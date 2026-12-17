use std::fs::File;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags, RenameFlags};
use rustix::io::Errno;
use streetlight_proto::transfer::{
    Contents, Entry, EntryKind, Failure, MAX_DEPTH, MAX_ENTRIES, Manifest, valid_name,
};

use crate::{Result, Source, SourceFile};

const PAYLOAD: &str = "payload";
const DIR_MODE: Mode = Mode::RUSR.union(Mode::WUSR).union(Mode::XUSR);
const FILE_MODE: Mode = Mode::RUSR.union(Mode::WUSR);
const DIR_OPEN: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const SOURCE_OPEN: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);
const CREATE: OFlags = OFlags::WRONLY
    .union(OFlags::CREATE)
    .union(OFlags::EXCL)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

fn disk_error(err: Errno) -> Failure {
    if err == Errno::EXIST || err == Errno::NOTEMPTY {
        Failure::DestinationExists
    } else {
        Failure::Io
    }
}

fn name_parent(path: &Path) -> Result<(&str, OwnedFd)> {
    // Only a local picker can supply this path. Anchor subsequent operations
    // to the directory handle even if the original path is moved or rebound.
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| valid_name(n))
        .ok_or(Failure::InvalidManifest)?;
    let parent = path
        .parent()
        .filter(|p| p.is_absolute())
        .ok_or(Failure::InvalidManifest)?;
    let fd = fs::open(parent, DIR_OPEN - OFlags::NOFOLLOW, Mode::empty()).map_err(disk_error)?;
    Ok((name, fd))
}

fn source_node(parent: &OwnedFd, name: &str) -> Result<(OwnedFd, std::fs::Metadata)> {
    let fd = fs::openat(parent, name, SOURCE_OPEN, Mode::empty())
        .map_err(|_| Failure::InvalidManifest)?;
    let meta = File::from(fd.try_clone().map_err(|_| Failure::Io)?)
        .metadata()
        .map_err(|_| Failure::Io)?;
    Ok((fd, meta))
}

impl Source {
    pub fn open(path: &Path) -> Result<(Self, Manifest)> {
        let (name, parent) = name_parent(path)?;
        let (fd, meta) = source_node(&parent, name)?;
        let mut source = Self(Vec::new());
        let contents = if meta.is_file() && meta.nlink() == 1 {
            source.0.push(Some(SourceFile {
                file: fd.into(),
                size: meta.len(),
                modified: meta.modified().ok(),
            }));
            Contents::File { size: meta.len() }
        } else if meta.is_dir() {
            let mut entries = Vec::new();
            source.tree(&fd, meta.dev(), &mut Vec::new(), &mut entries)?;
            Contents::Folder(entries)
        } else {
            return Err(Failure::InvalidManifest);
        };
        let manifest = Manifest {
            name: name.into(),
            contents,
        };
        manifest.validate()?;
        Ok((source, manifest))
    }

    fn tree(
        &mut self,
        fd: &OwnedFd,
        device: u64,
        prefix: &mut Vec<String>,
        entries: &mut Vec<Entry>,
    ) -> Result<()> {
        let mut names = Vec::new();
        for entry in Dir::read_from(fd).map_err(disk_error)? {
            let entry = entry.map_err(disk_error)?;
            let name = entry
                .file_name()
                .to_str()
                .map_err(|_| Failure::InvalidManifest)?;
            if matches!(name, "." | "..") {
                continue;
            }
            if !valid_name(name) {
                return Err(Failure::InvalidManifest);
            }
            if names.len() + entries.len() >= MAX_ENTRIES || prefix.len() >= MAX_DEPTH {
                return Err(Failure::TooLarge);
            }
            names.push(name.to_owned());
        }
        names.sort_unstable();
        for name in names {
            if entries.len() >= MAX_ENTRIES {
                return Err(Failure::TooLarge);
            }
            let (child, meta) = source_node(fd, &name)?;
            if meta.dev() != device {
                return Err(Failure::InvalidManifest);
            }
            prefix.push(name);
            if meta.is_dir() {
                entries.push(Entry {
                    path: prefix.clone(),
                    kind: EntryKind::Directory,
                });
                self.0.push(None);
                self.tree(&child, device, prefix, entries)?;
            } else if meta.is_file() && meta.nlink() == 1 {
                entries.push(Entry {
                    path: prefix.clone(),
                    kind: EntryKind::File { size: meta.len() },
                });
                self.0.push(Some(SourceFile {
                    file: child.into(),
                    size: meta.len(),
                    modified: meta.modified().ok(),
                }));
            } else {
                return Err(Failure::InvalidManifest);
            }
            prefix.pop();
        }
        Ok(())
    }
}

pub struct Destination {
    parent: OwnedFd,
    stage: OwnedFd,
    stage_name: String,
    name: String,
    replace: bool,
    files: Vec<Option<File>>,
}

impl Destination {
    pub fn prepare(path: &Path, manifest: &Manifest, replace: bool) -> Result<Self> {
        let (name, parent) = name_parent(path)?;
        Self::with_parent(parent, name, manifest, replace)
    }

    /// Create a transfer inside the directory chosen by the system picker.
    /// Open the directory itself without following a link at that boundary.
    pub fn in_directory(directory: &Path, name: &str, manifest: &Manifest) -> Result<Self> {
        if !directory.is_absolute() {
            return Err(Failure::InvalidManifest);
        }
        let parent = fs::open(directory, DIR_OPEN, Mode::empty()).map_err(disk_error)?;
        Self::with_parent(parent, name, manifest, false)
    }

    fn with_parent(
        parent: OwnedFd,
        name: &str,
        manifest: &Manifest,
        replace: bool,
    ) -> Result<Self> {
        if !valid_name(name) {
            return Err(Failure::InvalidManifest);
        }
        manifest.validate()?;
        let replace = match fs::statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat)
                if replace
                    && matches!(manifest.contents, Contents::File { .. })
                    && FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile =>
            {
                true
            }
            Ok(_) => return Err(Failure::DestinationExists),
            Err(Errno::NOENT) => false,
            Err(_) => return Err(Failure::Io),
        };
        let stage_name = format!(".streetlight-transfer-{:032x}", rand::random::<u128>());
        fs::mkdirat(&parent, &stage_name, DIR_MODE).map_err(disk_error)?;
        let stage = match fs::openat(&parent, &stage_name, DIR_OPEN, Mode::empty()) {
            Ok(fd) => fd,
            Err(err) => {
                let _ = fs::unlinkat(&parent, &stage_name, AtFlags::REMOVEDIR);
                return Err(disk_error(err));
            }
        };
        let mut dst = Self {
            parent,
            stage,
            stage_name,
            name: name.into(),
            replace,
            files: Vec::new(),
        };
        match &manifest.contents {
            Contents::File { .. } => {
                let file =
                    fs::openat(&dst.stage, PAYLOAD, CREATE, FILE_MODE).map_err(disk_error)?;
                dst.files.push(Some(file.into()));
            }
            Contents::Folder(entries) => {
                fs::mkdirat(&dst.stage, PAYLOAD, DIR_MODE).map_err(disk_error)?;
                let root =
                    fs::openat(&dst.stage, PAYLOAD, DIR_OPEN, Mode::empty()).map_err(disk_error)?;
                for entry in entries {
                    let (name, parents) =
                        entry.path.split_last().ok_or(Failure::InvalidManifest)?;
                    let dir = parents.iter().try_fold(
                        root.try_clone().map_err(|_| Failure::Io)?,
                        |cur, next| {
                            fs::openat(&cur, next, DIR_OPEN, Mode::empty()).map_err(disk_error)
                        },
                    )?;
                    match entry.kind {
                        EntryKind::Directory => {
                            fs::mkdirat(&dir, name, DIR_MODE).map_err(disk_error)?;
                            dst.files.push(None);
                        }
                        EntryKind::File { .. } => {
                            let file =
                                fs::openat(&dir, name, CREATE, FILE_MODE).map_err(disk_error)?;
                            dst.files.push(Some(file.into()));
                        }
                    }
                }
            }
        }
        Ok(dst)
    }

    pub fn write(&mut self, index: u16, bytes: &[u8]) -> Result<()> {
        self.files
            .get_mut(usize::from(index))
            .and_then(Option::as_mut)
            .ok_or(Failure::InvalidChunk)?
            .write_all(bytes)
            .map_err(|_| Failure::Io)
    }

    pub fn publish(&mut self, allowed: &dyn Fn() -> bool) -> Result<()> {
        for file in self.files.iter().flatten() {
            file.sync_all().map_err(|_| Failure::Io)?;
        }
        if !allowed() {
            return Err(Failure::Denied);
        }
        if self.replace {
            let stat = fs::statat(&self.parent, &self.name, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(disk_error)?;
            if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
                return Err(Failure::DestinationExists);
            }
            fs::renameat(&self.stage, PAYLOAD, &self.parent, &self.name).map_err(disk_error)
        } else {
            fs::renameat_with(
                &self.stage,
                PAYLOAD,
                &self.parent,
                &self.name,
                RenameFlags::NOREPLACE,
            )
            .map_err(disk_error)
        }
    }
}

impl Drop for Destination {
    fn drop(&mut self) {
        self.files.clear();
        remove_contents(&self.stage);
        let _ = fs::unlinkat(&self.parent, &self.stage_name, AtFlags::REMOVEDIR);
    }
}

fn remove_contents(fd: &OwnedFd) {
    let Ok(nodes) = Dir::read_from(fd) else {
        return;
    };
    for node in nodes.flatten() {
        let name = node.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        if let Ok(dir) = fs::openat(fd, name, DIR_OPEN, Mode::empty()) {
            remove_contents(&dir);
            let _ = fs::unlinkat(fd, name, AtFlags::REMOVEDIR);
        } else {
            let _ = fs::unlinkat(fd, name, AtFlags::empty());
        }
    }
}
