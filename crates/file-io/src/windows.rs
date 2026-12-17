use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::mem::{offset_of, size_of, size_of_val};
use std::os::windows::{
    fs::OpenOptionsExt,
    io::{AsRawHandle, FromRawHandle},
};
use std::path::Path;
use std::ptr::{null, null_mut};

use streetlight_proto::transfer::{
    Contents, Entry, EntryKind, Failure, MAX_DEPTH, MAX_ENTRIES, Manifest, valid_name,
};
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_DIRECTORY_FILE, FILE_DISPOSITION_INFORMATION, FILE_NAMES_INFORMATION,
    FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION,
    FILE_RENAME_INFORMATION_0, FILE_SYNCHRONOUS_IO_NONALERT, FileDispositionInformation,
    FileNamesInformation, FileRenameInformation, NtCreateFile, NtQueryDirectoryFile,
    NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    LocalFree, NTSTATUS, OBJ_CASE_INSENSITIVE, STATUS_DIRECTORY_NOT_EMPTY, STATUS_NO_MORE_FILES,
    STATUS_NO_SUCH_FILE, STATUS_OBJECT_NAME_COLLISION, STATUS_OBJECT_NAME_NOT_FOUND,
    UNICODE_STRING,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_DESCRIPTOR;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK, GetFileInformationByHandle, GetFileType,
    SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use crate::{Result, Source, SourceFile};

const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

fn disk_error(status: NTSTATUS) -> Failure {
    match status {
        STATUS_OBJECT_NAME_COLLISION | STATUS_DIRECTORY_NOT_EMPTY => Failure::DestinationExists,
        _ => Failure::Io,
    }
}

fn name_parent(path: &Path) -> Result<(&str, File)> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| valid_name(name))
        .ok_or(Failure::InvalidManifest)?;
    let parent = path.parent().ok_or(Failure::InvalidManifest)?;
    Ok((name, open_directory(parent, false)?))
}

fn open_directory(path: &Path, nofollow: bool) -> Result<File> {
    if !path.is_absolute() {
        return Err(Failure::InvalidManifest);
    }
    let mut flags = FILE_FLAG_BACKUP_SEMANTICS;
    if nofollow {
        flags |= FILE_FLAG_OPEN_REPARSE_POINT;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)
        .map_err(|_| Failure::Io)?;
    if attributes(&file)?.dwFileAttributes
        & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
        != FILE_ATTRIBUTE_DIRECTORY
    {
        return Err(Failure::InvalidManifest);
    }
    Ok(file)
}

fn attributes(file: &File) -> Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The file and the output buffer are live for both synchronous calls.
    if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK
        || unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
    {
        return Err(Failure::Io);
    }
    Ok(info)
}

// All names passed here are individual validated components or fixed internal names.
// NtCreateFile resolves the name relative to the open directory, with the final
// reparse point opened as an object instead of traversed.
fn open_at(
    parent: &File,
    name: &str,
    access: u32,
    share: u32,
    disposition: u32,
    options: u32,
    security: *const SECURITY_DESCRIPTOR,
) -> std::result::Result<File, NTSTATUS> {
    let wide: Vec<u16> = name.encode_utf16().collect();
    let length = size_of_val(wide.as_slice()) as u16;
    let name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: wide.as_ptr().cast_mut(),
    };
    let object = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: security,
        SecurityQualityOfService: null(),
    };
    let mut handle = null_mut();
    let mut io = IO_STATUS_BLOCK::default();
    // All pointers stay live until the synchronous open returns.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE,
            &object,
            &mut io,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            disposition,
            options | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        )
    };
    if status < 0 {
        return Err(status);
    }
    // The successful call returned a new owned file handle.
    Ok(unsafe { File::from_raw_handle(handle) })
}

fn entry_names(dir: &File, limit: usize) -> Result<Vec<String>> {
    const HEADER: usize = offset_of!(FILE_NAMES_INFORMATION, FileName);
    // A Windows component contains at most 255 UTF-16 code units. The
    // u32 backing storage provides the native structure's required alignment.
    let mut buffer = [0u32; (HEADER + 255 * 2).div_ceil(4)];
    let mut restart = true;
    let mut names = Vec::new();
    loop {
        let mut io = IO_STATUS_BLOCK::default();
        // The directory was opened with synchronous I/O. The output is one entry.
        let status = unsafe {
            NtQueryDirectoryFile(
                dir.as_raw_handle(),
                null_mut(),
                None,
                null(),
                &mut io,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer) as u32,
                FileNamesInformation,
                true,
                null(),
                restart,
            )
        };
        if status == STATUS_NO_MORE_FILES {
            break;
        }
        if status < 0 {
            return Err(disk_error(status));
        }
        restart = false;
        let bytes = buffer[2] as usize;
        if bytes % 2 != 0
            || HEADER + bytes > io.Information
            || HEADER + bytes > size_of_val(&buffer)
        {
            return Err(Failure::Io);
        }
        // The byte count and alignment were checked above.
        let units = unsafe {
            std::slice::from_raw_parts(
                buffer.as_ptr().cast::<u8>().add(HEADER).cast::<u16>(),
                bytes / 2,
            )
        };
        let name = String::from_utf16(units).map_err(|_| Failure::InvalidManifest)?;
        if matches!(name.as_str(), "." | "..") {
            continue;
        }
        if !valid_name(&name) {
            return Err(Failure::InvalidManifest);
        }
        if names.len() == limit {
            return Err(Failure::TooLarge);
        }
        names.push(name);
    }
    names.sort_unstable();
    Ok(names)
}

fn source_node(parent: &File, name: &str) -> Result<(File, BY_HANDLE_FILE_INFORMATION)> {
    let file = open_at(
        parent,
        name,
        FILE_GENERIC_READ,
        SHARE_ALL,
        FILE_OPEN,
        0,
        null(),
    )
    .map_err(|_| Failure::InvalidManifest)?;
    let info = attributes(&file)?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(Failure::InvalidManifest);
    }
    Ok((file, info))
}

fn source_file(file: File, info: &BY_HANDLE_FILE_INFORMATION) -> Result<SourceFile> {
    if info.nNumberOfLinks != 1 {
        return Err(Failure::InvalidManifest);
    }
    let meta = file.metadata().map_err(|_| Failure::Io)?;
    Ok(SourceFile {
        file,
        size: meta.len(),
        modified: meta.modified().ok(),
    })
}

impl Source {
    pub fn open(path: &Path) -> Result<(Self, Manifest)> {
        let (name, parent) = name_parent(path)?;
        let (file, info) = source_node(&parent, name)?;
        let mut source = Self(Vec::new());
        let contents = if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            let mut entries = Vec::new();
            source.tree(
                &file,
                info.dwVolumeSerialNumber,
                &mut Vec::new(),
                &mut entries,
            )?;
            Contents::Folder(entries)
        } else {
            let file = source_file(file, &info)?;
            let size = file.size;
            source.0.push(Some(file));
            Contents::File { size }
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
        dir: &File,
        volume: u32,
        prefix: &mut Vec<String>,
        entries: &mut Vec<Entry>,
    ) -> Result<()> {
        for name in entry_names(dir, MAX_ENTRIES - entries.len())? {
            if entries.len() >= MAX_ENTRIES || prefix.len() >= MAX_DEPTH {
                return Err(Failure::TooLarge);
            }
            let (file, info) = source_node(dir, &name)?;
            if info.dwVolumeSerialNumber != volume {
                return Err(Failure::InvalidManifest);
            }
            prefix.push(name);
            if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
                entries.push(Entry {
                    path: prefix.clone(),
                    kind: EntryKind::Directory,
                });
                self.0.push(None);
                self.tree(&file, volume, prefix, entries)?;
            } else {
                let file = source_file(file, &info)?;
                entries.push(Entry {
                    path: prefix.clone(),
                    kind: EntryKind::File { size: file.size },
                });
                self.0.push(Some(file));
            }
            prefix.pop();
        }
        Ok(())
    }
}

struct StageSecurity(*mut c_void);

impl StageSecurity {
    fn owner_only() -> Result<Self> {
        // Protect the staging directory and inherit owner/system access on its children.
        let sddl: Vec<_> = "D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)"
            .encode_utf16()
            .chain([0])
            .collect();
        let mut descriptor = null_mut();
        // The input is NUL-terminated. Windows allocates the output on success.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(Failure::Io);
        }
        Ok(Self(descriptor))
    }
}

impl Drop for StageSecurity {
    fn drop(&mut self) {
        // The conversion API allocates the descriptor with LocalAlloc.
        unsafe { LocalFree(self.0) };
    }
}

fn create_at(
    parent: &File,
    name: &str,
    dir: bool,
    security: *const SECURITY_DESCRIPTOR,
) -> Result<File> {
    open_at(
        parent,
        name,
        FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE,
        FILE_SHARE_READ | FILE_SHARE_DELETE,
        FILE_CREATE,
        if dir {
            FILE_DIRECTORY_FILE
        } else {
            FILE_NON_DIRECTORY_FILE
        },
        security,
    )
    .map_err(disk_error)
}

fn replace_existing(parent: &File, name: &str, allow_replace: bool) -> Result<bool> {
    match open_at(
        parent,
        name,
        FILE_READ_ATTRIBUTES,
        SHARE_ALL,
        FILE_OPEN,
        0,
        null(),
    ) {
        Ok(file)
            if allow_replace
                && attributes(&file)?.dwFileAttributes
                    & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                    == 0 =>
        {
            Ok(true)
        }
        Ok(_) => Err(Failure::DestinationExists),
        Err(STATUS_NO_SUCH_FILE | STATUS_OBJECT_NAME_NOT_FOUND) => Ok(false),
        Err(status) => Err(disk_error(status)),
    }
}

fn rename_at(file: &File, parent: &File, name: &str, replace: bool) -> Result<()> {
    #[repr(C)]
    struct Rename {
        head: FILE_RENAME_INFORMATION,
        tail: [u16; 255],
    }
    let count = name.encode_utf16().count();
    let mut data = Rename {
        head: FILE_RENAME_INFORMATION {
            Anonymous: FILE_RENAME_INFORMATION_0 {
                Flags: u32::from(replace),
            },
            RootDirectory: parent.as_raw_handle(),
            FileNameLength: (count * 2) as u32,
            FileName: [0],
        },
        tail: [0; 255],
    };
    // The name may extend into the structure's padding and trailing storage.
    let offset = offset_of!(FILE_RENAME_INFORMATION, FileName);
    let base = (&mut data as *mut Rename).cast::<u8>();
    // A validated name is at most 255 bytes of UTF-8, hence at most 255 UTF-16
    // units. The aligned trailing storage accommodates the entire name.
    unsafe {
        for (index, unit) in name.encode_utf16().enumerate() {
            base.add(offset).cast::<u16>().add(index).write(unit);
        }
    }
    let length = (offset + count * 2).max(size_of::<FILE_RENAME_INFORMATION>());
    let mut io = IO_STATUS_BLOCK::default();
    // Both handles and the full variable-length record stay live until return.
    let status = unsafe {
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut io,
            base.cast(),
            length as u32,
            FileRenameInformation,
        )
    };
    if status < 0 {
        return Err(disk_error(status));
    }
    Ok(())
}

fn delete_on_close(file: &File) {
    let mut io = IO_STATUS_BLOCK::default();
    let info = FILE_DISPOSITION_INFORMATION { DeleteFile: true };
    // The file has DELETE access and was created by this transfer.
    unsafe {
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut io,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
            FileDispositionInformation,
        );
    }
}

fn remove_contents(dir: &File, depth: usize) {
    let Ok(names) = entry_names(dir, MAX_ENTRIES) else {
        return;
    };
    for name in names {
        let Ok(child) = open_at(
            dir,
            &name,
            FILE_GENERIC_READ | DELETE,
            SHARE_ALL,
            FILE_OPEN,
            0,
            null(),
        ) else {
            continue;
        };
        if depth < MAX_DEPTH
            && attributes(&child).is_ok_and(|info| {
                info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                    == FILE_ATTRIBUTE_DIRECTORY
            })
        {
            remove_contents(&child, depth + 1);
        }
        delete_on_close(&child);
    }
}

struct StagedNode {
    file: File,
    directory: bool,
}

pub struct Destination {
    parent: File,
    stage: File,
    payload: Option<StagedNode>,
    entries: Vec<StagedNode>,
    name: String,
    replace: bool,
    published: bool,
}

impl Destination {
    pub fn prepare(path: &Path, manifest: &Manifest, replace: bool) -> Result<Self> {
        let (name, parent) = name_parent(path)?;
        Self::with_parent(parent, name, manifest, replace)
    }

    /// Create a transfer inside a directory selected locally with a system picker.
    pub fn in_directory(directory: &Path, name: &str, manifest: &Manifest) -> Result<Self> {
        Self::with_parent(open_directory(directory, true)?, name, manifest, false)
    }

    fn with_parent(parent: File, name: &str, manifest: &Manifest, replace: bool) -> Result<Self> {
        if !valid_name(name) {
            return Err(Failure::InvalidManifest);
        }
        manifest.validate()?;
        let directory = matches!(manifest.contents, Contents::Folder(_));
        let replace = replace_existing(&parent, name, replace && !directory)?;
        let security = StageSecurity::owner_only()?;
        let stage_name = format!(".streetlight-transfer-{:032x}", rand::random::<u128>());
        let stage = create_at(&parent, &stage_name, true, security.0.cast())?;
        let mut dest = Self {
            parent,
            stage,
            payload: None,
            entries: Vec::new(),
            name: name.into(),
            replace,
            published: false,
        };
        let payload = create_at(&dest.stage, "payload", directory, null())?;
        dest.payload = Some(StagedNode {
            file: payload,
            directory,
        });
        if let Contents::Folder(entries) = &manifest.contents {
            let root = &dest.payload.as_ref().unwrap().file;
            let mut directories: HashMap<&[String], usize> = HashMap::new();
            for entry in entries {
                let (name, parents) = entry.path.split_last().ok_or(Failure::InvalidManifest)?;
                let parent = if parents.is_empty() {
                    root
                } else {
                    &dest.entries[*directories.get(parents).ok_or(Failure::InvalidManifest)?].file
                };
                let directory = entry.kind == EntryKind::Directory;
                let file = create_at(parent, name, directory, null())?;
                if directory {
                    directories.insert(&entry.path, dest.entries.len());
                }
                dest.entries.push(StagedNode { file, directory });
            }
        }
        Ok(dest)
    }

    pub fn write(&mut self, index: u16, bytes: &[u8]) -> Result<()> {
        let node = match self.payload.as_mut() {
            Some(payload) if !payload.directory && index == 0 => Some(payload),
            _ => self.entries.get_mut(usize::from(index)),
        };
        if self.published {
            return Err(Failure::InvalidChunk);
        }
        node.filter(|node| !node.directory)
            .ok_or(Failure::InvalidChunk)?
            .file
            .write_all(bytes)
            .map_err(|_| Failure::Io)
    }

    pub fn publish(&mut self, allowed: &dyn Fn() -> bool) -> Result<()> {
        let payload = self
            .payload
            .as_ref()
            .filter(|_| !self.published)
            .ok_or(Failure::Io)?;
        for node in std::iter::once(payload)
            .chain(&self.entries)
            .filter(|node| !node.directory)
        {
            node.file.sync_all().map_err(|_| Failure::Io)?;
        }
        // NTFS directory renames can be blocked by open descendants.
        // The staging tree remains private and anchored by its root handle.
        self.entries.clear();
        let replace = self.replace && replace_existing(&self.parent, &self.name, true)?;
        if !allowed() {
            return Err(Failure::Denied);
        }
        rename_at(&payload.file, &self.parent, &self.name, replace)?;
        self.published = true;
        Ok(())
    }
}

impl Drop for Destination {
    fn drop(&mut self) {
        self.entries.clear();
        if let Some(payload) = self.payload.take()
            && !self.published
        {
            if payload.directory {
                remove_contents(&payload.file, 1);
            }
            delete_on_close(&payload.file);
        }
        delete_on_close(&self.stage);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process::Command};

    #[test]
    fn does_not_follow_junctions() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let output = temp.path().join("output");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&output).unwrap();
        fs::write(output.join("private.txt"), b"unrelated").unwrap();
        assert!(
            Command::new("cmd.exe")
                .args(["/C", "mklink", "/J", r"source\junction", "output"])
                .current_dir(temp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert_eq!(Source::open(&source).err(), Some(Failure::InvalidManifest));
        let manifest = Manifest {
            name: "received".into(),
            contents: Contents::File { size: 0 },
        };
        assert_eq!(
            Destination::in_directory(&source.join("junction"), &manifest.name, &manifest).err(),
            Some(Failure::InvalidManifest)
        );
        assert_eq!(fs::read_dir(output).unwrap().count(), 1);
        fs::remove_dir(source.join("junction")).unwrap();
    }

    #[test]
    fn folder_publish_preserves_a_destination_created_after_approval() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("output");
        let manifest = Manifest {
            name: "output".into(),
            contents: Contents::Folder(vec![Entry {
                path: vec!["content".into()],
                kind: EntryKind::File { size: 5 },
            }]),
        };
        let mut dest = Destination::prepare(&path, &manifest, false).unwrap();
        dest.write(0, b"offer").unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("original"), b"keep").unwrap();
        assert_eq!(dest.publish(&|| true), Err(Failure::DestinationExists));
        drop(dest);
        assert_eq!(fs::read(path.join("original")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }
}
