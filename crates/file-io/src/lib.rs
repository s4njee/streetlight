//! Descriptor-relative filesystem adapters for locally selected transfer items.
//! The wire protocol never resolves a peer-supplied OS path.
#![cfg(any(unix, windows))]

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::SystemTime;

use streetlight_proto::transfer::{CHUNK_BYTES, Failure};

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
#[cfg(unix)]
pub use unix::Destination;
#[cfg(windows)]
pub use windows::Destination;

type Result<T> = std::result::Result<T, Failure>;

struct SourceFile {
    file: File,
    size: u64,
    modified: Option<SystemTime>,
}

impl SourceFile {
    fn unchanged(&self) -> Result<()> {
        let meta = self.file.metadata().map_err(|_| Failure::Io)?;
        if meta.len() == self.size && meta.modified().ok() == self.modified {
            Ok(())
        } else {
            Err(Failure::SourceChanged)
        }
    }
}

pub struct Source(Vec<Option<SourceFile>>);

impl Source {
    pub fn read(&mut self, index: u16, offset: u64, count: usize) -> Result<Vec<u8>> {
        let source = self
            .0
            .get_mut(usize::from(index))
            .and_then(Option::as_mut)
            .ok_or(Failure::InvalidChunk)?;
        if !(1..=CHUNK_BYTES).contains(&count)
            || offset
                .checked_add(count as u64)
                .is_none_or(|end| end > source.size)
        {
            return Err(Failure::InvalidChunk);
        }
        source.unchanged()?;
        let mut bytes = vec![0; count];
        source
            .file
            .seek(SeekFrom::Start(offset))
            .map_err(|_| Failure::Io)?;
        source.file.read_exact(&mut bytes).map_err(|err| {
            if err.kind() == std::io::ErrorKind::UnexpectedEof {
                Failure::SourceChanged
            } else {
                Failure::Io
            }
        })?;
        source.unchanged()?;
        Ok(bytes)
    }

    pub fn unchanged(&self) -> Result<()> {
        self.0.iter().flatten().try_for_each(SourceFile::unchanged)
    }
}
/// Snapshot an explicitly chosen source or export a complete staged item.
/// Publishes under its own name (or an explicit alternate name) without overwrite.
pub fn copy_local(
    source: &Path,
    directory: &Path,
    name: Option<&str>,
    progress: &dyn Fn(u64, u64) -> bool,
) -> Result<()> {
    let (mut source, manifest) = Source::open(source)?;
    let total = manifest.validate()?;
    let mut done = 0;
    if !progress(done, total) {
        return Err(Failure::Cancelled);
    }
    let mut destination =
        Destination::in_directory(directory, name.unwrap_or(&manifest.name), &manifest)?;
    for index in 0..manifest.extent() as u16 {
        let Some(size) = manifest.file_size(index) else {
            continue;
        };
        let mut offset = 0;
        while offset < size {
            let count = (size - offset).min(CHUNK_BYTES as u64) as usize;
            let bytes = source.read(index, offset, count)?;
            destination.write(index, &bytes)?;
            offset += count as u64;
            done += count as u64;
            if !progress(done, total) {
                return Err(Failure::Cancelled);
            }
        }
    }
    source.unchanged()?;
    destination.publish(&|| progress(done, total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs as disk;

    #[test]
    fn copies_multi_chunk_folder_without_clobbering_existing_name() {
        let scratch = tempfile::tempdir().unwrap();
        let source = scratch.path().join("source");
        let output = scratch.path().join("output");
        disk::create_dir_all(source.join("資料/Empty")).unwrap();
        disk::create_dir(&output).unwrap();
        disk::create_dir(output.join("source")).unwrap();
        disk::write(output.join("source/original"), b"untouched").unwrap();
        let data = vec![0xa5; CHUNK_BYTES * 2 + 16];
        disk::write(source.join("資料/data.bin"), &data).unwrap();
        assert_eq!(
            copy_local(&source, &output, None, &|_, _| true),
            Err(Failure::DestinationExists)
        );
        assert_eq!(
            disk::read(output.join("source/original")).unwrap(),
            b"untouched"
        );
        copy_local(&source, &output, Some("new-copy"), &|_, _| true).unwrap();
        assert_eq!(
            disk::read(output.join("new-copy/資料/data.bin")).unwrap(),
            data
        );
        assert!(output.join("new-copy/資料/Empty").is_dir());
    }

    #[test]
    fn refuses_links_and_removes_partial_staging_on_cancellation() {
        let scratch = tempfile::tempdir().unwrap();
        let source = scratch.path().join("source");
        let output = scratch.path().join("output");
        disk::create_dir(&source).unwrap();
        disk::create_dir(&output).unwrap();
        let outside = scratch.path().join("outside");
        disk::write(&outside, b"private").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, source.join("linked")).unwrap();
            assert_eq!(
                copy_local(&source, &output, None, &|_, _| true),
                Err(Failure::InvalidManifest)
            );
            disk::remove_file(source.join("linked")).unwrap();
        }
        disk::hard_link(&outside, source.join("hardlink")).unwrap();
        assert_eq!(
            copy_local(&source, &output, None, &|_, _| true),
            Err(Failure::InvalidManifest)
        );
        disk::remove_file(source.join("hardlink")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&output, scratch.path().join("unsafe-output")).unwrap();
            assert!(
                copy_local(
                    &source,
                    &scratch.path().join("unsafe-output"),
                    None,
                    &|_, _| true
                )
                .is_err()
            );
        }
        disk::write(source.join("normal"), vec![0; CHUNK_BYTES * 2]).unwrap();
        assert_eq!(
            copy_local(&source, &output, None, &|done, _| done < CHUNK_BYTES as u64),
            Err(Failure::Cancelled)
        );
        assert_eq!(disk::read_dir(output).unwrap().count(), 0);
    }
}
