//! Local file consent. Network viewers only use the scoped transfer protocol.
use std::{ffi::OsString, os::unix::ffi::OsStringExt, path::PathBuf, sync::Arc};

use ashpd::desktop::file_chooser::SelectedFiles;
use serde::{Deserialize, Serialize};
use streetlight_host_core::transfer::{LocalTransfer, SessionFiles};
use streetlight_proto::transfer::{Action, Direction, Failure, Reply};

/// What the local file page and command need from a host.
pub(crate) trait LocalFiles: Send + Sync + 'static {
    /// The active session's file room, if its id is `room`.
    fn host_files(&self, room: &str) -> Option<Arc<SessionFiles>>;
    fn host_file_room(&self) -> Option<String>;
    /// Holds remote input while a picker on the host is open: it is the local person's consent,
    /// not something a viewer may click. Waits for input being delivered.
    fn hold_input_for_picker(self: Arc<Self>) -> impl std::future::Future<Output = PickerHold> + Send;
}

/// Remote input is held while the box lives; `Busy` while another picker is open.
pub(crate) type PickerHold = std::result::Result<Box<dyn Send>, Failure>;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum DialogRequest {
    Status {
        room: String,
    },
    OfferFile {
        room: String,
    },
    OfferFolder {
        room: String,
    },
    Approve {
        room: String,
        id: String,
        name: Option<String>,
    },
    Cancel {
        room: String,
        id: String,
        incoming: bool,
    },
}

/// Available to the token-authenticated, origin-less local command line only.
#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum CliRequest {
    Status,
    Offer {
        room: String,
        path: PathBuf,
    },
    Approve {
        room: String,
        id: String,
        directory: PathBuf,
        name: Option<String>,
    },
    Cancel {
        room: String,
        id: String,
        incoming: bool,
    },
}

#[derive(Serialize)]
pub(crate) struct Snapshot {
    pub room: Option<String>,
    send_allowed: bool,
    receive_allowed: bool,
    outgoing: Option<LocalTransfer>,
    incoming: Option<LocalTransfer>,
}

pub(crate) type Result = std::result::Result<Snapshot, FileError>;

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum FileError {
    Transfer(Failure),
    Picker(PickerError),
}

#[derive(Serialize)]
pub(crate) enum PickerError {
    PickerUnavailable,
}

impl From<Failure> for FileError {
    fn from(failure: Failure) -> Self {
        Self::Transfer(failure)
    }
}

impl Snapshot {
    fn from_room(room: Option<&SessionFiles>) -> Self {
        Self {
            room: room.and_then(SessionFiles::id),
            send_allowed: room.is_some_and(|r| r.allows(Direction::ToViewer)),
            receive_allowed: room.is_some_and(|r| r.allows(Direction::ToHost)),
            outgoing: room.and_then(|r| r.status(Direction::ToViewer)),
            incoming: room.and_then(|r| r.status(Direction::ToHost)),
        }
    }
}

pub(crate) async fn dialog(state: Arc<impl LocalFiles>, request: DialogRequest) -> Result {
    let id = match &request {
        DialogRequest::Status { room }
        | DialogRequest::OfferFile { room }
        | DialogRequest::OfferFolder { room }
        | DialogRequest::Approve { room, .. }
        | DialogRequest::Cancel { room, .. } => room,
    };
    let room = state.host_files(id).ok_or(Failure::Denied)?;
    match request {
        DialogRequest::Status { .. } => read(room).await,
        DialogRequest::Cancel { id, incoming, .. } => {
            execute(room, move |room| cancel(room, &id, incoming)).await
        }
        DialogRequest::OfferFile { .. } | DialogRequest::OfferFolder { .. } => {
            if !room.allows(Direction::ToViewer) {
                return Err(Failure::Denied.into());
            }
            let directory = matches!(request, DialogRequest::OfferFolder { .. });
            let path = pick(state, directory, false).await?;
            execute(room, move |room| room.offer_path(&path).map(|_| ())).await
        }
        DialogRequest::Approve { id, name, .. } => {
            if !room.allows(Direction::ToHost) {
                return Err(Failure::Denied.into());
            }
            let approved = id.parse().map_err(|_| Failure::NotFound)?;
            // Scope this picker to the request shown by the page. The worker
            // rejects a replacement request even if the user already chose a folder.
            let directory = pick(state, true, true).await?;
            execute(room, move |room| {
                room.approve_in_directory(approved, &directory, name.as_deref())
            })
            .await
        }
    }
}

pub(crate) async fn cli(state: Arc<impl LocalFiles>, request: CliRequest) -> Result {
    match request {
        CliRequest::Status => match state.host_file_room().and_then(|id| state.host_files(&id)) {
            Some(room) => read(room).await,
            None => Ok(Snapshot::from_room(None)),
        },
        CliRequest::Offer { room, path } => {
            execute(
                state.host_files(&room).ok_or(Failure::Denied)?,
                move |room| {
                    if !path.is_absolute() {
                        return Err(Failure::InvalidManifest);
                    }
                    room.offer_path(&path).map(|_| ())
                },
            )
            .await
        }
        CliRequest::Approve {
            room,
            id,
            directory,
            name,
        } => {
            let id = id.parse().map_err(|_| Failure::NotFound)?;
            execute(
                state.host_files(&room).ok_or(Failure::Denied)?,
                move |room| room.approve_in_directory(id, &directory, name.as_deref()),
            )
            .await
        }
        CliRequest::Cancel { room, id, incoming } => {
            execute(
                state.host_files(&room).ok_or(Failure::Denied)?,
                move |room| cancel(room, &id, incoming),
            )
            .await
        }
    }
}

async fn read(room: Arc<SessionFiles>) -> Result {
    execute(room, |_| Ok(())).await
}

async fn execute(
    room: Arc<SessionFiles>,
    work: impl FnOnce(&SessionFiles) -> std::result::Result<(), Failure> + Send + 'static,
) -> Result {
    tokio::task::spawn_blocking(move || {
        work(&room)?;
        Ok(Snapshot::from_room(Some(&room)))
    })
    .await
    .map_err(|_| Failure::Io)?
}

fn cancel(room: &SessionFiles, id: &str, incoming: bool) -> std::result::Result<(), Failure> {
    let id = id.parse().map_err(|_| Failure::NotFound)?;
    let direction = if incoming {
        Direction::ToHost
    } else {
        Direction::ToViewer
    };
    match room.exchange(Action::Cancel { direction, id }) {
        Reply::Failed(issue) => Err(issue),
        _ => Ok(()),
    }
}

async fn pick(
    state: Arc<impl LocalFiles>,
    directory: bool,
    destination: bool,
) -> std::result::Result<PathBuf, FileError> {
    // Keep the input lease until the dialog closes, even if the browser is closed.
    tokio::spawn(async move {
        let _pause = state.hold_input_for_picker().await?;
        let chooser = SelectedFiles::open_file()
            .title(if destination {
                "Choose where Streetlight should save the incoming item"
            } else {
                "Choose one item to offer to the Streetlight viewer"
            })
            .accept_label(if destination {
                "Approve destination"
            } else {
                "Offer item"
            })
            .directory(directory)
            .multiple(false)
            .modal(true);
        let response = chooser
            .send()
            .await
            .and_then(|request| request.response())
            .map_err(|error| match error {
                ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled) => {
                    FileError::Transfer(Failure::Cancelled)
                }
                _ => FileError::Picker(PickerError::PickerUnavailable),
            })?;
        let [uri] = response.uris() else {
            return Err(Failure::InvalidManifest.into());
        };
        let path = local_file_uri(uri.as_str()).ok_or(Failure::InvalidManifest)?;
        if destination && !path.is_dir() {
            return Err(Failure::InvalidManifest.into());
        }
        Ok(path)
    })
    .await
    .map_err(|_| Failure::Io)?
}

fn local_file_uri(uri: &str) -> Option<PathBuf> {
    let uri = uri.strip_prefix("file://")?;
    let path = uri
        .strip_prefix("localhost/")
        .map_or(uri, |_| &uri["localhost".len()..]);
    if !path.starts_with('/') || path.starts_with("//") || path.contains(['?', '#']) {
        return None;
    }
    let raw = path.as_bytes();
    if raw.iter().enumerate().any(|(index, byte)| {
        *byte == b'%'
            && !raw
                .get(index + 1..index + 3)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
    }) {
        return None;
    }
    let data = percent_encoding::percent_decode(raw).collect::<Vec<_>>();
    if data.contains(&0) || data.starts_with(b"//") {
        return None;
    }
    let path = PathBuf::from(OsString::from_vec(data));
    if path
        .components()
        .any(|part| part == std::path::Component::ParentDir)
    {
        return None;
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_paths_are_exactly_one_local_absolute_item() {
        assert_eq!(
            local_file_uri("file:///tmp/space%20and%20%23"),
            Some("/tmp/space and #".into())
        );
        assert_eq!(
            local_file_uri("file://localhost/tmp/item"),
            Some("/tmp/item".into())
        );
        for input in [
            "smb://machine/private",
            "file://machine/private",
            "file:relative",
            "file:///tmp/x%00y",
            "file:///tmp/%GG",
            "file:///tmp/%2e%2e/private",
            "file:////tmp/item",
        ] {
            assert!(local_file_uri(input).is_none(), "{input}");
        }
    }
}
