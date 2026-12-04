//! The daemon and its limit on open files. launchd starts it allowed 256, and every client connection is one: out of
//! file descriptors, it must keep serving, not exit (as it did on the machine it was first switched on, and launchd
//! restarted it into the same state every 10 s).
#![cfg(unix)]

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::{net::UnixStream, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos();
    // Short: a Unix socket's path has room for about 100 bytes.
    let dir = PathBuf::from("/tmp").join(format!("rn-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(dir.join("home")).unwrap();
    dir
}

/// A daemon in `dir`, outside any team, its limit on open files set to `soft` and `hard` before it starts.
fn daemon(dir: &Path, soft: u64, hard: u64) -> Child {
    let log = std::fs::File::create(dir.join("daemon.log")).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_reason-network"));
    cmd.arg("daemon")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir.join("home"))
        .env("REASON_NETWORK_HOME", dir.join("state"))
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("REASON_NETWORK_NO_SERVICE", "1")
        .env("REASON_NETWORK_NO_TRAY", "1")
        .env("REASON_NETWORK_NO_UPDATE", "1")
        .env("REASON_NETWORK_NO_MDNS", "1")
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log);
    // SAFETY: only setrlimit runs between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            let lim = libc::rlimit { rlim_cur: soft as libc::rlim_t, rlim_max: hard as libc::rlim_t };
            if libc::setrlimit(libc::RLIMIT_NOFILE, &lim) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while UnixStream::connect(socket(dir)).is_err() {
        assert!(child.try_wait().unwrap().is_none(), "the daemon exited: {}", log_of(dir));
        assert!(Instant::now() < deadline, "the daemon never listened: {}", log_of(dir));
        std::thread::sleep(Duration::from_millis(50));
    }
    child
}

fn socket(dir: &Path) -> PathBuf {
    dir.join("state").join("network.sock")
}

fn log_of(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("daemon.log")).unwrap_or_default()
}

/// A request's answer, on a connection of its own: an empty line if the connection closed before one came.
fn ask(dir: &Path, request: &str) -> std::io::Result<String> {
    let mut s = UnixStream::connect(socket(dir))?;
    s.set_read_timeout(Some(Duration::from_secs(15)))?;
    writeln!(s, "{request}")?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line)?;
    Ok(line)
}

fn stop(mut child: Child, dir: &Path) {
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn out_of_file_descriptors_the_daemon_keeps_serving() {
    let dir = scratch("files");
    // Room for what it opens to start and a few connections; it can't raise a hard limit.
    let child = daemon(&dir, 48, 48);
    // More connections than it can take: the rest wait unaccepted, and accepting fails for lack of descriptors.
    let held: Vec<UnixStream> = (0..80).filter_map(|_| UnixStream::connect(socket(&dir)).ok()).collect();
    assert!(held.len() > 48, "only {} connected", held.len());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !log_of(&dir).contains("the local socket: can't accept connections") {
        assert!(Instant::now() < deadline, "accepting never failed: {}", log_of(&dir));
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_secs(2));
    let mut child = child;
    assert!(child.try_wait().unwrap().is_none(), "the daemon exited: {}", log_of(&dir));
    // Once they go, it serves again. On macOS the kernel closes a connection the daemon fails to accept for want of a
    // descriptor (Linux leaves it waiting), and while the daemon works through the ones left waiting it can run out for
    // a moment again: a request whose connection is closed before an answer comes is asked again.
    drop(held);
    let deadline = Instant::now() + Duration::from_secs(15);
    let answer = loop {
        match ask(&dir, r#"{"id":7,"op":"team"}"#) {
            Ok(answer) if !answer.is_empty() => break answer,
            other => assert!(Instant::now() < deadline, "no answer: {other:?}\n{}", log_of(&dir)),
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    assert!(answer.contains(r#""id":7"#), "{answer}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !log_of(&dir).contains("the local socket: accepting connections again") {
        assert!(Instant::now() < deadline, "{}", log_of(&dir));
        std::thread::sleep(Duration::from_millis(100));
    }
    stop(child, &dir);
}

#[test]
fn the_daemon_raises_its_limit_on_open_files() {
    let dir = scratch("limit");
    let child = daemon(&dir, 64, 2048);
    assert!(log_of(&dir).contains("open files: raised the limit from 64 to 2048"), "{}", log_of(&dir));
    stop(child, &dir);
    // Up to 4096: a higher hard limit (this process's, which it can't raise) stays a ceiling it doesn't reach for.
    let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: getrlimit only writes the struct passed.
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) }, 0);
    let hard = lim.rlim_max;
    if hard > 4096 {
        let dir = scratch("limit");
        let child = daemon(&dir, 256, hard);
        assert!(log_of(&dir).contains("open files: raised the limit from 256 to 4096"), "{}", log_of(&dir));
        stop(child, &dir);
    }
}
