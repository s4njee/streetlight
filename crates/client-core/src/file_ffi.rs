//! Apple adapters call these on a file worker, never on the session/input queue.
//! OS paths are used only by the local file adapter and do not enter the wire format.
use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use std::ptr;

use anyhow::{Context, Result};
use streetlight_proto::transfer::Offer;

use super::{cstr, out_string, set_err};
use crate::{Client, file_exchange};

pub type FileProgress = extern "C" fn(ctx: *mut c_void, stage: u8, done: u64, total: u64) -> bool;

unsafe fn input_text<'a>(text: *const c_char) -> Result<&'a str> {
    anyhow::ensure!(!text.is_null(), "missing file argument");
    unsafe { CStr::from_ptr(text) }
        .to_str()
        .context("file argument is not valid UTF-8")
}

fn complete(result: Result<()>, err: *mut *mut c_char) -> bool {
    match result {
        Ok(()) => true,
        Err(issue) => {
            set_err(err, issue);
            false
        }
    }
}

/// Copy a locally selected item to another locally selected directory.
/// # Safety
/// Non-null strings must be valid NUL-terminated UTF-8. Callback and context must
/// remain valid for the call. `err` may be null or point to writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_file_copy(
    source: *const c_char,
    directory: *const c_char,
    new_name: *const c_char,
    progress: Option<FileProgress>,
    context: *mut c_void,
    err: *mut *mut c_char,
) -> bool {
    complete(
        (|| {
            let source = unsafe { input_text(source)? };
            let directory = unsafe { input_text(directory)? };
            let name = if new_name.is_null() {
                None
            } else {
                Some(unsafe { input_text(new_name)? })
            };
            streetlight_file_io::copy_local(
                Path::new(source),
                Path::new(directory),
                name,
                &|done, total| {
                    progress.is_none_or(|cb| cb(context, file_exchange::MOVING, done, total))
                },
            )
            .map_err(file_exchange::io_error)
        })(),
        err,
    )
}

/// Returns an offer or JSON null if the host has not offered a file.
/// # Safety
/// `c` must remain live and `err` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_file_offered_json(
    c: *const Client,
    epoch: u64,
    err: *mut *mut c_char,
) -> *mut c_char {
    let reply = unsafe { &*c }
        .offered_file_at(epoch)
        .and_then(|offer| serde_json::to_string(&offer).context("could not encode file offer"));
    match reply {
        Ok(json) => out_string(json),
        Err(issue) => {
            set_err(err, issue);
            ptr::null_mut()
        }
    }
}

/// Send an app-private snapshot of the item chosen by the user.
/// # Safety
/// `c` must remain live. Other arguments use the `sl_file_copy` contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_file_send(
    c: *const Client,
    epoch: u64,
    source: *const c_char,
    progress: Option<FileProgress>,
    context: *mut c_void,
    err: *mut *mut c_char,
) -> bool {
    complete(
        (|| {
            let source = unsafe { input_text(source)? };
            unsafe { &*c }.send_file_at(epoch, Path::new(source), &|stage, done, total| {
                progress.is_none_or(|cb| cb(context, stage, done, total))
            })
        })(),
        err,
    )
}

/// Receive the exact confirmed offer into an app-private staging directory.
/// # Safety
/// `c` must remain live. Other arguments use the `sl_file_copy` contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_file_receive(
    c: *const Client,
    epoch: u64,
    offer: *const c_char,
    directory: *const c_char,
    progress: Option<FileProgress>,
    context: *mut c_void,
    err: *mut *mut c_char,
) -> bool {
    complete(
        (|| {
            let offer: Offer = serde_json::from_str(&cstr(offer)).context("invalid file offer")?;
            let directory = unsafe { input_text(directory)? };
            unsafe { &*c }.receive_file_at(
                epoch,
                &offer,
                Path::new(directory),
                &|stage, done, total| progress.is_none_or(|cb| cb(context, stage, done, total)),
            )
        })(),
        err,
    )
}

/// A transfer that outlives its connection (DESK-4): run it, and after a dropout run it again on
/// the next stream with the same host to carry on from its last chunk.
pub struct SLFileJob(file_exchange::FileJob);

/// A job sending the item at `source`. NULL, with `err` set, if it can't be read.
/// # Safety
/// `source` must be a NUL-terminated string; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_file_job_send(source: *const c_char, err: *mut *mut c_char) -> *mut SLFileJob {
    let job = (|| file_exchange::FileJob::send(Path::new(unsafe { input_text(source)? })))();
    match job {
        Ok(job) => Box::into_raw(Box::new(SLFileJob(job))),
        Err(issue) => { set_err(err, issue); ptr::null_mut() }
    }
}

/// A job receiving the exact offer `offer_json` into `directory`, under the offer's name.
/// # Safety
/// Both strings must be NUL-terminated; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_file_job_receive(offer: *const c_char, directory: *const c_char,
                                             err: *mut *mut c_char) -> *mut SLFileJob {
    let job = (|| {
        let offer: Offer = serde_json::from_str(&cstr(offer)).context("invalid file offer")?;
        Ok::<_, anyhow::Error>(file_exchange::FileJob::receive(offer, Path::new(unsafe { input_text(directory)? })))
    })();
    match job {
        Ok(job) => Box::into_raw(Box::new(SLFileJob(job))),
        Err(issue) => { set_err(err, issue); ptr::null_mut() }
    }
}

/// The item's name and its size in bytes.
/// # Safety
/// `job` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_file_job_name(job: *const SLFileJob) -> *mut c_char {
    out_string(unsafe { &*job }.0.name().to_owned())
}

/// # Safety
/// `job` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_file_job_total(job: *const SLFileJob) -> u64 {
    unsafe { &*job }.0.total()
}

/// Runs or resumes the job on `c`'s stream with `epoch`, blocking. 0 when it finished, 1 when it
/// failed or was cancelled (`err` says why), 2 when the connection dropped: run it again on the
/// viewer's next stream.
/// # Safety
/// `job` and `c` must be live; the callback and context valid for the call; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_file_job_run(job: *const SLFileJob, c: *const Client, epoch: u64,
                                         progress: Option<FileProgress>, context: *mut c_void,
                                         err: *mut *mut c_char) -> u8 {
    let result = unsafe { &*job }.0.run(unsafe { &*c }, epoch, &|stage, done, total| {
        progress.is_none_or(|cb| cb(context, stage, done, total))
    });
    match result {
        Ok(()) => 0,
        Err(issue) if file_exchange::interrupted(&issue) => 2,
        Err(issue) => { set_err(err, issue); 1 }
    }
}

/// Ends a job that isn't running, such as an interrupted one, on the host too when `c` is live
/// and still on the stream with `epoch`. A running job stops when its progress callback says so.
/// # Safety
/// `job` must be live; `c` null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_file_job_cancel(job: *const SLFileJob, c: *const Client, epoch: u64) {
    unsafe { &*job }.0.cancel(unsafe { c.as_ref() }.map(|c| (c, epoch)));
}

/// # Safety
/// `job` must be null or a job from this API, freed once and not running.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_file_job_free(job: *mut SLFileJob) {
    if !job.is_null() { drop(unsafe { Box::from_raw(job) }); }
}
