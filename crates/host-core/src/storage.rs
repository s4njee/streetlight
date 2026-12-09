use std::{io::{self, Write}, path::Path};

pub fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(directory)?;
    let temporary = directory.join(format!(".streetlight-{:016x}.next", rand::random::<u64>()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    let result = file.write_all(data).and_then(|()| file.sync_all()).and_then(|()| std::fs::rename(&temporary, path));
    if result.is_err() { let _ = std::fs::remove_file(temporary); }
    result
}
