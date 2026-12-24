//! Fullscreen stream view: zero-copy video under GtkGraphicsOffload (lets the
//! compositor put the dmabuf on a hardware plane), an optional webview overlay,
//! and keyboard / mouse / scroll capture.

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gtk4::prelude::*;
use gtk4::{gdk, glib};
use streetlight_client_core::{Client, InputEvent, MouseButton, ColorSpace, RecordingStatus, Tile};
use anyhow::Context;

use crate::decode::Picture;
use crate::shortcuts::{Action, Shortcuts};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Viewport { x: f64, y: f64, w: f64, h: f64 }

fn viewport(window: (f64, f64), video: (u32, u32), backing: Option<f64>, pan: (f64, f64)) -> (Viewport, (f64, f64)) {
    let (sw, sh) = (f64::from(video.0.max(1)), f64::from(video.1.max(1)));
    let scale = backing.map_or_else(|| (window.0 / sw).min(window.1 / sh), |d| 1.0 / d);
    let (w, h) = (sw * scale, sh * scale);
    let (xm, ym) = (((w - window.0) / 2.0).max(0.0), ((h - window.1) / 2.0).max(0.0));
    let pan = (pan.0.clamp(-xm, xm), pan.1.clamp(-ym, ym));
    let origin = |viewport, video, pan| {
        let p: f64 = (viewport - video) / 2.0 + pan;
        backing.map_or(p, |d| (p * d).round() / d)
    };
    (Viewport { x: origin(window.0, w, pan.0), y: origin(window.1, h, pan.1), w, h }, pan)
}

/// One monitor's `tile` of a `frame` fitted to a `window` (DESK-7): where the whole frame would be
/// drawn, so that the tile fills as much of the window as it can, and where the tile is.
fn tiled(window: (f64, f64), frame: (u32, u32), tile: Tile) -> (Viewport, Viewport) {
    let (tw, th) = (f64::from(tile.width.max(1)), f64::from(tile.height.max(1)));
    let scale = (window.0 / tw).min(window.1 / th);
    let visible = Viewport { x: (window.0 - tw * scale) / 2.0, y: (window.1 - th * scale) / 2.0, w: tw * scale, h: th * scale };
    let full = Viewport {
        x: visible.x - f64::from(tile.x) * scale, y: visible.y - f64::from(tile.y) * scale,
        w: f64::from(frame.0.max(1)) * scale, h: f64::from(frame.1.max(1)) * scale,
    };
    (full, visible)
}

mod pixel {
    use super::*;
    use gtk4::subclass::prelude::*;

    #[derive(Default)]
    pub struct Canvas {
        pub(super) texture: RefCell<Option<gdk::Texture>>,
        pub(super) pan: Cell<(f64, f64)>,
        /// Draw only this part of the frame, fitted to the widget (DESK-7)
        pub(super) tile: Cell<Option<Tile>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Canvas {
        const NAME: &'static str = "StreetlightPixelCanvas";
        type Type = super::PixelCanvas;
        type ParentType = gtk4::Widget;
    }
    impl ObjectImpl for Canvas {}
    impl WidgetImpl for Canvas {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let obj = self.obj();
            let window = (f64::from(obj.width()), f64::from(obj.height()));
            let clip = gtk4::graphene::Rect::new(0.0, 0.0, window.0 as f32, window.1 as f32);
            snapshot.append_color(&gdk::RGBA::BLACK, &clip);
            let texture = self.texture.borrow();
            let Some(tex) = texture.as_ref() else { return };
            let frame = (tex.width() as u32, tex.height() as u32);
            let (r, clip) = match self.tile.get() {
                Some(tile) => {
                    let (full, visible) = tiled(window, frame, tile);
                    (full, gtk4::graphene::Rect::new(visible.x as f32, visible.y as f32, visible.w as f32, visible.h as f32))
                }
                None => (viewport(window, frame, Some(display_scale(&*obj)), self.pan.get()).0, clip),
            };
            snapshot.push_clip(&clip);
            snapshot.append_texture(tex, &gtk4::graphene::Rect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32));
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct PixelCanvas(ObjectSubclass<pixel::Canvas>) @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl PixelCanvas {
    fn update(&self, texture: Option<&gdk::Texture>) {
        use gtk4::subclass::prelude::ObjectSubclassIsExt;
        *self.imp().texture.borrow_mut() = texture.cloned();
        self.queue_draw();
    }

    fn pan_to(&self, pan: (f64, f64)) {
        use gtk4::subclass::prelude::ObjectSubclassIsExt;
        self.imp().pan.set(pan);
        self.queue_draw();
    }

    fn set_tile(&self, tile: Option<Tile>) {
        use gtk4::subclass::prelude::ObjectSubclassIsExt;
        self.imp().tile.set(tile);
        self.queue_draw();
    }
}

/// The even size in pixels a view of `size` points at `scale` wants, if it isn't `asked` already
/// and the host could make it.
fn follow_size(size: (i32, i32), scale: f64, asked: (u32, u32)) -> Option<(u32, u32)> {
    let pixels = |points: i32| (f64::from(points) * scale).round() as u32 & !1;
    let wanted = (pixels(size.0), pixels(size.1));
    (wanted != asked && wanted.0 >= 64 && wanted.1 >= 64).then_some(wanted)
}

fn display_scale(widget: &impl IsA<gtk4::Widget>) -> f64 {
    widget.native().and_then(|n| n.surface()).map_or_else(|| f64::from(widget.scale_factor()), |s| s.scale()).max(1.0)
}

type PlaneSetter = unsafe extern "C" fn(*mut gdk::ffi::GdkMemoryTextureBuilder, u32, usize);

/// GTK 4.20's per-plane setters, looked up at run time: the viewer still starts on an older GTK.
fn plane_setters() -> Option<(PlaneSetter, PlaneSetter)> {
    static SETTERS: std::sync::OnceLock<Option<(PlaneSetter, PlaneSetter)>> = std::sync::OnceLock::new();
    *SETTERS.get_or_init(|| unsafe {
        let offset = libc::dlsym(libc::RTLD_DEFAULT, c"gdk_memory_texture_builder_set_offset".as_ptr());
        let stride = libc::dlsym(libc::RTLD_DEFAULT, c"gdk_memory_texture_builder_set_stride_for_plane".as_ptr());
        (!offset.is_null() && !stride.is_null()).then(|| (std::mem::transmute::<*mut libc::c_void, PlaneSetter>(offset),
            std::mem::transmute::<*mut libc::c_void, PlaneSetter>(stride)))
    })
}

/// Whether GTK takes 4:4:4 planes itself, converting them on the GPU (DESK-5).
pub fn planar_444() -> bool {
    std::env::var_os("SL_RGB_444").is_none() && plane_setters().is_some()
}

/// GDK_MEMORY_G8_B8_R8_444: Y, Cb and Cr planes, 8 bits each, GTK 4.20 and newer.
const MEMORY_G8_B8_R8_444: i32 = 50;

/// A Sharp text picture as a texture GTK converts itself; None on a GTK older than 4.20.
pub fn yuv_texture(yuv: crate::decode::YuvFrame, color: &gdk::ColorState) -> Option<gdk::Texture> {
    let (set_offset, set_stride) = plane_setters()?;
    let plane = yuv.stride * yuv.height as usize;
    let builder = gdk::MemoryTextureBuilder::new()
        .set_width(yuv.width as i32)
        .set_height(yuv.height as i32)
        .set_format(gdk::MemoryFormat::__Unknown(MEMORY_G8_B8_R8_444))
        .set_bytes(Some(&glib::Bytes::from_owned(yuv.planes)))
        .set_stride(yuv.stride)
        .set_color_state(color);
    let raw: *mut gdk::ffi::GdkMemoryTextureBuilder = glib::translate::ToGlibPtr::to_glib_none(&builder).0;
    for index in 0..3u32 {
        unsafe {
            set_offset(raw, index, plane * index as usize);
            set_stride(raw, index, yuv.stride);
        }
    }
    Some(builder.build())
}

struct Ready {
    picture: Picture,
    decoded_us: u64,
    capture_us: u32,
    /// When to show it, or 0 for at once (GAME-8)
    show_us: u64,
}

/// How many frames wait for their turn at most. The decoder has two more pictures to spare, for
/// the screen. The Raspberry Pi's has little memory for them.
pub fn most_waiting() -> usize { if crate::drm::has_request_decoder() { 2 } else { 6 } }

pub struct FrameMailbox {
    waiting: Mutex<VecDeque<Ready>>,
    most: usize,
    /// The capture time of the frame on screen, and the refresh it went into
    shown: Mutex<Beat>,
}

/// Which refresh a frame goes into: as long after the one before it as their captures were apart,
/// while that is close to the time the frame is due. Going by its due time alone, a frame due near a
/// refresh would go now into that one and now into the next.
#[derive(Default)]
struct Beat { last: Option<(u32, u64)> }

impl Beat {
    /// Whether a frame shows in the refresh at `tick`, with one every `interval`.
    fn is_due(&self, capture_us: u32, due_us: u64, tick: u64, interval: u64) -> bool {
        let slack = interval / 4;
        let at = self.last.map(|(capture, shown)| shown + u64::from(capture_us.wrapping_sub(capture)))
            .filter(|at| (due_us.saturating_sub(slack)..=due_us + interval + slack).contains(at)).unwrap_or(due_us);
        tick + slack >= at
    }
}

impl FrameMailbox {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { waiting: Default::default(), most: most_waiting(), shown: Default::default() })
    }

    /// Called from the media thread. A frame to show at once replaces any not yet shown, and the UI
    /// needs to be woken for it if this returns true. One for later waits its turn, which
    /// [`StreamView::tick`] watches for.
    pub fn put(&self, picture: Picture, decoded_us: u64, capture_us: u32, show_us: u64) -> bool {
        let mut waiting = self.waiting.lock().unwrap();
        let empty = waiting.is_empty();
        if show_us == 0 { waiting.clear(); } else if waiting.len() >= self.most { waiting.pop_front(); }
        waiting.push_back(Ready { picture, decoded_us, capture_us, show_us });
        show_us == 0 && empty
    }

    /// The newest frame, if it's one to show at once.
    fn take(&self) -> Option<Ready> {
        let mut waiting = self.waiting.lock().unwrap();
        waiting.back().is_some_and(|ready| ready.show_us == 0).then(|| waiting.drain(..).next_back())?
    }

    /// The frame for the refresh at `tick`; any due before it are too late to show.
    fn take_due(&self, tick: u64, interval: u64) -> Option<Ready> {
        let (mut waiting, mut beat) = (self.waiting.lock().unwrap(), self.shown.lock().unwrap());
        let mut found = None;
        while waiting.front().is_some_and(|ready| beat.is_due(ready.capture_us, ready.show_us, tick, interval)) { found = waiting.pop_front(); }
        if let Some(ready) = &found { beat.last = Some((ready.capture_us, tick)); }
        found
    }
}

pub struct StreamView {
    pub root: gtk4::Overlay,
    picture: gtk4::Picture,
    offload: gtk4::GraphicsOffload,
    pixels: PixelCanvas,
    controls: gtk4::MenuButton,
    pixel_mode: Cell<bool>,
    pan: Cell<(f64, f64)>,
    buttons: RefCell<Vec<MouseButton>>,
    cursor_layer: gtk4::Fixed,
    cursor_picture: gtk4::Picture,
    cursor_shape: Cell<Option<u32>>,
    local_pointer: Cell<Option<(f64,f64)>>,
    stream_size: Cell<(u32, u32)>,
    /// One monitor's part of a stream of several, for this view to show alone (DESK-7)
    tile: Cell<Option<Tile>>,
    /// Ask the host to give its monitor this view's size when the window changes (DESK-2)
    follow_size: Cell<bool>,
    /// The size last asked for, and a size the view has had since when, not asked for yet
    asked_size: Cell<(u32, u32)>,
    settling: Cell<Option<((u32, u32), std::time::Instant)>>,
    resizing: Cell<bool>,
    client: RefCell<Option<Arc<Client>>>,
    /// The red mark while the stream is saved, and where the files went after (DESK-15)
    rec: gtk4::Label,
    /// The mark while the microphone is on (GAME-10)
    mic: gtk4::Label,
    /// The recording as last seen, while one runs
    recording: RefCell<Option<RecordingStatus>>,
    rec_timer: RefCell<Option<glib::SourceId>>,
    color: RefCell<gdk::ColorState>,
    pressed: RefCell<HashSet<u32>>,
    input_enabled: Cell<bool>,
    /// Control was released with its shortcut: nothing goes to the host until a click on the picture (UX-5).
    released: Cell<bool>,
    released_note: gtk4::Label,
    /// How the stream does (UX-3), while asked for
    health: gtk4::Label,
    shortcuts: RefCell<Shortcuts>,
    relative_allowed: Cell<bool>,
    pointer_lock: RefCell<Option<crate::pointer_lock::PointerLock>>,
    /// The lock was taken because an app on the host hid its pointer, and goes when it shows it.
    lock_automatic: Cell<bool>,
    /// The user let go of an automatic lock: don't take it again until the host shows its pointer.
    capture_declined: Cell<bool>,
    queued_timing: RefCell<Option<(u64, u32)>>,
    painted_timings: RefCell<VecDeque<(i64, u64, u32)>>,
    pub on_escape: RefCell<Option<Box<dyn Fn()>>>,
    /// Opens the clipboard and chat panel. While it's open the stream takes no local input.
    pub on_panel: RefCell<Option<Box<dyn Fn()>>>,
    panel_open: Cell<bool>,
}

impl StreamView {
    pub fn new() -> Rc<Self> {
        let picture = gtk4::Picture::new();
        picture.set_content_fit(gtk4::ContentFit::Contain);
        picture.set_can_shrink(true);
        picture.set_hexpand(true);
        picture.set_vexpand(true);
        let offload = gtk4::GraphicsOffload::new(Some(&picture));
        offload.set_black_background(true);
        let root = gtk4::Overlay::new();
        root.set_child(Some(&offload));
        root.set_focusable(true);
        let pixels: PixelCanvas = glib::Object::new();
        pixels.set_can_target(false);
        pixels.set_visible(false);
        root.add_overlay(&pixels);
        let cursor_layer=gtk4::Fixed::new();cursor_layer.set_can_target(false);
        cursor_layer.set_overflow(gtk4::Overflow::Hidden);
        let cursor_picture=gtk4::Picture::new();cursor_picture.set_can_target(false);
        cursor_picture.set_content_fit(gtk4::ContentFit::Fill);
        cursor_layer.put(&cursor_picture,0.0,0.0);root.add_overlay(&cursor_layer);

        let controls = gtk4::MenuButton::builder().icon_name("emblem-system-symbolic")
            .tooltip_text("Viewer options").halign(gtk4::Align::End)
            .valign(gtk4::Align::Start).margin_end(8).margin_top(8).visible(false).build();
        root.add_overlay(&controls);
        let rec = gtk4::Label::builder().halign(gtk4::Align::Start).valign(gtk4::Align::Start)
            .margin_start(8).margin_top(8).can_target(false).visible(false).build();
        root.add_overlay(&rec);
        let mic = gtk4::Label::builder().halign(gtk4::Align::Center).valign(gtk4::Align::Start)
            .margin_top(8).can_target(false).visible(false).build();
        mic.set_markup("<span background=\"#c62828\" foreground=\"white\" weight=\"bold\"> ● Microphone on </span>");
        root.add_overlay(&mic);
        let mic = gtk4::Label::builder().halign(gtk4::Align::End).valign(gtk4::Align::Start)
            .margin_end(12).margin_top(12).visible(false).can_target(false).build();
        mic.set_markup("<span background=\"#c62828\" foreground=\"white\" weight=\"bold\"> ● MICROPHONE ON </span>");
        root.add_overlay(&mic);
        let health = gtk4::Label::builder().halign(gtk4::Align::Start).valign(gtk4::Align::Start).xalign(0.0)
            .margin_start(8).margin_top(40).wrap(true).max_width_chars(48).can_target(false).visible(false).build();
        root.add_overlay(&health);
        let released_note = gtk4::Label::builder().halign(gtk4::Align::Center).valign(gtk4::Align::End)
            .margin_bottom(12).can_target(false).visible(false).build();
        released_note.set_markup("<span background=\"#333333\" foreground=\"white\"> Control released. Click the picture to take it back. </span>");
        root.add_overlay(&released_note);
        let v = Rc::new(Self {
            root, offload, pixels, controls, pixel_mode: Cell::new(false),
            pan: Cell::new((0.0, 0.0)), buttons: RefCell::new(Vec::new()),
            picture, cursor_layer,cursor_picture,cursor_shape:Cell::new(None),local_pointer:Cell::new(None),
            stream_size: Cell::new((1920, 1080)),
            tile: Cell::new(None),
            follow_size: Cell::new(false),
            asked_size: Cell::new((0, 0)),
            settling: Cell::new(None),
            resizing: Cell::new(false),
            client: RefCell::new(None),
            rec, mic, recording: RefCell::new(None), rec_timer: RefCell::new(None),
            color: RefCell::new(gdk::ColorState::srgb()),
            pressed: RefCell::new(HashSet::new()),
            input_enabled: Cell::new(true),
            released: Cell::new(false),
            released_note,
            health,
            shortcuts: RefCell::new(Shortcuts::new(&Default::default())),
            relative_allowed: Cell::new(true),
            pointer_lock: RefCell::new(None),
            lock_automatic: Cell::new(false),
            capture_declined: Cell::new(false),
            queued_timing: RefCell::new(None),
            painted_timings: RefCell::new(VecDeque::new()),
            on_escape: RefCell::new(None),
            on_panel: RefCell::new(None),
            panel_open: Cell::new(false),
        });
        v.install_input();
        v.install_controls();
        v.install_presentation_timing();
        let weak=Rc::downgrade(&v);
        glib::timeout_add_local(std::time::Duration::from_millis(4),move || {
            let Some(v)=weak.upgrade() else { return glib::ControlFlow::Break };
            v.update_cursor();
            v.follow_capture();
            v.follow_window_size();
            if let Some(lock)=v.pointer_lock.borrow_mut().as_mut()
                && let Err(e)=lock.dispatch() { tracing::warn!("pointer lock: {e:#}"); let _=lock.set_enabled(false); }
            glib::ControlFlow::Continue
        });
        v
    }

    pub fn set_stream_color(&self, color: ColorSpace) -> anyhow::Result<()> {
        if color == ColorSpace::Sdr601Full {
            // Unmanaged legacy NV12 uses this matrix/range at the compositor. Its
            // resulting RGB values use sRGB; GTK 4.18 cannot express the YUV CICP.
            *self.color.borrow_mut() = gdk::ColorState::srgb();
            tracing::info!("presentation: legacy BT.601/full NV12 compatibility");
            return Ok(());
        }
        let cicp = gdk::CicpParams::new();
        let hdr = color == ColorSpace::Hdr10;
        cicp.set_color_primaries(if hdr { 9 } else { 1 });
        cicp.set_transfer_function(if hdr { 16 } else { 1 });
        cicp.set_matrix_coefficients(if hdr { 9 } else { 1 });
        cicp.set_range(gdk::CicpRange::Narrow);
        *self.color.borrow_mut() = cicp.build_color_state().context("GTK cannot represent the stream's YUV color state; use the legacy compatibility path on GTK <4.20")?;
        Ok(())
    }

    pub fn attach(&self, client: Option<Arc<Client>>, size: (u32, u32)) {
        self.stream_size.set(size);
        self.asked_size.set(size);
        self.settling.set(None);
        self.panel_open.set(false);
        self.pan.set((0.0, 0.0));
        self.pixels.pan_to((0.0, 0.0));
        self.controls.popdown();
        self.controls.set_visible(client.is_some() && !self.is_fullscreen());
        if client.is_none() {
            self.pointer_lock.borrow_mut().take();
            self.cursor_picture.set_visible(false);self.cursor_shape.set(None);self.local_pointer.set(None);self.root.set_cursor_from_name(None);
            self.queued_timing.borrow_mut().take();
            self.painted_timings.borrow_mut().clear();
            self.picture.set_paintable(None::<&gdk::Paintable>);
            self.pixels.update(None);
            self.release_all_keys();
        }
        self.set_released(false);
        *self.shortcuts.borrow_mut() = Shortcuts::new(&crate::settings::Settings::load().shortcuts);
        *self.client.borrow_mut() = client;
        self.root.grab_focus();
    }

    /// Whether the host's monitor follows this view's size, for a stream asked at "this display's"
    /// size: resizing the window, or going full screen, gives a sharp picture at the new size.
    pub fn set_follow_size(&self, on: bool) {
        self.follow_size.set(on);
    }

    /// Asks the host for this view's size in pixels once it has held for a moment. One request
    /// at a time; a size the host can't give isn't asked for again.
    fn follow_window_size(self: &Rc<Self>) {
        if !self.follow_size.get() || self.resizing.get() { return; }
        let Some(client) = self.client.borrow().clone() else { return };
        let scale = display_scale(&self.root);
        let (w, h) = (self.root.width(), self.root.height());
        let Some(size) = follow_size((w, h), scale, self.asked_size.get()) else {
            self.settling.set(None);
            return;
        };
        match self.settling.get() {
            Some((settling, since)) if settling == size => {
                if since.elapsed() < std::time::Duration::from_millis(400) { return; }
            }
            _ => { self.settling.set(Some((size, std::time::Instant::now()))); return; }
        }
        if !client.supports_resize_display() { return; }
        self.settling.set(None);
        self.asked_size.set(size);
        self.resizing.set(true);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let asked = client.clone();
            let result = gtk4::gio::spawn_blocking(move || asked.resize_display(size.0, size.1)).await;
            let Some(view) = weak.upgrade() else { return };
            view.resizing.set(false);
            if !view.client.borrow().as_ref().is_some_and(|c| Arc::ptr_eq(c, &client)) { return; }
            match result {
                Ok(Ok(info)) => {
                    tracing::info!(width = info.width, height = info.height, "the host's monitor follows the window");
                    view.stream_size.set((info.width, info.height));
                }
                Ok(Err(error)) => tracing::warn!("the host's monitor can't follow the window: {error:#}"),
                Err(_) => {}
            }
        });
    }

    pub fn streaming(&self) -> bool {
        self.client.borrow().is_some()
    }

    /// Shows how the stream does over the picture, or stops (UX-3).
    fn toggle_health(self: &Rc<Self>) {
        let show = !self.health.is_visible();
        self.health.set_visible(show);
        if !show { return; }
        self.update_health();
        let weak = Rc::downgrade(self);
        glib::timeout_add_seconds_local(1, move || {
            let Some(view) = weak.upgrade().filter(|view| view.health.is_visible()) else { return glib::ControlFlow::Break };
            view.update_health();
            glib::ControlFlow::Continue
        });
    }

    fn update_health(&self) {
        let Some(health) = self.client.borrow().as_ref().map(|client| client.stats().health) else {
            self.health.set_visible(false);
            return;
        };
        let mut text = glib::markup_escape_text(&health.lines.join("\n")).to_string();
        if let Some(problem) = &health.problem { text += &format!("\n<b>{}</b>", glib::markup_escape_text(problem)); }
        self.health.set_markup(&format!("<span background=\"#1c1c1c\" foreground=\"white\">{text}</span>"));
    }

    /// Whether the stream is being saved (DESK-15).
    pub fn is_recording(&self) -> bool { self.recording.borrow().is_some() }

    /// Starts saving the stream, or stops.
    pub fn toggle_recording(self: &Rc<Self>) {
        if self.is_recording() { self.stop_recording(); return; }
        if let Err(error) = self.start_recording(None) { self.show_rec(&format!("Can't record: {error:#}"), false, 6); }
    }

    /// Saves the stream into `path`, or a new file in the Videos folder, with a red mark showing
    /// how long, until [`Self::stop_recording`] or the stream ends. Returns the file.
    pub fn start_recording(self: &Rc<Self>, path: Option<std::path::PathBuf>) -> anyhow::Result<std::path::PathBuf> {
        let client = self.client.borrow().clone().context("there's no stream to record")?;
        let path = match path { Some(path) => path, None => recording_path(client.host_name())? };
        client.start_recording(path.clone())?;
        println!("recording: {}", path.display());
        *self.recording.borrow_mut() = Some(RecordingStatus::default());
        self.show_rec("● REC 0:00", true, 0);
        let weak = Rc::downgrade(self);
        let timer = glib::timeout_add_local(std::time::Duration::from_millis(500), move || {
            let Some(view) = weak.upgrade() else { return glib::ControlFlow::Break };
            let now = view.client.borrow().as_ref().and_then(|c| c.recording());
            match now {
                Some(status) if status.error.is_none() => {
                    let seconds = status.seconds as u64;
                    view.show_rec(&format!("● REC {}:{:02}", seconds / 60, seconds % 60), true, 0);
                    *view.recording.borrow_mut() = Some(status);
                    glib::ControlFlow::Continue
                }
                // Stopped with the stream, or by an error: the files so far are kept.
                _ => {
                    view.rec_timer.take();
                    let last = view.client.borrow().as_ref().and_then(|c| c.stop_recording()).or_else(|| view.recording.take());
                    view.recording.take();
                    view.recorded(last);
                    glib::ControlFlow::Break
                }
            }
        });
        if let Some(old) = self.rec_timer.replace(Some(timer)) { old.remove(); }
        Ok(path)
    }

    /// Stops saving the stream, and says where the files went.
    pub fn stop_recording(&self) -> Option<RecordingStatus> {
        if let Some(timer) = self.rec_timer.take() { timer.remove(); }
        let last = self.recording.take()?;
        let done = self.client.borrow().as_ref().and_then(|c| c.stop_recording()).unwrap_or(last);
        self.recorded(Some(done.clone()));
        Some(done)
    }

    fn recorded(&self, done: Option<RecordingStatus>) {
        let Some(done) = done else { self.rec.set_visible(false); return };
        println!("recorded: {}", serde_json::to_string(&done).unwrap_or_default());
        let saved = match done.files.as_slice() {
            [] => "Nothing was recorded: no keyframe came".to_owned(),
            [one] => format!("Saved {}", one.display()),
            files => format!("Saved {} files, the first {}", files.len(), files[0].display()),
        };
        let text = match &done.error { Some(error) => format!("Recording stopped: {error}. {saved}"), None => saved };
        self.show_rec(&text, false, 6);
    }

    /// The mark in the corner: red while recording, or a note for `seconds`.
    fn show_rec(&self, text: &str, live: bool, seconds: u32) {
        let text = glib::markup_escape_text(text);
        let colour = if live { "#c62828" } else { "#202124" };
        self.rec.set_markup(&format!("<span background=\"{colour}\" foreground=\"white\" weight=\"bold\"> {text} </span>"));
        self.rec.set_visible(true);
        if seconds > 0 {
            let label = self.rec.downgrade();
            glib::timeout_add_seconds_local_once(seconds, move || {
                if let Some(label) = label.upgrade() && !label.label().contains("REC") { label.set_visible(false); }
            });
        }
    }

    /// Main thread: show the newest decoded frame in each of `views`: the stream's window, and with
    /// a stream of several monitors the others' windows too (DESK-7). The first reports when it
    /// was presented.
    pub fn present_all(views: &[Rc<StreamView>], mailbox: &FrameMailbox) {
        if let Some(ready) = mailbox.take() { Self::present(views, ready); }
    }

    /// Shows waiting frames as they come due, each in the refresh nearest its time (GAME-8), for as
    /// long as the mailbox lives.
    pub fn tick(views: &Rc<RefCell<Vec<Rc<StreamView>>>>, mailbox: &Arc<FrameMailbox>) {
        let Some(root) = views.borrow().first().map(|view| view.root.clone()) else { return };
        let (views, mailbox) = (Rc::downgrade(views), Arc::downgrade(mailbox));
        root.add_tick_callback(move |_, clock| {
            let (Some(views), Some(mailbox)) = (views.upgrade(), mailbox.upgrade()) else { return glib::ControlFlow::Break };
            let interval = clock.refresh_info(clock.frame_time()).0.max(1) as u64;
            let since = glib::monotonic_time().saturating_sub(clock.frame_time()).max(0) as u64;
            if let Some(ready) = mailbox.take_due(streetlight_client_core::now_us().saturating_sub(since), interval) {
                Self::present(&views.borrow(), ready);
            }
            glib::ControlFlow::Continue
        });
    }

    fn present(views: &[Rc<StreamView>], ready: Ready) {
        let Ready { picture, decoded_us, capture_us, .. } = ready;
        let Some(first) = views.first() else { return };
        if first.client.borrow().is_none() { return; }
        let Some(tex) = first.texture(picture) else { return };
        for (i, view) in views.iter().enumerate() {
            view.show(&tex, (i == 0).then_some((decoded_us, capture_us)));
        }
    }

    fn show(&self, tex: &gdk::Texture, timing: Option<(u64, u32)>) {
        if self.client.borrow().is_none() { return; }
        if self.pixel_mode.get() || self.tile.get().is_some() { self.pixels.update(Some(tex)); }
        else { self.picture.set_paintable(Some(tex)); }
        if let Some(timing) = timing { *self.queued_timing.borrow_mut() = Some(timing); }
    }

    fn texture(&self, picture: Picture) -> Option<gdk::Texture> {
        let f = match picture {
            Picture::Dmabuf(f) => f,
            Picture::Yuv(yuv) => return yuv_texture(yuv, &self.color.borrow()),
            Picture::Rgb(rgb) => {
                // Sharp text, already RGB: GTK uploads it as it is.
                let bytes = glib::Bytes::from_owned(rgb.pixels);
                return Some(gdk::MemoryTexture::new(rgb.width as i32, rgb.height as i32, gdk::MemoryFormat::B8g8r8x8, &bytes, rgb.stride).upcast());
            }
        };
        let display = self.picture.display();
        let mut b = gdk::DmabufTextureBuilder::new()
            .set_display(&display)
            .set_width(f.width)
            .set_height(f.height)
            .set_fourcc(f.fourcc)
            .set_modifier(f.modifier)
            .set_premultiplied(true)
            .set_color_state(Some(&self.color.borrow()))
            .set_n_planes(f.planes.len() as u32);
        for (i, p) in f.planes.iter().enumerate() {
            b = unsafe { b.set_fd(i as u32, p.fd) }.set_offset(i as u32, p.offset).set_stride(i as u32, p.stride);
        }
        // GTK keeps the dmabuf until it's done scanning out / sampling, then we free the frame.
        match unsafe { b.build_with_release_func(move || drop(f)) } {
            Ok(tex) => Some(tex),
            Err(e) => {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::error!("dmabuf texture import failed: {e}"));
                None
            }
        }
    }

    fn install_presentation_timing(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        // The host can turn the microphone off too, so the mark follows what is true (GAME-10).
        let view = weak.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(250), move || {
            let Some(view) = view.upgrade() else { return glib::ControlFlow::Break };
            view.mic.set_visible(view.client.borrow().as_ref().is_some_and(|c| c.microphone()));
            glib::ControlFlow::Continue
        });
        self.root.connect_realize(move |root| {
            let (Some(view), Some(clock)) = (weak.upgrade(), root.frame_clock()) else { return };
            let weak = Rc::downgrade(&view);
            clock.connect_after_paint(move |clock| {
                let Some(view) = weak.upgrade() else { return };
                if let Some((decoded, captured)) = view.queued_timing.borrow_mut().take() {
                    let mut pending = view.painted_timings.borrow_mut();
                    if pending.len() == 120 { pending.pop_front(); }
                    pending.push_back((clock.frame_counter(), decoded, captured));
                }
            });
        });
        let weak = Rc::downgrade(self);
        self.root.add_tick_callback(move |_, clock| {
            let Some(view) = weak.upgrade() else { return glib::ControlFlow::Break };
            let mut pending = view.painted_timings.borrow_mut();
            while let Some(&(counter, decoded, captured)) = pending.front() {
                let Some(timing) = clock.timings(counter) else { pending.pop_front(); continue };
                if !timing.is_complete() { break; }
                pending.pop_front();
                let presented = timing.presentation_time();
                // Zero means the compositor did not provide actual presentation feedback.
                // Never substitute the predicted time or texture creation time.
                if presented > 0 {
                    let age = glib::monotonic_time().saturating_sub(presented).max(0) as u64;
                    let local = streetlight_client_core::now_us().saturating_sub(age);
                    if let Some(client) = view.client.borrow().as_ref() { client.report_presentation(decoded, captured, local); }
                }
            }
            glib::ControlFlow::Continue
        });
    }

    fn viewport(&self) -> Viewport {
        let window = (f64::from(self.root.width()), f64::from(self.root.height()));
        if let Some(tile) = self.tile.get() { return tiled(window, self.stream_size.get(), tile).0; }
        let backing = self.pixel_mode.get().then(|| display_scale(&self.root));
        let (rect, _) = viewport((self.root.width().into(), self.root.height().into()), self.stream_size.get(), backing, self.pan.get());
        rect
    }

    /// Shows only `tile` of the stream, fitted to the view, or the whole stream again (DESK-7).
    pub fn set_tile(&self, tile: Option<Tile>) {
        if self.tile.replace(tile) == tile { return; }
        self.release_all_keys();
        self.pixel_mode.set(false);
        self.pan.set((0.0, 0.0));
        self.pixels.pan_to((0.0, 0.0));
        self.pixels.set_tile(tile);
        self.offload.set_visible(tile.is_none());
        self.pixels.set_visible(tile.is_some());
        if tile.is_some() { self.picture.set_paintable(None::<&gdk::Paintable>); } else { self.pixels.update(None); }
        self.local_pointer.set(None);
    }

    pub fn set_pixel_mode(&self, enabled: bool) {
        if self.tile.get().is_some() { return; }
        if self.pixel_mode.replace(enabled) == enabled { return; }
        self.release_all_keys();
        self.pointer_lock.borrow_mut().take();
        self.pan.set((0.0, 0.0));
        self.pixels.pan_to((0.0, 0.0));
        self.offload.set_visible(!enabled);
        self.pixels.set_visible(enabled);
        if enabled { self.picture.set_paintable(None::<&gdk::Paintable>); }
        else { self.pixels.update(None); }
        self.local_pointer.set(None);
        self.root.grab_focus();
        if let Some(client) = self.client.borrow().as_ref() { client.request_idr(); }
    }

    fn is_fullscreen(&self) -> bool {
        self.root.root().and_downcast::<gtk4::Window>().is_some_and(|w| w.is_fullscreen())
    }

    pub fn observe_window(self: &Rc<Self>, window: &gtk4::Window) {
        let weak = Rc::downgrade(self);
        window.connect_fullscreened_notify(move |_| {
            if let Some(view) = weak.upgrade() {
                view.controls.popdown();
                view.controls.set_visible(view.streaming() && !view.is_fullscreen());
            }
        });
        let weak = Rc::downgrade(self);
        window.connect_is_active_notify(move |w| {
            if !w.is_active() && let Some(view) = weak.upgrade() {
                view.release_all_keys();
                view.pointer_lock.borrow_mut().take();
                view.local_pointer.set(None);
            }
        });
    }

    fn toggle_fullscreen(&self) {
        self.release_all_keys();
        if let Some(window) = self.root.root().and_downcast::<gtk4::Window>() {
            if window.is_fullscreen() { window.unfullscreen(); } else { window.fullscreen(); }
        }
    }

    fn install_controls(self: &Rc<Self>) {
        let popover = gtk4::Popover::new();
        let list = gtk4::Box::new(gtk4::Orientation::Vertical, 3);
        let options = [
            "Fit to window", "Actual pixels (1:1)", "Toggle fullscreen", "Refresh picture",
            "Economy · up to 4 Mbps", "Balanced · up to 10 Mbps", "Sharp · up to 20 Mbps",
            "Send Escape", "Send Alt–Tab", "Send Super–Space", "Clipboard and chat",
            "Record, or stop", "Return / disconnect", "Statistics",
        ];
        for (i, label) in options.into_iter().enumerate() {
            let button = gtk4::Button::with_label(label);
            let action = match i { 2 => Some(Action::Fullscreen), 10 => Some(Action::Panel), 11 => Some(Action::Record), 12 => Some(Action::Leave), 13 => Some(Action::Statistics), _ => None };
            if let Some(action) = action {
                let (weak, button) = (Rc::downgrade(self), button.downgrade());
                popover.connect_show(move |_| if let (Some(view), Some(button)) = (weak.upgrade(), button.upgrade()) {
                    button.set_label(&format!("{label} ({})", view.shortcuts.borrow().label(action)));
                });
            }
            if i == 1 { button.set_tooltip_text(Some("Scroll to pan in view-only, or hold Alt while scrolling")); }
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                let Some(view) = weak.upgrade() else { return; };
                view.controls.popdown();
                view.release_all_keys();
                match i {
                    0 | 1 => view.set_pixel_mode(i == 1),
                    2 => view.toggle_fullscreen(),
                    3..=6 => if let Some(client) = view.client.borrow().as_ref() {
                        if i == 3 { client.request_idr(); } else { client.set_bitrate([4_000, 10_000, 20_000][i - 4]); }
                    },
                    7..=9 => {
                        let codes: &[u16] = match i { 7 => &[1], 8 => &[56, 15], _ => &[125, 57] };
                        for &code in codes { view.send(InputEvent::Key { code, down: true }); }
                        for &code in codes.iter().rev() { view.send(InputEvent::Key { code, down: false }); }
                    }
                    10 => { view.open_panel(); return; }
                    11 => view.toggle_recording(),
                    13 => view.toggle_health(),
                    _ => if let Some(cb) = view.on_escape.borrow().as_ref() { cb(); },
                }
                if view.streaming() { view.root.grab_focus(); }
            });
            if matches!(i, 7..=9) {
                button.set_sensitive(self.input_enabled.get());
                let weak = Rc::downgrade(self);
                let button = button.downgrade();
                popover.connect_show(move |_| {
                    if let (Some(view), Some(button)) = (weak.upgrade(), button.upgrade()) {
                        button.set_sensitive(view.input_enabled.get());
                    }
                });
            }
            list.append(&button);
        }
        let weak = Rc::downgrade(self);
        popover.connect_show(move |_| {
            if let Some(v) = weak.upgrade() { v.release_all_keys(); }
        });
        let weak = Rc::downgrade(self);
        popover.connect_closed(move |_| {
            if let Some(view) = weak.upgrade() {
                view.controls.set_visible(view.streaming() && !view.is_fullscreen());
            }
        });
        popover.set_child(Some(&list));
        self.controls.set_popover(Some(&popover));
    }

    fn open_panel(&self) {
        if !self.streaming() || self.panel_open.get() { return; }
        if let Some(cb) = self.on_panel.borrow().as_ref() { cb(); }
    }

    /// The bridge shows its panel over the stream. Held keys and buttons are let go first, so
    /// nothing stays pressed on the host while typing into the panel.
    #[cfg_attr(not(feature = "webview"), allow(dead_code))]
    pub fn set_panel_open(&self, open: bool) {
        if self.panel_open.replace(open) == open { return; }
        self.release_all_keys();
        self.local_pointer.set(None);
        if !open && self.streaming() { self.root.grab_focus(); }
    }

    fn update_cursor(&self) {
        let Some(client)=self.client.borrow().as_ref().cloned() else {return};
        let cursor=client.cursor();let p=cursor.position;
        let Some(bitmap)=cursor.bitmap else {self.cursor_picture.set_visible(false);return};
        if !p.visible || p.shape_id!=bitmap.id || p.source_width==0 || p.source_height==0 {
            self.cursor_picture.set_visible(false);return;
        }
        // The host's pointer is drawn in the window of the monitor it is on (DESK-7).
        if let Some(t) = self.tile.get() && self.local_pointer.get().is_none() {
            let (fw, fh) = self.stream_size.get();
            let (x, y) = (f64::from(p.x) * f64::from(fw) / f64::from(p.source_width), f64::from(p.y) * f64::from(fh) / f64::from(p.source_height));
            if x < f64::from(t.x) || y < f64::from(t.y) || x >= f64::from(t.x + t.width) || y >= f64::from(t.y + t.height) {
                self.cursor_picture.set_visible(false); return;
            }
        }
        if self.cursor_shape.get()!=Some(bitmap.id) {
            let bytes=glib::Bytes::from_owned(bitmap.rgba.clone());
            let texture=gdk::MemoryTexture::new(bitmap.width as i32,bitmap.height as i32,
                gdk::MemoryFormat::R8g8b8a8Premultiplied,&bytes,bitmap.width as usize*4);
            self.cursor_picture.set_paintable(Some(&texture));self.cursor_shape.set(Some(bitmap.id));
            tracing::info!("cursor overlay: shape {} {}x{} on {}x{} source",bitmap.id,bitmap.width,bitmap.height,p.source_width,p.source_height);
        }
        let r = self.viewport();
        let sx = r.w / f64::from(p.source_width);
        let sy = r.h / f64::from(p.source_height);
        self.cursor_picture.set_size_request((f64::from(bitmap.width)*sx).round() as i32,(f64::from(bitmap.height)*sy).round() as i32);
        let (x,y)=self.local_pointer.get().map(|(x,y)|(x-f64::from(bitmap.hotspot_x)*sx,y-f64::from(bitmap.hotspot_y)*sy))
            .unwrap_or((r.x+(f64::from(p.x)-f64::from(bitmap.hotspot_x))*sx,r.y+(f64::from(p.y)-f64::from(bitmap.hotspot_y))*sy));
        self.cursor_layer.move_(&self.cursor_picture,x,y);
        if self.takes_input() {
            let hide = self.local_pointer.get().is_some() || self.pointer_lock.borrow().as_ref().is_some_and(|p| p.active());
            self.root.set_cursor_from_name(hide.then_some("none"));
        }
        self.cursor_picture.set_visible(true);
    }

    /// Locks the pointer while an app on the host keeps its own hidden over the stream, as a game
    /// does when it takes the mouse (GAME-7), and lets it go where the host's pointer reappears.
    fn follow_capture(self: &Rc<Self>) {
        let Some(client) = self.client.borrow().as_ref().cloned() else { return };
        let captured = client.pointer_captured();
        if !captured { self.capture_declined.set(false); }
        let requested = self.pointer_lock.borrow().as_ref().is_some_and(|p| p.requested());
        if captured && !requested {
            if self.capture_declined.get() || !self.takes_input() || !self.relative_allowed.get() || self.panel_open.get()
                || !self.window_active() || !self.root.has_focus() || self.local_pointer.get().is_none() { return; }
            self.toggle_pointer_lock();
            let locked = self.pointer_lock.borrow().as_ref().is_some_and(|p| p.requested());
            self.lock_automatic.set(locked);
            if locked { tracing::info!("pointer captured: an app on the host hid its pointer"); }
        } else if !captured && requested && self.lock_automatic.get() {
            self.lock_automatic.set(false);
            let p = client.cursor().position;
            let at = (p.source_width > 0 && p.source_height > 0).then(|| {
                let r = self.viewport();
                let x = r.x + f64::from(p.x) * r.w / f64::from(p.source_width);
                let y = r.y + f64::from(p.y) * r.h / f64::from(p.source_height);
                self.surface_point(x, y)
            }).flatten();
            if let Some((x, y)) = at && let Some(lock) = self.pointer_lock.borrow_mut().as_mut()
                && let Err(e) = lock.hint_release_at(x, y) { tracing::warn!("pointer lock: {e:#}"); }
            self.root.queue_draw();
            // Unlock once a frame has carried the hint; the stream redraws at least that often.
            let weak = Rc::downgrade(self);
            glib::timeout_add_local_once(std::time::Duration::from_millis(50), move || {
                let Some(v) = weak.upgrade() else { return };
                if let Some(lock) = v.pointer_lock.borrow_mut().as_mut()
                    && let Err(e) = lock.set_enabled(false) { tracing::warn!("pointer lock: {e:#}"); }
                v.root.set_cursor_from_name(None);
                tracing::info!("pointer released: the host shows its pointer again");
            });
        }
    }

    /// A point on the stream view in the window surface's coordinates.
    fn surface_point(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let native = self.root.native()?;
        let point = self.root.compute_point(&native, &gtk4::graphene::Point::new(x as f32, y as f32))?;
        let (dx, dy) = native.surface_transform();
        Some((f64::from(point.x()) + dx, f64::from(point.y()) + dy))
    }

    pub fn toggle_pointer_lock(self: &Rc<Self>) {
        if !self.takes_input() || !self.relative_allowed.get() || !self.streaming() { return; }
        if self.pointer_lock.borrow().as_ref().is_some_and(|p| p.requested()) && self.lock_automatic.replace(false) {
            // The shortcut lets go of a capture; the next one waits for the host to show its pointer.
            self.capture_declined.set(true);
        }
        let mut pointer=self.pointer_lock.borrow_mut();
        if pointer.is_none() {
            let Some(surface)=self.root.native().and_then(|n| n.surface()) else { return };
            let weak=Rc::downgrade(self);
            match crate::pointer_lock::PointerLock::new(&surface,move |dx,dy| {
                if let Some(v) = weak.upgrade().filter(|v| v.window_active() && v.root.has_focus()) {
                    v.send(InputEvent::MouseMove { dx,dy });
                }
            }) {
                Ok(lock)=>*pointer=Some(lock),
                Err(e)=>{tracing::warn!("relative pointer unavailable; using absolute input: {e:#}");return;}
            }
        }
        let lock=pointer.as_mut().unwrap();
        let enable=!lock.requested();
        if let Err(e)=lock.set_enabled(enable) { tracing::warn!("pointer lock: {e:#}"); }
        self.root.set_cursor_from_name(if enable { Some("none") } else { None });
    }

    pub fn allow_relative_pointer(&self, allowed: bool) {
        self.relative_allowed.set(allowed);
        if !allowed { self.pointer_lock.borrow_mut().take(); }
    }

    /// A watched stream went on at another size (DESK-6).
    pub fn set_stream_size(&self, size: (u32, u32)) {
        if size.0 > 0 && size != self.stream_size.get() {
            self.stream_size.set(size);
            self.asked_size.set(size);
        }
    }

    pub fn set_input_enabled(&self, on: bool) {
        if !on { self.release_all_keys(); }
        self.input_enabled.set(on);
        if !on { self.pointer_lock.borrow_mut().take(); self.root.set_cursor_from_name(None); }
    }

    fn takes_input(&self) -> bool { self.input_enabled.get() && !self.released.get() }

    /// Stops sending the keyboard and mouse, or starts again.
    fn set_released(&self, released: bool) {
        if released {
            self.release_all_keys();
            self.pointer_lock.borrow_mut().take();
            self.local_pointer.set(None);
            self.root.set_cursor_from_name(None);
        }
        self.released.set(released);
        self.released_note.set_visible(released);
    }

    /// Does what one of the viewer's own shortcuts asks for.
    fn shortcut(self: &Rc<Self>, action: Action) {
        self.release_all_keys();
        match action {
            Action::Fullscreen => self.toggle_fullscreen(),
            Action::Options => { self.controls.set_visible(true); self.controls.popup(); }
            Action::Panel => self.open_panel(),
            Action::Record => self.toggle_recording(),
            Action::Pointer => self.toggle_pointer_lock(),
            Action::Statistics => self.toggle_health(),
            Action::Leave => if let Some(cb) = self.on_escape.borrow().as_ref() { cb(); },
            Action::Release => if self.input_enabled.get() { self.set_released(true); },
        }
    }

    fn window_active(&self) -> bool {
        self.root.root().and_downcast::<gtk4::Window>().is_some_and(|w| w.is_active())
    }

    fn send(&self, ev: InputEvent) {
        if !self.takes_input() {
            return;
        }
        if let Some(c) = self.client.borrow().as_ref() {
            c.send_input(ev);
        }
    }

    fn release_all_keys(&self) {
        let buttons = std::mem::take(&mut *self.buttons.borrow_mut());
        for button in buttons { self.send(InputEvent::MouseButton { button, down: false }); }
        let keys: Vec<u32> = self.pressed.borrow_mut().drain().collect();
        for k in keys {
            self.send(InputEvent::Key { code: k as u16, down: false });
        }
    }

    /// Widget coords → 0..65535 over the letterboxed video rectangle.
    fn map_abs(&self, x: f64, y: f64) -> Option<(u16, u16)> {
        let r = self.viewport();
        if r.w <= 0.0 || r.h <= 0.0 { return None; }
        let nx = (x - r.x) / r.w;
        let ny = (y - r.y) / r.h;
        let dragging = !self.buttons.borrow().is_empty();
        if !dragging && (!(0.0..=1.0).contains(&nx) || !(0.0..=1.0).contains(&ny)) { return None; }
        // A monitor's window takes the pointer over its own monitor only, unless dragging.
        if let Some(tile) = self.tile.get() && !dragging {
            let window = (f64::from(self.root.width()), f64::from(self.root.height()));
            let (_, visible) = tiled(window, self.stream_size.get(), tile);
            if x < visible.x || y < visible.y || x > visible.x + visible.w || y > visible.y + visible.h { return None; }
        }
        Some(((nx.clamp(0.0, 1.0) * 65535.0).round() as u16, (ny.clamp(0.0, 1.0) * 65535.0).round() as u16))
    }

    fn over_controls(&self, x: f64, y: f64) -> bool {
        if self.panel_open.get() { return true; }
        if self.controls.popover().is_some_and(|p| p.is_visible()) { return true; }
        self.controls.is_visible() && self.controls.compute_bounds(&self.root).is_some_and(|r|
            r.contains_point(&gtk4::graphene::Point::new(x as f32, y as f32)))
    }

    fn install_input(self: &Rc<Self>) {
        // Keyboard: GDK hardware keycodes on Linux are evdev codes + 8.
        let keys = gtk4::EventControllerKey::new();
        keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let v = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, keyval, keycode, state| {
            let Some(v) = v.upgrade() else { return glib::Propagation::Proceed };
            if !v.streaming() || !v.root.has_focus() || !v.window_active() {
                return glib::Propagation::Proceed;
            }
            let action = v.shortcuts.borrow().action(keyval, keycode.saturating_sub(8), state);
            if let Some(action) = action { v.shortcut(action); return glib::Propagation::Stop; }
            if !v.takes_input() { return glib::Propagation::Proceed; }
            let code = keycode.saturating_sub(8);
            if code > 0 && v.pressed.borrow_mut().insert(code) {
                v.send(InputEvent::Key { code: code as u16, down: true });
            }
            glib::Propagation::Stop
        });
        let v = Rc::downgrade(self);
        keys.connect_key_released(move |_, _, keycode, _| {
            let Some(v) = v.upgrade() else { return };
            let code = keycode.saturating_sub(8);
            if v.pressed.borrow_mut().remove(&code) {
                v.send(InputEvent::Key { code: code as u16, down: false });
            }
        });
        self.root.add_controller(keys);
        let focus = gtk4::EventControllerFocus::new();
        let v = Rc::downgrade(self);
        focus.connect_leave(move |_| {
            if let Some(v) = v.upgrade() {
                v.release_all_keys();
                v.pointer_lock.borrow_mut().take();
                v.root.set_cursor_from_name(None);
            }
        });
        self.root.add_controller(focus);

        let motion = gtk4::EventControllerMotion::new();
        let v = Rc::downgrade(self);
        motion.connect_motion(move |_, x, y| {
            let Some(v) = v.upgrade() else { return };
            if v.pointer_lock.borrow().as_ref().is_some_and(|p| p.active()) { v.local_pointer.set(None);return; }
            if !v.root.has_focus() || !v.window_active() || v.over_controls(x, y) { v.local_pointer.set(None); return; }
            if v.takes_input() && v.streaming() && v.map_abs(x, y).is_some() {v.local_pointer.set(Some((x,y)));}
            else { v.local_pointer.set(None); }
            if !v.pointer_lock.borrow().as_ref().is_some_and(|p| p.active())
                && let Some((x, y)) = v.map_abs(x, y) {
                v.send(InputEvent::MouseAbs { x, y });
            }
        });
        let v=Rc::downgrade(self);
        motion.connect_leave(move |_|{if let Some(v)=v.upgrade(){v.local_pointer.set(None);}});
        self.root.add_controller(motion);

        let click = gtk4::GestureClick::new();
        click.set_button(0);
        let v = Rc::downgrade(self);
        let map_btn = |b: u32| match b {
            1 => Some(MouseButton::Left),
            2 => Some(MouseButton::Middle),
            3 => Some(MouseButton::Right),
            8 => Some(MouseButton::Back),
            9 => Some(MouseButton::Forward),
            _ => None,
        };
        click.connect_pressed(move |g, _, x, y| {
            let Some(v) = v.upgrade() else { return };
            if v.over_controls(x, y) || !v.streaming() || !v.window_active() || !v.input_enabled.get() { return; }
            if v.released.get() {
                // This click only takes control back.
                v.set_released(false);
                v.root.grab_focus();
                return;
            }
            if !v.pointer_lock.borrow().as_ref().is_some_and(|p| p.active()) {
                let Some((x, y)) = v.map_abs(x, y) else { return; };
                v.send(InputEvent::MouseAbs { x, y });
            }
            v.root.grab_focus();
            if let Some(b) = map_btn(g.current_button()) {
                let mut held = v.buttons.borrow_mut();
                if !held.contains(&b) {
                    held.push(b);
                    v.send(InputEvent::MouseButton { button: b, down: true });
                }
            }
        });
        let v = Rc::downgrade(self);
        click.connect_released(move |g, _, _, _| {
            let Some(v) = v.upgrade() else { return };
            if let Some(b) = map_btn(g.current_button()) {
                let mut held = v.buttons.borrow_mut();
                if let Some(i) = held.iter().position(|button| *button == b) {
                    held.remove(i);
                    v.send(InputEvent::MouseButton { button: b, down: false });
                }
            }
        });
        let v = Rc::downgrade(self);
        click.connect_cancel(move |_, _| { if let Some(v) = v.upgrade() { v.release_all_keys(); } });
        self.root.add_controller(click);

        let scroll = gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::BOTH_AXES);
        let v = Rc::downgrade(self);
        scroll.connect_scroll(move |controller, dx, dy| {
            let Some(v) = v.upgrade().filter(|v| v.streaming() && !v.panel_open.get()) else { return glib::Propagation::Proceed; };
            if v.pixel_mode.get() && (!v.takes_input() || controller.current_event_state().contains(gdk::ModifierType::ALT_MASK)) {
                let (px, py) = v.pan.get();
                let (_, pan) = viewport((v.root.width().into(), v.root.height().into()), v.stream_size.get(),
                    Some(display_scale(&v.root)), (px - dx * 32.0, py - dy * 32.0));
                v.pan.set(pan); v.pixels.pan_to(pan); v.local_pointer.set(None);
            } else if v.root.has_focus() && v.window_active() && v.local_pointer.get().is_some() {
                v.send(InputEvent::Scroll { dx: (dx * 120.0) as i32, dy: (-dy * 120.0) as i32 });
            }
            glib::Propagation::Stop
        });
        self.root.add_controller(scroll);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frames_keep_their_beat_when_due_near_a_refresh() {
        // 60 fps on a 60 Hz screen, due within a hair of the refresh, now before it and now after
        let mut beat = Beat::default();
        let (mut tick, mut shown) = (1_000_000u64, Vec::new());
        for n in 0..200u32 {
            let due = 1_000_000 + u64::from(n) * 16_667 + if n % 3 == 0 { 4_600 } else { 3_700 };
            while !beat.is_due(n * 16_667, due, tick, 16_667) { tick += 16_667; }
            beat.last = Some((n * 16_667, tick));
            shown.push(tick);
        }
        assert!(shown.windows(2).all(|w| w[1] - w[0] == 16_667));
        // Far from its due time, a frame begins a new beat.
        assert!(!beat.is_due(200 * 16_667, tick + 100_000, tick + 16_667, 16_667));
    }

    #[test]
    fn a_monitor_s_tile_fills_its_window() {
        let tile = Tile { x: 1920, y: 200, width: 1920, height: 1080 };
        // A window of the tile's own shape, at half the size: the tile fills it.
        let (full, visible) = tiled((960.0, 540.0), (3840, 1280), tile);
        assert_eq!(visible, Viewport { x: 0.0, y: 0.0, w: 960.0, h: 540.0 });
        assert_eq!(full, Viewport { x: -960.0, y: -100.0, w: 1920.0, h: 640.0 });
        // A taller window: the tile is letterboxed, centred.
        let (_, visible) = tiled((1920.0, 1200.0), (3840, 1280), tile);
        assert_eq!(visible, Viewport { x: 0.0, y: 60.0, w: 1920.0, h: 1080.0 });
    }

    #[test]
    fn the_followed_size_is_even_pixels_once() {
        assert_eq!(follow_size((1280, 720), 1.0, (2560, 1440)), Some((1280, 720)));
        assert_eq!(follow_size((1001, 601), 1.25, (0, 0)), Some((1250, 750)), "pixels, rounded down to even");
        assert_eq!(follow_size((1280, 720), 2.0, (2560, 1440)), None, "already asked");
        assert_eq!(follow_size((20, 720), 1.0, (0, 0)), None, "too small to make");
    }

    #[test]
    fn actual_pixels_are_backing_pixels_and_panning_cannot_overscroll() {
        let (r, pan) = viewport((300.0, 220.0), (1920, 1080), Some(2.0), (900.0, -500.0));
        assert_eq!((r.x, r.y, r.w, r.h), (0.0, -320.0, 960.0, 540.0));
        assert_eq!(pan, (330.0, -160.0));
        let (r, _) = viewport((960.0, 720.0), (1920, 1080), None, (0.0, 0.0));
        assert_eq!((r.x, r.y, r.w, r.h), (0.0, 90.0, 960.0, 540.0));
    }
}

/// A new file for a recording of `host`: "Streetlight <host> <date and time>.mkv" in the Videos
/// folder, or the home folder (DESK-15).
pub fn recording_path(host: &str) -> anyhow::Result<std::path::PathBuf> {
    let folder = glib::user_special_dir(glib::UserDirectory::Videos).filter(|d| d.is_dir()).unwrap_or_else(glib::home_dir);
    let when = glib::DateTime::now_local().and_then(|t| t.format("%Y-%m-%d %H.%M.%S")).map_err(|e| anyhow::anyhow!("{e}"))?;
    let host: String = host.chars().map(|c| if c == '/' || c.is_control() { '-' } else { c }).collect();
    Ok(folder.join(format!("Streetlight {host} {when}.mkv")))
}

