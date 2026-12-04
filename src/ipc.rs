//! The daemon's local socket: a Unix socket, or a named pipe on Windows.

use crate::paths;
use anyhow::{Context, Result};
use std::io;

#[cfg(unix)]
pub use tokio::net::UnixStream as Stream;
#[cfg(windows)]
pub use tokio::net::windows::named_pipe::NamedPipeClient as Stream;

/// The daemon's end of a client's connection.
#[cfg(unix)]
pub use tokio::net::UnixStream as Accepted;
#[cfg(windows)]
pub use tokio::net::windows::named_pipe::NamedPipeServer as Accepted;

#[cfg(unix)]
pub async fn connect() -> io::Result<Stream> {
    Stream::connect(paths::socket()).await
}

#[cfg(windows)]
pub async fn connect() -> io::Result<Stream> {
    use std::os::windows::io::AsRawHandle;
    use tokio::net::windows::named_pipe::ClientOptions;
    let mut tries = 0;
    let pipe = loop {
        match ClientOptions::new().open(paths::socket()) {
            // Every instance is taken for a moment while the daemon opens the next one.
            Err(e)
                if e.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_PIPE_BUSY as i32) && tries < 20 =>
            {
                tries += 1
            }
            r => break r?,
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    };
    // Anyone on the machine can make a pipe by that name: talk only to the daemon that holds our lock.
    let mut server = 0;
    // SAFETY: asks about the pipe handle we hold.
    unsafe { windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut server) };
    if crate::client::running_daemon() != Some(server) {
        return Err(io::Error::other(format!("{} is not this user's network daemon", paths::socket().display())));
    }
    Ok(pipe)
}

/// The longest request a client may send, as one line: a message with its text files from an older client (64 KB of text, 512 KB of
/// files) takes
/// well under it, even escaped. Past it the connection is dropped, rather than read on into memory.
pub const MAX_LINE: usize = 4 << 20;

/// The next line a client sent, without its end; `None` once it sent all. An error past `MAX_LINE`, or for what isn't
/// UTF-8.
pub async fn read_line<R: tokio::io::AsyncBufRead + Unpin>(r: &mut R) -> io::Result<Option<String>> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt};
    let mut buf = Vec::new();
    if r.take(MAX_LINE as u64 + 1).read_until(b'\n', &mut buf).await? == 0 {
        return Ok(None);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    } else if buf.len() > MAX_LINE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a request over {} MB", MAX_LINE >> 20)));
    }
    String::from_utf8(buf).map(Some).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Where the daemon takes connections. Only the daemon holding the lock opens it.
pub struct Listener(#[cfg(unix)] tokio::net::UnixListener, #[cfg(windows)] Accepted);

impl Listener {
    #[cfg(unix)]
    pub fn bind() -> Result<Self> {
        let sock = paths::socket();
        paths::ensure_socket_dir()?;
        let listener = bind_socket(&sock)?;
        paths::link_legacy_socket(&sock);
        Ok(Listener(listener))
    }

    /// The first instance of the pipe, so nobody else holds its name.
    #[cfg(windows)]
    pub fn bind() -> Result<Self> {
        Ok(Listener(pipe(true).with_context(|| format!("creating {}", paths::socket().display()))?))
    }

    #[cfg(unix)]
    pub async fn accept(&mut self) -> io::Result<Accepted> {
        Ok(self.0.accept().await?.0)
    }

    /// Each client gets an instance of its own: once one connects, the next waits for whoever comes after.
    #[cfg(windows)]
    pub async fn accept(&mut self) -> io::Result<Accepted> {
        loop {
            let connected = self.0.connect().await;
            let this = std::mem::replace(&mut self.0, pipe(false)?);
            // One that left before we got to it is dropped.
            if connected.is_ok() {
                return Ok(this);
            }
        }
    }
}

#[cfg(unix)]
pub(crate) fn bind_socket(sock: &std::path::Path) -> Result<tokio::net::UnixListener> {
    if let Err(e) = std::fs::remove_file(sock)
        && e.kind() != io::ErrorKind::NotFound
    {
        return Err(e).with_context(|| format!("removing the old socket {}", sock.display()));
    }
    let listener = tokio::net::UnixListener::bind(sock).with_context(|| format!("binding {}", sock.display()))?;
    crate::util::chmod(sock, 0o600)?;
    Ok(listener)
}

#[cfg(windows)]
fn pipe(first: bool) -> io::Result<Accepted> {
    tokio::net::windows::named_pipe::ServerOptions::new().first_pipe_instance(first).create(paths::socket())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    struct SocketDir(std::path::PathBuf);

    #[cfg(unix)]
    impl SocketDir {
        fn new() -> Self {
            let dir = std::path::PathBuf::from("/tmp").join(format!("rn-bind-{}", ulid::Ulid::generate()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    #[cfg(unix)]
    impl Drop for SocketDir {
        fn drop(&mut self) {
            let _ = crate::util::chmod(&self.0, 0o700);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_missing_or_stale_socket_can_be_bound_and_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = SocketDir::new();
        let sock = dir.0.join("network.sock");
        for _ in 0..2 {
            let listener = bind_socket(&sock).unwrap();
            assert_eq!(std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(listener.local_addr().unwrap().as_pathname(), Some(sock.as_path()));
            drop(listener);
            assert!(sock.exists(), "the next bind replaces a stale socket");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_socket_path_that_cant_be_removed_reports_the_removal_error() {
        let dir = SocketDir::new();
        let sock = dir.0.join("network.sock");
        std::fs::create_dir(&sock).unwrap();
        let error = bind_socket(&sock).unwrap_err();
        assert!(error.to_string().contains("removing the old socket"), "{error:#}");
        let cause = error.downcast_ref::<io::Error>().unwrap();
        assert_ne!(cause.kind(), io::ErrorKind::AddrInUse);
        assert!(sock.is_dir(), "an existing directory must be left alone");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_read_only_socket_directory_reports_permission_denied_before_binding() {
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("permission fixture skipped for root");
            return;
        }
        let dir = SocketDir::new();
        let sock = dir.0.join("network.sock");
        drop(bind_socket(&sock).unwrap());
        crate::util::chmod(&dir.0, 0o500).unwrap();
        let error = bind_socket(&sock).unwrap_err();
        assert!(error.to_string().contains("removing the old socket"), "{error:#}");
        assert_eq!(error.downcast_ref::<io::Error>().unwrap().kind(), io::ErrorKind::PermissionDenied);
        assert!(sock.exists());
    }

    #[tokio::test]
    async fn a_request_is_a_line_of_at_most_max_line() {
        let lines = format!("{}\r\n{{\"id\":1}}\nlast", "x".repeat(MAX_LINE - 1));
        let mut r = tokio::io::BufReader::new(lines.as_bytes());
        assert_eq!(read_line(&mut r).await.unwrap().map(|l| l.len()), Some(MAX_LINE - 1));
        assert_eq!(read_line(&mut r).await.unwrap().as_deref(), Some("{\"id\":1}"));
        assert_eq!(read_line(&mut r).await.unwrap().as_deref(), Some("last"));
        assert_eq!(read_line(&mut r).await.unwrap(), None);
        // One that doesn't end in time is cut off there, not read on to its end.
        let endless = "x".repeat(MAX_LINE * 3);
        let mut r = tokio::io::BufReader::new(endless.as_bytes());
        assert_eq!(read_line(&mut r).await.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(r.get_ref().len() >= MAX_LINE, "read on past the limit");
        let mut r = tokio::io::BufReader::new(&b"\xff\n"[..]);
        assert_eq!(read_line(&mut r).await.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}
