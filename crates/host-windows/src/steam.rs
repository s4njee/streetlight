//! Steam's installed games, as apps viewers can start.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use steamlocate::app::StateFlag;
use streetlight_proto::control::AppDetails;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

const BIG_PICTURE: &str = "steam";
/// Steamworks Common Redistributables: installed like a game, but not one
const REDISTRIBUTABLES: u32 = 228980;

pub fn apps() -> Vec<AppDetails> {
    let Ok(steam) = steamlocate::locate() else { return Vec::new() };
    let mut games = BTreeMap::new();
    for library in steam.libraries().into_iter().flatten().flatten() {
        for app in library.apps().flatten().filter(|app| app.app_id != REDISTRIBUTABLES) {
            let installed = app.state_flags.is_some_and(|flags| flags.flags().any(|flag| flag == StateFlag::FullyInstalled));
            if let Some(name) = app.name.filter(|name| installed && !name.trim().is_empty()) { games.insert(app.app_id, name); }
        }
    }
    let mut games: Vec<_> = games.into_iter().map(|(id, name)| AppDetails { id: format!("steam:{id}"), name,
        launch_uri: Some(format!("steam://rungameid/{id}")), artwork_url: None }).collect();
    games.sort_by_cached_key(|game| game.name.to_lowercase());
    games.insert(0, AppDetails { id: BIG_PICTURE.into(), name: "Steam Big Picture".into(),
        launch_uri: Some("steam://open/bigpicture".into()), artwork_url: None });
    games
}

/// Only what [`apps`] lists starts, by its id: a viewer's own address is never opened.
fn address(id: &str) -> Option<String> {
    if id == BIG_PICTURE { return Some("steam://open/bigpicture".into()); }
    Some(format!("steam://rungameid/{}", id.strip_prefix("steam:")?.parse::<u32>().ok()?))
}

pub fn launch(app: &AppDetails) -> Result<(), String> {
    let address = HSTRING::from(address(&app.id).ok_or("this is not a Steam game")?);
    let code = unsafe { ShellExecuteW(None, w!("open"), &address, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) }.0 as isize;
    if code > 32 { Ok(()) } else { Err(format!("Steam did not open ({code})")) }
}

/// The game's picture in Steam's own cache.
pub fn artwork(app: &AppDetails) -> Option<Vec<u8>> {
    let id: u32 = app.id.strip_prefix("steam:")?.parse().ok()?;
    let folder = steamlocate::locate().ok()?.path().join("appcache").join("librarycache").join(id.to_string());
    let file = ["library_600x900.jpg", "library_capsule.jpg", "header.jpg"].into_iter().find_map(|name| find(&folder, name))?;
    std::fs::read(file).ok()
}

/// Steam keeps some pictures in a folder of their own, one level down.
fn find(folder: &Path, name: &str) -> Option<PathBuf> {
    let direct = folder.join(name);
    if direct.is_file() { return Some(direct); }
    std::fs::read_dir(folder).ok()?.flatten().map(|entry| entry.path().join(name)).find(|path| path.is_file())
}

#[cfg(test)]
#[test]
fn only_steam_ids_become_addresses() {
    assert_eq!(address("steam:292030").as_deref(), Some("steam://rungameid/292030"));
    assert_eq!(address("steam").as_deref(), Some("steam://open/bigpicture"));
    for bad in ["steam:1/../x", "steam:", "calc.exe", "steam:-1"] { assert_eq!(address(bad), None); }
}
