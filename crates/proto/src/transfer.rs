//! Session-scoped file exchange. Only the sender's logical names are on the
//! wire. The receiver chooses its actual destination out of band.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::control::Permissions;

pub const FILE_TRANSFER: u16 = 4;
pub const DRAGGED_FILE: u16 = 7;
// Cannot parse as an untagged clipboard request or as the chat tag.
pub const FILE_TAG: &[u8] = b"\x00\x7fSL\x02";
pub const CHUNK_BYTES: usize = 64 * 1024;
pub const MAX_FRAME: usize = CHUNK_BYTES + 256;
pub const MAX_BUNDLE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 256;
pub const MAX_DEPTH: usize = 16;
const MAX_PATH_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub name: String,
    pub contents: Contents,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Contents {
    File { size: u64 },
    Folder(Vec<Entry>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: Vec<String>,
    pub kind: EntryKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    Directory,
    File { size: u64 },
}

impl Manifest {
    /// Validated manifests have explicit, parent-first directories and no
    /// ambiguous or traversal path. Filesystem adapters must still use
    /// exclusive creation because filesystem name normalization varies.
    pub fn validate(&self) -> Result<u64, Failure> {
        if !valid_name(&self.name) { return Err(Failure::InvalidManifest); }
        let total = match &self.contents {
            Contents::File { size } => *size,
            Contents::Folder(entries) if entries.len() <= MAX_ENTRIES => {
                let mut dirs = BTreeMap::new();
                let mut total = 0u64;
                let mut name_bytes = 0;
                for entry in entries {
                    if entry.path.is_empty() || entry.path.len() > MAX_DEPTH ||
                        !entry.path.iter().all(|component| valid_name(component)) {
                        return Err(Failure::InvalidManifest);
                    }
                    name_bytes += entry.path.iter().map(String::len).sum::<usize>();
                    if name_bytes > MAX_PATH_BYTES { return Err(Failure::TooLarge); }
                    if entry.path.len() > 1 {
                        let parent: Vec<String> = entry.path[..entry.path.len() - 1]
                            .iter().map(|s| s.to_lowercase()).collect();
                        // Match the declared spelling as well as its folded form.
                        // Otherwise a case-sensitive receiver would make two trees.
                        let Some((EntryKind::Directory, declared)) = dirs.get(&parent) else {
                            return Err(Failure::InvalidManifest);
                        };
                        if *declared != &entry.path[..entry.path.len() - 1] {
                            return Err(Failure::InvalidManifest);
                        }
                    }
                    let folded: Vec<String> = entry.path.iter().map(|s| s.to_lowercase()).collect();
                    if dirs.insert(folded, (entry.kind, entry.path.as_slice())).is_some() {
                        return Err(Failure::InvalidManifest);
                    }
                    if let EntryKind::File { size } = entry.kind {
                        total = total.checked_add(size).ok_or(Failure::TooLarge)?;
                    }
                }
                total
            }
            Contents::Folder(_) => return Err(Failure::TooLarge),
        };
        if total > MAX_BUNDLE_BYTES { return Err(Failure::TooLarge); }
        Ok(total)
    }

    pub fn extent(&self) -> usize {
        match &self.contents { Contents::File { .. } => 1, Contents::Folder(entries) => entries.len() }
    }

    /// Where a transfer `done` bytes in stands: the entry and the offset in it, past finished
    /// files, empty ones and directories, as the host counts. `(extent, 0)` once all have moved.
    pub fn position(&self, done: u64) -> (u16, u64) {
        let mut left = done;
        for index in 0..self.extent() as u16 {
            if let Some(size) = self.file_size(index) {
                if left < size { return (index, left); }
                left -= size;
            }
        }
        (self.extent() as u16, 0)
    }

    /// How many bytes come before `offset` in entry `index`, or None for no such place.
    pub fn done_at(&self, index: u16, offset: u64) -> Option<u64> {
        if usize::from(index) == self.extent() && offset == 0 {
            return Some((0..index).filter_map(|i| self.file_size(i)).sum());
        }
        let size = self.file_size(index)?;
        (offset <= size).then(|| (0..index).filter_map(|i| self.file_size(i)).sum::<u64>() + offset)
    }

    pub fn file_size(&self, index: u16) -> Option<u64> {
        match &self.contents {
            Contents::File { size } if index == 0 => Some(*size),
            Contents::Folder(entries) => match entries.get(usize::from(index))?.kind {
                EntryKind::File { size } => Some(size),
                EntryKind::Directory => None,
            },
            _ => None,
        }
    }
}

pub fn valid_name(s: &str) -> bool {
    if s.is_empty() || s.len() > 255 || s == "." || s == ".." ||
        s.starts_with(char::is_whitespace) || s.ends_with(['.', ' ']) ||
        s.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' |
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')) {
        return false;
    }
    let upper = s.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    !matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        && !["COM", "LPT"].iter().any(|prefix| upper.strip_prefix(prefix)
            .is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    /// The viewer sends, the host receives.
    ToHost,
    /// The host sends, the viewer receives.
    ToViewer,
}

impl Direction {
    pub fn allowed(self, permissions: Permissions) -> bool {
        permissions.view && match self {
            Self::ToHost => permissions.file_receive,
            Self::ToViewer => permissions.file_send,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub epoch: u64,
    pub action: Action,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Action {
    /// Only returns the host's explicitly offered item.
    Offered,
    Offer(Manifest),
    Status { direction: Direction, id: u64 },
    Push { id: u64, index: u16, offset: u64, bytes: Vec<u8> },
    Pull { id: u64, index: u16, offset: u64, limit: u32 },
    Finish { direction: Direction, id: u64 },
    Cancel { direction: Direction, id: u64 },
    /// Claim the file in the remote desktop's active drag. No OS path crosses the wire.
    ClaimDrag,
}

impl Action {
    pub fn direction(&self) -> Direction {
        match self {
            Self::Offer(_) | Self::Push { .. } => Direction::ToHost,
            Self::Offered | Self::Pull { .. } | Self::ClaimDrag => Direction::ToViewer,
            Self::Status { direction, .. } | Self::Finish { direction, .. } | Self::Cancel { direction, .. } => *direction,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    // Serialized as a number on the wire. Platform adapters display an opaque
    // string if their JSON client cannot round-trip a full u64.
    pub id: u64,
    pub manifest: Manifest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Failure {
    Denied,
    NotFound,
    Busy,
    InvalidManifest,
    TooLarge,
    NotReady,
    InvalidChunk,
    SourceChanged,
    DestinationExists,
    Io,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Pending,
    Ready,
    Complete,
    Failed(Failure),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
    Offered(Option<Offer>),
    Accepted(u64),
    Progress { phase: Phase, done: u64 },
    Chunk(Vec<u8>),
    Failed(Failure),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_only_uses_bounded_portable_names_and_declared_ancestors() {
        for name in ["../private", "..", "/tmp", "C:root", "a\\b", "nul.dat", "com¹.txt", "a.", "a ", "a\n", "x\u{202e}"] {
            assert!(!valid_name(name), "{name:?}");
        }
        for name in ["tree", "résumé.txt", "作業", ".config", "notes(2).txt"] {
            assert!(valid_name(name), "{name:?}");
        }
        let entry = |path: &[&str], kind| Entry { path: path.iter().map(|s| (*s).into()).collect(), kind };
        let dir = entry(&["Notes"], EntryKind::Directory);
        let file = entry(&["Notes", "a.txt"], EntryKind::File { size: 17 });
        let manifest = |entries| Manifest { name: "bundle".into(), contents: Contents::Folder(entries) };
        assert_eq!(manifest(vec![dir.clone(), file.clone()]).validate(), Ok(17));
        assert_eq!(manifest(vec![file.clone(), dir.clone()]).validate(), Err(Failure::InvalidManifest));
        assert_eq!(manifest(vec![dir.clone(), entry(&["notes", "a.txt"], file.kind)]).validate(), Err(Failure::InvalidManifest));
        assert_eq!(manifest(vec![dir.clone(), file.clone(), entry(&["Notes", "A.txt"], file.kind)]).validate(), Err(Failure::InvalidManifest));
        assert_eq!(manifest(vec![entry(&["large"], EntryKind::File { size: MAX_BUNDLE_BYTES + 1 })]).validate(), Err(Failure::TooLarge));
        assert_eq!(manifest(vec![]).validate(), Ok(0));
    }

    #[test]
    fn a_resumed_transfer_finds_its_place_past_folders_and_empty_files() {
        let entry = |path: &[&str], kind| Entry { path: path.iter().map(|s| (*s).into()).collect(), kind };
        let manifest = Manifest { name: "tree".into(), contents: Contents::Folder(vec![
            entry(&["a"], EntryKind::File { size: 10 }),
            entry(&["d"], EntryKind::Directory),
            entry(&["d", "empty"], EntryKind::File { size: 0 }),
            entry(&["d", "b"], EntryKind::File { size: 5 }),
        ]) };
        assert_eq!(manifest.position(0), (0, 0));
        assert_eq!(manifest.position(9), (0, 9));
        assert_eq!(manifest.position(10), (3, 0), "past the folder and the empty file");
        assert_eq!(manifest.position(14), (3, 4));
        assert_eq!(manifest.position(15), (4, 0));
        assert_eq!(manifest.done_at(3, 4), Some(14));
        assert_eq!(manifest.done_at(4, 0), Some(15));
        assert_eq!(manifest.done_at(0, 11), None);
        assert_eq!(manifest.done_at(1, 0), None, "a folder holds no bytes");
        let single = Manifest { name: "f".into(), contents: Contents::File { size: 3 } };
        assert_eq!((single.position(2), single.position(3)), ((0, 2), (1, 0)));
    }

    #[test]
    fn transfers_need_their_own_direction_grant_and_tag() {
        let p = Permissions { file_receive: true, ..Permissions::basic(true, false, false) };
        assert!(Direction::ToHost.allowed(p));
        assert!(!Direction::ToViewer.allowed(p));
        assert!(!Direction::ToHost.allowed(Permissions { view: false, ..p }));
        assert_ne!(FILE_TAG, crate::control::CHAT_TAG);
        assert!(crate::control::decode::<crate::control::ClipboardRequest>(FILE_TAG).is_err());
    }
}
