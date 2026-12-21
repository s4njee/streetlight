//! Files between this computer and the host (DESK-4): one item at a time, chosen in the panel
//! or dropped on the stream. A transfer the connection drops in the middle of waits, and goes on
//! from its last chunk once the viewer has reconnected to the same host.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};
use std::time::{Duration, Instant};

use gtk4::glib;
use serde_json::{Value, json};
use streetlight_client_core::{Client, FILE_WAITING_FOR_HOST, FileJob, file_interrupted};
use streetlight_proto::transfer::{Contents, Offer};

struct Transfer {
    job: Arc<FileJob>,
    sending: bool,
    stop: Arc<AtomicBool>,
    /// The connection dropped: it goes on with the next stream.
    paused: bool,
}

#[derive(Default)]
struct Files {
    transfer: Option<Transfer>,
    /// The host's offer the panel last showed, to receive exactly that one.
    offer: Option<Offer>,
}

thread_local! {
    static FILES: RefCell<Files> = RefCell::default();
}

/// Sends the item at `path` to the host on the stream with `epoch`.
pub(crate) fn send(path: PathBuf, client: Arc<Client>, epoch: u64) -> Result<(), String> {
    idle()?;
    let job = FileJob::send(&path).map_err(|e| describe(&e))?;
    start(job, true, client, epoch);
    Ok(())
}

/// Receives the offer last shown into `directory`.
pub(crate) fn receive(directory: PathBuf, client: Arc<Client>, epoch: u64) -> Result<(), String> {
    idle()?;
    let offer = FILES.with(|f| f.borrow_mut().offer.take()).ok_or("The host no longer offers that file.")?;
    start(FileJob::receive(offer, &directory), false, client, epoch);
    Ok(())
}

/// The host's offered item for the panel, without its id: JavaScript can't hold 64 bits.
pub(crate) fn offered(client: &Client, epoch: u64) -> Result<Value, String> {
    let offer = client.offered_file_at(epoch).map_err(|e| describe(&e))?;
    let shown = offer.as_ref().map(|offer| json!({
        "name": offer.manifest.name,
        "size": offer.manifest.validate().unwrap_or(0),
        "folder": matches!(offer.manifest.contents, Contents::Folder(_)),
    }));
    glib::idle_add_once(move || FILES.with(|f| f.borrow_mut().offer = offer));
    Ok(shown.unwrap_or(Value::Null))
}

/// Carries on a transfer the connection dropped, on the viewer's new stream.
pub(crate) fn resume(client: Arc<Client>, epoch: u64) {
    let job = FILES.with(|f| {
        let mut f = f.borrow_mut();
        let transfer = f.transfer.as_mut().filter(|t| t.paused)?;
        transfer.paused = false;
        Some((transfer.job.clone(), transfer.sending, transfer.stop.clone()))
    });
    if let Some((job, sending, stop)) = job {
        run(job, sending, stop, client, epoch);
    }
}

/// Stops the transfer: at its next chunk if moving, on the host too if it was waiting.
pub(crate) fn cancel(live: Option<(Arc<Client>, u64)>) {
    let paused = FILES.with(|f| {
        let mut f = f.borrow_mut();
        let transfer = f.transfer.as_ref()?;
        transfer.stop.store(true, Ordering::Relaxed);
        if !transfer.paused { return None; }
        f.transfer.take().map(|t| t.job)
    });
    if let Some(job) = paused {
        std::thread::spawn(move || job.cancel(live.as_ref().map(|(client, epoch)| (client.as_ref(), *epoch))));
        crate::bridge::file_event(json!({ "state": "cancelled" }));
    }
}

/// What the panel shows on opening.
pub(crate) fn status() -> Value {
    FILES.with(|f| match &f.borrow().transfer {
        Some(t) => json!({ "state": if t.paused { "paused" } else { "moving" }, "name": t.job.name(),
                           "sending": t.sending, "total": t.job.total() }),
        None => Value::Null,
    })
}

fn idle() -> Result<(), String> {
    match FILES.with(|f| f.borrow().transfer.is_some()) {
        true => Err("A transfer is under way. Wait for it, or cancel it first.".into()),
        false => Ok(()),
    }
}

fn start(job: FileJob, sending: bool, client: Arc<Client>, epoch: u64) {
    let (job, stop) = (Arc::new(job), Arc::new(AtomicBool::new(false)));
    FILES.with(|f| f.borrow_mut().transfer = Some(Transfer { job: job.clone(), sending, stop: stop.clone(), paused: false }));
    run(job, sending, stop, client, epoch);
}

fn run(job: Arc<FileJob>, sending: bool, stop: Arc<AtomicBool>, client: Arc<Client>, epoch: u64) {
    let (name, total) = (job.name().to_owned(), job.total());
    std::thread::spawn(move || {
        let last = Mutex::new(Instant::now() - Duration::from_secs(1));
        let progress = |stage: u8, done: u64, total: u64| {
            let mut last = last.lock().unwrap();
            if last.elapsed() >= Duration::from_millis(150) {
                *last = Instant::now();
                let state = if stage == FILE_WAITING_FOR_HOST { "waiting" } else { "moving" };
                let update = json!({ "state": state, "name": name, "sending": sending, "done": done, "total": total });
                glib::idle_add_once(move || crate::bridge::file_event(update));
            }
            !stop.load(Ordering::Relaxed)
        };
        let result = job.run(&client, epoch, &progress);
        let stopped = stop.load(Ordering::Relaxed);
        glib::idle_add_once(move || {
            let update = match result {
                Ok(()) => json!({ "state": "done", "name": name, "sending": sending, "total": total }),
                Err(error) if file_interrupted(&error) && !stopped => {
                    FILES.with(|f| if let Some(t) = f.borrow_mut().transfer.as_mut() { t.paused = true });
                    return crate::bridge::file_event(json!({ "state": "paused", "name": name, "sending": sending }));
                }
                Err(_) if stopped => json!({ "state": "cancelled", "name": name }),
                Err(error) => json!({ "state": "failed", "name": name, "message": describe(&error) }),
            };
            FILES.with(|f| f.borrow_mut().transfer.take());
            crate::bridge::file_event(update);
        });
    });
}

/// Why a transfer didn't happen, in words.
fn describe(error: &anyhow::Error) -> String {
    let text = format!("{error:#}");
    let known = [
        ("ApprovalTimedOut", "The host didn't accept the file in time."),
        ("DestinationExists", "Something with that name is already there."),
        ("OfferChanged", "The host offers something else now. Check again."),
        ("SourceChanged", "The file changed while it was being sent."),
        ("Busy", "The host is busy with another transfer."),
        ("TooLarge", "That's too large: 16 GiB and 256 items at most."),
        ("InvalidManifest", "That name or folder can't be sent."),
        ("Denied", "This device may not transfer files that way."),
        ("NotFound", "The host no longer has that transfer."),
        ("Cancelled", "The transfer was cancelled."),
        ("Io", "A file couldn't be read or written."),
    ];
    known.iter().find(|(code, _)| text.contains(code)).map_or(text, |(_, words)| (*words).into())
}
