//! Viewer file transport. Protocol messages only carry logical names and chunks.
//! Callers stage or export system document-provider URLs through their local adapter.
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use streetlight_file_io::{Destination, Source};
use streetlight_proto::transfer::{Action, CHUNK_BYTES, Direction, Failure, Offer, Phase, Reply};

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
        let (mut source, manifest) = Source::open(path).map_err(io_error)?;
        let total = manifest.validate().map_err(io_error)?;
        allow_progress(progress(WAITING_FOR_HOST, 0, total))?;
        let id = match self.transfer_at(epoch, Action::Offer(manifest.clone()))? {
            Reply::Accepted(id) => id,
            Reply::Failed(issue) => return Err(io_error(issue)),
            _ => anyhow::bail!("unexpected file offer response"),
        };
        let direction = Direction::ToHost;
        let result = (|| {
            let deadline = Instant::now() + Duration::from_secs(110);
            loop {
                allow_progress(progress(WAITING_FOR_HOST, 0, total))?;
                match self.transfer_at(epoch, Action::Status { direction, id })? {
                    Reply::Progress {
                        phase: Phase::Ready,
                        done: 0,
                    } => break,
                    Reply::Progress {
                        phase: Phase::Pending,
                        done: 0,
                    } if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    Reply::Progress {
                        phase: Phase::Pending,
                        ..
                    } => anyhow::bail!("ApprovalTimedOut"),
                    Reply::Progress {
                        phase: Phase::Failed(issue),
                        ..
                    }
                    | Reply::Failed(issue) => return Err(io_error(issue)),
                    _ => anyhow::bail!("unexpected file approval"),
                }
            }

            let mut done = 0;
            for index in 0..manifest.extent() as u16 {
                let Some(size) = manifest.file_size(index) else {
                    continue;
                };
                let mut offset = 0;
                while offset < size {
                    allow_progress(progress(MOVING, done, total))?;
                    let count = (size - offset).min(CHUNK_BYTES as u64) as usize;
                    let bytes = source.read(index, offset, count).map_err(io_error)?;
                    done += bytes.len() as u64;
                    expect_progress(
                        self.transfer_at(
                            epoch,
                            Action::Push {
                                id,
                                index,
                                offset,
                                bytes,
                            },
                        )?,
                        Phase::Ready,
                        done,
                    )?;
                    offset += count as u64;
                }
            }
            source.unchanged().map_err(io_error)?;
            allow_progress(progress(MOVING, done, total))?;
            expect_progress(
                self.transfer_at(epoch, Action::Finish { direction, id })?,
                Phase::Complete,
                total,
            )
        })();
        if result.is_err() {
            let _ = self.transfer_at(epoch, Action::Cancel { direction, id });
        }
        result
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
        self.receive_file(epoch, expected, progress, |manifest| {
            Destination::in_directory(parent, &manifest.name, manifest).map_err(io_error)
        })
    }

    /// Fulfill a local file promise at the exact path supplied by the drop destination.
    pub fn receive_file_to_at(
        &self,
        epoch: u64,
        expected: &Offer,
        destination: &Path,
        progress: &dyn Fn(u8, u64, u64) -> bool,
    ) -> Result<()> {
        self.receive_file(epoch, expected, progress, |manifest| {
            Destination::prepare(destination, manifest, false).map_err(io_error)
        })
    }

    fn receive_file(
        &self,
        epoch: u64,
        expected: &Offer,
        progress: &dyn Fn(u8, u64, u64) -> bool,
        prepare: impl FnOnce(&streetlight_proto::transfer::Manifest) -> Result<Destination>,
    ) -> Result<()> {
        let manifest = &expected.manifest;
        let id = expected.id;
        let direction = Direction::ToViewer;
        let total = manifest.validate().map_err(io_error)?;
        allow_progress(progress(MOVING, 0, total))?;
        if self.offered_file_at(epoch)?.as_ref() != Some(expected) {
            anyhow::bail!("OfferChanged");
        }
        let mut destination = prepare(manifest)?;
        let result = (|| {
            let mut done = 0;
            for index in 0..manifest.extent() as u16 {
                let Some(size) = manifest.file_size(index) else {
                    continue;
                };
                let mut offset = 0;
                while offset < size {
                    allow_progress(progress(MOVING, done, total))?;
                    let limit = (size - offset).min(CHUNK_BYTES as u64) as u32;
                    let data = match self.transfer_at(
                        epoch,
                        Action::Pull {
                            id,
                            index,
                            offset,
                            limit,
                        },
                    )? {
                        Reply::Chunk(data) => data,
                        Reply::Failed(issue) => return Err(io_error(issue)),
                        _ => anyhow::bail!("unexpected file chunk"),
                    };
                    destination.write(index, &data).map_err(io_error)?;
                    offset += data.len() as u64;
                    done += data.len() as u64;
                }
            }
            allow_progress(progress(MOVING, done, total))?;
            expect_progress(
                self.transfer_at(epoch, Action::Finish { direction, id })?,
                Phase::Complete,
                total,
            )?;
            destination
                .publish(&|| {
                    self.file_transfer_allowed(epoch, direction) && progress(MOVING, done, total)
                })
                .map_err(io_error)
        })();
        drop(destination);
        if result.is_err() {
            let _ = self.transfer_at(epoch, Action::Cancel { direction, id });
        }
        result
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
