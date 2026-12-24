//! WebKitGTK webview UI and its JS ↔ native bridge (same protocol as the iPad app):
//!   JS → native: webkit.messageHandlers.streetlight.postMessage('{"id","cmd","args"}')
//!   native → JS: streetlight.__resolve(id, ok, value) / streetlight.__event(name, data)

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{gdk, glib};
use serde_json::{Value, json};
use streetlight_client_core::{self as core, ChatAction, Client, ClipboardAction, ClipboardContent, ConnectOptions};
use webkit6::prelude::*;

use crate::session::{self, Session};
use crate::settings::{Overrides, Settings};
use crate::view::{FrameMailbox, StreamView};

const INDEX_HTML: &str = include_str!("../../../web/client/index.html");

struct Ui {
    webview: webkit6::WebView,
    view: Rc<StreamView>,
    window: gtk4::ApplicationWindow,
    client: Option<Arc<Client>>,
    session: Option<Session>,
    starting: bool,
    start_generation: u64,
    connect_generation: u64,
    /// The stream was started without input
    view_only: bool,
    /// The room as the page last heard it, and the asks it was shown (DESK-6)
    room: Option<(core::ViewerRoom, core::Players)>,
    control: bool,
    /// The other monitors' windows, for a stream of this computer's monitors (DESK-7)
    spread: Option<crate::monitors::Spread>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

pub fn install(window: &gtk4::ApplicationWindow, view: Rc<StreamView>) {
    let ucm = webkit6::UserContentManager::new();
    ucm.register_script_message_handler("streetlight", None);
    let webview = webkit6::WebView::builder().user_content_manager(&ucm).build();
    webview.set_background_color(&gdk::RGBA::new(0.0, 0.0, 0.0, 0.0));
    webview.set_hexpand(true);
    webview.set_vexpand(true);
    if let Some(s) = WebViewExt::settings(&webview) {
        s.set_enable_developer_extras(std::env::var_os("SL_DEVTOOLS").is_some());
        s.set_enable_back_forward_navigation_gestures(false);
    }
    ucm.connect_script_message_received(Some("streetlight"), |_, value| {
        let raw = value.to_str();
        match serde_json::from_str::<Value>(&raw) {
            Ok(msg) => handle(msg),
            Err(e) => tracing::warn!("bad bridge message: {e}"),
        }
    });
    // Dev hook: run a script once the UI has loaded (used for automated UI tests).
    if let Ok(script) = std::env::var("SL_UI_EVAL") {
        webview.connect_load_changed(move |wv, ev| {
            if ev == webkit6::LoadEvent::Finished {
                wv.evaluate_javascript(&script, None, None, None::<&gtk4::gio::Cancellable>, |_| {});
            }
        });
    }
    crate::menu_pad::spawn(|press| {
        glib::idle_add_once(move || {
            // Only for the window in front: another viewer or a game may be using the controller.
            let Some((window, streaming)) = UI.with(|u| u.borrow().as_ref().map(|u| (u.window.clone(), u.session.is_some()))) else { return };
            if !window.is_active() { return; }
            match press {
                crate::menu_pad::Press::Leave if streaming => end_stream(Some("returned to menu".into())),
                crate::menu_pad::Press::Key(key) if !streaming => event("pad", json!(key)),
                _ => {}
            }
        });
    });
    webview.load_html(INDEX_HTML, Some("streetlight://app/"));
    view.root.add_overlay(&webview);
    // Over the stream while the PC is locked (DESK-13)
    let lock = gtk4::Label::builder().halign(gtk4::Align::Center).valign(gtk4::Align::Start).margin_top(24).wrap(true)
        .css_classes(["osd", "toolbar"]).can_target(false).visible(false).build();
    view.root.add_overlay(&lock);

    let v2 = view.clone();
    *view.on_escape.borrow_mut() = Some(Box::new(move || {
        let _ = &v2;
        end_stream(Some("returned to menu".into()));
    }));
    *view.on_panel.borrow_mut() = Some(Box::new(open_panel));
    // Files dropped on the stream go to the host (DESK-4).
    let drop = gtk4::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
    drop.connect_drop(|_, value, _, _| {
        let Ok(files) = value.get::<gdk::FileList>() else { return false };
        let paths: Vec<_> = files.files().iter().filter_map(|file| file.path()).collect();
        let Some(path) = paths.first().cloned() else { return false };
        let Ok((client, epoch)) = streaming_client() else { return false };
        if !client.permissions().is_some_and(|p| p.view && p.file_receive) || !client.supports_file_transfer() { return false; }
        open_panel();
        let result = crate::files::send(path, client, epoch);
        let note = match result {
            Err(message) => json!({ "state": "failed", "message": message }),
            Ok(()) if paths.len() > 1 => json!({ "state": "note", "message": format!("Sending the first of {} items: drop one at a time.", paths.len()) }),
            Ok(()) => return true,
        };
        file_event(note);
        true
    });
    view.root.add_controller(drop);
    UI.with(|u| *u.borrow_mut() = Some(Ui { webview, view, window: window.clone(), client: None, session: None, starting: false, start_generation: 0, connect_generation: 0,
        view_only: false, room: None, control: false, spread: None }));

    window.connect_close_request(|_| {
        end_stream(None);
        if let Some(c) = client() { c.stop(); }
        glib::Propagation::Proceed
    });

    // Watch for the host ending the stream / dropping the connection.
    glib::timeout_add_local(Duration::from_millis(500), move || {
        let reason = UI.with(|u| {
            let u = u.borrow();
            let u = u.as_ref()?;
            u.session.as_ref()?;
            u.client.as_ref()?.stopped_reason()
        });
        if let Some(r) = reason {
            end_stream(Some(r));
        }
        follow_room();
        let message = UI.with(|u| u.borrow().as_ref().filter(|u| u.session.is_some()).and_then(|u| u.client.as_ref()?.pc_lock().message()));
        lock.set_visible(message.is_some());
        lock.set_label(message.unwrap_or_default());
        glib::ControlFlow::Continue
    });
}

/// Tells the page who is in the stream as that changes, opens the panel when someone asks the
/// viewer in control, and lets this viewer type only while it has control (DESK-6).
fn follow_room() {
    let changed = UI.with(|u| {
        let mut u = u.borrow_mut();
        let u = u.as_mut()?;
        u.session.as_ref()?;
        let client = u.client.clone()?;
        u.view.set_stream_size(client.stream_size());
        let control = client.permissions().is_some_and(|p| p.control);
        if control != u.control {
            u.control = control;
            let on = control && !u.view_only && crate::INPUT_ENABLED.load(std::sync::atomic::Ordering::Relaxed);
            u.view.set_input_enabled(on);
            if let Some(spread) = &u.spread { spread.set_input_enabled(on); }
        }
        let room = (client.viewers()?, client.players().unwrap_or_default());
        if u.room.as_ref() == Some(&room) { return None; }
        let asks = |(room, players): &(core::ViewerRoom, core::Players)|
            room.asking.iter().map(|a| a.id).chain(players.asking.iter().copied()).collect::<Vec<_>>();
        let seen = u.room.as_ref().map(asks).unwrap_or_default();
        let asked = room.0.in_control() && asks(&room).iter().any(|id| !seen.contains(id));
        u.room = Some(room);
        Some((asked, client))
    });
    let Some((asked, client)) = changed else { return };
    if asked && !UI.with(|u| u.borrow().as_ref().is_some_and(|u| u.webview.is_visible())) { open_panel(); }
    event("viewers", room_json(&client));
}

fn room_json(client: &Client) -> Value {
    json!({ "room": client.room_json(), "permissions": client.permissions() })
}

/// Release transport runtimes before Rust destroys the main thread's Tokio TLS.
pub fn shutdown() {
    if UI.with(|u| u.borrow().is_some()) {
        end_stream(None);
        UI.with(|u| { u.borrow_mut().take(); });
    }
}

fn js(script: String) {
    UI.with(|u| {
        if let Some(u) = u.borrow().as_ref() {
            u.webview.evaluate_javascript(&script, None, None, None::<&gtk4::gio::Cancellable>, |_| {});
        }
    });
}

fn resolve(id: u64, r: Result<Value, String>) {
    let (ok, v) = match r {
        Ok(v) => (true, v),
        Err(e) => (false, Value::String(e)),
    };
    js(format!("window.streetlight.__resolve({id}, {ok}, {v})"));
}

/// A file transfer's progress, for the panel.
pub(crate) fn file_event(data: Value) {
    event("fileProgress", data);
}

fn event(name: &str, data: Value) {
    js(format!("window.streetlight.__event({}, {data})", Value::String(name.into())));
}

/// Run `f` on a worker thread and resolve the JS promise on the main thread.
fn background(id: u64, f: impl FnOnce() -> Result<Value, String> + Send + 'static) {
    std::thread::spawn(move || {
        let r = f();
        glib::idle_add_once(move || resolve(id, r));
    });
}

fn client() -> Option<Arc<Client>> {
    UI.with(|u| u.borrow().as_ref().and_then(|u| u.client.clone()))
}

/// The client and epoch of the stream on screen. A clipboard or chat request is bound to the
/// epoch it was made in, so it fails rather than reach another desktop session.
fn streaming_client() -> Result<(Arc<Client>, u64), String> {
    UI.with(|u| {
        let u = u.borrow();
        let u = u.as_ref().filter(|u| u.session.is_some()).ok_or("no stream is running")?;
        let client = u.client.clone().ok_or("not connected")?;
        let epoch = client.session_epoch();
        Ok((client, epoch))
    })
}

/// What the panel can offer, from the host's extensions and this device's grant.
fn panel_features(client: &Client) -> Value {
    let p = client.permissions().filter(|p| p.view);
    let clipboard = client.supports_text_clipboard();
    json!({
        "clipboard_read": clipboard && p.is_some_and(|p| p.clipboard_read),
        "clipboard_write": clipboard && p.is_some_and(|p| p.clipboard_write),
        // Formatted text and pictures too
        "rich": client.supports_rich_clipboard(),
        "chat": client.supports_chat() && p.is_some_and(|p| p.chat),
        // Files each way (DESK-4): the host receives what this device sends.
        "files_send": client.supports_file_transfer() && p.is_some_and(|p| p.file_receive),
        "files_receive": client.supports_file_transfer() && p.is_some_and(|p| p.file_send),
        "file": crate::files::status(),
        // Who else watches, and who asks (DESK-6)
        "viewers": client.viewers().map(|_| room_json(client)),
        // Saving the stream, and whether the host is told (DESK-15)
        "recording": client.recording().is_some(),
        "recording_notice": client.supports_recording_notice(),
        // This computer's microphone on the PC (GAME-10)
        "microphone": client.supports_microphone().then(|| client.microphone()),
    })
}

/// Show the clipboard and chat panel over the stream. The stream keeps playing behind it.
fn open_panel() {
    let features = UI.with(|u| {
        let u = u.borrow();
        let u = u.as_ref().filter(|u| u.session.is_some())?;
        let features = panel_features(u.client.as_ref()?);
        u.view.set_panel_open(true);
        u.webview.set_visible(true);
        u.webview.grab_focus();
        Some(features)
    });
    if let Some(features) = features { event("streamPanel", features); }
}

fn close_panel() {
    UI.with(|u| {
        let u = u.borrow();
        let Some(u) = u.as_ref().filter(|u| u.session.is_some()) else { return };
        u.webview.set_visible(false);
        u.view.set_panel_open(false);
    });
}

fn handle(msg: Value) {
    let id = msg["id"].as_u64().unwrap_or(0);
    let args = msg["args"].clone();
    let cmd = msg["cmd"].as_str().unwrap_or("").to_string();
    let err = |e: anyhow::Error| format!("{e:#}");
    match cmd.as_str() {
        "discover" => background(id, || Ok(json!(core::discovery::browse(Duration::from_millis(1500))))),
        "desktopFeatures" => resolve(id, Ok(json!(true))),
        "knownHosts" => resolve(id, Ok(json!(core::store::KnownHosts::load(&crate::data_dir()).hosts))),
        "editHost" => {
            let dir = crate::data_dir();
            let mut k = core::store::KnownHosts::load(&dir);
            if k.edit(args["fingerprint"].as_str().unwrap_or_default(), args["name"].as_str().unwrap_or_default(), args["address"].as_str().unwrap_or_default()) {
                resolve(id, k.save(&dir).map(|_| Value::Null).map_err(|e| e.to_string()));
            } else { resolve(id, Err("invalid saved name or address".into())); }
        }
        // Turn a sleeping computer on (REACH-1)
        "wakeHost" => {
            let fingerprint = args["fingerprint"].as_str().unwrap_or_default().to_owned();
            background(id, move || core::wake::wake(&crate::data_dir(), &fingerprint, &crate::hostname()).map_err(err).map(|sent| json!({
                "through": match sent { core::wake::Sent::Here => None, core::wake::Sent::Through(other) => Some(other) } })));
        }
        // What the network to a saved computer takes (REACH-4)
        "testNetwork" => {
            let fingerprint = args["fingerprint"].as_str().unwrap_or_default().to_owned();
            background(id, move || core::network_test::test_saved(&crate::data_dir(), &fingerprint, &crate::hostname()).map_err(err).map(|test| json!(test)));
        }
        "forgetHost" => {
            let mut k = core::store::KnownHosts::load(&crate::data_dir());
            k.remove(args["fingerprint"].as_str().unwrap_or(""));
            let _ = core::games::Games::forget(&crate::data_dir(), args["fingerprint"].as_str().unwrap_or(""));
            resolve(id, k.save(&crate::data_dir()).map(|_| Value::Null).map_err(|e| e.to_string()));
        }
        // This viewer's settings for one game (GAME-12); `settings` replaces them first, when given
        "gameSettings" => {
            let Some(client) = client() else { return resolve(id, Err("not connected".into())) };
            let app = args["app"].as_str().unwrap_or_default();
            let saved = if args["settings"].is_null() { Ok(()) } else {
                serde_json::from_value(args["settings"].clone()).map_err(anyhow::Error::from).and_then(|p| client.set_game_profile(app, p))
            };
            resolve(id, saved.map(|()| json!(client.game_profile(app))).map_err(err));
        }
        "connect" => {
            let host = args["host"].as_str().unwrap_or("").to_string();
            let expected = args["expected"].as_str().map(str::to_owned);
            let generation = UI.with(|u| { let mut u = u.borrow_mut(); let u = u.as_mut().unwrap(); u.connect_generation += 1; u.connect_generation });
            std::thread::spawn(move || {
                let r = Client::connect_pinned(ConnectOptions { host, client_name: crate::hostname(), data_dir: crate::data_dir(), caps: crate::caps() }, expected.as_deref());
                glib::idle_add_once(move || {
                    if !UI.with(|u| u.borrow().as_ref().is_some_and(|u| u.connect_generation == generation)) {
                        if let Ok((c, _)) = r { c.disconnect(); }
                        return resolve(id, Err("connection cancelled".into()));
                    }
                    match r {
                        Ok((c, w)) => {
                            UI.with(|u| u.borrow_mut().as_mut().unwrap().client = Some(Arc::new(c)));
                            resolve(id, Ok(json!({ "host_name": w.host_name, "paired": w.paired, "host_fingerprint": w.host_fingerprint, "capabilities": w.capabilities })));
                        }
                        Err(e) => resolve(id, Err(err(e))),
                    }
                });
            });
        }
        // A host's link pairs without a PIN (TRUST-2); the page then connects to what comes back.
        "acceptInvitation" => {
            let link = args["link"].as_str().unwrap_or_default().to_owned();
            background(id, move || Client::accept_invitation(&link, &crate::hostname(), crate::data_dir())
                .map(|(address, fingerprint)| json!({ "address": address, "fingerprint": fingerprint })).map_err(err));
        }
        "disconnect" => {
            end_stream(None);
            UI.with(|u| {
                let mut u = u.borrow_mut(); let u = u.as_mut().unwrap(); u.connect_generation += 1;
                if let Some(c) = u.client.take() { c.disconnect(); }
            });
            resolve(id, Ok(Value::Null));
        }
        "pair" => {
            let Some(c) = client() else { return resolve(id, Err("not connected".into())) };
            let pin = core::random_pin();
            event("pairPin", json!({ "pin": pin }));
            background(id, move || c.pair(&pin).map(|ok| json!({ "ok": ok })).map_err(err));
        }
        "apps" => {
            let Some(c) = client() else { return resolve(id, Err("not connected".into())) };
            background(id, move || c.apps().map(|a| json!(a.iter().map(|a| json!({"id": a.id, "name": a.name})).collect::<Vec<_>>())).map_err(err));
        }
        // The game the host is running for viewers (null for none); {quit: id} quits it first.
        "appSession" => {
            let Some(c) = client() else { return resolve(id, Err("not connected".into())) };
            let quit = args.get("quit").and_then(Value::as_str).map(str::to_owned);
            background(id, move || {
                let session = match quit { Some(app) => c.quit_app(&app), None => c.app_session() };
                session.map(|session| json!(session)).map_err(err)
            });
        }
        // An app's picture from the host, as a data URL, or null when it has none.
        "appArtwork" => {
            let Some(c) = client() else { return resolve(id, Err("not connected".into())) };
            let Some(app) = args.get("id").and_then(Value::as_str).map(str::to_owned) else {
                return resolve(id, Err("missing app id".into()));
            };
            background(id, move || c.app_artwork(&app).map_err(err).map(|image| match image {
                Some(image) => {
                    use base64::Engine as _;
                    let kind = if image.starts_with(b"\x89PNG") { "png" } else { "jpeg" };
                    json!(format!("data:image/{kind};base64,{}", base64::engine::general_purpose::STANDARD.encode(image)))
                }
                None => Value::Null,
            }));
        }
        // A support file in Downloads (UX-4); returns its path.
        // Another viewer beside this one, for another host (VIEW-6)
        "newWindow" => background(id, move || std::env::current_exe().and_then(|exe| std::process::Command::new(exe).spawn())
            .map(|mut child| { std::thread::spawn(move || child.wait()); json!(null) }).map_err(|e| err(e.into()))),
        "saveSupport" => background(id, || {
            let mut report = core::support::report();
            let settings = Settings::load();
            report["viewer"] = json!({
                "gtk": format!("{}.{}.{}", gtk4::major_version(), gtk4::minor_version(), gtk4::micro_version()),
                "hdr_supported": crate::decode::supports_hdr(), "sharp_supported": crate::decode::supports_full_chroma(),
                "resolution": settings.resolution, "fps": settings.fps, "bitrate_kbps": settings.bitrate_kbps, "codec": settings.codec,
                "hdr": settings.hdr, "fec_percent": settings.fec_percent, "pace_mbps": settings.pace_mbps,
                "virtual_display": settings.virtual_display, "pacing": settings.pacing,
            });
            let folder = glib::user_special_dir(glib::UserDirectory::Downloads).unwrap_or_else(glib::home_dir);
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let path = folder.join(format!("streetlight-viewer-support-{now}.json"));
            std::fs::write(&path, serde_json::to_vec_pretty(&report).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            Ok(json!(path))
        }),
        "getSettings" => {
            let mut settings=json!(Settings::load());settings["hdr_supported"]=json!(crate::decode::supports_hdr());
            // Sharp text needs the host's H.264 4:4:4 too: a host without it streams plain H.264.
            settings["sharp_supported"]=json!(crate::decode::supports_full_chroma() && !crate::drm::has_request_decoder());
            // A monitor of the host's for each of this computer's, in a window on each (DESK-7)
            settings["monitors"]=json!(UI.with(|u| u.borrow().as_ref().map_or(0, |u| gtk4::prelude::WidgetExt::display(&u.window).monitors().n_items())));
            resolve(id,Ok(settings));
        },
        "setSettings" => {
            let r = serde_json::from_value::<Settings>(args).map_err(|e| e.to_string()).and_then(|s| {
                crate::shortcuts::Shortcuts::check(&s.shortcuts)?;
                s.save().map_err(|e| e.to_string())
            });
            resolve(id, r.map(|_| Value::Null));
        }
        "displays" => {
            let Some(client) = client() else { return resolve(id, Err("not connected".into())) };
            std::thread::spawn(move || {
                let result = client.displays().map(|d| json!(d)).map_err(|e| format!("{e:#}"));
                glib::idle_add_once(move || resolve(id, result));
            });
        }
        "start" => {
            let target = if args["target"].is_null() { None } else {
                match serde_json::from_value(args["target"].clone()) {
                    Ok(target) => Some(target),
                    Err(e) => return resolve(id, Err(format!("bad display target: {e}"))),
                }
            };
            start_stream(id, args["app"].as_str().map(String::from), target, args["view_only"].as_bool().unwrap_or(false), false);
        },
        // Ask the viewer in control to let this one watch (DESK-6).
        "watch" => start_stream(id, None, None, true, true),
        "askControl" | "answerViewer" | "giveControl" | "askToPlay" | "letPlay" => {
            let Some(client) = client() else { return resolve(id, Err("not connected".into())) };
            let viewer = args["id"].as_u64().unwrap_or(0);
            let allow = args["allow"].as_bool().unwrap_or(false);
            background(id, move || {
                match cmd.as_str() {
                    "askControl" => client.ask_control().map(drop),
                    "answerViewer" => client.answer_viewer(viewer, allow).map(drop),
                    "askToPlay" => client.ask_to_play().map(drop),
                    "letPlay" => client.let_play(viewer, allow).map(drop),
                    _ => client.give_control(viewer).map(drop),
                }.map_err(err)?;
                Ok(room_json(&client))
            });
        }
        // This computer's microphone on or off (GAME-10)
        "microphone" => {
            let (client, _) = match streaming_client() { Ok(current) => current, Err(e) => return resolve(id, Err(e)) };
            background(id, move || {
                if client.microphone() { crate::microphone::turn_off(&client) } else { crate::microphone::turn_on(&client) }.map_err(err)?;
                Ok(json!({ "microphone": client.microphone() }))
            });
        }
        // Start or stop saving the stream (DESK-15)
        "record" => {
            let Some(view) = UI.with(|u| u.borrow().as_ref().filter(|u| u.session.is_some()).map(|u| u.view.clone())) else {
                return resolve(id, Err("there's no stream to record".into()));
            };
            if view.is_recording() {
                let done = view.stop_recording();
                resolve(id, Ok(json!({ "recording": false, "done": done })));
            } else {
                resolve(id, view.start_recording(None).map(|path| json!({ "recording": true, "path": path })).map_err(err));
            }
        }
        "stop" => {
            end_stream(None);
            resolve(id, Ok(Value::Null));
        }
        "stats" => resolve(id, Ok(client().map(|c| json!(c.stats())).unwrap_or(Value::Null))),
        "closePanel" => { close_panel(); resolve(id, Ok(Value::Null)); }
        "clipboardToLocal" => {
            let (client, epoch) = match streaming_client() { Ok(c) => c, Err(e) => return resolve(id, Err(e)) };
            std::thread::spawn(move || {
                let content = if client.supports_rich_clipboard() {
                    client.clipboard_read_rich(epoch)
                } else {
                    client.clipboard_at(epoch, ClipboardAction::Read).map(|text| text.map(ClipboardContent::Text))
                }.map_err(err);
                glib::idle_add_once(move || resolve(id, content.and_then(|content| {
                    let Some(content) = content else { return Ok(json!({ "copied": false })) };
                    if streaming_client().map(|(_, now)| now) != Ok(epoch) { return Err("the stream ended".into()); }
                    let display = gdk::Display::default().ok_or("no display")?;
                    let kind = crate::clip::kind(&content);
                    crate::clip::set_local(&display.clipboard(), content)?;
                    Ok(json!({ "copied": true, "kind": kind }))
                })));
            });
        }
        "clipboardToHost" => {
            let (client, epoch) = match streaming_client() { Ok(c) => c, Err(e) => return resolve(id, Err(e)) };
            let Some(display) = gdk::Display::default() else { return resolve(id, Err("no display".into())) };
            let clipboard = display.clipboard();
            glib::spawn_future_local(async move {
                if client.supports_rich_clipboard() {
                    let content = match crate::clip::local(&clipboard).await {
                        Ok(content) => content,
                        Err(e) => return resolve(id, Err(e)),
                    };
                    let kind = crate::clip::kind(&content);
                    return background(id, move || client.clipboard_write_rich(epoch, content)
                        .map(|_| json!({ "kind": kind })).map_err(err));
                }
                let text = match clipboard.read_text_future().await {
                    Ok(Some(text)) if !text.is_empty() => text.to_string(),
                    _ => return resolve(id, Err("this computer's clipboard has no text to send".into())),
                };
                background(id, move || client.clipboard_at(epoch, ClipboardAction::Write(text)).map(|_| json!({ "kind": "text" })).map_err(err));
            });
        }
        "fileSend" => {
            let (client, epoch) = match streaming_client() { Ok(c) => c, Err(e) => return resolve(id, Err(e)) };
            let Some(window) = UI.with(|u| u.borrow().as_ref().map(|u| u.window.clone())) else { return };
            let folder = args["folder"].as_bool().unwrap_or(false);
            let dialog = gtk4::FileDialog::builder()
                .title(if folder { "Send a folder to the host" } else { "Send a file to the host" }).modal(true).build();
            glib::spawn_future_local(async move {
                let picked = if folder { dialog.select_folder_future(Some(&window)).await } else { dialog.open_future(Some(&window)).await };
                let Some(path) = picked.ok().and_then(|file| file.path()) else { return resolve(id, Ok(json!({ "chosen": false }))) };
                if streaming_client().map(|(_, now)| now) != Ok(epoch) { return resolve(id, Err("the stream ended".into())); }
                resolve(id, crate::files::send(path, client, epoch).map(|()| json!({ "chosen": true })));
            });
        }
        "fileOffered" => {
            let (client, epoch) = match streaming_client() { Ok(c) => c, Err(e) => return resolve(id, Err(e)) };
            background(id, move || crate::files::offered(&client, epoch));
        }
        "fileReceive" => {
            let (client, epoch) = match streaming_client() { Ok(c) => c, Err(e) => return resolve(id, Err(e)) };
            let Some(window) = UI.with(|u| u.borrow().as_ref().map(|u| u.window.clone())) else { return };
            let dialog = gtk4::FileDialog::builder().title("Save the host's file in").modal(true).build();
            if let Some(downloads) = glib::user_special_dir(glib::UserDirectory::Downloads) {
                dialog.set_initial_folder(Some(&gtk4::gio::File::for_path(downloads)));
            }
            glib::spawn_future_local(async move {
                let Some(path) = dialog.select_folder_future(Some(&window)).await.ok().and_then(|file| file.path())
                else { return resolve(id, Ok(json!({ "chosen": false }))) };
                if streaming_client().map(|(_, now)| now) != Ok(epoch) { return resolve(id, Err("the stream ended".into())); }
                resolve(id, crate::files::receive(path, client, epoch).map(|()| json!({ "chosen": true })));
            });
        }
        // Test hooks, only with SL_UI_EVAL: a script can't use the file dialogs or drop files.
        "fileSendPath" | "fileReceiveTo" if std::env::var_os("SL_UI_EVAL").is_some() => {
            let (client, epoch) = match streaming_client() { Ok(c) => c, Err(e) => return resolve(id, Err(e)) };
            let path = PathBuf::from(args["path"].as_str().unwrap_or_default());
            let result = if cmd == "fileSendPath" { crate::files::send(path, client, epoch) }
                else { crate::files::receive(path, client, epoch) };
            resolve(id, result.map(|()| json!({ "chosen": true })));
        }
        "fileCancel" => {
            crate::files::cancel(streaming_client().ok());
            resolve(id, Ok(Value::Null));
        }
        "chat" => {
            let (client, epoch) = match streaming_client() { Ok(c) => c, Err(e) => return resolve(id, Err(e)) };
            let action = match args["text"].as_str() {
                Some(text) => ChatAction::Post(text.to_owned()),
                None => ChatAction::Since(args["after"].as_u64().unwrap_or(0)),
            };
            background(id, move || client.chat_at(epoch, action).map(|reply| json!(reply)).map_err(err));
        }
        "quit" => {
            let window = UI.with(|u| u.borrow().as_ref().map(|u| u.window.clone()));
            if let Some(window) = window { window.close(); }
        },
        other => resolve(id, Err(format!("unknown command {other}"))),
    }
}

fn start_stream(id: u64, app: Option<String>, target: Option<streetlight_client_core::DisplayTarget>, view_only: bool, watch: bool) {
    let state = UI.with(|u| {
        let mut u = u.borrow_mut();
        let u = u.as_mut().unwrap();
        if u.starting || u.session.is_some() { return None; }
        let client = u.client.clone()?;
        u.starting = true;
        u.start_generation += 1;
        Some((client, u.view.clone(), u.window.clone(), u.start_generation))
    });
    let Some((client, view, window, generation)) = state else { return resolve(id, Err("not connected or stream already starting".into())) };
    let app = if target.is_some() { None } else { app };
    let game = app.as_deref().map(|app| client.game_profile(app)).unwrap_or_default();
    let overrides = Overrides { virtual_display: target.as_ref().map(|_| false), ..Default::default() }.or_game(&game);
    let settings = Settings::load();
    let mut req = client.compatible_request(settings.request(app.clone(), &overrides, crate::native_mode(&window)), &crate::caps());
    // This computer's monitors, each in a window of its own (DESK-7)
    let mut target = target;
    let mut spread = None;
    if settings.resolution == "monitors" && target.is_none() && app.is_none() && !watch && client.supports_display_layout()
        && let Some((layout, monitors)) = crate::monitors::layout(&gtk4::prelude::WidgetExt::display(&window)) {
        match core::layout_request(req.clone(), &layout).and_then(|r| Ok((r, layout.tiles().ok_or_else(|| anyhow::anyhow!("no tiles"))?))) {
            Ok((matched, tiles)) => {
                tracing::info!(monitors = monitors.len(), width = matched.display.width, height = matched.display.height, "a host monitor for each of this computer's");
                req = matched;
                target = Some(core::DisplayTarget::Match(layout));
                spread = Some((monitors, tiles));
            }
            Err(e) => {
                UI.with(|u| if let Some(u) = u.borrow_mut().as_mut() { u.starting = false; });
                return resolve(id, Err(format!("{e:#}")));
            }
        }
    }
    client.set_privacy_screen(settings.privacy.mode());
    client.set_pacing(settings.pacing);
    view.set_follow_size(spread.is_none() && !watch && app.is_none() && settings.follows_window(&overrides));
    // A watcher's controllers go through when it's let in to play; the core lets nothing else.
    client.set_local_input_enabled((!view_only || watch) && crate::INPUT_ENABLED.load(std::sync::atomic::Ordering::Relaxed));
    let mailbox = FrameMailbox::new();
    let views: crate::monitors::Views = Rc::new(RefCell::new(vec![view.clone()]));
    StreamView::tick(&views, &mailbox);
    let (v, mb) = (views.clone(), mailbox.clone());
    let expected = client.clone();
    let relative = !matches!(target, Some(core::DisplayTarget::All));
    let done = move |result: anyhow::Result<Session>| {
        let current = UI.with(|u| {
            let mut u = u.borrow_mut();
            let Some(u) = u.as_mut() else { return false };
            u.starting = false;
            u.start_generation == generation && u.client.as_ref().is_some_and(|c| Arc::ptr_eq(c, &expected))
        });
        if !current { drop(result); return resolve(id, Err("stream start cancelled".into())); }
        match result {
            Ok(sess) => {
                let color = UI.with(|u| u.borrow().as_ref().unwrap().view.set_stream_color(sess.info.color));
                if let Err(e) = color { drop(sess); return resolve(id, Err(format!("{e:#}"))); }
                let resumer = expected.clone();
                let control = expected.permissions().is_none_or(|p| p.control);
                let permitted = !view_only && control;
                let info = json!({ "width": sess.info.width, "height": sess.info.height, "fps": sess.info.fps, "codec": format!("{:?}", sess.info.codec),
                    "permissions": expected.permissions(), "view_only": !permitted });
                UI.with(|u| {
                    let mut u = u.borrow_mut();
                    let u = u.as_mut().unwrap();
                    u.view.allow_relative_pointer(relative);
                    u.view.set_input_enabled(permitted && crate::INPUT_ENABLED.load(std::sync::atomic::Ordering::Relaxed));
                    u.view.attach(Some(expected.clone()), (sess.info.width, sess.info.height));
                    if let Some((monitors, tiles)) = &spread {
                        u.spread = Some(crate::monitors::spread(crate::monitors::Setup {
                            window: u.window.upcast_ref(), view: &u.view, views: &views, monitors, tiles, client: &expected,
                            size: (sess.info.width, sess.info.height), color: sess.info.color,
                            input: permitted && crate::INPUT_ENABLED.load(std::sync::atomic::Ordering::Relaxed),
                        }));
                    }
                    u.webview.set_visible(false);
                    u.session = Some(sess);
                    (u.view_only, u.room, u.control) = (view_only && !watch, None, control);
                });
                // Others can ask this viewer to watch only while it follows the room.
                if resumer.supports_viewers() && !watch {
                    let follower = resumer.clone();
                    std::thread::spawn(move || { let _ = follower.follow_viewers(); });
                }
                // A transfer the last stream's dropout paused goes on (DESK-4).
                let epoch = resumer.session_epoch();
                crate::files::resume(resumer, epoch);
                resolve(id, Ok(info));
            }
            Err(e) => resolve(id, Err(format!("{e:#}"))),
        }
    };
    if watch { session::watch_async(client, req, mailbox, move || StreamView::present_all(&v.borrow(), &mb), done); }
    else { session::start_async(client, req, target, mailbox, move || StreamView::present_all(&v.borrow(), &mb), done); }
}

fn end_stream(reason: Option<String>) {
    let (had, can_reconnect) = UI.with(|u| {
        let mut u = u.borrow_mut();
        let u = u.as_mut().unwrap();
        let can_reconnect = reason.is_some() && u.client.as_ref().is_some_and(|c| c.reconnectable());
        u.start_generation += 1;
        if u.starting { if let Some(c) = &u.client { c.request_stop(); } }
        let had = u.session.is_some();
        if had {
            u.spread.take();
            u.view.attach(None, (0, 0));
            u.session.take();
            u.webview.set_visible(true);
            u.webview.grab_focus();
        }
        (had, can_reconnect)
    });
    if had {
        event("streamEnded", json!({ "reason": reason, "reconnectable": can_reconnect }));
    }
}
