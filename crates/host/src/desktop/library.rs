//! The PC's installed games: Steam's, and those of Lutris, Heroic and RetroArch's playlists, each
//! read from that launcher's own files (GAME-1). Nothing here writes to them or goes online.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;
use sha2::{Digest, Sha256};
use streetlight_proto::control::AppDetails;

use super::steam;
use crate::capture::gamescope;
use crate::config::{App, Compositor};

/// The app list goes out in one message, which has room for many more than this.
const MOST_GAMES: usize = 3000;
const LONGEST_NAME: usize = 200;

/// A game from a launcher other than Steam
#[derive(Clone, Debug, PartialEq)]
struct Found {
    /// `lutris:`, `heroic:` or `retroarch:`, then what names it there
    id: String,
    name: String,
    command: String,
    /// Where its picture may be, the best first
    pictures: Vec<PathBuf>,
}

/// Every installed game, by name.
pub fn apps() -> Vec<AppDetails> {
    let mut games = steam::apps();
    games.extend(others().into_iter().map(|game| AppDetails {
        id: game.id,
        name: game.name,
        launch_uri: None,
        artwork_url: None,
    }));
    games.sort_by_cached_key(|game| game.name.to_lowercase());
    games.truncate(MOST_GAMES);
    games
}

/// The game's picture, from what its launcher already downloaded.
pub fn artwork(app: &AppDetails) -> Option<Vec<u8>> {
    if steam::app_id(app).is_some() { return steam::artwork(app); }
    others().into_iter().find(|game| game.id == app.id)?.pictures.iter().find_map(|path| steam::picture(path))
}

/// How to run a game of another launcher's in gamescope; None for an id that isn't one.
pub fn command(id: &str) -> Option<Result<App, String>> {
    let (launcher, process) = match id.split_once(':')?.0 {
        "lutris" => ("Lutris", Some("lutris")),
        "heroic" => ("Heroic", Some("heroic")),
        "retroarch" => ("RetroArch", None),
        _ => return None,
    };
    let Some(game) = others().into_iter().find(|game| game.id == id) else {
        return Some(Err(format!("this game is no longer installed in {launcher}")));
    };
    // One that's open would take the game over and start it on the desktop, as Steam does.
    if process.is_some_and(gamescope::program_running) {
        return Some(Err(format!("quit {launcher} on the PC first: it's already running there, so '{}' would open on the desktop instead of on the stream", game.name)));
    }
    Some(Ok(App {
        id: game.id,
        name: game.name,
        command: Some(game.command),
        stop_on_disconnect: true,
        compositor: Compositor::Gamescope,
        gamescope_args: vec![],
    }))
}

/// Read again at most every few seconds, as Steam's are.
fn others() -> Vec<Found> {
    static LIBRARY: Mutex<Option<(Instant, Vec<Found>)>> = Mutex::new(None);
    let mut library = LIBRARY.lock().unwrap();
    if let Some((read, games)) = library.as_ref() && read.elapsed() < Duration::from_secs(5) {
        return games.clone();
    }
    let games = std::env::home_dir().map(|home| {
        let dir = |name, default| std::env::var_os(name).map(PathBuf::from).filter(|dir| dir.is_absolute())
            .unwrap_or_else(|| home.join(default));
        find(&home, &dir("XDG_CONFIG_HOME", ".config"), &dir("XDG_DATA_HOME", ".local/share"))
    }).unwrap_or_default();
    *library = Some((Instant::now(), games.clone()));
    games
}

/// Each launcher as its own package has it, then as its Flatpak does; a game in both is listed once.
fn find(home: &Path, config: &Path, data: &Path) -> Vec<Found> {
    let flatpak = |app: &str| (home.join(".var/app").join(app), format!("flatpak run {app}"));
    let (lutris_box, lutris_run) = flatpak("net.lutris.Lutris");
    let (heroic_box, heroic_run) = flatpak("com.heroicgameslauncher.hgl");
    let (retro_box, retro_run) = flatpak("org.libretro.RetroArch");
    let mut seen = BTreeSet::new();
    [
        lutris(&data.join("lutris"), "lutris"),
        lutris(&lutris_box.join("data/lutris"), &lutris_run),
        heroic(&config.join("heroic"), "heroic"),
        heroic(&heroic_box.join("config/heroic"), &heroic_run),
        retroarch(home, &config.join("retroarch"), "retroarch"),
        retroarch(home, &retro_box.join("config/retroarch"), &retro_run),
    ].into_iter().flatten().filter(|game| seen.insert(game.id.clone())).collect()
}

fn title(name: &str) -> Option<String> {
    let name: String = name.trim().chars().filter(|c| !c.is_control()).take(LONGEST_NAME).collect();
    (!name.is_empty()).then_some(name)
}

/// A launcher's own name for a game, if it can stand in a command and an address as it is.
fn plain(name: &str) -> bool {
    !name.is_empty() && name.len() <= 128 && !name.starts_with(['-', '.'])
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// Lutris: the `games` table of `pga.db`. Its Steam games are in Steam's list already.
fn lutris(root: &Path, run: &str) -> Vec<Found> {
    let read = || -> rusqlite::Result<Vec<Found>> {
        let database = rusqlite::Connection::open_with_flags(root.join("pga.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        database.busy_timeout(Duration::from_millis(200))?;
        let mut games = database.prepare(
            "SELECT id, name, coalesce(slug, '') FROM games WHERE installed = 1 AND name IS NOT NULL AND coalesce(runner, '') NOT IN ('', 'steam')")?;
        let rows = games.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)))?;
        Ok(rows.filter_map(Result::ok).filter_map(|(id, name, slug)| Some(Found {
            id: format!("lutris:{id}"),
            name: title(&name)?,
            command: format!("exec {run} lutris:rungameid/{id}"),
            pictures: if plain(&slug) {
                ["banners", "coverart"].iter().flat_map(|kind| ["jpg", "png"].map(|end| root.join(kind).join(format!("{slug}.{end}")))).collect()
            } else { vec![] },
        })).collect())
    };
    if !root.join("pga.db").is_file() { return vec![]; }
    read().unwrap_or_else(|error| { tracing::warn!("cannot read Lutris's games: {error}"); vec![] })
}

fn json(path: &Path) -> Value {
    // The largest is the list of everything the person owns, installed or not.
    let small = fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() <= 64 << 20);
    small.then(|| fs::read(path).ok()).flatten().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] { value[key].as_array().map_or(&[], Vec::as_slice) }

/// Heroic: what each store's helper says is installed, with names and pictures from Heroic's list.
fn heroic(root: &Path, run: &str) -> Vec<Found> {
    if !root.is_dir() { return vec![]; }
    let mut games = Vec::new();
    let mut add = |runner: &str, app: &str, name: Option<&str>, known: Option<&Value>| {
        let name = known.and_then(|game| game["overrides"]["title"].as_str().filter(|name| !name.trim().is_empty()).or(game["title"].as_str())).or(name);
        let Some(name) = name.and_then(title).filter(|_| plain(app)) else { return };
        let pictures = known.map(|game| pictures(root, game)).unwrap_or_default();
        games.push(Found {
            id: format!("heroic:{runner}:{app}"),
            name,
            command: format!("exec {run} --no-gui heroic://launch/{runner}/{app}"),
            pictures,
        });
    };
    let known = |games: &[Value], app: &str| games.iter().find(|game| game["app_name"] == app).cloned();

    // Epic
    let library = json(&root.join("store_cache/legendary_library.json"));
    let installed = json(&root.join("legendaryConfig/legendary/installed.json"));
    for (app, game) in installed.as_object().into_iter().flatten() {
        if game["is_dlc"] == true { continue; }
        add("legendary", app, game["title"].as_str(), known(list(&library, "library"), app).as_ref());
    }
    // GOG and ZOOM Platform
    for store in ["gog", "zoom"] {
        let library = json(&root.join(format!("store_cache/{store}_library.json")));
        for game in list(&json(&root.join(format!("{store}_store/installed.json"))), "installed") {
            let Some(app) = game["appName"].as_str() else { continue };
            // GOG's shared files are kept as a game of their own.
            if game["is_dlc"] == true || app == "gog-redist" { continue; }
            add(store, app, None, known(list(&library, "games"), app).as_ref());
        }
    }
    // Amazon
    let library = json(&root.join("store_cache/nile_library.json"));
    for game in json(&root.join("nile_config/nile/installed.json")).as_array().into_iter().flatten() {
        let Some(app) = game["id"].as_str() else { continue };
        add("nile", app, None, known(list(&library, "library"), app).as_ref());
    }
    // Added by hand
    for game in list(&json(&root.join("sideload_apps/library.json")), "games") {
        let Some(app) = game["app_name"].as_str() else { continue };
        if game["is_installed"] == true { add("sideload", app, None, Some(game)); }
    }
    games
}

/// Heroic keeps a picture it has shown under the SHA-256 of its address, which for Epic's ends in
/// the size that was asked for.
fn pictures(root: &Path, game: &Value) -> Vec<PathBuf> {
    ["art_cover", "art_square"].iter().flat_map(|kind| [game["overrides"][kind].as_str(), game[kind].as_str()])
        .flatten().filter(|url| !url.is_empty())
        .flat_map(|url| match url.strip_prefix("file://") {
            Some(path) => vec![PathBuf::from(percent_encoding::percent_decode_str(path).decode_utf8_lossy().into_owned())],
            None => ["", "?h=400&resize=1&w=300", "?h=800&resize=1&w=600"].iter()
                .map(|size| root.join("images-cache").join(hex(&format!("{url}{size}")))).collect(),
        }).collect()
}

fn hex(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// RetroArch: the playlists its scanner makes, one for each system.
fn retroarch(home: &Path, root: &Path, run: &str) -> Vec<Found> {
    let mut playlists: Vec<PathBuf> = fs::read_dir(root.join("playlists")).into_iter().flatten().flatten()
        .map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|end| end == "lpl")).collect();
    playlists.sort();
    let expand = |path: &str| match path.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(path),
    };
    let mut games = Vec::new();
    for playlist in playlists {
        let system = playlist.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let read = json(&playlist);
        let core = |value: &Value| value.as_str().filter(|core| !core.is_empty() && *core != "DETECT").map(expand);
        let usual = core(&read["default_core_path"]);
        for item in list(&read, "items") {
            let (Some(path), Some(core)) = (item["path"].as_str(), core(&item["core_path"]).or_else(|| usual.clone())) else { continue };
            let content = expand(path);
            // A game inside an archive is `archive#game`.
            let archive = path.rsplit_once('#').map(|(archive, _)| expand(archive));
            if !content.is_absolute() || !(content.is_file() || archive.is_some_and(|archive| archive.is_file())) || !core.is_file() { continue; }
            let file = Path::new(path.rsplit(['/', '#']).next().unwrap_or(path)).file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let label = item["label"].as_str().filter(|label| !label.trim().is_empty()).unwrap_or(&file);
            let Some(name) = title(label) else { continue };
            let (Some(core), Some(content)) = (core.to_str(), content.to_str()) else { continue };
            let picture = |label: &str| root.join("thumbnails").join(&system).join("Named_Boxarts")
                .join(format!("{}.png", label.replace(['&', '*', '/', ':', '`', '"', '<', '>', '?', '\\', '|'], "_")));
            games.push(Found {
                id: format!("retroarch:{}", &hex(content)[..16]),
                name,
                command: format!("exec {run} -f -L {} {}", gamescope::quote(core), gamescope::quote(content)),
                pictures: vec![picture(&file), picture(label)],
            });
        }
    }
    games
}

#[cfg(test)]
mod tests {
    use super::*;

    const JPEG: &[u8] = &[0xff, 0xd8, 0xff, 0xe0, 1, 2, 3];

    fn put(path: PathBuf, bytes: impl AsRef<[u8]>) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn list(home: &Path) -> Vec<Found> { find(home, &home.join(".config"), &home.join(".local/share")) }

    fn art(game: &Found) -> Option<Vec<u8>> { game.pictures.iter().find_map(|path| steam::picture(path)) }

    #[test]
    fn a_pc_without_launchers_has_no_games() {
        assert_eq!(list(tempfile::tempdir().unwrap().path()), []);
    }

    #[test]
    fn lutris_games_are_read_from_its_database() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".var/app/net.lutris.Lutris/data/lutris");
        fs::create_dir_all(&root).unwrap();
        let database = rusqlite::Connection::open(root.join("pga.db")).unwrap();
        database.execute_batch("CREATE TABLE games (id INTEGER PRIMARY KEY, name TEXT, slug TEXT, runner TEXT, installed INTEGER);
            INSERT INTO games VALUES (3, 'Sky ''Quest''', 'sky-quest', 'wine', 1), (4, 'Gone', 'gone', 'linux', 0),
                (5, 'On Steam', 'on-steam', 'steam', 1), (6, 'No runner', 'x', NULL, 1), (7, 'Odd', '../../odd', 'linux', 1);").unwrap();
        put(root.join("coverart/sky-quest.jpg"), JPEG);
        let games = list(home.path());
        assert_eq!(games.iter().map(|g| (g.id.as_str(), g.name.as_str())).collect::<Vec<_>>(), [("lutris:3", "Sky 'Quest'"), ("lutris:7", "Odd")]);
        assert_eq!(games[0].command, "exec flatpak run net.lutris.Lutris lutris:rungameid/3");
        assert_eq!(art(&games[0]).as_deref(), Some(JPEG));
        assert!(games[1].pictures.is_empty());
    }

    #[test]
    fn heroic_games_are_read_from_each_store() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".config/heroic");
        let cover = "https://cdn.example/quail.jpg";
        put(root.join("legendaryConfig/legendary/installed.json"),
            r#"{"Quail": {"title": "Quail", "is_dlc": false}, "Extra": {"title": "Extra", "is_dlc": true}, "a;b": {"title": "Bad name"}}"#);
        put(root.join("store_cache/legendary_library.json"),
            format!(r#"{{"library": [{{"app_name": "Quail", "title": "Quail Deluxe", "art_cover": "{cover}"}}]}}"#));
        put(root.join("images-cache").join(hex(&format!("{cover}?h=400&resize=1&w=300"))), JPEG);
        put(root.join("gog_store/installed.json"), r#"{"installed": [{"appName": "1207", "is_dlc": false}, {"appName": "gog-redist"}, {"appName": "99"}]}"#);
        put(root.join("store_cache/gog_library.json"), r#"{"games": [{"app_name": "1207", "title": "Old Game"}, {"app_name": "5", "title": "Not installed"}]}"#);
        put(root.join("nile_config/nile/installed.json"), r#"[{"id": "amzn1.adg.product.x-1", "path": "/games/x"}]"#);
        put(root.join("store_cache/nile_library.json"), r#"{"library": [{"app_name": "amzn1.adg.product.x-1", "title": "Prime Game"}]}"#);
        put(root.join("sideload_apps/library.json"),
            r#"{"games": [{"app_name": "k3J", "title": "By Hand", "is_installed": true}, {"app_name": "k4", "title": "Removed", "is_installed": false}]}"#);
        let games = list(home.path());
        assert_eq!(games.iter().map(|g| (g.id.as_str(), g.name.as_str())).collect::<Vec<_>>(), [
            ("heroic:legendary:Quail", "Quail Deluxe"), ("heroic:gog:1207", "Old Game"),
            ("heroic:nile:amzn1.adg.product.x-1", "Prime Game"), ("heroic:sideload:k3J", "By Hand")]);
        assert_eq!(games[0].command, "exec heroic --no-gui heroic://launch/legendary/Quail");
        assert_eq!(art(&games[0]).as_deref(), Some(JPEG));
    }

    #[test]
    fn retroarch_games_are_read_from_its_playlists() {
        let home = tempfile::tempdir().unwrap();
        let (root, roms) = (home.path().join(".config/retroarch"), home.path().join("roms"));
        for file in ["core.so", "it's here.gb", "pack.zip"] { put(roms.join(file), "x"); }
        let at = roms.display();
        put(root.join("playlists/Nintendo - Game Boy.lpl"), format!(r#"{{"version": "1.5", "default_core_path": "{at}/core.so", "items": [
            {{"path": "~/roms/it's here.gb", "label": "Cat & Dog", "core_path": "DETECT"}},
            {{"path": "{at}/pack.zip#Two.gb", "label": "", "core_path": "{at}/core.so"}},
            {{"path": "{at}/missing.gb", "label": "Missing", "core_path": "DETECT"}},
            {{"path": "{at}/pack.zip", "label": "No core", "core_path": "{at}/missing.so"}}]}}"#));
        put(root.join("playlists/old.lpl"), "/a\nSix lines\n");
        put(root.join("thumbnails/Nintendo - Game Boy/Named_Boxarts/Cat _ Dog.png"), b"\x89PNG\r\n\x1a\nimage");
        let games = list(home.path());
        assert_eq!(games.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), ["Cat & Dog", "Two"]);
        assert_eq!(games[0].command, format!(r"exec retroarch -f -L '{at}/core.so' '{at}/it'\''s here.gb'"));
        assert!(art(&games[0]).is_some() && art(&games[1]).is_none());
        assert_ne!(games[0].id, games[1].id);
    }
}
