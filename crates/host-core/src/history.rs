//! Who has connected, when, and with what access (TRUST-3): the last streams, in
//! `history.json` beside the trusted devices. It holds no addresses and nothing of the picture.
use std::{collections::BTreeMap, path::{Path, PathBuf}, sync::Mutex, time::{SystemTime, UNIX_EPOCH}};

use serde::{Deserialize, Serialize};

/// Older visits fall off the end.
const KEPT: usize = 200;

/// A device back within this many seconds, as after a dropout, goes on with its visit.
const SAME_VISIT: u64 = 120;

/// How a device used the PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisitKind {
    /// It had the stream.
    Stream,
    /// It watched the stream another viewer had.
    Watch,
    /// It was a trackpad and keyboard, without a picture.
    Input,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Visit {
    pub device: String,
    pub fingerprint: String,
    pub kind: VisitKind,
    /// It could use the keyboard and mouse, for some of the time at least.
    pub control: bool,
    /// The app or game it started, if not the desktop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// Seconds since 1970, as is `ended`.
    pub started: u64,
    /// None while it lasts, or when the host was killed during it.
    #[serde(default)]
    pub ended: Option<u64>,
}

pub fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() }

/// The visits, the oldest first, and which connections have one now.
pub struct History {
    path: PathBuf,
    state: Mutex<(Vec<Visit>, BTreeMap<u64, usize>)>,
}

impl History {
    /// An unreadable file starts a new history: it must not keep the host from starting.
    pub fn open(directory: &Path) -> Self {
        let path = directory.join("history.json");
        let visits = match std::fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data).unwrap_or_else(|error| {
                tracing::warn!("{}: {error}; starting a new history", path.display());
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        Self { path, state: Mutex::new((visits, BTreeMap::new())) }
    }

    /// Connection `owner` begins a visit, or goes on with the one its device just had. Whether the
    /// device is newly here, rather than back from a dropout or starting another app.
    pub fn began(&self, owner: u64, visit: Visit) -> bool {
        let mut state = self.state.lock().unwrap();
        let (visits, live) = &mut *state;
        if let Some(index) = live.remove(&owner) { visits[index].ended = Some(visit.started); }
        let last = visits.iter().rposition(|v| v.fingerprint == visit.fingerprint).filter(|index| {
            !live.values().any(|live| live == index)
                && visits[*index].ended.is_some_and(|ended| visit.started.saturating_sub(ended) <= SAME_VISIT)
        });
        if let Some(index) = last && visits[index].kind == visit.kind && visits[index].app == visit.app {
            visits[index].control |= visit.control;
            visits[index].ended = None;
            live.insert(owner, index);
            self.save(visits);
            return false;
        }
        if visits.len() >= KEPT {
            visits.remove(0);
            live.retain(|_, index| *index > 0);
            for index in live.values_mut() { *index -= 1; }
        }
        live.insert(owner, visits.len());
        visits.push(visit);
        self.save(visits);
        last.is_none()
    }

    /// Connection `owner`, a watcher until now, controls the PC.
    pub fn controls(&self, owner: u64) {
        let mut state = self.state.lock().unwrap();
        let (visits, live) = &mut *state;
        let Some(&index) = live.get(&owner) else { return };
        if !visits[index].control {
            visits[index].control = true;
            self.save(visits);
        }
    }

    pub fn ended(&self, owner: u64) {
        let mut state = self.state.lock().unwrap();
        let (visits, live) = &mut *state;
        let Some(index) = live.remove(&owner) else { return };
        visits[index].ended = Some(now().max(visits[index].started));
        self.save(visits);
    }

    /// Ends every visit but those of `staying`.
    pub fn ended_except(&self, staying: &[u64]) {
        let gone: Vec<u64> = self.state.lock().unwrap().1.keys().copied().filter(|owner| !staying.contains(owner)).collect();
        for owner in gone { self.ended(owner); }
    }

    /// The visits, the newest first, and whether each still lasts.
    pub fn visits(&self) -> Vec<(Visit, bool)> {
        let state = self.state.lock().unwrap();
        state.0.iter().enumerate().rev().map(|(index, visit)| (visit.clone(), state.1.values().any(|&live| live == index))).collect()
    }

    /// Forgets the visits that are over.
    pub fn clear(&self) -> std::io::Result<()> {
        let mut state = self.state.lock().unwrap();
        let (visits, live) = &mut *state;
        let (mut kept, mut moved) = (Vec::new(), BTreeMap::new());
        for (&owner, &index) in live.iter() {
            moved.insert(owner, kept.len());
            kept.push(visits[index].clone());
        }
        crate::storage::write_private(&self.path, &serde_json::to_vec_pretty(&kept)?)?;
        (*visits, *live) = (kept, moved);
        Ok(())
    }

    fn save(&self, visits: &[Visit]) {
        let written = serde_json::to_vec_pretty(visits).map_err(std::io::Error::from)
            .and_then(|data| crate::storage::write_private(&self.path, &data));
        if let Err(error) = written { tracing::warn!("could not save the connection history: {error}"); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visit(device: &str, started: u64) -> Visit {
        Visit { device: device.into(), fingerprint: format!("{device}-fp"), kind: VisitKind::Stream, control: false, app: None, started, ended: None }
    }

    #[test]
    fn a_restarted_stream_is_one_visit_and_survives_a_restart_of_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(dir.path());
        assert!(history.began(1, visit("Phone", 100)));
        assert!(!history.began(1, visit("Phone", 110)), "the same stream in another size");
        assert!(!history.began(1, Visit { app: Some("steam:1".into()), ..visit("Phone", 120) }), "it was already here");
        assert!(history.began(2, Visit { kind: VisitKind::Watch, ..visit("Laptop", 130) }));
        history.controls(2);
        history.ended(1);
        history.ended(1);
        let seen = history.visits();
        assert_eq!(seen.iter().map(|(v, live)| (v.device.as_str(), v.started, v.control, v.ended.is_some(), *live)).collect::<Vec<_>>(),
            [("Laptop", 130, true, false, true), ("Phone", 120, false, true, false), ("Phone", 100, false, true, false)]);
        let again = History::open(dir.path());
        assert!(again.visits().iter().all(|(_, live)| !live), "nothing lasts over a restart");
        assert_eq!(again.visits().len(), 3);
        history.clear().unwrap();
        assert_eq!(history.visits().len(), 1, "the visit that lasts stays");
        history.ended(2);
        assert!(History::open(dir.path()).visits()[0].0.ended.is_some());
    }

    #[test]
    fn a_device_back_from_a_dropout_goes_on_with_its_visit() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(dir.path());
        let start = now();
        assert!(history.began(1, visit("Phone", start)));
        history.ended(1);
        assert!(!history.began(2, Visit { control: true, ..visit("Phone", start + SAME_VISIT) }));
        assert_eq!(history.visits().len(), 1);
        let (seen, live) = history.visits().remove(0);
        assert!(live && seen.control && seen.started == start && seen.ended.is_none());
        history.ended(2);
        assert!(history.began(3, visit("Phone", start + 2 * SAME_VISIT + 60)));
        assert_eq!(history.visits().len(), 2);
    }

    #[test]
    fn the_oldest_go_first_and_a_long_visit_can_outlive_its_entry() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(dir.path());
        history.began(1, visit("Long", 0));
        for n in 2..=(KEPT as u64 + 1) {
            history.began(n, visit(&format!("Short {n}"), n));
            history.ended(n);
        }
        assert_eq!(history.visits().len(), KEPT);
        history.ended(1);
        assert!(history.visits().iter().all(|(v, live)| v.device.starts_with("Short") && !live && v.ended.is_some()));
        std::fs::write(dir.path().join("history.json"), "nonsense").unwrap();
        assert!(History::open(dir.path()).visits().is_empty());
    }
}
