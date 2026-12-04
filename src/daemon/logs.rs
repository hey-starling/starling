//! Size rotation of the daemon's stderr file, keeping inherited service handles on the current log.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    path::Path,
    time::Duration,
};

const MAX_BYTES: u64 = 10 * 1024 * 1024;
const CHECK_EVERY: Duration = Duration::from_secs(10);

pub(super) async fn run() {
    let mut warned = false;
    loop {
        let result = match tokio::task::spawn_blocking(|| rotate(&crate::paths::log(), MAX_BYTES)).await {
            Ok(r) => r,
            Err(e) => Err(io::Error::other(e)),
        };
        match result {
            Ok(rotated) => {
                warned = false;
                if rotated {
                    log("rotated daemon.log; keeping up to two previous logs");
                }
            }
            Err(e) if !warned => {
                log(&format!("could not rotate daemon.log: {e}; will try again"));
                warned = true;
            }
            Err(_) => {}
        }
        tokio::time::sleep(CHECK_EVERY).await;
    }
}

fn log(msg: &str) {
    // A full disk can make stderr fail too; reporting a rotation failure must not stop the retry loop.
    let _ = writeln!(io::stderr(), "[{}] {msg}", crate::util::now_ms());
}

fn large(path: &Path, limit: u64) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(m) => Ok(m.len() >= limit),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn rotate(path: &Path, limit: u64) -> io::Result<bool> {
    if !large(path, limit)? {
        return Ok(false);
    }
    // Every daemon/net/relay log uses Rust's stderr lock. Keep their writes out of the copy/truncate window.
    let stderr = io::stderr();
    let mut locked = stderr.lock();
    locked.flush()?;
    #[cfg(unix)]
    let file = File::from(std::os::fd::AsFd::as_fd(&stderr).try_clone_to_owned()?);
    #[cfg(windows)]
    let file = File::from(std::os::windows::io::AsHandle::as_handle(&stderr).try_clone_to_owned()?);
    let mut writer = file.metadata()?.is_file().then_some(file);
    rotate_file(path, limit, writer.as_mut())
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

fn rotate_file(path: &Path, limit: u64, mut writer: Option<&mut File>) -> io::Result<bool> {
    if !large(path, limit)? {
        return Ok(false);
    }
    let mut current = OpenOptions::new().read(true).write(true).open(path)?;
    if let Some(w) = writer.as_mut() {
        // A foreground redirection may not use append mode. Its shared offset must follow the truncation too.
        w.seek(SeekFrom::End(0))?;
    }
    let one = path.with_extension("log.1");
    let two = path.with_extension("log.2");
    let temp = path.with_extension("log.tmp");
    remove(&temp)?;
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut archive = options.open(&temp)?;
        io::copy(&mut current, &mut archive)?;
        drop(archive);
        remove(&two)?;
        match fs::rename(&one, &two) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            r => r?,
        }
        fs::rename(&temp, &one)?;
        // Renaming the active file would leave launchd and inherited handles writing into an old archive.
        // Only truncate once its complete contents have been saved.
        current.set_len(0)?;
        if let Some(w) = writer {
            w.seek(SeekFrom::End(0))?;
        }
        Ok(true)
    })();
    let _ = remove(&temp);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("reason-network-logs-{}", ulid::Ulid::generate()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn log(&self) -> std::path::PathBuf {
            self.0.join("daemon.log")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_missing_or_small_log_is_left_alone_and_the_threshold_rotates() {
        let dir = Scratch::new();
        let path = dir.log();
        assert!(!rotate_file(&path, 8, None).unwrap());
        assert!(!path.exists());
        fs::write(&path, b"1234567").unwrap();
        assert!(!rotate_file(&path, 8, None).unwrap());
        fs::write(&path, b"12345678").unwrap();
        assert!(rotate_file(&path, 8, None).unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"");
        assert_eq!(fs::read(path.with_extension("log.1")).unwrap(), b"12345678");
    }

    #[test]
    fn repeated_rotations_keep_only_the_two_most_recent_archives() {
        let dir = Scratch::new();
        let path = dir.log();
        for n in 0..20 {
            fs::write(&path, format!("log {n}")).unwrap();
            assert!(rotate_file(&path, 1, None).unwrap());
        }
        assert_eq!(fs::read_to_string(path.with_extension("log.1")).unwrap(), "log 19");
        assert_eq!(fs::read_to_string(path.with_extension("log.2")).unwrap(), "log 18");
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 3);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(path.with_extension("log.1")).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn inherited_append_and_non_append_writers_keep_writing_to_the_current_log_without_holes() {
        for append in [false, true] {
            let dir = Scratch::new();
            let path = dir.log();
            let mut writer =
                OpenOptions::new().create(true).write(true).append(append).truncate(!append).open(&path).unwrap();
            writer.write_all(b"before rotation").unwrap();
            let mut inherited = writer.try_clone().unwrap();
            assert!(rotate_file(&path, 1, Some(&mut inherited)).unwrap());
            writer.write_all(b"after rotation").unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"after rotation");
            assert_eq!(fs::read(path.with_extension("log.1")).unwrap(), b"before rotation");
        }
    }

    #[test]
    fn a_failed_archive_keeps_the_current_log_and_can_be_retried() {
        let dir = Scratch::new();
        let path = dir.log();
        fs::write(&path, b"keep this log").unwrap();
        // An occupied archive path fails consistently on Unix and Windows, without relying on chmod/root.
        let blocked = path.with_extension("log.2");
        fs::create_dir(&blocked).unwrap();
        assert!(rotate_file(&path, 1, None).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"keep this log");
        assert!(!path.with_extension("log.tmp").exists());
        fs::remove_dir(&blocked).unwrap();
        fs::write(path.with_extension("log.tmp"), b"an interrupted archive").unwrap();
        assert!(rotate_file(&path, 1, None).unwrap());
        assert_eq!(fs::read(path.with_extension("log.1")).unwrap(), b"keep this log");
    }
}
