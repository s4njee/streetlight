//! The Steam library, from xv (`xv-server/src/steam.rs`): installed games with their artwork, and
//! whether a game's launch options run it through this host (`streetlight-host steam-run %command%`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use steamlocate::app::StateFlag;
use steamlocate::{Library, SteamDir};
use streetlight_proto::control::AppDetails;

pub fn apps() -> Vec<AppDetails> {
    let Ok(installs) = steamlocate::locate_all() else {
        return Vec::new();
    };
    let mut games = BTreeMap::new();
    for steam in installs {
        for (id, game) in installed_games(&steam) {
            games.entry(id).or_insert(game);
        }
    }
    let mut games: Vec<_> = games.into_values().collect();
    games.sort_by_cached_key(|game| game.name.to_lowercase());
    games
}

fn installed_games(steam: &SteamDir) -> BTreeMap<u32, AppDetails> {
    let cache = fs::read(steam.path().join("appcache/appinfo.vdf")).ok();
    let app_info = cache
        .as_deref()
        .and_then(|data| steam_vdf_parser::parse_appinfo(data).ok());
    let extra_libraries = steam
        .libraries()
        .into_iter()
        .flatten()
        .filter_map(Result::ok);
    let primary = Library::from_dir(steam.path()).ok();
    let mut games = BTreeMap::new();
    for library in primary.into_iter().chain(extra_libraries) {
        for app in library.apps().filter_map(Result::ok) {
            if games.contains_key(&app.app_id) {
                continue;
            }
            let Some(name) = app
                .name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
            else {
                continue;
            };
            let Some(flags) = app.state_flags else {
                continue;
            };
            if !flags.flags().any(|flag| flag == StateFlag::FullyInstalled)
                || flags.flags().any(|flag| {
                    matches!(
                        flag,
                        StateFlag::Uninstalled | StateFlag::Uninstalling | StateFlag::FilesMissing
                    )
                })
            {
                continue;
            }
            let folder = Path::new(&app.install_dir);
            if folder.file_name() != Some(folder.as_os_str())
                || !library.resolve_app_dir(&app).is_dir()
            {
                continue;
            }
            let id = app.app_id.to_string();
            let app_type = app_info.as_ref().and_then(|info| {
                info.get_str(&[id.as_str(), "appinfo", "common", "type"])
                    .or_else(|| info.get_str(&[id.as_str(), "common", "type"]))
            });
            if !is_game(app.app_id, name, app_type) {
                continue;
            }
            games.insert(app.app_id, AppDetails {
                id: format!("steam:{id}"),
                name: name.into(),
                launch_uri: Some(format!("steam://rungameid/{id}")),
                artwork_url: Some(format!(
                    "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{id}/header.jpg"
                )),
            });
        }
    }
    games
}

fn is_game(id: u32, name: &str, app_type: Option<&str>) -> bool {
    if let Some(app_type) = app_type {
        return ["game", "demo", "mod", "beta"]
            .iter()
            .any(|kind| app_type.eq_ignore_ascii_case(kind));
    }
    // A newly installed game can precede its appinfo record. Filter the built-in Steam tools
    // that also get manifests when the cache is unavailable.
    let name = name.to_ascii_lowercase();
    id != 228980
        && !name.starts_with("steam linux runtime")
        && !matches!(name.as_str(), "proton experimental" | "proton hotfix")
        && !name
            .strip_prefix("proton ")
            .is_some_and(|version| version.starts_with(|ch: char| ch.is_ascii_digit()))
}

pub fn launch(app: &AppDetails) -> Result<(), String> {
    let app_id = app_id(app).ok_or("invalid Steam app ID")?;
    open_uri(&format!("steam://rungameid/{app_id}"))
}

pub(crate) fn app_id(app: &AppDetails) -> Option<u32> {
    app.id.strip_prefix("steam:")?.parse().ok()
}

pub(crate) fn wrapper_configured(app: u32) -> bool {
    use std::os::unix::fs::MetadataExt;

    let Ok(processes) = fs::read_dir("/proc") else {
        return false;
    };
    let mut executables = Vec::new();
    let uid = unsafe { libc::getuid() };
    for process in processes.flatten() {
        let path = process.path();
        if process
            .metadata()
            .is_ok_and(|metadata| metadata.uid() == uid)
            && fs::read_to_string(path.join("comm")).is_ok_and(|name| name.trim() == "steam")
            && let Ok(executable) = fs::read_link(path.join("exe"))
        {
            executables.push(executable);
        }
    }
    let Ok(installs) = steamlocate::locate_all() else {
        return false;
    };
    let roots: std::collections::BTreeSet<_> = installs
        .into_iter()
        .filter_map(|install| install.path().canonicalize().ok())
        .filter(|root| executables.iter().any(|exe| exe.starts_with(root)))
        .collect();
    roots.len() == 1 && roots.first().is_some_and(|root| has_wrapper(root, app))
}

fn has_wrapper(root: &Path, app: u32) -> bool {
    fn find<'read, 'data>(
        node: &'read steam_vdf_parser::Value<'data>,
        key: &str,
    ) -> Option<&'read steam_vdf_parser::Value<'data>> {
        node.as_obj()?
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value)
    }
    let configured = || {
        let text = fs::read_to_string(root.join("config/loginusers.vdf")).ok()?;
        let logins = steam_vdf_parser::parse_text(&text).ok()?;
        let mut users = logins
            .as_obj()?
            .iter()
            .filter(|(id, _)| id.parse::<u64>().is_ok());
        let first = users.next()?;
        let account = if let Some(second) = users.next() {
            let mut recent = [first, second]
                .into_iter()
                .chain(users)
                .filter(|(_, user)| find(user, "MostRecent").and_then(|v| v.as_str()) == Some("1"));
            let selected = recent.next()?;
            if recent.next().is_some() {
                return None;
            }
            selected.0
        } else {
            first.0
        };
        let local_id = account
            .parse::<u64>()
            .ok()?
            .checked_sub(76_561_197_960_265_728)?;
        let text =
            fs::read_to_string(root.join(format!("userdata/{local_id}/config/localconfig.vdf")))
                .ok()?;
        let settings = steam_vdf_parser::parse_text(&text).ok()?;
        let app = app.to_string();
        let options = ["Software", "Valve", "Steam", "apps", &app, "LaunchOptions"]
            .into_iter()
            .try_fold(settings.value(), find)?
            .as_str()?
            .trim();
        let launcher = options
            .strip_suffix(" steam-run %command%")?
            .trim()
            .trim_matches('"');
        if launcher == "streetlight-host" {
            return Some(());
        }
        let executable = Path::new(launcher).canonicalize().ok()?;
        (executable == std::env::current_exe().ok()?.canonicalize().ok()?).then_some(())
    };
    configured().is_some()
}

fn open_uri(uri: &str) -> Result<(), String> {
    let mut launcher = std::process::Command::new("xdg-open")
        .arg(uri)
        .spawn()
        .map_err(|error| format!("cannot open Steam: {error}"))?;
    std::thread::spawn(move || match launcher.wait() {
        Ok(status) if status.success() => {}
        result => tracing::warn!(?result, "Steam URI launcher failed"),
    });
    Ok(())
}
