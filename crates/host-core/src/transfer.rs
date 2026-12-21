//! Explicit, session-scoped file offers and receipts. Network requests never supply OS paths.
use std::path::PathBuf;
use std::path::Path;
use std::sync::{Mutex, atomic::{AtomicU8, Ordering}};
use std::time::{Duration, Instant};

use serde::Serialize;
use streetlight_file_io::{Destination, Source};
use streetlight_proto::control::Permissions;
use streetlight_proto::transfer::{
    Action, CHUNK_BYTES, Direction, Failure, Manifest, Offer, Phase, Reply,
};

type Result<T> = std::result::Result<T, Failure>;
const IDLE: Duration = Duration::from_secs(120);

struct Transfer {
    offer: Offer,
    phase: Phase,
    touched: Instant,
    index: u16,
    offset: u64,
    done: u64,
    source: Option<Source>,
    target: Option<Destination>,
}

impl Transfer {
    fn new(manifest: Manifest, phase: Phase) -> Self {
        let mut t = Self {
            offer: Offer {
                id: rand::random::<std::num::NonZeroU64>().get(),
                manifest,
            },
            phase,
            touched: Instant::now(),
            index: 0,
            offset: 0,
            done: 0,
            source: None,
            target: None,
        };
        t.advance(0);
        t
    }
    fn active(&self) -> bool {
        matches!(self.phase, Phase::Pending | Phase::Ready)
    }
    fn end(&mut self, phase: Phase) {
        self.phase = phase;
        self.source.take();
        self.target.take();
    }
    fn progress(&self) -> Reply {
        Reply::Progress {
            phase: self.phase.clone(),
            done: self.done,
        }
    }

    fn advance(&mut self, n: usize) {
        self.offset += n as u64;
        self.done += n as u64;
        let m = &self.offer.manifest;
        while usize::from(self.index) < m.extent()
            && m.file_size(self.index).unwrap_or(0) == self.offset
        {
            self.index += 1;
            self.offset = 0;
        }
        self.touched = Instant::now();
    }

    /// Goes back to an earlier place in what this host sends, for a viewer that lost chunks
    /// with its connection and resumes where its own copy ends.
    fn rewind(&mut self, index: u16, offset: u64) -> Result<()> {
        let done = self.offer.manifest.done_at(index, offset).ok_or(Failure::InvalidChunk)?;
        if self.phase != Phase::Ready || self.source.is_none() || done > self.done {
            return Err(Failure::InvalidChunk);
        }
        self.index = index;
        self.offset = offset;
        self.done = done;
        self.advance(0);
        Ok(())
    }

    fn remaining(&self, index: u16, offset: u64) -> Result<u64> {
        if self.phase != Phase::Ready {
            return Err(Failure::NotReady);
        }
        if self.index != index || self.offset != offset {
            return Err(Failure::InvalidChunk);
        }
        self.offer
            .manifest
            .file_size(index)
            .map(|size| size - offset)
            .ok_or(Failure::InvalidChunk)
    }

    fn handle(&mut self, action: Action, allowed: &dyn Fn() -> bool) -> Result<Reply> {
        if let Phase::Failed(issue) = self.phase {
            if matches!(action, Action::Status { .. } | Action::Cancel { .. }) {
                return Ok(self.progress());
            }
            return Err(issue);
        }
        match action {
            Action::Status { .. } => Ok(self.progress()),
            Action::Cancel { .. } => {
                if self.active() {
                    self.end(Phase::Failed(Failure::Cancelled));
                }
                Ok(self.progress())
            }
            Action::Push {
                index,
                offset,
                bytes,
                ..
            } => {
                let n = bytes.len();
                if !(1..=CHUNK_BYTES).contains(&n) || n as u64 > self.remaining(index, offset)? {
                    return Err(Failure::InvalidChunk);
                }
                self.target
                    .as_mut()
                    .ok_or(Failure::NotReady)?
                    .write(index, &bytes)?;
                self.advance(n);
                Ok(self.progress())
            }
            Action::Pull {
                index,
                offset,
                limit,
                ..
            } => {
                if !(1..=CHUNK_BYTES as u32).contains(&limit) {
                    return Err(Failure::InvalidChunk);
                }
                if (index, offset) != (self.index, self.offset) {
                    self.rewind(index, offset)?;
                }
                let count = self.remaining(index, offset)?.min(u64::from(limit)) as usize;
                let bytes = self
                    .source
                    .as_mut()
                    .ok_or(Failure::NotReady)?
                    .read(index, offset, count)?;
                self.advance(count);
                Ok(Reply::Chunk(bytes))
            }
            Action::Finish { .. } if self.phase == Phase::Complete => Ok(self.progress()),
            Action::Finish { .. } => {
                if self.phase != Phase::Ready
                    || usize::from(self.index) != self.offer.manifest.extent()
                {
                    return Err(Failure::NotReady);
                }
                if let Some(source) = &self.source {
                    source.unchanged()?;
                }
                if let Some(target) = &mut self.target {
                    target.publish(allowed)?;
                }
                self.end(Phase::Complete);
                Ok(self.progress())
            }
            _ => Err(Failure::InvalidChunk),
        }
    }
}

#[derive(Default)]
pub struct Room {
    closed: bool,
    incoming: Option<Transfer>,
    outgoing: Option<Transfer>,
}

#[derive(Serialize)]
pub struct LocalTransfer {
    pub id: String, // Keep full ID precision in JavaScript UIs.
    pub manifest: Manifest,
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
}

impl Room {
    fn slot(&mut self, dir: Direction) -> &mut Option<Transfer> {
        let slot = match dir {
            Direction::ToHost => &mut self.incoming,
            Direction::ToViewer => &mut self.outgoing,
        };
        if let Some(t) = slot
            && t.active()
            && t.touched.elapsed() >= IDLE
        {
            t.end(Phase::Failed(Failure::Cancelled));
        }
        slot
    }
    fn busy(&mut self) -> bool {
        [Direction::ToHost, Direction::ToViewer].into_iter()
            .any(|dir| self.slot(dir).as_ref().is_some_and(Transfer::active))
    }
    pub fn close(&mut self) {
        self.closed = true;
        self.incoming.take();
        self.outgoing.take();
    }
    pub fn revoke(&mut self, dir: Direction) {
        self.slot(dir).take();
    }

    pub fn local_status(&mut self, dir: Direction) -> Option<LocalTransfer> {
        let t = self.slot(dir).as_ref()?;
        Some(LocalTransfer {
            id: t.offer.id.to_string(),
            manifest: t.offer.manifest.clone(),
            phase: t.phase.clone(),
            done: t.done,
            total: t.offer.manifest.validate().unwrap_or_default(),
        })
    }

    pub fn offer_path(&mut self, path: &Path) -> Result<u64> {
        self.offer(|| Some(path.into()))?.map(|offer| offer.id).ok_or(Failure::NotFound)
    }

    fn offer(&mut self, path: impl FnOnce() -> Option<PathBuf>) -> Result<Option<Offer>> {
        if self.closed {
            return Err(Failure::Denied);
        }
        let slot = self.slot(Direction::ToViewer);
        if slot.as_ref().is_some_and(Transfer::active) {
            return Err(Failure::Busy);
        }
        let Some(path) = path() else { return Ok(None); };
        let (source, manifest) = Source::open(&path)?;
        let mut transfer = Transfer::new(manifest, Phase::Ready);
        transfer.source = Some(source);
        let offer = transfer.offer.clone();
        *slot = Some(transfer);
        Ok(Some(offer))
    }

    pub fn approve(&mut self, id: u64, path: &Path, replace: bool) -> Result<()> {
        self.approve_with(id, |manifest| Destination::prepare(path, manifest, replace))
    }

    fn approve_in_directory(&mut self, id: u64, directory: &Path, name: Option<&str>) -> Result<()> {
        self.approve_with(id, |manifest| {
            Destination::in_directory(directory, name.unwrap_or(&manifest.name), manifest)
        })
    }

    fn approve_with(&mut self, id: u64, prepare: impl FnOnce(&Manifest) -> Result<Destination>) -> Result<()> {
        if self.closed {
            return Err(Failure::Denied);
        }
        let t = self
            .slot(Direction::ToHost)
            .as_mut()
            .filter(|t| t.offer.id == id)
            .ok_or(Failure::NotFound)?;
        if t.phase != Phase::Pending {
            return Err(Failure::NotReady);
        }
        t.target = Some(prepare(&t.offer.manifest)?);
        t.phase = Phase::Ready;
        t.touched = Instant::now();
        Ok(())
    }

    pub fn exchange(&mut self, action: Action) -> Reply {
        self.exchange_if(action, &|| true)
    }

    fn exchange_if(&mut self, action: Action, allowed: &dyn Fn() -> bool) -> Reply {
        self.try_exchange(action, allowed)
            .unwrap_or_else(Reply::Failed)
    }

    fn try_exchange(&mut self, action: Action, allowed: &dyn Fn() -> bool) -> Result<Reply> {
        if self.closed || !allowed() {
            return Err(Failure::Denied);
        }
        let slot = self.slot(action.direction());
        let id = match action {
            Action::ClaimDrag => return Err(Failure::Denied),
            Action::Offered => {
                return Ok(Reply::Offered(
                    slot.as_ref()
                        .filter(|t| t.phase == Phase::Ready)
                        .map(|t| t.offer.clone()),
                ));
            }
            Action::Offer(manifest) => {
                if slot.as_ref().is_some_and(Transfer::active) {
                    return Err(Failure::Busy);
                }
                manifest.validate()?;
                let t = Transfer::new(manifest, Phase::Pending);
                let id = t.offer.id;
                *slot = Some(t);
                return Ok(Reply::Accepted(id));
            }
            Action::Status { id, .. }
            | Action::Push { id, .. }
            | Action::Pull { id, .. }
            | Action::Finish { id, .. }
            | Action::Cancel { id, .. } => id,
        };
        let t = slot
            .as_mut()
            .filter(|t| t.offer.id == id)
            .ok_or(Failure::NotFound)?;
        let result = t.handle(action, allowed);
        if let Err(
            error @ (Failure::Io
            | Failure::SourceChanged
            | Failure::DestinationExists
            | Failure::Denied),
        ) = result
        {
            t.end(Phase::Failed(error));
        }
        result
    }
}

/// Capture teardown can invalidate a direction without waiting on the disk.
pub struct SessionFiles {
    id: u128,
    grants: AtomicU8,
    room: Mutex<Room>,
}

impl SessionFiles {
    pub fn new(grants: Permissions) -> Self {
        Self {
            id: rand::random(),
            grants: AtomicU8::new(Self::bits(grants)),
            room: Mutex::new(Room::default()),
        }
    }
    fn bits(grants: Permissions) -> u8 {
        u8::from(Direction::ToHost.allowed(grants)) | (u8::from(Direction::ToViewer.allowed(grants)) << 1)
    }
    /// Whether a transfer is under way, to keep for a viewer that dropped out.
    pub fn busy(&self) -> bool {
        self.room.lock().unwrap().busy()
    }
    /// Carries the room into the viewer's next stream, under that stream's grants: a direction
    /// it no longer has loses its transfer.
    pub fn regrant(&self, grants: Permissions) {
        self.grants.store(Self::bits(grants), Ordering::Release);
        let mut room = self.room.lock().unwrap();
        self.cleanup(&mut room);
    }
    fn bit(dir: Direction) -> u8 {
        match dir {
            Direction::ToHost => 1,
            Direction::ToViewer => 2,
        }
    }
    pub fn id(&self) -> Option<String> {
        (self.grants.load(Ordering::Acquire) != 0).then(|| format!("{:032x}", self.id))
    }
    pub fn allows(&self, dir: Direction) -> bool {
        self.grants.load(Ordering::Acquire) & Self::bit(dir) != 0
    }

    pub fn revoke(&self, dir: Direction) {
        self.grants.fetch_and(!Self::bit(dir), Ordering::AcqRel);
        if let Ok(mut room) = self.room.try_lock() {
            self.cleanup(&mut room);
        }
    }
    pub fn close(&self) {
        self.grants.store(0, Ordering::Release);
        if let Ok(mut room) = self.room.try_lock() {
            room.close();
        }
    }
    fn cleanup(&self, room: &mut Room) {
        match self.grants.load(Ordering::Acquire) {
            0 => room.close(),
            1 => room.revoke(Direction::ToViewer),
            2 => room.revoke(Direction::ToHost),
            _ => {}
        }
    }
    fn run<T>(&self, dir: Direction, body: impl FnOnce(&mut Room) -> Result<T>) -> Result<T> {
        if !self.allows(dir) {
            return Err(Failure::Denied);
        }
        let mut room = self.room.lock().unwrap();
        self.cleanup(&mut room);
        if !self.allows(dir) {
            return Err(Failure::Denied);
        }
        let result = body(&mut room);
        self.cleanup(&mut room);
        if !self.allows(dir) {
            return Err(Failure::Denied);
        }
        result
    }
    pub fn exchange(&self, action: Action) -> Reply {
        let dir = action.direction();
        self.run(dir, |room| {
            Ok(room.exchange_if(action, &|| self.allows(dir)))
        })
        .unwrap_or_else(Reply::Failed)
    }
    pub fn offer_path(&self, path: &Path) -> Result<u64> {
        self.run(Direction::ToViewer, |r| r.offer_path(path))
    }

    pub(crate) fn claim_dragged_file(&self, path: impl FnOnce() -> Option<PathBuf>) -> Reply {
        self.run(Direction::ToViewer, |r| r.offer(path))
            .map(Reply::Offered)
            .unwrap_or_else(Reply::Failed)
    }
    pub fn approve(&self, id: u64, path: &Path, replace: bool) -> Result<()> {
        self.run(Direction::ToHost, |r| r.approve(id, path, replace))
    }
    /// The local picker supplies the directory. The portable offer name (or
    /// a local alternate) selects a child, never a peer-supplied absolute path.
    pub fn approve_in_directory(&self, id: u64, directory: &Path, name: Option<&str>) -> Result<()> {
        self.run(Direction::ToHost, |r| r.approve_in_directory(id, directory, name))
    }
    pub fn status(&self, dir: Direction) -> Option<LocalTransfer> {
        self.run(dir, |r| Ok(r.local_status(dir))).ok().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use streetlight_proto::transfer::{Contents, Entry, EntryKind};
    use std::fs as disk;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    fn offer(room: &RoomHandle, contents: Contents) -> u64 {
        let Reply::Accepted(id) = room.0.exchange(Action::Offer(Manifest {
            name: "Remote offer".into(),
            contents,
        })) else {
            panic!("offer denied");
        };
        id
    }
    struct RoomHandle(SessionFiles);
    fn session() -> RoomHandle {
        RoomHandle(SessionFiles::new(Permissions {
            file_receive: true,
            file_send: true,
            ..Permissions::basic(true, false, false)
        }))
    }
    fn push(id: u64, index: u16, offset: u64, bytes: &[u8]) -> Action {
        Action::Push {
            id,
            index,
            offset,
            bytes: bytes.into(),
        }
    }
    fn finish(id: u64, direction: Direction) -> Action {
        Action::Finish { direction, id }
    }

    #[test]
    fn nested_folder_remains_private_until_all_entries_finish() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("New folder");
        let room = session();
        let file = |name: &str, size| Entry {
            path: vec!["dir".into(), name.into()],
            kind: EntryKind::File { size },
        };
        let id = offer(
            &room,
            Contents::Folder(vec![
                Entry {
                    path: vec!["dir".into()],
                    kind: EntryKind::Directory,
                },
                file("empty", 0),
                file("résumé", 5),
            ]),
        );
        assert_eq!(
            room.0.exchange(push(id, 2, 0, b"hello")),
            Reply::Failed(Failure::NotReady)
        );
        assert_eq!(disk::read_dir(temp.path()).unwrap().count(), 0);
        room.0.approve(id, &dest, false).unwrap();
        assert_eq!(
            room.0.exchange(push(id, 0, 0, b"bad")),
            Reply::Failed(Failure::InvalidChunk)
        );
        assert_eq!(
            room.0.exchange(push(id, 2, 0, b"he")),
            Reply::Progress {
                phase: Phase::Ready,
                done: 2
            }
        );
        assert_eq!(
            room.0.exchange(push(id, 2, 1, b"bad")),
            Reply::Failed(Failure::InvalidChunk)
        );
        assert_eq!(
            room.0.exchange(finish(id, Direction::ToHost)),
            Reply::Failed(Failure::NotReady)
        );
        assert!(!dest.exists());
        room.0.exchange(push(id, 2, 2, b"llo"));
        assert_eq!(
            room.0.exchange(finish(id, Direction::ToHost)),
            Reply::Progress {
                phase: Phase::Complete,
                done: 5
            }
        );
        assert_eq!(disk::read(dest.join("dir/résumé")).unwrap(), b"hello");
        assert_eq!(disk::read(dest.join("dir/empty")).unwrap(), b"");
        assert_eq!(disk::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn collisions_cancellation_and_revocation_leave_original_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("exists");
        let room = session();
        let receive = || offer(&room, Contents::File { size: 5 });
        let id = receive();
        room.0.approve(id, &target, false).unwrap();
        room.0.exchange(push(id, 0, 0, b"hello"));
        disk::write(&target, b"original").unwrap();
        assert_eq!(
            room.0.exchange(finish(id, Direction::ToHost)),
            Reply::Failed(Failure::DestinationExists)
        );
        assert_eq!(disk::read(&target).unwrap(), b"original");
        let id = receive();
        assert_eq!(
            room.0.approve(id, &target, false),
            Err(Failure::DestinationExists)
        );
        room.0.approve(id, &target, true).unwrap();
        room.0.exchange(push(id, 0, 0, b"xx"));
        assert_eq!(
            room.0.exchange(Action::Cancel {
                direction: Direction::ToHost,
                id
            }),
            Reply::Progress {
                phase: Phase::Failed(Failure::Cancelled),
                done: 2
            }
        );
        assert_eq!(disk::read(&target).unwrap(), b"original");
        let id = receive();
        room.0.approve(id, &target, true).unwrap();
        room.0.exchange(push(id, 0, 0, b"hello"));
        assert_eq!(
            room.0.exchange(finish(id, Direction::ToHost)),
            Reply::Progress {
                phase: Phase::Complete,
                done: 5
            }
        );
        assert_eq!(disk::read(&target).unwrap(), b"hello");
        let id = receive();
        room.0
            .approve(id, &temp.path().join("stopped"), false)
            .unwrap();
        assert_eq!(disk::read_dir(temp.path()).unwrap().count(), 2);
        room.0.revoke(Direction::ToHost);
        assert_eq!(disk::read_dir(temp.path()).unwrap().count(), 1);
        assert_eq!(
            room.0.exchange(push(id, 0, 0, b"hello")),
            Reply::Failed(Failure::Denied)
        );
        assert_eq!(room.0.exchange(Action::Offered), Reply::Offered(None));
        room.0.close();
        assert_eq!(
            room.0.exchange(Action::Offered),
            Reply::Failed(Failure::Denied)
        );
    }

    #[cfg(unix)]
    #[test]
    fn refuses_source_symlinks_and_anchors_destination_to_selected_directory() {
        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path().join("outside");
        let selected = temp.path().join("selected");
        let moved = temp.path().join("moved");
        disk::create_dir(&outside).unwrap();
        disk::create_dir(&selected).unwrap();
        symlink(&outside, selected.join("link")).unwrap();
        let room = session();
        assert_eq!(room.0.offer_path(&selected), Err(Failure::InvalidManifest));
        let id = offer(&room, Contents::File { size: 1 });
        room.0
            .approve(id, &selected.join("destination"), false)
            .unwrap();
        disk::rename(&selected, &moved).unwrap();
        symlink(&outside, &selected).unwrap();
        room.0.exchange(push(id, 0, 0, b"x"));
        assert_eq!(
            room.0.exchange(finish(id, Direction::ToHost)),
            Reply::Progress {
                phase: Phase::Complete,
                done: 1
            }
        );
        assert_eq!(disk::read_dir(&outside).unwrap().count(), 0);
        assert_eq!(disk::read(moved.join("destination")).unwrap(), b"x");
    }

    #[test]
    fn download_reads_selected_file_in_bounded_chunks_and_detects_changes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("selected.bin");
        let bytes = vec![0xaa; CHUNK_BYTES * 3 + 23];
        disk::write(&path, &bytes).unwrap();
        let room = session();
        let mut offset = 0;
        let mut received = Vec::new();
        let id = room.0.offer_path(&path).unwrap();
        assert!(matches!(room.0.exchange(Action::Offered), Reply::Offered(Some(p)) if p.id == id));
        while offset < bytes.len() as u64 {
            let Reply::Chunk(chunk) = room.0.exchange(Action::Pull {
                id,
                offset,
                index: 0,
                limit: CHUNK_BYTES as u32,
            }) else {
                panic!("chunk denied");
            };
            received.extend_from_slice(&chunk);
            offset += chunk.len() as u64;
        }
        assert_eq!(received, bytes);
        assert_eq!(
            room.0.exchange(finish(id, Direction::ToViewer)),
            Reply::Progress {
                phase: Phase::Complete,
                done: offset
            }
        );
        let id = room.0.offer_path(&path).unwrap();
        disk::write(&path, b"changed").unwrap();
        assert_eq!(
            room.0.exchange(Action::Pull {
                id,
                index: 0,
                offset: 0,
                limit: 512
            }),
            Reply::Failed(Failure::SourceChanged)
        );
    }
}
