//! C ABI for the Apple viewers (see clients/ios/include/StreetlightCore.h).
//!
//! Strings returned by the library are heap-allocated UTF-8 and must be released
//! with `sl_string_free`. Errors are reported through an optional `char **err`.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::PathBuf;
use std::ptr;
use std::time::Duration;

use crate::{Client, ConnectOptions, DisplayTarget, InputEvent, MediaSink, MouseButton, StreamRequest, TouchPhase, VideoFrame};
use streetlight_proto::control::{ChatAction, ClientCaps, ClipboardAction, Codec, GamepadState, MAX_CLIPBOARD_BYTES};

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios"))]
#[path = "file_ffi.rs"]
mod file_ffi;

pub type VideoCb = extern "C" fn(ctx: *mut c_void, data: *const u8, len: usize, frame: u32, keyframe: bool, received_us: u64);
pub type AudioCb = extern "C" fn(ctx: *mut c_void, data: *const u8, len: usize);
pub type ConfigureCb = extern "C" fn(ctx: *mut c_void, info_json: *const c_char) -> bool;

fn cstr(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() }
}

fn out_string(s: impl Into<Vec<u8>>) -> *mut c_char {
    CString::new(s).map(CString::into_raw).unwrap_or(ptr::null_mut())
}

fn set_err(err: *mut *mut c_char, e: impl std::fmt::Display) {
    if !err.is_null() {
        unsafe { *err = out_string(e.to_string()) };
    }
}

/// # Safety
/// `s` must be null or an unreleased string returned by this library; no aliases may use it after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_string_free(s: *mut c_char) {
    if !s.is_null() {
        drop(unsafe { CString::from_raw(s) });
    }
}

/// Connect to `host` ("addr" or "addr:port"). Returns NULL on error.
/// `welcome_json` receives {"host_name","paired","host_fingerprint"}.
/// # Safety
/// Every non-null C string must point to valid NUL-terminated bytes for the entire call.
/// Every non-null output pointer must point to writable, aligned pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_connect(
    host: *const c_char,
    client_name: *const c_char,
    data_dir: *const c_char,
    caps_json: *const c_char,
    welcome_json: *mut *mut c_char,
    err: *mut *mut c_char,
) -> *mut Client {
    unsafe { sl_connect_pinned(host, client_name, data_dir, caps_json, ptr::null(), welcome_json, err) }
}

/// Like sl_connect, optionally require a specific saved fingerprint before pairing or starting media.
/// # Safety
/// Every non-null C string must point to valid bytes for the entire call. Outputs must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_connect_pinned(
    host: *const c_char, client_name: *const c_char, data_dir: *const c_char, caps_json: *const c_char,
    expected: *const c_char, welcome_json: *mut *mut c_char, err: *mut *mut c_char,
) -> *mut Client {
    unsafe { sl_connect_pinned_status(host, client_name, data_dir, caps_json, expected, welcome_json, err, ptr::null_mut()) }
}

/// As sl_connect_pinned, with an optional retry classification for transport failures.
/// # Safety
/// Inputs must use the sl_connect_pinned contract. retryable must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_connect_pinned_status(
    host: *const c_char, client_name: *const c_char, data_dir: *const c_char, caps_json: *const c_char,
    expected: *const c_char, welcome_json: *mut *mut c_char, err: *mut *mut c_char, retryable: *mut bool,
) -> *mut Client {
    if !retryable.is_null() { unsafe { *retryable = false }; }
    let caps = serde_json::from_str::<ClientCaps>(&cstr(caps_json)).unwrap_or(ClientCaps {
        codecs: vec![Codec::Hevc],
        hdr: false,
        max_width: 3840,
        max_height: 2160,
        max_fps: 120,
        cursor_metadata: false, audio_channels: 2,
    });
    let opts = ConnectOptions { host: cstr(host), client_name: cstr(client_name), data_dir: PathBuf::from(cstr(data_dir)), caps };
    let pinned = cstr(expected);
    match Client::connect_pinned(opts, (!pinned.is_empty()).then_some(pinned.as_str())) {
        Ok((c, w)) => {
            if !welcome_json.is_null() {
                let j = serde_json::json!({ "host_name": w.host_name, "paired": w.paired, "host_fingerprint": w.host_fingerprint, "host_addr": c.host_addr.to_string(), "capabilities": w.capabilities });
                unsafe { *welcome_json = out_string(j.to_string()) };
            }
            Box::into_raw(Box::new(c))
        }
        Err(e) => {
            if !retryable.is_null() {
                unsafe { *retryable = retryable_connect_error(&e) };
            }
            set_err(err, format!("{e:#}"));
            ptr::null_mut()
        }
    }
}

fn retryable_connect_error(error: &anyhow::Error) -> bool {
    error.is::<tokio::time::error::Elapsed>()
        || matches!(error.downcast_ref::<quinn::ConnectionError>(),
            Some(quinn::ConnectionError::TimedOut | quinn::ConnectionError::Reset))
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn only_typed_transport_failure_is_retryable() {
        let timeout = anyhow::Error::new(quinn::ConnectionError::TimedOut).context("while connecting");
        assert!(retryable_connect_error(&timeout));
        assert!(retryable_connect_error(&quinn::ConnectionError::Reset.into()));
        assert!(!retryable_connect_error(&quinn::ConnectionError::LocallyClosed.into()));
        assert!(!retryable_connect_error(&anyhow::anyhow!("host identity changed")));
        assert!(!retryable_connect_error(&anyhow::anyhow!("connection timed out")));
    }
}

/// # Safety
/// `c` must be a live client throughout the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_permissions_json(c: *const Client) -> *mut c_char {
    out_string(serde_json::to_string(&unsafe { &*c }.permissions()).unwrap_or_default())
}

/// Null text with a true result means the host has no plain text to copy.
/// # Safety
/// `c` must be live and the output pointers must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_clipboard_read(c: *const Client, text: *mut *mut c_char, err: *mut *mut c_char) -> bool {
    if !text.is_null() { unsafe { *text = ptr::null_mut() }; }
    match unsafe { &*c }.clipboard(ClipboardAction::Read) {
        Ok(value) => {
            if !text.is_null() { unsafe { *text = value.map_or(ptr::null_mut(), out_string) }; }
            true
        }
        Err(e) => { set_err(err, e); false }
    }
}

/// # Safety
/// `c` must be live, `text` must reference `len` bytes (unless empty), and `err` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_clipboard_write(c: *const Client, text: *const u8, len: usize, err: *mut *mut c_char) -> bool {
    if len > MAX_CLIPBOARD_BYTES || (len != 0 && text.is_null()) {
        set_err(err, "clipboard text is not supported or exceeds 64 KiB");
        return false;
    }
    let bytes = if len == 0 { &[] } else { unsafe { std::slice::from_raw_parts(text, len) } };
    let Ok(value) = std::str::from_utf8(bytes) else {
        set_err(err, "clipboard text is not valid UTF-8");
        return false;
    };
    match unsafe { &*c }.clipboard(ClipboardAction::Write(value.into())) {
        Ok(_) => true,
        Err(e) => { set_err(err, e); false }
    }
}

/// Snapshot the current scope for auxiliary requests on a successfully started stream.
/// # Safety
/// `c` must be a live client throughout the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_session_epoch(c: *const Client) -> u64 {
    unsafe { &*c }.session_epoch()
}

/// Perform an explicit chat exchange bound to a snapshot of the stream epoch.
/// # Safety
/// `c` must be live. `action_json` must be a NUL-terminated C string. `err` may be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_chat_json(c: *const Client, epoch: u64, action_json: *const c_char, err: *mut *mut c_char) -> *mut c_char {
    let action = match serde_json::from_str::<ChatAction>(&cstr(action_json)) {
        Ok(action) => action,
        Err(_) => { set_err(err, "invalid chat action"); return ptr::null_mut(); }
    };
    match unsafe { &*c }.chat_at(epoch, action) {
        Ok(reply) => match serde_json::to_string(&reply) {
            Ok(reply) => out_string(reply),
            Err(_) => { set_err(err, "could not encode chat reply"); ptr::null_mut() }
        },
        Err(e) => { set_err(err, e); ptr::null_mut() }
    }
}

/// # Safety
/// `c` must be a live client throughout the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_reconnectable(c: *const Client) -> bool { unsafe { &*c }.reconnectable() }

/// # Safety
/// Every non-null C string must be valid and NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_edit_host(dir: *const c_char, fp: *const c_char, name: *const c_char, address: *const c_char) -> bool {
    let dir = PathBuf::from(cstr(dir));
    let mut known = crate::store::KnownHosts::load(&dir);
    known.edit(&cstr(fp), &cstr(name), &cstr(address)) && known.save(&dir).is_ok()
}

/// # Safety
/// `c` must be null or an exclusively owned live handle from `sl_connect`; no concurrent calls may use it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_free(c: *mut Client) {
    if !c.is_null() {
        drop(unsafe { Box::from_raw(c) });
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sl_random_pin() -> *mut c_char {
    out_string(crate::random_pin())
}

/// Blocks until the host user enters `pin` (≤5 min). Returns 1 paired, 0 rejected, -1 error.
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
/// Every non-null C string must point to valid NUL-terminated bytes for the entire call.
/// Every non-null output pointer must point to writable, aligned pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_pair(c: *const Client, pin: *const c_char, err: *mut *mut c_char) -> i32 {
    let c = unsafe { &*c };
    match c.pair(&cstr(pin)) {
        Ok(true) => 1,
        Ok(false) => 0,
        Err(e) => {
            set_err(err, format!("{e:#}"));
            -1
        }
    }
}

/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
/// Every non-null output pointer must point to writable, aligned pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_apps_json(c: *const Client, err: *mut *mut c_char) -> *mut c_char {
    let c = unsafe { &*c };
    match c.apps() {
        Ok(a) => out_string(serde_json::json!(a.iter().map(|a| serde_json::json!({"id": a.id, "name": a.name})).collect::<Vec<_>>()).to_string()),
        Err(e) => {
            set_err(err, format!("{e:#}"));
            ptr::null_mut()
        }
    }
}

/// Copies an app's picture (JPEG or PNG) from the host into `out`. Returns its length, 0 when
/// the host has none, or -1 with `err` set. `capacity` of `SL_MAX_APP_ARTWORK` always fits.
///
/// # Safety
/// `c` must be a live handle, `id` a NUL-terminated string, and `out` writable for `capacity`
/// bytes. Every non-null output pointer must point to writable, aligned pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_app_artwork(c: *const Client, id: *const c_char, out: *mut u8, capacity: usize, err: *mut *mut c_char) -> isize {
    let c = unsafe { &*c };
    let id = unsafe { std::ffi::CStr::from_ptr(id) }.to_string_lossy();
    match c.app_artwork(&id) {
        Ok(Some(image)) if image.len() <= capacity => {
            unsafe { ptr::copy_nonoverlapping(image.as_ptr(), out, image.len()) };
            image.len() as isize
        }
        Ok(Some(_)) => { set_err(err, "the picture is larger than the buffer"); -1 }
        Ok(None) => 0,
        Err(e) => { set_err(err, format!("{e:#}")); -1 }
    }
}

/// The game the host is running for viewers, as JSON (`null` for none): `{"id","name","live",
/// "keep_seconds"}`. With `quit` non-null, quits that game first; stop this viewer's own stream
/// of it before. Returns NULL with `err` set on failure.
///
/// # Safety
/// `c` must be a live handle, and `quit` NULL or a NUL-terminated string. Every non-null output
/// pointer must point to writable, aligned pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_app_session_json(c: *const Client, quit: *const c_char, err: *mut *mut c_char) -> *mut c_char {
    let c = unsafe { &*c };
    let result = if quit.is_null() { c.app_session() }
        else { c.quit_app(&unsafe { std::ffi::CStr::from_ptr(quit) }.to_string_lossy()) };
    match result.and_then(|session| Ok(serde_json::to_string(&session)?)) {
        Ok(json) => out_string(json),
        Err(e) => { set_err(err, format!("{e:#}")); ptr::null_mut() }
    }
}

struct CSink {
    ctx: *mut c_void,
    configure: Option<ConfigureCb>,
    video: VideoCb,
    audio: AudioCb,
}
unsafe impl Send for CSink {}

impl MediaSink for CSink {
    fn configure(&mut self, info: &crate::StreamInfo) -> anyhow::Result<()> {
        if let Some(configure) = self.configure {
            let json = CString::new(stream_info_json(info))?;
            anyhow::ensure!(configure(self.ctx, json.as_ptr()), "viewer rejected the negotiated stream format");
        }
        Ok(())
    }

    fn video(&mut self, f: VideoFrame) {
        (self.video)(self.ctx, f.data.as_ptr(), f.data.len(), f.frame_number, f.keyframe, f.received_us);
    }
    fn audio(&mut self, p: &[u8]) {
        (self.audio)(self.ctx, p.as_ptr(), p.len());
    }
}

/// Start streaming. `request_json` is a `StreamRequest`. Callbacks run on the media
/// thread; the data pointers are only valid during the call. Returns StreamInfo JSON.
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
/// Every non-null C string must point to valid NUL-terminated bytes for the entire call.
/// Every non-null output pointer must point to writable, aligned pointer storage.
/// Callbacks and their context must remain valid until `sl_stop` or `sl_free` finishes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_start(
    c: *const Client,
    request_json: *const c_char,
    video: VideoCb,
    audio: AudioCb,
    ctx: *mut c_void,
    err: *mut *mut c_char,
) -> *mut c_char {
    unsafe { sl_start_configured(c, request_json, None, video, audio, ctx, err) }
}

fn stream_info_json(info: &crate::StreamInfo) -> String {
    serde_json::json!({
        "width": info.width, "height": info.height, "fps": info.fps,
        "codec": format!("{:?}", info.codec), "color": format!("{:?}", info.color),
        "audio_channels": info.audio_channels, "audio_sample_rate": info.audio_sample_rate,
    }).to_string()
}

/// Like `sl_start`, with synchronous negotiation before any media callbacks.
/// # Safety
/// Same requirements as `sl_start`. The configuration JSON is valid only during the callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_start_configured(
    c: *const Client,
    request_json: *const c_char,
    configure: Option<ConfigureCb>,
    video: VideoCb,
    audio: AudioCb,
    ctx: *mut c_void,
    err: *mut *mut c_char,
) -> *mut c_char {
    unsafe { sl_start_display_configured(c, request_json, ptr::null(), configure, video, audio, ctx, err) }
}

/// # Safety
/// Same contract as sl_start_configured. target_json can be null for the default display.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_start_display_configured(
    c: *const Client, request_json: *const c_char, target_json: *const c_char,
    configure: Option<ConfigureCb>, video: VideoCb, audio: AudioCb, ctx: *mut c_void,
    err: *mut *mut c_char,
) -> *mut c_char {
    let c = unsafe { &*c };
    let req: StreamRequest = match serde_json::from_str(&cstr(request_json)) {
        Ok(r) => r,
        Err(e) => {
            set_err(err, format!("bad request: {e}"));
            return ptr::null_mut();
        }
    };
    let target: Option<DisplayTarget> = if target_json.is_null() { None } else {
        match serde_json::from_str(&cstr(target_json)) {
            Ok(target) => Some(target),
            Err(e) => { set_err(err, format!("bad display target: {e}")); return ptr::null_mut(); }
        }
    };
    match c.start_display(req, target, CSink { ctx, configure, video, audio }) {
        Ok(info) => out_string(stream_info_json(&info)),
        Err(e) => {
            set_err(err, format!("{e:#}"));
            ptr::null_mut()
        }
    }
}

/// # Safety
/// c must remain a live client and err must be null or point to writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_displays_json(c: *const Client, err: *mut *mut c_char) -> *mut c_char {
    match unsafe { &*c }.displays() {
        Ok(list) => out_string(serde_json::to_string(&list).expect("serializable display inventory")),
        Err(e) => { set_err(err, format!("{e:#}")); ptr::null_mut() }
    }
}

/// # Safety
/// c must remain a live client through this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_set_bitrate(c: *const Client, kbps: u32) {
    unsafe { &*c }.set_bitrate(kbps);
}

/// Close without joining or freeing the client, allowing a concurrent pair/start to return.
/// # Safety
/// `c` must be a non-null live handle that cannot be freed until this call completes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_cancel(c: *const Client) {
    unsafe { &*c }.disconnect();
}

/// Gate every input path locally, independently of host grants or protocol version.
/// # Safety
/// `c` must remain a live client throughout this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_disable_input(c: *const Client) {
    unsafe { &*c }.set_local_input_enabled(false);
}

/// Arm input only for a running stream with explicit view and control grants.
/// Legacy connections without permission metadata cannot be armed this way.
/// # Safety
/// `c` must remain a live client throughout this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_enable_input(c: *const Client) -> bool {
    unsafe { &*c }.arm_viewer_input()
}

/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_stop(c: *const Client) {
    unsafe { &*c }.stop();
}

/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_request_idr(c: *const Client) {
    unsafe { &*c }.request_idr();
}

/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_report_timing(c: *const Client, decode_us: u32, present_us: u32) {
    unsafe { &*c }.report_timing(decode_us, present_us);
}

/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_stats_json(c: *const Client) -> *mut c_char {
    out_string(serde_json::to_string(&unsafe { &*c }.stats()).unwrap_or_default())
}

/// NULL while the stream is healthy, otherwise the reason it ended.
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_stopped_reason(c: *const Client) -> *mut c_char {
    match unsafe { &*c }.stopped_reason() {
        Some(r) => out_string(r),
        None => ptr::null_mut(),
    }
}

/// # Safety
/// Every non-null C string must point to valid NUL-terminated bytes for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_known_hosts_json(data_dir: *const c_char) -> *mut c_char {
    let k = crate::store::KnownHosts::load(&PathBuf::from(cstr(data_dir)));
    out_string(serde_json::to_string(&k.hosts).unwrap_or_default())
}

/// # Safety
/// Every non-null C string must point to valid NUL-terminated bytes for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_forget_host(data_dir: *const c_char, fingerprint: *const c_char) {
    let dir = PathBuf::from(cstr(data_dir));
    let mut k = crate::store::KnownHosts::load(&dir);
    k.remove(&cstr(fingerprint));
    let _ = k.save(&dir);
}

#[unsafe(no_mangle)]
pub extern "C" fn sl_discover_json(timeout_ms: u32) -> *mut c_char {
    out_string(serde_json::to_string(&crate::discovery::browse(Duration::from_millis(timeout_ms as u64))).unwrap_or_default())
}

// ---- input (fast paths; called at touch / pointer rate) --------------------------------

/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_input_key(c: *const Client, evdev_code: u16, down: bool) {
    unsafe { &*c }.send_input(InputEvent::Key { code: evdev_code, down });
}

/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_input_mouse_move(c: *const Client, dx: i32, dy: i32) {
    unsafe { &*c }.send_input(InputEvent::MouseMove { dx, dy });
}

/// x, y normalised to 0..=65535 over the streamed display.
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_input_mouse_abs(c: *const Client, x: u16, y: u16) {
    unsafe { &*c }.send_input(InputEvent::MouseAbs { x, y });
}

/// button: 0 left, 1 right, 2 middle, 3 back, 4 forward.
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_input_mouse_button(c: *const Client, button: u8, down: bool) {
    let button = match button {
        1 => MouseButton::Right,
        2 => MouseButton::Middle,
        3 => MouseButton::Back,
        4 => MouseButton::Forward,
        _ => MouseButton::Left,
    };
    unsafe { &*c }.send_input(InputEvent::MouseButton { button, down });
}

/// 120 units per wheel notch; positive dy scrolls up.
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_input_scroll(c: *const Client, dx: i32, dy: i32) {
    unsafe { &*c }.send_input(InputEvent::Scroll { dx, dy });
}

/// phase: 0 down, 1 move, 2 up.
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_input_touch(c: *const Client, id: u8, phase: u8, x: u16, y: u16) {
    let phase = match phase {
        0 => TouchPhase::Down,
        1 => TouchPhase::Move,
        _ => TouchPhase::Up,
    };
    unsafe { &*c }.send_input(InputEvent::Touch { id, phase, x, y });
}

/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sl_input_gamepad(c: *const Client, id: u8, buttons: u32, lx: i16, ly: i16, rx: i16, ry: i16, lt: u8, rt: u8) {
    unsafe { &*c }.send_input(InputEvent::Gamepad(GamepadState { id, buttons, lx, ly, rx, ry, lt, rt }));
}

/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_input_gamepad_disconnected(c: *const Client, id: u8) {
    unsafe { &*c }.send_input(InputEvent::GamepadDisconnected { id });
}

/// `SLRumble` in StreetlightCore.h.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SlRumble {
    pub id: u8,
    pub low: u16,
    pub high: u16,
    pub duration_ms: u16,
}

/// Writes the rumble commands received since the last call, at most one per controller, and
/// returns how many. Poll it every few frames while controllers are in use: unread commands
/// expire after 100 ms.
///
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, and `out` must have room for
/// `capacity` commands; both valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_take_rumble(c: *const Client, out: *mut SlRumble, capacity: usize) -> usize {
    if out.is_null() { return 0; }
    let commands = unsafe { &*c }.take_gamepad_rumble();
    let count = commands.len().min(capacity);
    for (i, r) in commands.into_iter().take(count).enumerate() {
        unsafe { out.add(i).write(SlRumble { id: r.id, low: r.low, high: r.high, duration_ms: r.duration_ms }) };
    }
    count
}
