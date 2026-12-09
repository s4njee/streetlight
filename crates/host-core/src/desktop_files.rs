//! Local AppKit file commands. Only the scoped room survives across an open panel.
use std::{
    ffi::{CStr, CString, c_char},
    path::Path,
    ptr,
    sync::Arc,
};

use streetlight_proto::transfer::{Action, Direction, Failure, Reply};

use super::{Service, json_string};
use crate::transfer::SessionFiles;

/// The returned clone has no capture lifecycle lock. Stop and revoke invalidate it.
#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_files(
    service: *const Service,
    room: *const c_char,
) -> *mut Arc<SessionFiles> {
    if service.is_null() || room.is_null() {
        return ptr::null_mut();
    }
    let state = &unsafe { &*service }.state;
    if !state.config.files || state.closed.load(std::sync::atomic::Ordering::Acquire) {
        return ptr::null_mut();
    }
    let Ok(id) = unsafe { CStr::from_ptr(room) }.to_str() else {
        return ptr::null_mut();
    };
    state
        .session
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|s| {
            (s.files.id().as_deref() == Some(id)).then(|| Box::into_raw(Box::new(s.files.clone())))
        })
        .unwrap_or(ptr::null_mut())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_files_free(files: *mut Arc<SessionFiles>) {
    if !files.is_null() {
        drop(unsafe { Box::from_raw(files) });
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_files_status(files: *const Arc<SessionFiles>) -> *mut c_char {
    let Some(files) = (unsafe { files.as_ref() }) else {
        return ptr::null_mut();
    };
    json_string(serde_json::json!({
        "send_allowed": files.allows(Direction::ToViewer),
        "receive_allowed": files.allows(Direction::ToHost),
        "outgoing": files.status(Direction::ToViewer),
        "incoming": files.status(Direction::ToHost),
    }))
}

fn file_action_result(result: Result<(), Failure>) -> *mut c_char {
    match result {
        Ok(()) => ptr::null_mut(),
        Err(issue) => CString::new(format!("{issue:?}")).unwrap().into_raw(),
    }
}

unsafe fn text<'a>(value: *const c_char) -> Result<&'a str, Failure> {
    if value.is_null() {
        return Err(Failure::InvalidManifest);
    }
    unsafe { CStr::from_ptr(value) }
        .to_str()
        .map_err(|_| Failure::InvalidManifest)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_files_offer(
    files: *const Arc<SessionFiles>,
    path: *const c_char,
) -> *mut c_char {
    file_action_result((|| {
        let files = unsafe { files.as_ref() }.ok_or(Failure::Denied)?;
        let path = unsafe { text(path)? };
        files.offer_path(Path::new(path)).map(|_| ())
    })())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_files_approve(
    files: *const Arc<SessionFiles>,
    id: *const c_char,
    directory: *const c_char,
    name: *const c_char,
) -> *mut c_char {
    file_action_result((|| {
        let files = unsafe { files.as_ref() }.ok_or(Failure::Denied)?;
        let id: u64 = unsafe { text(id)? }
            .parse()
            .map_err(|_| Failure::NotFound)?;
        let directory = unsafe { text(directory)? };
        let name = if name.is_null() {
            None
        } else {
            Some(unsafe { text(name)? })
        };
        files.approve_in_directory(id, Path::new(directory), name)
    })())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_files_cancel(
    files: *const Arc<SessionFiles>,
    incoming: bool,
    id: *const c_char,
) -> *mut c_char {
    file_action_result((|| {
        let files = unsafe { files.as_ref() }.ok_or(Failure::Denied)?;
        let id: u64 = unsafe { text(id)? }
            .parse()
            .map_err(|_| Failure::NotFound)?;
        let direction = if incoming {
            Direction::ToHost
        } else {
            Direction::ToViewer
        };
        match files.exchange(Action::Cancel { direction, id }) {
            Reply::Failed(issue) => Err(issue),
            _ => Ok(()),
        }
    })())
}

#[cfg(test)]
mod tests {
    use super::*;
    use streetlight_proto::control::Permissions;

    #[test]
    fn retaining_a_local_picker_handle_does_not_keep_a_closed_room_alive() {
        let files = Arc::new(SessionFiles::new(Permissions {
            file_send: true,
            file_receive: true,
            ..Permissions::basic(true, false, false)
        }));
        let scope = Box::into_raw(Box::new(files.clone()));
        let scratch = tempfile::tempdir().unwrap();
        let source = scratch.path().join("authorized.txt");
        std::fs::write(&source, b"fixture bytes").unwrap();
        let path = CString::new(source.to_str().unwrap()).unwrap();
        assert!(unsafe { sl_host_files_offer(scope, path.as_ptr()) }.is_null());
        files.close();
        let denied = unsafe { sl_host_files_offer(scope, path.as_ptr()) };
        assert!(!denied.is_null());
        assert_eq!(
            unsafe { CString::from_raw(denied) }.to_str().unwrap(),
            "Denied"
        );
        assert!(files.status(Direction::ToViewer).is_none());
        unsafe { sl_host_files_free(scope) };
    }

    #[test]
    fn destination_consent_is_bound_to_one_offer_and_never_replaces_a_file() {
        use streetlight_proto::transfer::{Contents, Manifest, Phase};
        let files = Arc::new(SessionFiles::new(Permissions {
            file_send: true,
            file_receive: true,
            ..Permissions::basic(true, false, false)
        }));
        let scope = Box::into_raw(Box::new(files.clone()));
        let scratch = tempfile::tempdir().unwrap();
        let folder = CString::new(scratch.path().to_str().unwrap()).unwrap();
        let original = scratch.path().join("receipt.txt");
        std::fs::write(&original, b"do not replace").unwrap();
        let Reply::Accepted(id) = files.exchange(Action::Offer(Manifest {
            name: "receipt.txt".into(),
            contents: Contents::File { size: 3 },
        })) else {
            panic!("fixture offer refused")
        };
        let id_text = CString::new(id.to_string()).unwrap();
        let alternate = CString::new("Copy of receipt.txt").unwrap();
        let error =
            unsafe { sl_host_files_approve(scope, id_text.as_ptr(), folder.as_ptr(), ptr::null()) };
        assert!(!error.is_null());
        assert_eq!(
            unsafe { CString::from_raw(error) }.to_str().unwrap(),
            "DestinationExists"
        );
        assert_eq!(
            files.status(Direction::ToHost).unwrap().phase,
            Phase::Pending
        );
        assert!(
            unsafe {
                sl_host_files_approve(scope, id_text.as_ptr(), folder.as_ptr(), alternate.as_ptr())
            }
            .is_null()
        );
        files.revoke(Direction::ToViewer);
        assert!(matches!(
            files.exchange(Action::Push {
                id,
                index: 0,
                offset: 0,
                bytes: b"new".to_vec()
            }),
            Reply::Progress {
                phase: Phase::Ready,
                done: 3
            }
        ));
        assert!(!scratch.path().join("Copy of receipt.txt").exists());
        assert!(matches!(
            files.exchange(Action::Finish {
                direction: Direction::ToHost,
                id
            }),
            Reply::Progress {
                phase: Phase::Complete,
                done: 3
            }
        ));
        assert_eq!(std::fs::read(original).unwrap(), b"do not replace");
        assert_eq!(
            std::fs::read(scratch.path().join("Copy of receipt.txt")).unwrap(),
            b"new"
        );
        unsafe { sl_host_files_free(scope) };
    }
}
