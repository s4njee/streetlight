//! The desktop service's C ABI for native apps (the Swift Mac host): a [`DesktopPlatform`] made
//! of C callbacks, and `sl_host_*` functions over [`Service`]. See `clients/macos/Include`.
use std::{ffi::{CStr, CString, c_char, c_void}, ptr, sync::Arc};

use streetlight_proto::control::{ChatReply, ClipboardAction, ClipboardReply, InputEvent, MAX_CLIPBOARD_BYTES, MouseButton, valid_clipboard_text};

use super::{Config, DesktopPlatform, LocalChat, Service, StreamFormat};

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "desktop_files.rs"]
mod files;

type Start = extern "C" fn(*mut c_void, u64, *const c_char) -> bool;
type Stop = extern "C" fn(*mut c_void, u64);
type Input = extern "C" fn(*mut c_void, u64, u32, i32, i32);
type Clipboard = extern "C" fn(*mut c_void, u64, bool, *mut u8, usize, *mut usize) -> u32;

struct CPlatform { ctx: *mut c_void, start: Start, stop: Stop, input: Input, clipboard: Option<Clipboard> }
// The embedding app keeps `ctx` alive until sl_host_free returns and allows callbacks on worker threads.
unsafe impl Send for CPlatform {}
unsafe impl Sync for CPlatform {}

impl DesktopPlatform for CPlatform {
    fn start(&self, epoch: u64, format: &StreamFormat) -> Result<(), String> {
        let json = serde_json::to_vec(format).ok().and_then(|j| CString::new(j).ok()).ok_or("bad stream format")?;
        if (self.start)(self.ctx, epoch, json.as_ptr()) { Ok(()) }
        else { Err("Mac capture did not start. Check the sharing window on the host.".into()) }
    }

    fn stop(&self, epoch: u64) { (self.stop)(self.ctx, epoch) }

    fn input(&self, epoch: u64, event: InputEvent) {
        let (kind, a, b) = match event {
            InputEvent::Key { code, down } => (0, i32::from(code), i32::from(down)),
            InputEvent::MouseAbs { x, y } => (1, i32::from(x), i32::from(y)),
            InputEvent::MouseMove { dx, dy } => (2, dx, dy),
            InputEvent::MouseButton { button, down } => (3, match button {
                MouseButton::Left => 0, MouseButton::Right => 1, MouseButton::Middle => 2,
                MouseButton::Back => 3, MouseButton::Forward => 4,
            }, i32::from(down)),
            InputEvent::Scroll { dx, dy } => (4, dx, dy),
            _ => return,
        };
        (self.input)(self.ctx, epoch, kind, a, b);
    }

    fn clipboard_available(&self) -> bool { self.clipboard.is_some() }

    fn clipboard(&self, epoch: u64, action: ClipboardAction) -> ClipboardReply {
        let Some(exchange) = self.clipboard else { return ClipboardReply::Unavailable };
        let (writing, mut buffer, mut count) = match action {
            ClipboardAction::Read => (false, vec![0; MAX_CLIPBOARD_BYTES], 0),
            ClipboardAction::Write(text) => {
                let size = text.len();
                (true, text.into_bytes(), size)
            }
            _ => return ClipboardReply::Unavailable,
        };
        // The AppKit adapter dispatches on the main thread and rechecks the grant there.
        match exchange(self.ctx, epoch, writing, buffer.as_mut_ptr(), buffer.len(), &mut count) {
            1 if writing => ClipboardReply::Written,
            2 if !writing && count <= buffer.len() => {
                buffer.truncate(count);
                String::from_utf8(buffer).ok().filter(|s| valid_clipboard_text(s))
                    .map_or(ClipboardReply::InvalidText, |s| ClipboardReply::Text(Some(s)))
            }
            3 if !writing => ClipboardReply::Text(None),
            4 => ClipboardReply::Denied,
            5 => ClipboardReply::InvalidText,
            _ => ClipboardReply::Unavailable,
        }
    }
}

fn json_string(value: serde_json::Value) -> *mut c_char {
    CString::new(value.to_string()).unwrap().into_raw()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_open(config: *const c_char, context: *mut c_void,
    start: Start, stop: Stop, input: Input, error: *mut *mut c_char) -> *mut Service {
    unsafe { sl_host_open_with_clipboard(config, context, start, stop, input, None, error) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_open_with_clipboard(config: *const c_char, context: *mut c_void,
    start: Start, stop: Stop, input: Input, clipboard: Option<Clipboard>, error: *mut *mut c_char) -> *mut Service {
    let res = serde_json::from_slice::<Config>(unsafe { CStr::from_ptr(config) }.to_bytes()).map_err(anyhow::Error::from)
        .and_then(|config| Service::open(config, Arc::new(CPlatform { ctx: context, start, stop, input, clipboard })));
    match res {
        Ok(service) => Box::into_raw(Box::new(service)),
        Err(e) => {
            if !error.is_null() { unsafe { *error = CString::new(format!("{e:#}").replace('\0', "")).unwrap().into_raw(); } }
            ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_clipboard_allowed(s: *const Service, epoch: u64, writing: bool) -> bool {
    unsafe { &*s }.clipboard_allowed(epoch, writing)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_halt(s: *const Service) { unsafe { &*s }.halt(); }

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_free(s: *mut Service) {
    if !s.is_null() { drop(unsafe { Box::from_raw(s) }); }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_string_free(s: *mut c_char) {
    if !s.is_null() { drop(unsafe { CString::from_raw(s) }); }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_status(s: *const Service) -> *mut c_char {
    json_string(serde_json::to_value(unsafe { &*s }.status()).unwrap_or_default())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_respond(s: *const Service, owner: u64, pin: *const c_char) -> bool {
    unsafe { sl_host_respond_with(s, owner, pin, true) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_respond_with(s: *const Service, owner: u64, pin: *const c_char, remember: bool) -> bool {
    unsafe { sl_host_respond_with_chat(s, owner, pin, remember, false) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_respond_with_chat(s: *const Service, owner: u64, pin: *const c_char, remember: bool, guest_chat: bool) -> bool {
    let pin = if pin.is_null() { None } else { Some(unsafe { CStr::from_ptr(pin) }.to_string_lossy().into_owned()) };
    unsafe { &*s }.respond(owner, pin.as_deref(), remember, guest_chat)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_local_chat(s: *const Service, request: *const c_char) -> *mut c_char {
    if s.is_null() || request.is_null() { return json_string(serde_json::json!(ChatReply::Denied)); }
    let Ok(request) = serde_json::from_slice::<LocalChat>(unsafe { CStr::from_ptr(request) }.to_bytes())
        else { return json_string(serde_json::json!(ChatReply::InvalidText)); };
    json_string(serde_json::json!(unsafe { &*s }.local_chat(request)))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_device_policy(s: *const Service, peer: *const c_char, value: *const c_char) -> bool {
    let Some(peer) = unsafe { CStr::from_ptr(peer) }.to_str().ok() else { return false; };
    let rules = if value.is_null() { None } else {
        let Ok(rules) = serde_json::from_slice(unsafe { CStr::from_ptr(value) }.to_bytes()) else { return false; };
        Some(rules)
    };
    unsafe { &*s }.set_device_policy(peer, rules).is_ok()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_disconnect_viewer(s: *const Service) { unsafe { &*s }.disconnect_viewer(); }

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_enable_input(s: *const Service, enabled: bool) { unsafe { &*s }.enable_input(enabled); }

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_video_controls(s: *const Service, epoch: u64, bitrate: *mut u32) -> bool {
    let Some(controls) = unsafe { &*s }.video_controls(epoch) else { return false };
    unsafe { *bitrate = controls.bitrate_kbps; }
    controls.keyframe
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_force_idr(s: *const Service, epoch: u64) { unsafe { &*s }.force_keyframe(epoch); }

#[unsafe(no_mangle)]
extern "C" fn sl_host_now_us() -> u32 { streetlight_proto::now_us() as u32 }

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_video(s: *const Service, epoch: u64, data: *const u8, len: usize, keyframe: bool, capture_us: u32) {
    if data.is_null() || !(1..=4_000_000).contains(&len) { return; }
    let data = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
    unsafe { &*s }.video(epoch, data, keyframe, capture_us);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_pcm(s: *const Service, epoch: u64, data: *const f32, len: usize) {
    if data.is_null() || !(2..=16384).contains(&len) { return; }
    unsafe { &*s }.pcm(epoch, unsafe { std::slice::from_raw_parts(data, len) });
}
