//! C ABI for the Apple viewers (see clients/ios/include/StreetlightCore.h).
//!
//! Strings returned by the library are heap-allocated UTF-8 and must be released
//! with `sl_string_free`. Errors are reported through an optional `char **err`.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::PathBuf;
use std::ptr;
use std::time::Duration;

use anyhow::Context as _;

use crate::touch::TouchPad;
use crate::{Client, ConnectOptions, DisplayTarget, InputEvent, MediaSink, MouseButton, StreamRequest, TouchPhase, VideoFrame};
use streetlight_proto::control::{ChatAction, ClientCaps, ClipboardAction, ClipboardContent, Codec, GamepadState, MAX_CLIPBOARD_BYTES};

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios"))]
#[path = "file_ffi.rs"]
mod file_ffi;

pub type VideoCb = extern "C" fn(ctx: *mut c_void, data: *const u8, len: usize, frame: u32, keyframe: bool, wait_us: u64);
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

/// One copy on a clipboard, as C sees it. `kind` is 0 for nothing, 1 for plain text, 2 for a PNG
/// picture and 3 for formatted text. `data` holds `len` bytes: UTF-8 text, the PNG, or UTF-8
/// HTML. Formatted text may come with its plain text, a NUL-terminated string. Free one the
/// core filled with `sl_clipboard_content_free`.
#[repr(C)]
pub struct SLClipboardContent {
    pub kind: u8,
    pub data: *mut u8,
    pub len: usize,
    pub plain_text: *mut c_char,
}

/// # Safety
/// `c` must be a live client throughout the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_supports_rich_clipboard(c: *const Client) -> bool {
    unsafe { &*c }.supports_rich_clipboard()
}

/// Reads the host's clipboard as formatted text, a picture or plain text, for the stream with
/// `epoch`. On success `out` holds what it found, kind 0 when nothing.
/// # Safety
/// `c` must be live, `out` writable, and `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_clipboard_read_rich(c: *const Client, epoch: u64, out: *mut SLClipboardContent,
                                                err: *mut *mut c_char) -> bool {
    let empty = SLClipboardContent { kind: 0, data: ptr::null_mut(), len: 0, plain_text: ptr::null_mut() };
    unsafe { out.write(empty) };
    let content = match unsafe { &*c }.clipboard_read_rich(epoch) {
        Ok(content) => content,
        Err(e) => { set_err(err, e); return false; }
    };
    let (kind, bytes, plain_text) = match content {
        None => return true,
        Some(ClipboardContent::Text(text)) => (1, text.into_bytes(), None),
        Some(ClipboardContent::Png(bytes)) => (2, bytes, None),
        Some(ClipboardContent::Html { html, plain_text }) => (3, html.into_bytes(), plain_text),
    };
    let bytes = Box::into_raw(bytes.into_boxed_slice());
    unsafe {
        out.write(SLClipboardContent {
            kind,
            len: bytes.len(),
            data: bytes.cast(),
            plain_text: plain_text.map_or(ptr::null_mut(), out_string),
        })
    };
    true
}

/// Puts formatted text (kind 3), a PNG picture (2) or plain text (1) on the host's clipboard,
/// for the stream with `epoch`. Formatted text too large to send goes as its plain text.
/// # Safety
/// `c` must be live, `data` must reference `len` bytes (unless empty), `plain_text` must be null
/// or a NUL-terminated string, and `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_clipboard_write_rich(c: *const Client, epoch: u64, kind: u8, data: *const u8, len: usize,
                                                 plain_text: *const c_char, err: *mut *mut c_char) -> bool {
    if len != 0 && data.is_null() {
        set_err(err, "no clipboard data");
        return false;
    }
    let bytes = if len == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(data, len) } };
    let text = |bytes: &[u8]| std::str::from_utf8(bytes).map(str::to_owned).map_err(|_| "clipboard text is not valid UTF-8");
    let content = match kind {
        1 => text(bytes).map(ClipboardContent::Text),
        2 => Ok(ClipboardContent::Png(bytes.to_vec())),
        3 => text(bytes).map(|html| ClipboardContent::Html {
            html,
            plain_text: (!plain_text.is_null()).then(|| cstr(plain_text)),
        }),
        _ => Err("unknown kind of clipboard content"),
    };
    match content.map_err(anyhow::Error::msg).and_then(|content| unsafe { &*c }.clipboard_write_rich(epoch, content)) {
        Ok(()) => true,
        Err(e) => { set_err(err, e); false }
    }
}

/// # Safety
/// `content` must be null or one `sl_clipboard_read_rich` filled, freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_clipboard_content_free(content: *mut SLClipboardContent) {
    let Some(content) = (unsafe { content.as_mut() }) else { return };
    if !content.data.is_null() {
        drop(unsafe { Box::from_raw(ptr::slice_from_raw_parts_mut(content.data, content.len)) });
    }
    unsafe { sl_string_free(content.plain_text) };
    *content = SLClipboardContent { kind: 0, data: ptr::null_mut(), len: 0, plain_text: ptr::null_mut() };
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

/// Wakes the saved host `fp` (REACH-1). Blocks for up to some seconds. Null when the packet went
/// out, with in `*through` the name of the other host that sent it, if one did; else the reason.
///
/// # Safety
/// Every non-null C string must be valid and NUL-terminated, and `through` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_wake_host(dir: *const c_char, fp: *const c_char, name: *const c_char, through: *mut *mut c_char) -> *mut c_char {
    if !through.is_null() { unsafe { *through = ptr::null_mut() }; }
    match crate::wake::wake(&PathBuf::from(cstr(dir)), &cstr(fp), &cstr(name)) {
        Ok(crate::wake::Sent::Here) => ptr::null_mut(),
        Ok(crate::wake::Sent::Through(other)) => {
            if !through.is_null() { unsafe { *through = out_string(other) }; }
            ptr::null_mut()
        }
        Err(error) => out_string(format!("{error:#}")),
    }
}

/// Measures the network to the saved host `fp` (REACH-4). Blocks for about four seconds. JSON as
/// `network_test::NetworkTest`, or null with `*err` set.
///
/// # Safety
/// Every non-null C string must be valid and NUL-terminated, and `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_test_network(dir: *const c_char, fp: *const c_char, name: *const c_char, err: *mut *mut c_char) -> *mut c_char {
    match crate::network_test::test_saved(&PathBuf::from(cstr(dir)), &cstr(fp), &cstr(name)).and_then(|test| Ok(serde_json::to_string(&test)?)) {
        Ok(json) => out_string(json),
        Err(error) => {
            if !err.is_null() { unsafe { *err = out_string(format!("{error:#}")) }; }
            ptr::null_mut()
        }
    }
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

/// What this viewer remembers for a game (GAME-12), as JSON. Free with `sl_string_free`.
///
/// # Safety
/// `c` must be a live handle and `app` a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_game_settings_json(c: *const Client, app: *const c_char) -> *mut c_char {
    let app = unsafe { std::ffi::CStr::from_ptr(app) }.to_string_lossy();
    out_string(serde_json::to_string(&unsafe { &*c }.game_profile(&app)).unwrap_or_default())
}

/// # Safety
/// `c` must be a live handle, and `app` and `json` NUL-terminated strings. A non-null `err` must
/// point to writable, aligned pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_set_game_settings(c: *const Client, app: *const c_char, json: *const c_char, err: *mut *mut c_char) -> bool {
    let (app, json) = unsafe { (std::ffi::CStr::from_ptr(app).to_string_lossy(), std::ffi::CStr::from_ptr(json).to_string_lossy()) };
    let saved = serde_json::from_str(&json).map_err(anyhow::Error::from).and_then(|p| unsafe { &*c }.set_game_profile(&app, p));
    if let Err(e) = saved { set_err(err, format!("{e:#}")); return false; }
    true
}

/// Where a game has its on-screen controls (GAME-6), as JSON; free it with `sl_free_string`.
///
/// # Safety
/// `c` must be a live handle and `app` a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_touch_layout_json(c: *const Client, app: *const c_char) -> *mut c_char {
    let app = unsafe { std::ffi::CStr::from_ptr(app) }.to_string_lossy();
    out_string(serde_json::to_string(&unsafe { &*c }.touch_layout(&app)).unwrap_or_default())
}

/// `{}` puts the usual ones back.
///
/// # Safety
/// `c` must be a live handle, and `app` and `json` NUL-terminated strings. A non-null `err` must
/// point to writable, aligned pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_set_touch_layout(c: *const Client, app: *const c_char, json: *const c_char, err: *mut *mut c_char) -> bool {
    let (app, json) = unsafe { (std::ffi::CStr::from_ptr(app).to_string_lossy(), std::ffi::CStr::from_ptr(json).to_string_lossy()) };
    let saved = serde_json::from_str(&json).map_err(anyhow::Error::from).and_then(|l| unsafe { &*c }.set_touch_layout(&app, l));
    if let Err(e) = saved { set_err(err, format!("{e:#}")); return false; }
    true
}

/// An on-screen controller with the layout in `json`, or the usual one if that can't be read. Free
/// it with `sl_touch_free`, and use it from one thread at a time.
///
/// # Safety
/// `json` must be a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_touch_new(json: *const c_char) -> *mut TouchPad {
    let json = unsafe { std::ffi::CStr::from_ptr(json) }.to_string_lossy();
    Box::into_raw(Box::new(TouchPad::new(serde_json::from_str(&json).unwrap_or_default())))
}

/// # Safety
/// `t` must be null or from `sl_touch_new`, and is not to be used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_touch_free(t: *mut TouchPad) {
    if !t.is_null() { drop(unsafe { Box::from_raw(t) }); }
}

/// # Safety
/// `t` must be from `sl_touch_new`, as in every call below.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_touch_resize(t: *mut TouchPad, width: f32, height: f32) { unsafe { &mut *t }.resize(width, height); }

/// Where to draw the layout's `index`th control: its middle and how far it reaches. False past the last.
///
/// # Safety
/// See `sl_touch_resize`; `out` must have room for three floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_touch_spot(t: *const TouchPad, index: usize, out: *mut f32) -> bool {
    let Some((x, y, radius)) = unsafe { &*t }.drawn(index) else { return false };
    unsafe { std::ptr::copy_nonoverlapping([x, y, radius].as_ptr(), out, 3) };
    true
}

/// Whether a point is on a control
///
/// # Safety
/// See `sl_touch_resize`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_touch_hit(t: *const TouchPad, x: f32, y: f32) -> bool { unsafe { &*t }.hit(x, y).is_some() }

/// Phase 0 is down, 1 a move and 2 up. False for a finger that came down on no control.
///
/// # Safety
/// See `sl_touch_resize`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_touch_finger(t: *mut TouchPad, finger: u64, phase: u8, x: f32, y: f32) -> bool {
    let pad = unsafe { &mut *t };
    match phase { 0 => return pad.down(finger, x, y), 1 => pad.moved(finger, x, y), _ => pad.up(finger) }
    true
}

/// The device turns, in rad/s about its own axes; `turns` is how many quarters to the left it's held.
///
/// # Safety
/// See `sl_touch_resize`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_touch_turned(t: *mut TouchPad, x: f32, y: f32, z: f32, turns: u8) { unsafe { &mut *t }.turned([x, y, z], turns); }

/// # Safety
/// See `sl_touch_resize`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_touch_clear(t: *mut TouchPad) { unsafe { &mut *t }.clear(); }

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SLPadState { pub buttons: u32, pub lx: i16, pub ly: i16, pub rx: i16, pub ry: i16, pub lt: u8, pub rt: u8 }

/// What the controls are doing now
///
/// # Safety
/// See `sl_touch_resize`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_touch_state(t: *const TouchPad) -> SLPadState {
    let GamepadState { buttons, lx, ly, rx, ry, lt, rt, .. } = unsafe { &*t }.state(0);
    SLPadState { buttons, lx, ly, rx, ry, lt, rt }
}

/// `sl_input_gamepad` for an on-screen controller, which a game's controller layout leaves alone.
///
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_input_touch_pad(c: *const Client, id: u8, s: SLPadState) {
    let SLPadState { buttons, lx, ly, rx, ry, lt, rt } = s;
    let client = unsafe { &*c };
    client.send_input(client.touch_event(GamepadState { id, buttons, lx, ly, rx, ry, lt, rt }));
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
        (self.video)(self.ctx, f.data.as_ptr(), f.data.len(), f.frame_number, f.keyframe, if f.show_us == 0 { 0 } else { f.show_us.saturating_sub(crate::now_us()) });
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

/// Whether the host can give this stream's own monitor a new size (`RESIZE_DISPLAY`).
/// # Safety
/// `c` must remain a live client through this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_supports_resize_display(c: *const Client) -> bool {
    unsafe { &*c }.supports_resize_display()
}

/// Gives the stream's own monitor a new size in pixels, keeping its windows. The stream goes on
/// with the same callbacks: `configure` runs again, on this thread, before any frame at the new
/// size. Returns StreamInfo JSON (the old size if the host couldn't give the new one); the
/// stream's epoch changes, so read `sl_session_epoch` again. NULL with `err` set on failure.
/// # Safety
/// `c` must remain a live client through this call; `err` null or writable pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_resize_display(c: *const Client, width: u32, height: u32, err: *mut *mut c_char) -> *mut c_char {
    match unsafe { &*c }.resize_display(width, height) {
        Ok(info) => out_string(stream_info_json(&info)),
        Err(e) => { set_err(err, format!("{e:#}")); ptr::null_mut() }
    }
}

/// Whether the host can make monitors matching this viewer's own (DESK-7).
/// # Safety
/// `c` must remain a live client through this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_supports_display_layout(c: *const Client) -> bool {
    unsafe { &*c }.supports_display_layout()
}

/// A stream of the viewer's own monitors (DESK-7). `layout_json` is {"monitors": [{"x", "y",
/// "pixel_width", "pixel_height", "scale_120"}]} in the viewer's desktop coordinates, and
/// `request_json` a StreamRequest. Returns {"request", "tiles": [{"x", "y", "width", "height"}]}:
/// the request to start with the target {"Match": layout}, and where each monitor is in its frame.
/// NULL with `err` set when the layout can't be streamed.
/// # Safety
/// Both strings must be valid NUL-terminated bytes; `err` null or writable pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_layout_request(layout_json: *const c_char, request_json: *const c_char, err: *mut *mut c_char) -> *mut c_char {
    let made = (|| -> anyhow::Result<String> {
        let layout: crate::DisplayLayout = serde_json::from_str(&cstr(layout_json)).context("invalid layout")?;
        let request: StreamRequest = serde_json::from_str(&cstr(request_json)).context("invalid stream request")?;
        let tiles = layout.tiles().context("these monitors overlap, or are too many or too large to stream")?;
        let request = crate::layout_request(request, &layout)?;
        Ok(serde_json::json!({ "request": request, "tiles": tiles }).to_string())
    })();
    match made {
        Ok(json) => out_string(json),
        Err(e) => { set_err(err, format!("{e:#}")); ptr::null_mut() }
    }
}

/// Whether the host can blank its own monitors during a stream (DESK-8).
/// # Safety
/// `c` must remain a live client through this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_supports_privacy_screen(c: *const Client) -> bool {
    unsafe { &*c }.supports_privacy_screen()
}

/// The privacy screen for this connection's next streams (DESK-8): 0 off, 1 the host's monitors
/// go dark, 2 its keyboard and mouse are blocked too. A stream that can't have it fails to start.
/// Such a stream needs a monitor of its own: no target, or {"Match": layout}.
/// # Safety
/// `c` must remain a live client through this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_set_privacy_screen(c: *const Client, mode: u8) {
    unsafe { &*c }.set_privacy_screen(crate::privacy_mode(mode));
}

/// Show frames as evenly as they were captured, rather than as soon as they can (GAME-8). Each then
/// comes with how long to wait before it shows.
///
/// # Safety
/// `c` must remain a live client through this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_set_smooth(c: *const Client, smooth: bool) {
    unsafe { &*c }.set_pacing(if smooth { crate::Pacing::Smooth } else { crate::Pacing::Latency });
}

/// Whether the host shows that this viewer records (DESK-15).
/// # Safety
/// `c` must remain a live client through this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_supports_recording_notice(c: *const Client) -> bool {
    unsafe { &*c }.supports_recording_notice()
}

/// Saves the stream from its next keyframe into `path`, a Matroska file that must not be there
/// yet (DESK-15). When the stream changes size, the next file goes on beside it: "name (2).mkv".
/// It stops with the stream, or with `sl_record_stop`. False with `err` set when it can't start.
/// # Safety
/// `c` must remain a live client through this call; `path` valid NUL-terminated bytes; `err` null
/// or writable pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_record_start(c: *const Client, path: *const c_char, err: *mut *mut c_char) -> bool {
    match unsafe { &*c }.start_recording(std::path::PathBuf::from(cstr(path))) {
        Ok(()) => true,
        Err(e) => { set_err(err, format!("{e:#}")); false }
    }
}

/// Finishes the recording and returns how it ended, as {"seconds", "bytes", "files", "error"};
/// NULL when there was none.
/// # Safety
/// `c` must remain a live client through this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_record_stop(c: *const Client) -> *mut c_char {
    unsafe { &*c }.stop_recording().map_or(ptr::null_mut(), |done| out_string(serde_json::to_string(&done).expect("serializable status")))
}

/// The recording as it goes, as `sl_record_stop` gives it; NULL when there is none, as after the
/// stream ended.
/// # Safety
/// `c` must remain a live client through this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_record_status(c: *const Client) -> *mut c_char {
    unsafe { &*c }.recording().map_or(ptr::null_mut(), |now| out_string(serde_json::to_string(&now).expect("serializable status")))
}

/// What to tell the person here while the PC is locked (DESK-13): that the picture is paused, or
/// that they may type its password. NULL while it's open. Free with `sl_string_free`.
/// # Safety
/// `c` must remain a live client through this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_lock_message(c: *const Client) -> *mut c_char {
    unsafe { &*c }.pc_lock().message().map_or(ptr::null_mut(), |message| out_string(message.to_owned()))
}

/// Whether more than one viewer can see this host's stream (DESK-6).
/// # Safety
/// `c` must remain a live client through this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_supports_viewers(c: *const Client) -> bool {
    unsafe { &*c }.supports_viewers()
}

/// The room as JSON once `done` worked.
fn room_reply<T>(c: &Client, done: anyhow::Result<T>, err: *mut *mut c_char) -> *mut c_char {
    match done.and_then(|_| c.room_json().context("the host didn't say who is in the stream")) {
        Ok(room) => out_string(room.to_string()),
        Err(e) => { set_err(err, format!("{e:#}")); ptr::null_mut() }
    }
}

/// Asks the host to keep this viewer told who is in the stream, and returns the room as JSON:
/// `{"viewers": [{"id", "name", "control", "you"}], "asking": [{"id", "name", "control"}],
/// "waiting"}`, and `Client::room_json`'s additions on a host where watchers may play (GAME-13).
/// A viewer in control must call this for others to ask it to watch.
/// # Safety
/// `c` must remain a live client through this call; `err` null or writable pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_follow_viewers(c: *const Client, err: *mut *mut c_char) -> *mut c_char {
    let c = unsafe { &*c };
    room_reply(c, c.follow_viewers(), err)
}

/// The room as the host last said, as JSON, or NULL before `sl_follow_viewers`.
/// # Safety
/// `c` must remain a live client through this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_viewers_json(c: *const Client) -> *mut c_char {
    unsafe { &*c }.room_json().map_or(ptr::null_mut(), |room| out_string(room.to_string()))
}

/// Asks the viewer in control to let this one watch, and blocks until it answers (up to a
/// minute). `request_json` is a `StreamRequest` with this viewer's network settings;
/// `full_chroma` says it decodes H.264 4:4:4. Returns StreamInfo JSON. When the stream goes on
/// under new keys, `configure` runs again, on a worker thread, before frames in the new format.
/// # Safety
/// Same requirements as `sl_start_configured`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sl_watch(
    c: *const Client, request_json: *const c_char, full_chroma: bool,
    configure: Option<ConfigureCb>, video: VideoCb, audio: AudioCb, ctx: *mut c_void,
    err: *mut *mut c_char,
) -> *mut c_char {
    let c = unsafe { &*c };
    let req: StreamRequest = match serde_json::from_str(&cstr(request_json)) {
        Ok(r) => r,
        Err(e) => { set_err(err, format!("bad request: {e}")); return ptr::null_mut(); }
    };
    match c.watch(req, full_chroma, CSink { ctx, configure, video, audio }) {
        Ok(info) => out_string(stream_info_json(&info)),
        Err(e) => { set_err(err, format!("{e:#}")); ptr::null_mut() }
    }
}

/// The size of the stream being received; a watched stream can go on at another size, under a
/// new epoch, without a call. Zero before any stream.
/// # Safety
/// `c` must remain a live client through this call; `width` and `height` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_stream_size(c: *const Client, width: *mut u32, height: *mut u32) {
    let (w, h) = unsafe { &*c }.stream_size();
    unsafe { (*width, *height) = (w, h); }
}

/// A watcher asks the viewer in control for control. Returns the room JSON.
/// # Safety
/// `c` must remain a live client through this call; `err` null or writable pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_ask_control(c: *const Client, err: *mut *mut c_char) -> *mut c_char {
    let c = unsafe { &*c };
    room_reply(c, c.ask_control(), err)
}

/// The viewer in control allows or refuses viewer `id`'s ask. Returns the room JSON.
/// # Safety
/// `c` must remain a live client through this call; `err` null or writable pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_answer_viewer(c: *const Client, id: u64, allow: bool, err: *mut *mut c_char) -> *mut c_char {
    let c = unsafe { &*c };
    room_reply(c, c.answer_viewer(id, allow), err)
}

/// The viewer in control gives control to watcher `id`. Returns the room JSON.
/// # Safety
/// `c` must remain a live client through this call; `err` null or writable pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_give_control(c: *const Client, id: u64, err: *mut *mut c_char) -> *mut c_char {
    let c = unsafe { &*c };
    room_reply(c, c.give_control(id), err)
}

/// A watcher asks the viewer in control to play with its controllers (GAME-13). Returns the room JSON.
/// # Safety
/// `c` must remain a live client through this call; `err` null or writable pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_ask_to_play(c: *const Client, err: *mut *mut c_char) -> *mut c_char {
    let c = unsafe { &*c };
    room_reply(c, c.ask_to_play(), err)
}

/// The viewer in control lets watcher `id` play, stops it or refuses its ask; a watcher may stop
/// itself. Returns the room JSON.
/// # Safety
/// `c` must remain a live client through this call; `err` null or writable pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_let_play(c: *const Client, id: u64, play: bool, err: *mut *mut c_char) -> *mut c_char {
    let c = unsafe { &*c };
    room_reply(c, c.let_play(id, play), err)
}

/// Whether the PC can have this viewer's microphone.
/// # Safety
/// `c` must remain a live client through this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_supports_microphone(c: *const Client) -> bool { unsafe { &*c }.supports_microphone() }

/// Turns this viewer's microphone on or off on the PC. False with `err` when the host refuses.
/// # Safety
/// `c` must remain a live client through this call; `err` null or writable pointer storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_set_microphone(c: *const Client, on: bool, err: *mut *mut c_char) -> bool {
    match unsafe { &*c }.set_microphone(on) {
        Ok(()) => true,
        Err(e) => { set_err(err, format!("{e:#}")); false }
    }
}

/// Whether the host takes this viewer's microphone now. Stop recording once it doesn't.
/// # Safety
/// `c` must remain a live client through this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_microphone(c: *const Client) -> bool { unsafe { &*c }.microphone() }

/// Sound from the microphone: `count` mono 48 kHz samples.
/// # Safety
/// `c` must remain a live client through this call, and `pcm` point to `count` floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_push_microphone(c: *const Client, pcm: *const f32, count: usize) {
    if pcm.is_null() || count == 0 { return; }
    unsafe { &*c }.push_microphone(unsafe { std::slice::from_raw_parts(pcm, count) });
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
/// Input with no picture: `sl_enable_input` then lets it through.
/// # Safety
/// `c` must remain a live client throughout this call, and a non-null `err` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_start_input_only(c: *const Client, err: *mut *mut c_char) -> bool {
    match unsafe { &*c }.start_input_only() {
        Ok(_) => true,
        Err(error) => {
            set_err(err, error);
            false
        }
    }
}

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

/// Pictures the player has taken in all, and those it couldn't decode; 0 taken when it can't tell.
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_report_playback(c: *const Client, decoded: u64, errors: u64) {
    unsafe { &*c }.report_playback(decoded, errors);
}

/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_stats_json(c: *const Client) -> *mut c_char {
    out_string(serde_json::to_string(&unsafe { &*c }.stats()).unwrap_or_default())
}

/// Pairs by a host's link and returns {address, fingerprint} to connect with, as JSON (TRUST-2).
/// Blocks. NULL and `err` when it fails; free either with `sl_string_free`.
/// # Safety
/// The strings must be null or NUL-terminated and valid for the call; `err` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_accept_invitation(link: *const c_char, client_name: *const c_char, data_dir: *const c_char, err: *mut *mut c_char) -> *mut c_char {
    match Client::accept_invitation(&cstr(link), &cstr(client_name), PathBuf::from(cstr(data_dir))) {
        Ok((address, fingerprint)) => out_string(serde_json::json!({ "address": address, "fingerprint": fingerprint }).to_string()),
        Err(e) => { set_err(err, format!("{e:#}")); ptr::null_mut() }
    }
}

/// The core's part of a support file (UX-4), as JSON: nothing in it names a person, a device or a
/// place. Free with `sl_string_free`.
#[unsafe(no_mangle)]
pub extern "C" fn sl_support_json() -> *mut c_char {
    out_string(serde_json::to_string_pretty(&crate::support::report()).unwrap_or_default())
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
    let _ = crate::games::Games::forget(&dir, &cstr(fingerprint));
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

/// Whether the host takes a pen as a drawing tablet (DESK-12).
/// # Safety
/// `c` must remain a live client through this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_supports_pen(c: *const Client) -> bool {
    unsafe { &*c }.supports_pen()
}

/// A pen's position and pressure, 0..=65535, its tilt in degrees (positive when its top leans right,
/// or towards the viewer), and flags: 1 near, 2 touching, 4 eraser, 8 and 16 its buttons. Without
/// "near" the pen has gone.
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_input_pen(c: *const Client, x: u16, y: u16, pressure: u16, tilt_x: i8, tilt_y: i8, flags: u8) {
    let has = |bit: u8| flags & bit != 0;
    unsafe { &*c }.send_input(InputEvent::Pen(crate::PenState { x, y, pressure, tilt_x, tilt_y, near: has(1), touching: has(2),
        eraser: has(4), button: has(8), button2: has(16) }));
}

/// Whether the host types any text (DESK-11).
/// # Safety
/// `c` must remain a live client through this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_supports_text(c: *const Client) -> bool {
    unsafe { &*c }.supports_text()
}

/// Types what makes `new` of `old`, both UTF-8, where `old` was typed just before or is empty.
/// Enter is `\n` and Backspace U+0008. Nothing for a host without `sl_supports_text`.
/// # Safety
/// `c` must be a live client, and `old` and `new` NUL-terminated strings, for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_input_text(c: *const Client, old: *const c_char, new: *const c_char) {
    let (old, new) = unsafe { (CStr::from_ptr(old), CStr::from_ptr(new)) };
    unsafe { &*c }.retype(&old.to_string_lossy(), &new.to_string_lossy());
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

/// Whether the host can present a controller as a DualSense (`PAD_DUALSENSE`): then send
/// `sl_input_pad_state` and the other `sl_input_pad_*` calls, and show `sl_take_lights`.
///
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_presents_dualsense(c: *const Client) -> bool {
    unsafe { &*c }.presents_dualsense()
}

/// `sl_input_gamepad` with the kind of controller the host should present: 0 Xbox, 1 DualSense,
/// 2 DualSense Edge.
///
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sl_input_pad_state(c: *const Client, kind: u8, id: u8, buttons: u32, lx: i16, ly: i16, rx: i16, ry: i16, lt: u8, rt: u8) {
    use streetlight_proto::control::PadKind;
    let kind = match kind { 1 => PadKind::DualSense, 2 => PadKind::DualSenseEdge, _ => PadKind::Xbox };
    unsafe { &*c }.send_input(InputEvent::PadState { kind, state: GamepadState { id, buttons, lx, ly, rx, ry, lt, rt } });
}

/// One motion reading: gyro in rad/s and acceleration in m/s², in SDL's axes (x right, y up,
/// z toward the player), stamped in microseconds on a clock that only goes forward.
///
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sl_input_pad_motion(c: *const Client, id: u8, timestamp_us: u32, gx: f32, gy: f32, gz: f32, ax: f32, ay: f32, az: f32) {
    use streetlight_proto::control::PadMotion;
    unsafe { &*c }.send_input(InputEvent::PadMotion(PadMotion { id, timestamp_us, gyro: [gx, gy, gz], accel: [ax, ay, az] }));
}

/// Up to two touchpad fingers, 0-65535 across and down; a finger that isn't down is left out.
///
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sl_input_pad_touchpad(c: *const Client, id: u8, down0: bool, x0: u16, y0: u16, down1: bool, x1: u16, y1: u16) {
    let fingers = [down0.then_some((x0, y0)), down1.then_some((x1, y1))];
    unsafe { &*c }.send_input(InputEvent::PadTouchpad { id, fingers });
}

/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_input_pad_battery(c: *const Client, id: u8, percent: u8, charging: bool) {
    unsafe { &*c }.send_input(InputEvent::PadBattery { id, percent: percent.min(100), charging });
}

/// `SLLight` in StreetlightCore.h.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SlLight {
    pub id: u8,
    pub r: u8,
    pub g: u8,
    pub b: u8,
    /// The five player lights, lowest bit leftmost
    pub player: u8,
}

/// Writes the light bars a game changed since the last call (at most one per controller) and
/// returns how many.
///
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, and `out` must have room for
/// `capacity` entries; both valid for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_take_lights(c: *const Client, out: *mut SlLight, capacity: usize) -> usize {
    if out.is_null() { return 0; }
    let lights = unsafe { &*c }.take_gamepad_lights();
    let count = lights.len().min(capacity);
    for (i, l) in lights.into_iter().take(count).enumerate() {
        unsafe { out.add(i).write(SlLight { id: l.id, r: l.rgb[0], g: l.rgb[1], b: l.rgb[2], player: l.player }) };
    }
    count
}

/// `SLPointer` in StreetlightCore.h: where to draw the host's pointer, for streams with
/// `cursor_metadata`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SlPointer {
    /// In the picture's pixels, top-left origin, of a `source_width` × `source_height` picture
    pub x: i32,
    pub y: i32,
    pub source_width: u32,
    pub source_height: u32,
    /// The image to draw (`sl_pointer_image`); 0 until the host sent one
    pub shape_id: u32,
    pub visible: bool,
    /// An app on the host took the mouse (GAME-7): lock the viewer's pointer and send
    /// `sl_input_mouse_move` until this turns false.
    pub captured: bool,
}

/// The host's pointer now. Ask on every frame: `captured` needs it to time a game hiding the pointer.
///
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`, and `out` writable; both valid
/// for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_pointer(c: *const Client, out: *mut SlPointer) -> bool {
    if out.is_null() { return false; }
    let client = unsafe { &*c };
    let cursor = client.cursor();
    let p = cursor.position;
    let shape_id = cursor.bitmap.as_ref().filter(|b| b.id == p.shape_id).map_or(0, |b| b.id);
    unsafe { out.write(SlPointer { x: p.x, y: p.y, source_width: p.source_width, source_height: p.source_height,
        shape_id, visible: p.visible && shape_id != 0, captured: client.pointer_captured() }) };
    true
}

/// Copies the pointer image `shape_id` as premultiplied RGBA8 rows, `width` × 4 bytes each, and
/// returns its byte count; 0 when the host's current image is another one or `capacity` is short.
/// Images are at most 256 × 256.
///
/// # Safety
/// `c` must be a non-null live handle returned by `sl_connect`; the out pointers writable and
/// `rgba` writable for `capacity` bytes; all valid for the entire call.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sl_pointer_image(c: *const Client, shape_id: u32, width: *mut u32, height: *mut u32,
                                          hotspot_x: *mut i32, hotspot_y: *mut i32, rgba: *mut u8, capacity: usize) -> usize {
    if [width, height].iter().any(|p| p.is_null()) || hotspot_x.is_null() || hotspot_y.is_null() || rgba.is_null() { return 0; }
    let Some(bitmap) = unsafe { &*c }.cursor().bitmap.filter(|b| b.id == shape_id && b.valid()) else { return 0 };
    if bitmap.rgba.len() > capacity { return 0; }
    unsafe {
        std::ptr::copy_nonoverlapping(bitmap.rgba.as_ptr(), rgba, bitmap.rgba.len());
        width.write(bitmap.width);
        height.write(bitmap.height);
        hotspot_x.write(bitmap.hotspot_x);
        hotspot_y.write(bitmap.hotspot_y);
    }
    bitmap.rgba.len()
}

/// A decoder for the host's sound in the stream's layout (`audio_channels` in its info).
pub struct SlAudioDecoder(crate::audio::OpusDecoder);

/// The channels to ask a host for (`audio_channels` in the caps) for an output with `speakers`.
#[unsafe(no_mangle)]
pub extern "C" fn sl_audio_channels_for_speakers(speakers: u32) -> u8 {
    crate::audio::layout_for_speakers(speakers).channels()
}

/// A decoder for 2, 6 or 8 channels; null for any other count. Free it with
/// `sl_audio_decoder_free`.
#[unsafe(no_mangle)]
pub extern "C" fn sl_audio_decoder_new(channels: u8) -> *mut SlAudioDecoder {
    crate::audio::OpusDecoder::new(channels).map_or(std::ptr::null_mut(), |d| Box::into_raw(Box::new(SlAudioDecoder(d))))
}

/// Decodes one packet from the stream's audio callback into `pcm`, interleaved 48 kHz floats in
/// WAVE speaker order (FL FR FC LFE RL RR SL SR), and returns the frames written, or -1. A
/// `len` of 0 conceals a lost packet. `capacity` counts floats: 5760 * channels always fits.
///
/// # Safety
/// `d` must come from `sl_audio_decoder_new` and not be freed; `packet` readable for `len` bytes
/// (or null with `len` 0), and `pcm` writable for `capacity` floats; one call at a time per decoder.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_audio_decode(d: *mut SlAudioDecoder, packet: *const u8, len: usize, pcm: *mut f32, capacity: usize) -> i32 {
    if d.is_null() || pcm.is_null() || (packet.is_null() && len > 0) { return -1; }
    let packet = if len == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(packet, len) } };
    let pcm = unsafe { std::slice::from_raw_parts_mut(pcm, capacity) };
    unsafe { &mut *d }.0.decode(packet, pcm).map_or(-1, |frames| frames as i32)
}

/// # Safety
/// `d` must come from `sl_audio_decoder_new`, or be null; not used after.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sl_audio_decoder_free(d: *mut SlAudioDecoder) {
    if !d.is_null() { drop(unsafe { Box::from_raw(d) }); }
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
