//! Glue for one stream: media sink (decode on the media thread), audio, gamepads.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use anyhow::Result;
use gtk4::glib;
use streetlight_client_core::{Client, GamepadRumble, GamepadState, InputEvent, MediaSink, StreamInfo, StreamRequest, VideoFrame, now_us, pad_buttons as pb};

use crate::audio::AudioOut;
use crate::decode::Decoder;
use crate::view::FrameMailbox;

struct Sink {
    decoder: Option<Decoder>,
    codec: streetlight_client_core::Codec,
    mailbox: Arc<FrameMailbox>,
    wake: Arc<dyn Fn() + Send + Sync>,
    audio: Option<AudioOut>,
    audio_tried: bool,
    audio_channels: u8,
    client: std::sync::Weak<Client>,
}

impl MediaSink for Sink {
    fn configure(&mut self, info: &StreamInfo) -> Result<()> {
        // Again when the host's monitor follows this window to a new size: a fresh decoder for it.
        self.decoder = None;
        self.codec = info.codec;
        self.audio_channels = info.audio_channels;
        Ok(())
    }
    fn audio_lost(&mut self) { self.audio(&[]); }
    fn video(&mut self, f: VideoFrame) {
        if self.decoder.is_none() {
            match Decoder::new(self.codec) {
                Ok(d) => self.decoder = Some(d),
                Err(e) => {
                    tracing::error!("{e:#}");
                    return;
                }
            }
        }
        let t0 = now_us();
        match self.decoder.as_mut().unwrap().decode(&f.data) {
            Ok(Some(pic)) => {
                let decoded_us = now_us();
                let Some(c) = self.client.upgrade() else { return };
                c.report_decode((decoded_us - t0) as u32);
                let captured_us = c.host_to_local_us(f.capture_us);
                if self.mailbox.put(pic, decoded_us, captured_us) {
                    (self.wake)();
                }
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!("decode: {e:#}");
                if let Some(c) = self.client.upgrade() {
                    c.report_decode_error();
                    c.request_idr();
                }
            }
        }
    }

    fn audio(&mut self, packet: &[u8]) {
        if crate::audio::DISABLED.load(Ordering::Relaxed) { return; }
        if self.audio.is_none() && !self.audio_tried {
            self.audio_tried = true;
            self.audio = AudioOut::new(usize::from(self.audio_channels)).map_err(|e| tracing::warn!("audio disabled: {e:#}")).ok();
        }
        let failed = if let Some(a) = self.audio.as_mut() {
            a.push(packet);
            let (underruns, errors) = a.counters();
            if let Some(c) = self.client.upgrade() { c.report_audio_stats(underruns, errors); }
            errors != 0
        } else { false };
        if failed {
            // Stop the backend worker promptly; a failed ALSA poll can otherwise spin.
            self.audio.take();
        }
    }
}

type Present = Arc<glib::thread_guard::ThreadGuard<Box<dyn Fn()>>>;

pub struct Session {
    pub info: StreamInfo,
    stop: Arc<AtomicBool>,
    client: Arc<Client>,
    // Keep the owner on the GTK thread until after the media sink has stopped.
    _present: Present,
    _main_thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.client.stop();
    }
}

fn prepare(client: &Arc<Client>, codec: streetlight_client_core::Codec, mailbox: Arc<FrameMailbox>, present: impl Fn() + 'static) -> (Sink, Present) {
    let present = Arc::new(glib::thread_guard::ThreadGuard::new(Box::new(present) as Box<dyn Fn()>));
    let owner = present.clone();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let p = present.clone();
        glib::idle_add_full(glib::Priority::HIGH, move || { (p.get_ref())(); glib::ControlFlow::Break });
    });
    (Sink { decoder: None, codec, mailbox, wake, audio: None, audio_tried: false, audio_channels: 2, client: Arc::downgrade(client) }, owner)
}

fn finish(client: Arc<Client>, info: StreamInfo, present: Present) -> Session {
    let stop = Arc::new(AtomicBool::new(false));
    if crate::INPUT_ENABLED.load(Ordering::Relaxed) { spawn_gamepads(Arc::downgrade(&client), stop.clone()); }
    Session { info, stop, client, _present: present, _main_thread: std::marker::PhantomData }
}

/// Direct CLI path. The callback and its owner are always created on the GTK thread.
pub fn start(client: &Arc<Client>, req: StreamRequest, target: Option<streetlight_client_core::DisplayTarget>, mailbox: Arc<FrameMailbox>, present: impl Fn() + 'static) -> Result<Session> {
    let (sink, owner) = prepare(client, req.codec, mailbox, present);
    let info = client.start_display(req, target, sink)?;
    Ok(finish(client.clone(), info, owner))
}

/// Webview path: only transport startup runs on a worker. GTK closures are created,
/// invoked and dropped on the main thread, including the failure path.
#[cfg(feature = "webview")]
pub fn start_async(client: Arc<Client>, req: StreamRequest, target: Option<streetlight_client_core::DisplayTarget>, mailbox: Arc<FrameMailbox>, present: impl Fn() + 'static,
    done: impl FnOnce(Result<Session>) + 'static) {
    let (sink, owner) = prepare(&client, req.codec, mailbox, present);
    let done = glib::thread_guard::ThreadGuard::new(done);
    thread::spawn(move || {
        let result = client.start_display(req, target, sink);
        glib::idle_add_once(move || {
            let result = result.map(|info| finish(client, info, owner));
            done.into_inner()(result);
        });
    });
}

/// Asks the viewer in control to let this one watch (DESK-6). Blocks a worker until it answers;
/// the answer comes back on the main thread as for `start_async`.
#[cfg(feature = "webview")]
pub fn watch_async(client: Arc<Client>, req: StreamRequest, mailbox: Arc<FrameMailbox>, present: impl Fn() + 'static,
    done: impl FnOnce(Result<Session>) + 'static) {
    let (sink, owner) = prepare(&client, req.codec, mailbox, present);
    let done = glib::thread_guard::ThreadGuard::new(done);
    thread::spawn(move || {
        let result = client.watch(req, crate::decode::supports_full_chroma(), sink);
        glib::idle_add_once(move || {
            let result = result.map(|info| finish(client, info, owner));
            done.into_inner()(result);
        });
    });
}

/// Who reads a controller. Each keeps its number for the session.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PadOwner {
    Gilrs(gilrs::GamepadId),
    Hid(std::path::PathBuf),
}

fn pad_slot(owners: &mut Vec<PadOwner>, owner: PadOwner) -> u8 {
    let index = owners.iter().position(|o| *o == owner).unwrap_or_else(|| { owners.push(owner); owners.len() - 1 });
    index as u8
}

/// gilrs leaves this controller to the DualSense reader, or to nobody: a Streetlight host on
/// this computer made it, and sending it back would make another.
fn left_to_others(p: &gilrs::Gamepad<'_>, reading_dualsenses: bool) -> bool {
    use streetlight_proto::dualsense as ds;
    let sony = p.vendor_id() == Some(ds::VENDOR_SONY)
        && [Some(ds::PRODUCT_DUALSENSE), Some(ds::PRODUCT_DUALSENSE_EDGE)].contains(&p.product_id());
    p.os_name().starts_with("Streetlight") || (sony && reading_dualsenses)
}

pub(crate) fn spawn_gamepads(client: std::sync::Weak<Client>, stop: Arc<AtomicBool>) {
    thread::Builder::new()
        .name("gamepads".into())
        .spawn(move || {
            let Ok(mut g) = gilrs::Gilrs::new() else {
                tracing::warn!("gamepad support unavailable");
                return;
            };
            let mut owners: Vec<PadOwner> = Vec::new();
            let mut states: HashMap<u8, GamepadState> = HashMap::new();
            // Dropping an effect stops it, so ending the session silences the controllers.
            let mut rumble: HashMap<u8, gilrs::ff::Effect> = HashMap::new();
            // DualSenses read through hidraw when the host can present one
            let mut hid: HashMap<u8, Arc<crate::dualsense::Output>> = HashMap::new();
            let gone: Arc<std::sync::Mutex<Vec<u8>>> = Arc::default();
            let mut refused: Vec<std::path::PathBuf> = Vec::new();
            let mut scanned: Option<std::time::Instant> = None;
            while !stop.load(Ordering::Relaxed) {
                let Some(c) = client.upgrade() else { return };
                for id in gone.lock().unwrap().drain(..) { hid.remove(&id); }
                if c.presents_dualsense() && scanned.is_none_or(|at| at.elapsed() >= Duration::from_secs(1)) {
                    scanned = Some(std::time::Instant::now());
                    for found in crate::dualsense::find() {
                        let id = pad_slot(&mut owners, PadOwner::Hid(found.node.clone()));
                        if hid.contains_key(&id) || refused.contains(&found.node) { continue; }
                        let gone = gone.clone();
                        match crate::dualsense::spawn(&found, id, client.clone(), stop.clone(), move || gone.lock().unwrap().push(id)) {
                            Ok(output) => { hid.insert(id, output); }
                            Err(error) => {
                                tracing::warn!("{} is used as an ordinary controller, as it can't be opened: {error}", found.node.display());
                                refused.push(found.node);
                            }
                        }
                    }
                }
                let mut dirty = false;
                // Block briefly for the first event, then drain whatever else is queued.
                // Rumble waits for this too, so keep it short.
                let mut next = g.next_event_blocking(Some(Duration::from_millis(15)));
                while let Some(ev) = next {
                    next = g.next_event();
                    if left_to_others(&g.gamepad(ev.id), !hid.is_empty()) { continue; }
                    let id = pad_slot(&mut owners, PadOwner::Gilrs(ev.id));
                    if let gilrs::EventType::Disconnected = ev.event {
                        rumble.remove(&id);
                        states.remove(&id);
                        c.send_input(InputEvent::GamepadDisconnected { id });
                        continue;
                    }
                    states.insert(id, snapshot(id, &g.gamepad(ev.id)));
                    dirty = true;
                }
                if dirty {
                    for s in states.values() {
                        c.send_input(InputEvent::Gamepad(*s));
                    }
                }
                for light in c.take_gamepad_lights() {
                    if let Some(output) = hid.get(&light.id) { output.light(&light); }
                }
                for command in c.take_gamepad_rumble() {
                    if let Some(output) = hid.get(&command.id) {
                        output.rumble(&command);
                        continue;
                    }
                    let Some(PadOwner::Gilrs(pad)) = owners.get(usize::from(command.id)).cloned() else { continue };
                    let effect = rumble_effect(&mut g, pad, &command);
                    // The new effect starts before the old one is dropped, so a renewal has no gap.
                    match effect {
                        Some(effect) => drop(rumble.insert(command.id, effect)),
                        None => drop(rumble.remove(&command.id)),
                    }
                }
                for output in hid.values() { output.expire(); }
            }
        })
        .ok();
}

/// Starts a host rumble command on `pad`. `None` for a stop, or a controller without motors.
fn rumble_effect(g: &mut gilrs::Gilrs, pad: gilrs::GamepadId, command: &GamepadRumble) -> Option<gilrs::ff::Effect> {
    use gilrs::ff::{BaseEffect, BaseEffectType, EffectBuilder, Repeat, Ticks};
    if (command.low, command.high) == (0, 0) || command.duration_ms == 0 { return None; }
    if !g.connected_gamepad(pad)?.is_ff_supported() { return None; }
    let motor = |kind| BaseEffect { kind, ..Default::default() };
    let effect = EffectBuilder::new()
        .add_effect(motor(BaseEffectType::Strong { magnitude: command.low }))
        .add_effect(motor(BaseEffectType::Weak { magnitude: command.high }))
        .repeat(Repeat::For(Ticks::from_ms(command.duration_ms.into())))
        .gamepads(&[pad])
        .finish(g);
    match effect.and_then(|effect| effect.play().map(|()| effect)) {
        Ok(effect) => Some(effect),
        Err(error) => { tracing::debug!(%error, "play controller rumble"); None }
    }
}

fn snapshot(id: u8, p: &gilrs::Gamepad<'_>) -> GamepadState {
    use gilrs::{Axis, Button};
    let mut buttons = 0u32;
    for (b, bit) in [
        (Button::South, pb::A),
        (Button::East, pb::B),
        (Button::West, pb::X),
        (Button::North, pb::Y),
        (Button::LeftTrigger, pb::LB),
        (Button::RightTrigger, pb::RB),
        (Button::Select, pb::BACK),
        (Button::Start, pb::START),
        (Button::Mode, pb::GUIDE),
        (Button::LeftThumb, pb::LS),
        (Button::RightThumb, pb::RS),
        (Button::DPadUp, pb::UP),
        (Button::DPadDown, pb::DOWN),
        (Button::DPadLeft, pb::LEFT),
        (Button::DPadRight, pb::RIGHT),
    ] {
        if p.is_pressed(b) {
            buttons |= bit;
        }
    }
    let ax = |a: Axis| (p.value(a).clamp(-1.0, 1.0) * 32767.0) as i16;
    let trig = |b: Button| (p.button_data(b).map(|d| d.value()).unwrap_or(0.0).clamp(0.0, 1.0) * 255.0) as u8;
    GamepadState {
        id,
        buttons,
        lx: ax(Axis::LeftStickX),
        ly: ax(Axis::LeftStickY),
        rx: ax(Axis::RightStickX),
        ry: ax(Axis::RightStickY),
        lt: trig(Button::LeftTrigger2),
        rt: trig(Button::RightTrigger2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use evdev::{AbsInfo, AbsoluteAxisCode as Axis, AttributeSet, EventSummary, FFEffectCode, FFEffectKind, KeyCode, UInputCode, UinputAbsSetup};
    use std::time::Instant;

    /// Plays the part of a controller with motors, reporting each level they're set to.
    fn fake_controller(stop: Arc<AtomicBool>) -> std::sync::mpsc::Receiver<(u16, u16)> {
        let keys: AttributeSet<KeyCode> = [KeyCode::BTN_SOUTH, KeyCode::BTN_EAST, KeyCode::BTN_NORTH, KeyCode::BTN_WEST, KeyCode::BTN_START].into_iter().collect();
        // The kernel gives every rumble controller these extra features, and gilrs looks for them.
        let ff: AttributeSet<FFEffectCode> = [FFEffectCode::FF_RUMBLE, FFEffectCode::FF_PERIODIC, FFEffectCode::FF_SQUARE,
            FFEffectCode::FF_TRIANGLE, FFEffectCode::FF_SINE, FFEffectCode::FF_GAIN].into_iter().collect();
        let axis = |code| UinputAbsSetup::new(code, AbsInfo::new(0, -32768, 32767, 0, 0, 0));
        let mut pad = evdev::uinput::VirtualDevice::builder().unwrap().name("Streetlight rumble test")
            .with_keys(&keys).unwrap().with_ff(&ff).unwrap().with_ff_effects_max(4)
            .with_absolute_axis(&axis(Axis::ABS_X)).unwrap().with_absolute_axis(&axis(Axis::ABS_Y)).unwrap()
            .build().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let mut uploaded = HashMap::new();
            while !stop.load(Ordering::Relaxed) {
                let events: Vec<_> = pad.fetch_events().unwrap().collect();
                for event in events {
                    match event.destructure() {
                        EventSummary::UInput(e, UInputCode::UI_FF_UPLOAD, _) => {
                            let upload = pad.process_ff_upload(e).unwrap();
                            if let FFEffectKind::Rumble { strong_magnitude, weak_magnitude } = upload.effect().kind {
                                uploaded.insert(upload.effect_id() as u16, (strong_magnitude, weak_magnitude));
                            }
                        }
                        EventSummary::UInput(e, UInputCode::UI_FF_ERASE, _) => drop(pad.process_ff_erase(e).unwrap()),
                        EventSummary::ForceFeedback(e, _, 1..) => drop(tx.send(uploaded[&e.code().0])),
                        _ => {}
                    }
                }
            }
        });
        rx
    }

    /// Creates a virtual controller on this computer, but presses nothing on it.
    #[test]
    #[ignore = "Needs /dev/uinput"]
    fn host_rumble_drives_the_controller_and_stops() {
        let done = Arc::new(AtomicBool::new(false));
        let levels = fake_controller(done.clone());
        let mut g = gilrs::Gilrs::new().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let pad = loop {
            while g.next_event().is_some() {}
            if let Some((id, _)) = g.gamepads().find(|(_, p)| p.os_name() == "Streetlight rumble test") { break id; }
            assert!(Instant::now() < deadline, "gilrs never saw the controller");
            thread::sleep(Duration::from_millis(20));
        };
        let until = |level: (u16, u16)| {
            let end = Instant::now() + Duration::from_secs(1);
            while let Ok(l) = levels.recv_timeout(end.saturating_duration_since(Instant::now())) {
                if l == level { return true; }
            }
            false
        };
        let command = |low, high, duration_ms| GamepadRumble { epoch: 1, serial: 1, id: 0, low, high, duration_ms };
        let effect = rumble_effect(&mut g, pad, &command(40_000, 1_000, 5_000)).expect("no effect");
        assert!(until((40_000, 1_000)), "the motors never started");
        drop(effect);
        assert!(until((0, 0)), "the motors never stopped");
        let _short = rumble_effect(&mut g, pad, &command(9, 9, 100)).expect("no effect");
        assert!(until((9, 9)));
        assert!(until((0, 0)), "the command outlived its duration");
        assert!(rumble_effect(&mut g, pad, &command(0, 0, 0)).is_none());
        done.store(true, Ordering::Relaxed);
    }
}
