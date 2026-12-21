//! Viewer file transport. Protocol messages only carry logical names and chunks.
//! Callers stage or export system document-provider URLs through their local adapter.
use std::path::{Path, PathBuf};
use std::cell::Cell;
use std::sync::{Mutex, atomic::Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use streetlight_file_io::{Destination, Source};
use streetlight_proto::transfer::{Action, CHUNK_BYTES, Direction, Failure, Manifest, Offer, Phase, Reply};

use crate::Client;

pub const MOVING: u8 = 0;
pub const WAITING_FOR_HOST: u8 = 1;

pub fn io_error(error: Failure) -> anyhow::Error {
    anyhow::anyhow!("{error:?}")
}

impl Client {
    pub fn offered_file_at(&self, epoch: u64) -> Result<Option<Offer>> {
        match self.transfer_at(epoch, Action::Offered)? {
            Reply::Offered(offer) => Ok(offer),
            Reply::Failed(issue) => Err(io_error(issue)),
            _ => anyhow::bail!("unexpected file offer"),
        }
    }

    /// Ask the host to turn the current drag into an ordinary session file offer.
    pub fn claim_dragged_file_at(&self, epoch: u64) -> Result<Option<Offer>> {
        match self.transfer_at(epoch, Action::ClaimDrag)? {
            Reply::Offered(offer) => Ok(offer),
            Reply::Failed(issue) => Err(io_error(issue)),
            _ => anyhow::bail!("unexpected file drag response"),
        }
    }

    /// The selected document has already been snapshotted to app-private staging.
    pub fn send_file_at(
        &self,
        epoch: u64,
        path: &Path,
        progress: &dyn Fn(u8, u64, u64) -> bool,
    ) -> Result<()> {
        FileJob::send(path)?.run(self, epoch, progress)
    }

    /// Download into private staging, then let the platform export the finished item.
    /// The entire offer must match the one the viewer saw before choosing to receive it.
    pub fn receive_file_at(
        &self,
        epoch: u64,
        expected: &Offer,
        parent: &Path,
        progress: &dyn Fn(u8, u64, u64) -> bool,
    ) -> Result<()> {
        FileJob::receive(expected.clone(), parent).run(self, epoch, progress)
    }

    /// Fulfill a local file promise at the exact path supplied by the drop destination.
    pub fn receive_file_to_at(
        &self,
        epoch: u64,
        expected: &Offer,
        destination: &Path,
        progress: &dyn Fn(u8, u64, u64) -> bool,
    ) -> Result<()> {
        FileJob::receive_to(expected.clone(), destination).run(self, epoch, progress)
    }

    /// Whether a request that failed without a reply lost the connection, in a way the viewer
    /// reconnects from. Waits for QUIC's verdict: a dropout shows as an idle timeout.
    fn connection_dropped(&self) -> bool {
        let deadline = Instant::now() + Duration::from_secs(8);
        while self.conn.close_reason().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        self.reconnectable()
    }

    /// After a request for stream `epoch` failed: the epoch of the same stream restarted, as a
    /// resize or a game's quality change does, waiting up to 5 s for it to come back. The host
    /// keeps the session and its transfers through that. None when the stream didn't restart.
    fn restarted_stream(&self, epoch: u64) -> Option<u64> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let (streaming, now) = (self.shared.streaming.load(Ordering::Acquire), self.shared.cursor_epoch.load(Ordering::Acquire));
            if streaming && now != epoch { return Some(now); }
            if streaming || self.conn.close_reason().is_some() || Instant::now() >= deadline { return None; }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// A transfer the connection dropped in the middle of. It goes on from where it stopped when
/// [`FileJob::run`] is called again on the viewer's next stream with the same host.
#[derive(Debug)]
pub struct Interrupted;

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the connection dropped; the transfer goes on when the viewer reconnects")
    }
}

impl std::error::Error for Interrupted {}

/// Whether `error` is an [`Interrupted`] transfer, to resume rather than report.
pub fn interrupted(error: &anyhow::Error) -> bool {
    error.is::<Interrupted>()
}

/// One item moving between viewer and host. It outlives the connection it started on: when a
/// dropout interrupts it, the host keeps its side for the viewer's return (DESK-4), and running
/// it again on the next stream carries on from the last chunk either side has.
pub struct FileJob {
    state: Mutex<Job>,
    manifest: Manifest,
    total: u64,
}

enum Job {
    Send { source: Source, id: Option<u64> },
    Receive { offer: Offer, place: Place, destination: Option<Destination>, done: u64 },
    Finished,
}

enum Place {
    Directory(PathBuf),
    Exact(PathBuf),
}

impl FileJob {
    /// Sends the item at `path`, a snapshot the platform made.
    pub fn send(path: &Path) -> Result<Self> {
        let (source, manifest) = Source::open(path).map_err(io_error)?;
        let total = manifest.validate().map_err(io_error)?;
        Ok(Self { state: Mutex::new(Job::Send { source, id: None }), manifest, total })
    }

    /// Receives the host's offer into `parent`, under the offer's name.
    pub fn receive(offer: Offer, parent: &Path) -> Self {
        Self::receiving(offer, Place::Directory(parent.into()))
    }

    /// Receives the host's offer at exactly `destination`, as a drop destination asks.
    pub fn receive_to(offer: Offer, destination: &Path) -> Self {
        Self::receiving(offer, Place::Exact(destination.into()))
    }

    fn receiving(offer: Offer, place: Place) -> Self {
        let manifest = offer.manifest.clone();
        let total = manifest.validate().unwrap_or(0);
        Self { state: Mutex::new(Job::Receive { offer, place, destination: None, done: 0 }), manifest, total }
    }

    pub fn name(&self) -> &str {
        &self.manifest.name
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    /// Runs the transfer, or resumes it, on `client`'s stream with `epoch`. Errors with
    /// [`Interrupted`] when the connection dropped: run it again after reconnecting. Any other
    /// error, or a progress callback returning false, ends it for good.
    pub fn run(&self, client: &Client, epoch: u64, progress: &dyn Fn(u8, u64, u64) -> bool) -> Result<()> {
        let mut job = self.state.lock().unwrap();
        let direction = match &*job {
            Job::Send { .. } => Direction::ToHost,
            Job::Receive { .. } => Direction::ToViewer,
            Job::Finished => anyhow::bail!("the transfer has ended"),
        };
        let mut lost = false;
        // A restart of the stream moves the job on to its new epoch.
        let epoch = Cell::new(epoch);
        let request = |action: Action, lost: &mut bool| -> Result<Reply> {
            loop {
                match client.transfer_at(epoch.get(), action.clone()) {
                    Err(_) if let Some(next) = client.restarted_stream(epoch.get()) => epoch.set(next),
                    reply => return reply.inspect_err(|_| *lost = client.connection_dropped()),
                }
            }
        };
        let result = match &mut *job {
            Job::Send { source, id } => self.send_on(source, id, progress, &mut |a| request(a, &mut lost)),
            Job::Receive { offer, place, destination, done } => {
                self.receive_on(client, &epoch, offer, place, destination, done, progress, &mut |a| request(a, &mut lost))
            }
            Job::Finished => unreachable!(),
        };
        match result {
            Ok(()) => {
                *job = Job::Finished;
                Ok(())
            }
            Err(_) if lost => Err(Interrupted.into()),
            Err(error) => {
                let id = match &*job {
                    Job::Send { id, .. } => *id,
                    Job::Receive { offer, .. } => Some(offer.id),
                    Job::Finished => None,
                };
                if let Some(id) = id {
                    let _ = client.transfer_at(epoch.get(), Action::Cancel { direction, id });
                }
                *job = Job::Finished;
                Err(error)
            }
        }
    }

    /// Cancels it, on the host too if `client` still reaches it.
    pub fn cancel(&self, client: Option<(&Client, u64)>) {
        let mut job = self.state.lock().unwrap();
        let (direction, id) = match &*job {
            Job::Send { id, .. } => (Direction::ToHost, *id),
            Job::Receive { offer, .. } => (Direction::ToViewer, Some(offer.id)),
            Job::Finished => return,
        };
        if let (Some((client, epoch)), Some(id)) = (client, id) {
            let _ = client.transfer_at(epoch, Action::Cancel { direction, id });
        }
        *job = Job::Finished;
    }

    fn send_on(
        &self,
        source: &mut Source,
        id: &mut Option<u64>,
        progress: &dyn Fn(u8, u64, u64) -> bool,
        request: &mut dyn FnMut(Action) -> Result<Reply>,
    ) -> Result<()> {
        let (manifest, total) = (&self.manifest, self.total);
        let direction = Direction::ToHost;
        allow_progress(progress(WAITING_FOR_HOST, 0, total))?;
        let id = match *id {
            Some(id) => id,
            None => match request(Action::Offer(manifest.clone()))? {
                Reply::Accepted(accepted) => *id.insert(accepted),
                Reply::Failed(issue) => return Err(io_error(issue)),
                _ => anyhow::bail!("unexpected file offer response"),
            },
        };
        // Waits for the host's approval; a resumed transfer is usually approved already.
        let deadline = Instant::now() + Duration::from_secs(110);
        let mut done = loop {
            match request(Action::Status { direction, id })? {
                Reply::Progress { phase: Phase::Ready, done } => break done,
                Reply::Progress { phase: Phase::Complete, .. } => return Ok(()),
                Reply::Progress { phase: Phase::Pending, done: 0 } if Instant::now() < deadline => {
                    allow_progress(progress(WAITING_FOR_HOST, 0, total))?;
                    std::thread::sleep(Duration::from_millis(200));
                }
                Reply::Progress { phase: Phase::Pending, .. } => anyhow::bail!("ApprovalTimedOut"),
                Reply::Progress { phase: Phase::Failed(issue), .. } | Reply::Failed(issue) => return Err(io_error(issue)),
                _ => anyhow::bail!("unexpected file approval"),
            }
        };
        ensure!(done <= total, "invalid file progress from host");
        let (first, mut offset) = manifest.position(done);
        for index in first..manifest.extent() as u16 {
            let Some(size) = manifest.file_size(index) else { continue };
            if index != first { offset = 0; }
            while offset < size {
                allow_progress(progress(MOVING, done, total))?;
                let count = (size - offset).min(CHUNK_BYTES as u64) as usize;
                let bytes = source.read(index, offset, count).map_err(io_error)?;
                done += bytes.len() as u64;
                expect_progress(request(Action::Push { id, index, offset, bytes })?, Phase::Ready, done)?;
                offset += count as u64;
            }
        }
        source.unchanged().map_err(io_error)?;
        allow_progress(progress(MOVING, done, total))?;
        expect_progress(request(Action::Finish { direction, id })?, Phase::Complete, total)
    }

    #[allow(clippy::too_many_arguments)]
    fn receive_on(
        &self,
        client: &Client,
        epoch: &Cell<u64>,
        offer: &Offer,
        place: &Place,
        destination: &mut Option<Destination>,
        done: &mut u64,
        progress: &dyn Fn(u8, u64, u64) -> bool,
        request: &mut dyn FnMut(Action) -> Result<Reply>,
    ) -> Result<()> {
        let (manifest, total) = (&self.manifest, self.total);
        let direction = Direction::ToViewer;
        manifest.validate().map_err(io_error)?;
        allow_progress(progress(MOVING, *done, total))?;
        match request(Action::Offered)? {
            Reply::Offered(Some(now)) if now == *offer => {}
            Reply::Failed(issue) => return Err(io_error(issue)),
            _ => anyhow::bail!("OfferChanged"),
        }
        let target = match destination {
            Some(target) => target,
            None => destination.insert(match place {
                Place::Directory(parent) => Destination::in_directory(parent, &manifest.name, manifest),
                Place::Exact(path) => Destination::prepare(path, manifest, false),
            }.map_err(io_error)?),
        };
        let id = offer.id;
        let (first, mut offset) = manifest.position(*done);
        for index in first..manifest.extent() as u16 {
            let Some(size) = manifest.file_size(index) else { continue };
            if index != first { offset = 0; }
            while offset < size {
                allow_progress(progress(MOVING, *done, total))?;
                let limit = (size - offset).min(CHUNK_BYTES as u64) as u32;
                let data = match request(Action::Pull { id, index, offset, limit })? {
                    Reply::Chunk(data) => data,
                    Reply::Failed(issue) => return Err(io_error(issue)),
                    _ => anyhow::bail!("unexpected file chunk"),
                };
                target.write(index, &data).map_err(io_error)?;
                offset += data.len() as u64;
                *done += data.len() as u64;
            }
        }
        allow_progress(progress(MOVING, *done, total))?;
        expect_progress(request(Action::Finish { direction, id })?, Phase::Complete, total)?;
        let finished = *done;
        target
            .publish(&|| client.file_transfer_allowed(epoch.get(), direction) && progress(MOVING, finished, total))
            .map_err(io_error)
    }
}

fn allow_progress(allowed: bool) -> Result<()> {
    if allowed {
        Ok(())
    } else {
        Err(io_error(Failure::Cancelled))
    }
}

fn expect_progress(reply: Reply, wanted: Phase, expected: u64) -> Result<()> {
    match reply {
        Reply::Progress {
            phase: Phase::Failed(issue),
            ..
        }
        | Reply::Failed(issue) => Err(io_error(issue)),
        Reply::Progress { phase, done } => {
            ensure!(
                phase == wanted && done == expected,
                "invalid file progress from host"
            );
            Ok(())
        }
        _ => anyhow::bail!("unexpected file progress"),
    }
}
