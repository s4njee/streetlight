//! Host web UI + JSON API, bound to loopback only (the person at the host PC
//! approves pairings and edits settings here).

use anyhow::{Context, bail};
use axum::extract::Request;
use axum::http::Method;
use axum::middleware::{self, Next};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use rust_embed::Embed;
use serde::Deserialize;
use serde_json::json;
use streetlight_proto::pair;

use crate::config::Settings;
use crate::files;
use crate::server::AppState;
use streetlight_host_core::control::Approval;

#[derive(Embed)]
#[folder = "../../web/host/"]
struct Assets;

pub async fn run(state: Arc<AppState>, port: u16) -> anyhow::Result<()> {
    // Bind before publishing a new token: a second host must not invalidate the first.
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    let token = new_token();
    write_token(&token_path()?, &token)?;
    let app = router_at(state, token, port);
    tracing::info!("web UI on http://127.0.0.1:{port}/");
    axum::serve(listener, app).await?;
    Ok(())
}

pub fn new_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn token_path() -> anyhow::Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os("XDG_RUNTIME_DIR")
            .context("XDG_RUNTIME_DIR is required for the host API token")?,
    )
    .join("streetlight/token"))
}

/// Publish atomically without following a token symlink. The containing directory
/// must belong to this user and be private, including when it already exists.
pub fn write_token(path: &FsPath, token: &str) -> anyhow::Result<()> {
    use std::io::Write;
    let dir = path.parent().context("token directory")?;
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    check_private(dir, true)?;
    let tmp = dir.join(format!(".token-{}", new_token()));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(token.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.context("publish API token")
}

fn check_private(path: &FsPath, directory: bool) -> anyhow::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o777 != if directory { 0o700 } else { 0o600 }
        || if directory {
            !meta.is_dir()
        } else {
            !meta.is_file()
        }
    {
        bail!(
            "{} must be owned by this user with mode {}",
            path.display(),
            if directory { "0700" } else { "0600" }
        );
    }
    Ok(())
}

#[derive(Clone)]
struct LocalApi {
    token: Arc<String>,
    authorities: [String; 3],
}

async fn guard(State(api): State<LocalApi>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let single = |name: &str| {
        let mut values = headers.get_all(name).iter();
        let first = values.next().and_then(|v| v.to_str().ok());
        if values.next().is_some() { None } else { first }
    };
    let host_ok = single("host").is_some_and(|h| api.authorities.iter().any(|allowed| allowed == h));
    let origin_ok = !headers.contains_key("origin")
        || single("origin").is_some_and(|o| api.authorities.iter().any(|h| o == format!("http://{h}")));
    let mutation = request.method() != Method::GET;
    let token_ok = single("x-streetlight-token").is_some_and(|t| t == api.token.as_str());
    if !host_ok || (mutation && (!origin_ok || !token_ok)) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
        .headers_mut()
        .insert(header::X_FRAME_OPTIONS, "DENY".parse().unwrap());
    response
        .headers_mut()
        .insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    response
}

/// The fixed Host allowlist remains in force when tests serve this on an ephemeral port.
pub fn router(state: Arc<AppState>, token: String) -> Router {
    router_at(state, token, streetlight_proto::control::WEB_PORT)
}

/// The socket is still loopback-only, including when a lab uses another port.
pub fn router_at(state: Arc<AppState>, token: String, port: u16) -> Router {
    let token = Arc::new(token);
    let api = LocalApi { token: token.clone(), authorities: [format!("127.0.0.1:{port}"), format!("localhost:{port}"), format!("[::1]:{port}")] };
    Router::new()
        .route("/api/status", get(status))
        .route("/api/pair", post(submit_pin))
        .route("/api/chat", post(chat))
        .route("/api/files", post(local_file_dialog))
        .route("/api/files/terminal", post(local_file_terminal))
        .route("/api/clients/{fp}", delete(unpair).put(update_policy))
        .route("/api/sharing", post(set_sharing))
        .route("/api/viewer/disconnect", post(disconnect_viewer))
        .route("/api/settings", get(get_settings).put(put_settings))
        .fallback(get(static_file).with_state(token.clone()))
        .with_state(state)
        .layer(middleware::from_fn_with_state(api, guard))
}

async fn static_file(State(token): State<Arc<String>>, uri: axum::http::Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    match Assets::get(path) {
        Some(f) if path == "index.html" => (
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            String::from_utf8_lossy(&f.data).replace("__STREETLIGHT_TOKEN__", &token),
        )
            .into_response(),
        Some(f) => (
            [(
                header::CONTENT_TYPE,
                mime_guess::from_path(path)
                    .first_or_octet_stream()
                    .to_string(),
            )],
            f.data,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn status(State(s): State<Arc<AppState>>) -> Json<serde_json::Value> {
    let pending = s
        .pairing
        .pending()
        .map(|p| json!({ "client_name": p.client_name, "fingerprint": p.fingerprint, "owner": p.owner }));
    Json(json!({
        "host_name": s.settings.lock().unwrap().host_name,
        "host_fingerprint": pair::fingerprint_hex(&s.identity.fingerprint()),
        "version": env!("CARGO_PKG_VERSION"),
        "status": *s.status.lock().unwrap(),
        "pending": pending,
        "clients": s.trust.lock().unwrap().clients,
        "clipboard_available": s.clipboard_available(),
        "files_available": true,
        "sharing": s.sharing.load(std::sync::atomic::Ordering::Acquire),
    }))
}

#[derive(Deserialize)]
struct PinBody {
    pin: Option<String>,
    owner: Option<u64>,
    remember: Option<bool>,
    guest_chat: Option<bool>,
    /// The device may use the keyboard and mouse (TRUST-1). Absent: only see and hear.
    control: Option<bool>,
    /// Forget the device after so many seconds (TRUST-4)
    keep_secs: Option<u64>,
}

impl PinBody {
    /// None without a PIN: a refusal.
    fn approval(self) -> Option<Approval> {
        Some(Approval { pin: self.pin?, remember: self.remember.unwrap_or(true), guest_chat: self.guest_chat.unwrap_or(false),
            control: self.control, keep_secs: self.keep_secs })
    }
}

/// What `streetlight-host pair` gives the device.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PairAccess { pub control: bool, pub keep_secs: Option<u64> }

impl PairAccess {
    pub fn from_args(args: &[String]) -> Option<Self> {
        let mut access = Self::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--control" => access.control = true,
                "--for" => access.keep_secs = Some(duration_secs(args.next()?)?),
                _ => return None,
            }
        }
        Some(access)
    }
}

/// `30m`, `8h` or `7d`, in seconds.
fn duration_secs(text: &str) -> Option<u64> {
    let unit = match text.chars().last()? { 'm' => 60, 'h' => 3600, 'd' => 86_400, _ => return None };
    text[..text.len() - 1].parse::<u64>().ok()?.checked_mul(unit).filter(|&secs| secs > 0)
}

async fn submit_pin(
    State(s): State<Arc<AppState>>,
    Json(b): Json<PinBody>,
) -> Json<serde_json::Value> {
    let (ok, owner) = (b.pin.is_some() || b.owner.is_some(), b.owner);
    Json(json!({ "ok": ok && s.pairing.answer(owner, b.approval()) }))
}

async fn chat(State(s): State<Arc<AppState>>, Json(request): Json<streetlight_host_core::chat::LocalRequest>)
    -> Json<streetlight_proto::control::ChatReply> {
    Json(tokio::task::spawn_blocking(move || s.host_chat(request)).await
        .unwrap_or(streetlight_proto::control::ChatReply::Denied))
}

fn file_response(result: files::Result) -> Json<serde_json::Value> {
    Json(match result {
        Ok(snapshot) => json!({"status": snapshot}),
        Err(error) => json!({"error": error}),
    })
}

async fn local_file_dialog(State(state): State<Arc<AppState>>, Json(request): Json<files::DialogRequest>) -> Json<serde_json::Value> {
    file_response(files::dialog(state, request).await)
}

async fn local_file_terminal(State(state): State<Arc<AppState>>, headers: axum::http::HeaderMap,
                             Json(request): Json<files::CliRequest>) -> Response {
    // Browser requests must use the chooser endpoint. Do not accept submitted
    // filesystem paths from the browser, even with a valid management token.
    if headers.contains_key(header::ORIGIN) || headers.contains_key("sec-fetch-site") {
        return StatusCode::FORBIDDEN.into_response();
    }
    file_response(files::cli(state, request).await).into_response()
}

async fn unpair(State(s): State<Arc<AppState>>, Path(fp): Path<String>) -> StatusCode {
    match s.set_device(&fp, None) {
        Ok(_) => StatusCode::NO_CONTENT,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn update_policy(State(s): State<Arc<AppState>>, Path(fp): Path<String>,
    Json(policy): Json<streetlight_proto::control::Permissions>) -> StatusCode {
    match s.set_device(&fp, Some(policy)) {
        Ok(true) => StatusCode::NO_CONTENT,
        Ok(false) => StatusCode::NOT_FOUND,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

#[derive(Deserialize)]
struct Sharing { enabled: bool }

async fn set_sharing(State(s): State<Arc<AppState>>, Json(sharing): Json<Sharing>) -> StatusCode {
    match tokio::task::spawn_blocking(move || s.set_sharing(sharing.enabled)).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn disconnect_viewer(State(s): State<Arc<AppState>>) -> StatusCode {
    s.disconnect_viewer();
    StatusCode::NO_CONTENT
}

async fn get_settings(State(s): State<Arc<AppState>>) -> Json<Settings> {
    Json(s.settings.lock().unwrap().clone())
}

#[derive(Deserialize)]
struct SettingsUpdate {
    #[serde(flatten)]
    settings: Settings,
    #[serde(default)]
    confirm: bool,
}

async fn put_settings(
    State(s): State<Arc<AppState>>,
    Json(update): Json<SettingsUpdate>,
) -> StatusCode {
    let mut current = s.settings.lock().unwrap();
    let commands = app_commands;
    let changed = commands(&current) != commands(&update.settings);
    if changed && !update.confirm {
        return StatusCode::CONFLICT;
    }
    match update.settings.save() {
        Ok(()) => {
            if changed {
                tracing::warn!(old = ?commands(&current), new = ?commands(&update.settings), "app command configuration changed via web API");
            }
            *current = update.settings;
            StatusCode::NO_CONTENT
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

type Launch = (Option<String>, crate::config::Compositor, Vec<String>);

/// What each app id runs. Ordering within duplicate IDs counts: launch selects the first
/// matching app, so moving or removing a commandless shadow entry can change what runs. Where
/// it runs counts too: gamescope wraps the command in another program.
fn app_commands(settings: &Settings) -> std::collections::BTreeMap<String, Vec<Launch>> {
    let mut by_id = std::collections::BTreeMap::<String, Vec<Launch>>::new();
    for app in &settings.apps {
        by_id.entry(app.id.clone()).or_default().push((app.command.clone(), app.compositor, app.gamescope_args.clone()));
    }
    by_id.retain(|_, commands| commands.iter().any(|c| c.0.is_some()));
    by_id
}

/// `streetlight-host pair 1234` — submit a PIN to a running host without a browser.
pub fn submit_pin_cli(pin: &str, access: &PairAccess, port: u16) -> anyhow::Result<bool> {
    let body = json!({ "pin": pin, "control": access.control, "keep_secs": access.keep_secs });
    Ok(local_post(port, "/api/pair", body)?["ok"].as_bool().unwrap_or(false))
}

pub fn files_cli(args: &[String], port: u16) -> anyhow::Result<()> {
    use files::CliRequest;
    let status = |request| local_post(port, "/api/files/terminal", serde_json::to_value(request)?);
    let initial = status(CliRequest::Status)?;
    if args == ["status"] {
        println!("{}", serde_json::to_string_pretty(&initial["status"])?);
        return Ok(());
    }
    let room = initial["status"]["room"].as_str().context("no active file session")?.to_string();
    let absolute = |path: &str| -> anyhow::Result<PathBuf> { Ok(std::env::current_dir()?.join(path)) };
    let request = match args {
        [action, path] if action == "offer" => CliRequest::Offer { room, path: absolute(path)? },
        [action, id, directory] if action == "approve" => CliRequest::Approve { room, id: id.clone(), directory: absolute(directory)?, name: None },
        [action, id, directory, flag, name] if action == "approve" && flag == "--as" => CliRequest::Approve { room, id: id.clone(), directory: absolute(directory)?, name: Some(name.clone()) },
        [action, direction, id] if action == "cancel" && matches!(direction.as_str(), "incoming" | "outgoing") =>
            CliRequest::Cancel { room, id: id.clone(), incoming: direction == "incoming" },
        _ => bail!("use `files status`, `files offer <path>`, `files approve <id> <folder> [--as <name>]`, or `files cancel <incoming|outgoing> <id>`"),
    };
    let reply = status(request)?;
    if let Some(error) = reply["error"].as_str() { bail!("file action failed: {error}"); }
    println!("{}", serde_json::to_string_pretty(&reply["status"])?);
    Ok(())
}

fn local_post(port: u16, endpoint: &str, body: serde_json::Value) -> anyhow::Result<serde_json::Value> {
    use std::io::{Read, Write};
    let path = token_path()?;
    check_private(path.parent().unwrap(), true)?;
    check_private(&path, false)?;
    let token = std::fs::read_to_string(&path)?;
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("invalid host API token");
    }
    let body = body.to_string();
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port))?;
    write!(
        s,
        "POST {endpoint} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Streetlight-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    let mut resp = String::new();
    s.read_to_string(&mut resp)?;
    if !resp.starts_with("HTTP/1.1 200 ") {
        bail!(
            "host API request failed: {}",
            resp.lines().next().unwrap_or("empty response")
        );
    }
    let (_, response) = resp.split_once("\r\n\r\n").context("invalid host API response")?;
    Ok(serde_json::from_str(response)?)
}

/// The web API for `serve`, on the desktop service. It has the same shapes as portal mode's
/// API (`run`), so the page, `streetlight-host pair` and `files`, and the test scripts work with
/// either. Device changes may also carry the controller, app and curtain grants, which only the
/// service has.
pub async fn run_desktop(host: Arc<crate::desktop::Host>, port: u16) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    let token = new_token();
    write_token(&token_path()?, &token)?;
    let token = Arc::new(token);
    let api = LocalApi { token: token.clone(), authorities: [format!("127.0.0.1:{port}"), format!("localhost:{port}"), format!("[::1]:{port}")] };
    let app = Router::new()
        .route("/api/status", get(service_status))
        .route("/api/pair", post(service_pin))
        .route("/api/chat", post(service_chat))
        .route("/api/files", post(service_file_dialog))
        .route("/api/files/terminal", post(service_file_terminal))
        .route("/api/clients/{fp}", delete(service_unpair).put(service_device))
        .route("/api/sharing", post(service_sharing))
        .route("/api/viewer/disconnect", post(service_disconnect))
        .route("/api/settings", get(service_settings).put(service_save_settings))
        .route("/api/sign-in", get(service_sign_in))
        .route("/api/library", get(service_library))
        .route("/api/wake", get(service_wake))
        .route("/api/gpus", get(|| async { Json(tokio::task::spawn_blocking(crate::gpu::choose::gpus).await.unwrap_or_default()) }))
        .route("/api/setup", get(|| async { Json(tokio::task::spawn_blocking(crate::setup::checks).await.unwrap_or_default()) }))
        .route("/api/game/quit", post(service_quit_game))
        .route("/api/support", get(service_support))
        .route("/api/invite", post(service_invite).delete(service_withdraw_invitation))
        .route("/api/history", get(service_history).delete(service_clear_history))
        .route("/api/clients/{fp}/expiry", post(service_expiry))
        .fallback(get(static_file).with_state(token))
        .with_state(host)
        .layer(middleware::from_fn_with_state(api, guard));
    tracing::info!("web UI on http://127.0.0.1:{port}/");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn service_status(State(host): State<Arc<crate::desktop::Host>>) -> Json<serde_json::Value> {
    use streetlight_host_core::desktop::DesktopPlatform;
    let s = host.service.status();
    let format = s.format.as_ref();
    let app = host.kde.app();
    let pending = s.pending.as_ref().map(|p| json!({ "client_name": p.client_name, "fingerprint": p.fingerprint, "owner": p.owner }));
    Json(json!({
        "host_name": host.settings().host_name,
        "host_fingerprint": host.service.fingerprint(),
        "version": env!("CARGO_PKG_VERSION"),
        "status": {
            "streaming": format.is_some(),
            "client": s.client,
            // Viewers watching the stream the client controls (DESK-6)
            "watchers": s.watchers,
            // Viewers saving the stream (DESK-15)
            "recording": s.recording,
            "microphone": s.microphone,
            "client_fingerprint": s.client_fingerprint,
            "permissions": s.access,
            "chat_room": s.chat_room,
            "files_room": s.files_room,
            // Seconds a pairing code still works (TRUST-2)
            "invitation": host.service.invitation_left().map(|left| left.as_secs()),
            "output_name": host.kde.virtual_output(),
            "width": format.map_or(0, |f| f.width),
            "height": format.map_or(0, |f| f.height),
            "fps": format.map_or(0, |f| f.fps),
            "codec": format.map(|f| format!("{:?}", f.codec)),
            "bitrate_kbps": s.bitrate_kbps.unwrap_or(0),
            "last_feedback": s.feedback,
            "capture_path": host.kde.capture_path(),
            "app_id": app.as_ref().map(|a| a.0.clone()),
            "app_pid": app.as_ref().map(|a| a.1),
            "app_running": app.as_ref().is_some_and(|a| a.2),
            // A game kept running after its stream stopped, and how long it has left.
            "kept_game": host.kde.app_session().filter(|game| !game.1)
                .map(|(id, _, left)| json!({ "id": id, "seconds_left": left.map_or(0, |left| left.as_secs()) })),
        },
        "pending": pending,
        "clients": s.devices.iter().map(|d| json!({ "name": d.name, "fingerprint": d.fingerprint,
            "paired_at": d.paired_at, "permissions": d.permissions, "gamepad": d.gamepad, "apps": d.apps,
            "curtain": d.curtain, "unlock": d.unlock, "microphone": d.microphone,
            "wake": d.wake, "expires_at": d.expires_at })).collect::<Vec<_>>(),
        // The grants beyond `permissions` this host offers
        "grants": { "gamepad": host.kde.accepts_gamepads(), "apps": host.kde.supports_apps(),
            "curtain": host.kde.supports_curtain(), "unlock": host.kde.supports_unlock(), "microphone": host.kde.supports_microphone(),
            "wake": host.kde.supports_wake_relay() },
        "clipboard_available": s.clipboard_available,
        "files_available": s.files_available,
        "sharing": s.sharing,
    }))
}

/// A PIN approves the waiting request (the one named by `owner`, or the only one); `owner`
/// without a PIN refuses it.
async fn service_pin(State(host): State<Arc<crate::desktop::Host>>, Json(b): Json<PinBody>) -> Json<serde_json::Value> {
    let owner = b.owner.or_else(|| host.service.status().pending.map(|p| p.owner));
    let answers = b.pin.is_some() || b.owner.is_some();
    let ok = owner.is_some_and(|owner| answers && match b.approval() {
        Some(approval) => host.service.approve(owner, approval),
        None => host.service.respond(owner, None, false, false),
    });
    Json(json!({ "ok": ok }))
}

#[derive(Deserialize)]
struct InviteBody {
    #[serde(default)]
    control: bool,
    /// How long the device is kept; None until it is unpaired
    keep_secs: Option<u64>,
}

/// A link for one device to pair with, and its QR code as an SVG path (TRUST-2).
async fn service_invite(State(host): ServiceHost, Json(body): Json<InviteBody>) -> Response {
    let approval = streetlight_host_core::desktop::Approval { remember: true, control: Some(body.control), keep_secs: body.keep_secs, ..Default::default() };
    let made = host.service.invite(approval).and_then(|link| { let (size, path) = qr(&link)?; Ok((link, size, path)) });
    match made {
        Ok((link, size, path)) => Json(json!({ "link": link, "size": size, "path": path,
            "seconds": streetlight_host_core::control::INVITATION_TIME.as_secs() })).into_response(),
        Err(error) => { tracing::warn!("could not make a pairing code: {error:#}"); StatusCode::INTERNAL_SERVER_ERROR.into_response() }
    }
}

async fn service_withdraw_invitation(State(host): ServiceHost) -> StatusCode { host.service.withdraw_invitation(); StatusCode::NO_CONTENT }

/// The side of the code with its quiet border, and its dark modules.
fn qr(text: &str) -> anyhow::Result<(i32, String)> {
    const BORDER: i32 = 4;
    let code = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Low).map_err(|_| anyhow::anyhow!("the link is too long for a code"))?;
    let mut path = String::new();
    for y in 0..code.size() { for x in 0..code.size() { if code.get_module(x, y) { path += &format!("M{},{}h1v1h-1z", x + BORDER, y + BORDER); } } }
    Ok((code.size() + 2 * BORDER, path))
}

async fn service_sharing(State(host): State<Arc<crate::desktop::Host>>, Json(sharing): Json<Sharing>) -> StatusCode {
    match tokio::task::spawn_blocking(move || host.service.set_sharing(sharing.enabled)).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// Quits the kept game, for the person at the host.
async fn service_quit_game(State(host): ServiceHost, Json(body): Json<serde_json::Value>) -> StatusCode {
    use streetlight_host_core::desktop::DesktopPlatform;
    let Some(id) = body["id"].as_str().map(str::to_owned) else { return StatusCode::BAD_REQUEST };
    match tokio::task::spawn_blocking(move || host.kde.quit_app(&id)).await {
        Ok(true) => StatusCode::NO_CONTENT,
        Ok(false) => StatusCode::NOT_FOUND,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn service_disconnect(State(host): State<Arc<crate::desktop::Host>>) -> StatusCode {
    host.service.disconnect_viewer();
    StatusCode::NO_CONTENT
}

type ServiceHost = State<Arc<crate::desktop::Host>>;

async fn service_chat(State(host): ServiceHost, Json(request): Json<streetlight_host_core::chat::LocalRequest>)
    -> Json<streetlight_proto::control::ChatReply> {
    Json(tokio::task::spawn_blocking(move || host.service.local_chat(request)).await
        .unwrap_or(streetlight_proto::control::ChatReply::Denied))
}

async fn service_file_dialog(State(host): ServiceHost, Json(request): Json<files::DialogRequest>) -> Json<serde_json::Value> {
    file_response(files::dialog(host, request).await)
}

async fn service_file_terminal(State(host): ServiceHost, headers: axum::http::HeaderMap,
                               Json(request): Json<files::CliRequest>) -> Response {
    // As `local_file_terminal`: paths come only from the command line, never a browser.
    if headers.contains_key(header::ORIGIN) || headers.contains_key("sec-fetch-site") {
        return StatusCode::FORBIDDEN.into_response();
    }
    file_response(files::cli(host, request).await).into_response()
}

/// A device's permissions, and optionally its controller, app and curtain grants.
#[derive(Deserialize)]
struct DevicePolicy {
    #[serde(flatten)]
    permissions: streetlight_proto::control::Permissions,
    gamepad: Option<bool>,
    apps: Option<bool>,
    curtain: Option<bool>,
    /// "Connect while locked" (DESK-13)
    unlock: Option<bool>,
    /// Its microphone may be this PC's (GAME-10)
    microphone: Option<bool>,
    /// It may have this PC wake others on its network (REACH-1)
    wake: Option<bool>,
}

async fn service_device(State(host): ServiceHost, Path(fp): Path<String>, Json(policy): Json<DevicePolicy>) -> StatusCode {
    let Some(device) = host.service.status().devices.into_iter().find(|d| d.fingerprint == fp) else {
        return StatusCode::NOT_FOUND;
    };
    let result = tokio::task::spawn_blocking(move || {
        host.service.set_device_extended_grants(&fp, policy.permissions,
            policy.gamepad.unwrap_or(device.gamepad), policy.apps.unwrap_or(device.apps), policy.wake.unwrap_or(device.wake),
            policy.curtain.unwrap_or(device.curtain))?;
        host.service.set_device_unlock(&fp, policy.unlock.unwrap_or(device.unlock))?;
        host.service.set_device_microphone(&fp, policy.microphone.unwrap_or(device.microphone))
    }).await;
    match result {
        Ok(Ok(())) => StatusCode::NO_CONTENT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

#[derive(Deserialize)]
struct Expiry {
    /// From now; null keeps the device until it is unpaired.
    keep_secs: Option<u64>,
}

async fn service_expiry(State(host): ServiceHost, Path(fp): Path<String>, Json(expiry): Json<Expiry>) -> StatusCode {
    if !host.service.status().devices.iter().any(|d| d.fingerprint == fp) { return StatusCode::NOT_FOUND; }
    match tokio::task::spawn_blocking(move || host.service.set_device_expiry(&fp, expiry.keep_secs)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// A support file (UX-4). What goes in is listed here one by one, so a new setting or status that
/// names a person, a device, an app or an address stays out until someone decides otherwise.
async fn service_support(State(host): ServiceHost) -> Json<serde_json::Value> {
    let s = host.settings();
    let status = host.service.status();
    let gpus = tokio::task::spawn_blocking(crate::gpu::choose::gpus).await.unwrap_or_default();
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let system = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let system = system.lines().find_map(|line| line.strip_prefix("PRETTY_NAME=")).unwrap_or_default().trim_matches('"').to_owned();
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "system": system,
        "kernel": kernel.trim(),
        "gpus": gpus,
        "settings": {
            "gpu": if s.render_node.is_empty() { "automatic" } else { &s.render_node },
            "max_bitrate_kbps": s.max_bitrate_kbps, "rc_mode": s.rc_mode, "embed_cursor": s.embed_cursor,
            "adaptive_bitrate": s.adaptive_bitrate, "hdr": s.hdr_metadata.is_some(), "surround_sink": s.surround_sink,
            "private_audio": s.private_audio, "game_keepalive_secs": s.game_keepalive_secs,
            "reconnect_grace_secs": s.reconnect_grace_secs,
        },
        "streaming": status.format.is_some(),
        "watchers": status.watchers.len(),
        "events": streetlight_proto::support::log(),
    }))
}

/// Who has connected, the newest first (TRUST-3).
async fn service_history(State(host): ServiceHost) -> Json<serde_json::Value> {
    Json(host.service.history().into_iter().map(|(visit, live)| {
        let mut entry = json!(visit);
        entry["live"] = live.into();
        entry
    }).collect())
}

async fn service_clear_history(State(host): ServiceHost) -> StatusCode {
    match tokio::task::spawn_blocking(move || host.service.clear_history()).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn service_unpair(State(host): ServiceHost, Path(fp): Path<String>) -> StatusCode {
    if !host.service.status().devices.iter().any(|d| d.fingerprint == fp) {
        return StatusCode::NOT_FOUND;
    }
    match tokio::task::spawn_blocking(move || host.service.set_device_policy(&fp, None)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// The games imported from Steam and the other launchers, hidden ones included, for the page's library list.
async fn service_library(State(host): ServiceHost) -> Response {
    let hidden = host.settings().hidden_apps;
    match tokio::task::spawn_blocking(crate::desktop::library::apps).await {
        Ok(games) => Json(games.into_iter().map(|game| json!({
            "id": game.id, "name": game.name, "hidden": hidden.contains(&game.id),
        })).collect::<Vec<_>>()).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The wired network cards, and whether the system lets each wake this PC (REACH-1).
async fn service_wake() -> Response {
    match tokio::task::spawn_blocking(crate::desktop::network::cards).await {
        Ok(cards) => Json(cards).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// How the PC signs in: whether by itself, and through which program.
async fn service_sign_in() -> Response {
    match tokio::task::spawn_blocking(crate::desktop::SignIn::read).await {
        Ok(sign_in) => Json(sign_in).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn service_settings(State(host): ServiceHost) -> Json<Settings> {
    Json(host.settings())
}

/// As `put_settings`, which this shares its app-command check with. Replies with whether the
/// change needs a restart.
async fn service_save_settings(State(host): ServiceHost, Json(update): Json<SettingsUpdate>) -> Response {
    let changed = app_commands(&host.settings()) != app_commands(&update.settings);
    if changed && !update.confirm {
        return StatusCode::CONFLICT.into_response();
    }
    let next = update.settings;
    if changed {
        tracing::warn!(old = ?app_commands(&host.settings()), new = ?app_commands(&next), "app command configuration changed via web API");
    }
    match tokio::task::spawn_blocking(move || host.save_settings(next)).await {
        Ok(Ok(restart)) => Json(json!({ "restart": restart })).into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_arguments_give_control_and_time_only_when_asked() {
        let parse = |args: &str| PairAccess::from_args(&args.split_whitespace().map(str::to_owned).collect::<Vec<_>>());
        assert_eq!(parse(""), Some(PairAccess { control: false, keep_secs: None }));
        assert_eq!(parse("--for 8h --control"), Some(PairAccess { control: true, keep_secs: Some(28_800) }));
        for wrong in ["--for", "--for 8", "--for h", "--for 0m", "--for -1d", "--for 8é", "--for 99999999999999999999d", "--controls"] {
            assert_eq!(parse(wrong), None, "{wrong}");
        }
    }
}
