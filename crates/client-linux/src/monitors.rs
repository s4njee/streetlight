//! A stream of this computer's own monitors (DESK-7): the host makes a monitor for each, in the
//! same places and sizes, and sends them as one frame. Each monitor's part of it goes to a window
//! of its own, full screen on that monitor.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gtk4::prelude::*;
use gtk4::{gdk, glib};
use streetlight_client_core::{Client, ColorSpace, DisplayLayout, Tile, VirtualMonitor};

use crate::view::StreamView;

/// This computer's monitors as a layout for the host to match, left to right, and the GDK
/// monitors in the same order. None for one monitor: a single window does that.
pub fn layout(display: &gdk::Display) -> Option<(DisplayLayout, Vec<gdk::Monitor>)> {
    let list = display.monitors();
    let mut monitors: Vec<gdk::Monitor> = (0..list.n_items()).filter_map(|i| list.item(i)?.downcast().ok()).collect();
    if monitors.len() < 2 { return None; }
    monitors.sort_by_key(|m| { let g = m.geometry(); (g.x(), g.y()) });
    let layout = DisplayLayout { monitors: monitors.iter().map(|m| monitor(m.geometry(), m.scale())).collect() };
    Some((layout, monitors))
}

/// A monitor of `logical` size and place at `scale`, as the host would make it.
fn monitor(logical: gdk::Rectangle, scale: f64) -> VirtualMonitor {
    let scale_120 = (scale * 120.0).round().clamp(60.0, 480.0) as u16;
    let pixels = |points: i32| (f64::from(points) * f64::from(scale_120) / 120.0).round() as u32;
    VirtualMonitor { x: logical.x(), y: logical.y(), pixel_width: pixels(logical.width()), pixel_height: pixels(logical.height()), scale_120 }
}

/// The windows of a stream of several monitors beyond the first, which is the main window's.
/// Dropping it closes them.
pub struct Spread {
    windows: Vec<(gtk4::ApplicationWindow, Rc<StreamView>)>,
    /// What the main window was before it went full screen on the first monitor
    main: Option<(gtk4::Window, bool)>,
    main_view: Rc<StreamView>,
}

/// What the stream's windows share: the main view first.
pub type Views = Rc<RefCell<Vec<Rc<StreamView>>>>;

pub struct Setup<'a> {
    pub window: &'a gtk4::Window,
    pub view: &'a Rc<StreamView>,
    pub views: &'a Views,
    pub monitors: &'a [gdk::Monitor],
    pub tiles: &'a [Tile],
    pub client: &'a Arc<Client>,
    pub size: (u32, u32),
    pub color: ColorSpace,
    pub input: bool,
}

/// Puts the main view on the first monitor's tile, full screen there, and opens a window on each
/// other monitor with its tile. Leaving the stream from any of them leaves it from the main one.
pub fn spread(s: Setup<'_>) -> Spread {
    let main = Some((s.window.clone(), s.window.is_fullscreen()));
    s.view.set_tile(s.tiles.first().copied());
    if let Some(first) = s.monitors.first() { s.window.fullscreen_on_monitor(first); }
    let mut windows = Vec::new();
    for (monitor, &tile) in s.monitors.iter().zip(s.tiles).skip(1) {
        let mut builder = gtk4::ApplicationWindow::builder().title(format!("Streetlight · {}", monitor.connector().unwrap_or_default()));
        if let Some(app) = s.window.application() { builder = builder.application(&app); }
        let window = builder.build();
        let view = StreamView::new();
        window.set_child(Some(&view.root));
        view.observe_window(window.upcast_ref());
        view.set_tile(Some(tile));
        view.set_input_enabled(s.input);
        if let Err(e) = view.set_stream_color(s.color) { tracing::warn!("{e:#}"); }
        let main = Rc::downgrade(s.view);
        *view.on_escape.borrow_mut() = Some(Box::new(move || {
            if let Some(main) = main.upgrade() && let Some(leave) = main.on_escape.borrow().as_ref() { leave(); }
        }));
        let main = Rc::downgrade(s.view);
        *view.on_panel.borrow_mut() = Some(Box::new(move || {
            if let Some(main) = main.upgrade() && let Some(open) = main.on_panel.borrow().as_ref() { open(); }
        }));
        let main = Rc::downgrade(s.view);
        window.connect_close_request(move |_| {
            if let Some(main) = main.upgrade() && main.streaming() && let Some(leave) = main.on_escape.borrow().as_ref() { leave(); }
            glib::Propagation::Proceed
        });
        view.attach(Some(s.client.clone()), s.size);
        window.fullscreen_on_monitor(monitor);
        window.present();
        tracing::info!(monitor = monitor.connector().as_deref().unwrap_or("?"), ?tile, "a window for the host's monitor");
        s.views.borrow_mut().push(view.clone());
        windows.push((window, view));
    }
    Spread { windows, main, main_view: s.view.clone() }
}

impl Spread {
    /// Keyboard and mouse in the other monitors' windows, as in the main one.
    #[cfg_attr(not(feature = "webview"), allow(dead_code))]
    pub fn set_input_enabled(&self, on: bool) {
        for (_, view) in &self.windows { view.set_input_enabled(on); }
    }
}

impl Drop for Spread {
    fn drop(&mut self) {
        for (window, view) in self.windows.drain(..) {
            view.attach(None, (0, 0));
            window.destroy();
        }
        self.main_view.set_tile(None);
        if let Some((window, fullscreen)) = self.main.take() && !fullscreen { window.unfullscreen(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_monitor_keeps_its_place_and_native_pixels() {
        let m = monitor(gdk::Rectangle::new(1920, -200, 1536, 864), 1.25);
        assert_eq!(m, VirtualMonitor { x: 1920, y: -200, pixel_width: 1920, pixel_height: 1080, scale_120: 150 });
        assert_eq!(m.logical_rect().map(|r| (r.width, r.height)), Some((1536, 864)));
    }
}
