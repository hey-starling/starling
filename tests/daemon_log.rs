//! Exercise rotation through the real daemon, with only disposable local state and no team.
#![cfg(unix)]

use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Daemon {
    child: Child,
    root: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn a_daemon_keeps_logging_and_serving_after_rotating_its_inherited_stderr() {
    let root = PathBuf::from("/tmp").join(format!("rn-log-{}", ulid::Ulid::generate()));
    let state = root.join("state");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir(root.join("home")).unwrap();
    let path = state.join("daemon.log");
    // Deliberately not append mode: truncation also has to reset the inherited writer's offset.
    let mut log = File::create(&path).unwrap();
    log.write_all(b"previous daemon log\n").unwrap();
    for _ in 0..160 {
        log.write_all(&[b'x'; 65536]).unwrap();
    }
    let child = Command::new(env!("CARGO_BIN_EXE_reason-network"))
        .arg("daemon")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.join("home"))
        .env("REASON_NETWORK_HOME", &state)
        .env("CLAUDE_CONFIG_DIR", root.join("claude"))
        .env("REASON_NETWORK_NO_SERVICE", "1")
        .env("REASON_NETWORK_NO_TRAY", "1")
        .env("REASON_NETWORK_NO_UPDATE", "1")
        .env("REASON_NETWORK_NO_MDNS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap();
    let mut daemon = Daemon { child, root };
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut stream = loop {
        assert!(daemon.child.try_wait().unwrap().is_none(), "isolated daemon exited");
        if fs::metadata(&path).unwrap().len() < 1024 * 1024
            && fs::read_to_string(&path).unwrap().contains("rotated daemon.log")
            && let Ok(stream) = UnixStream::connect(state.join("network.sock"))
        {
            break stream;
        }
        assert!(Instant::now() < deadline, "the daemon did not rotate its log and start serving");
        std::thread::sleep(Duration::from_millis(50));
    };
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    writeln!(stream, r#"{{"id":7,"op":"team"}}"#).unwrap();
    let mut reply = String::new();
    BufReader::new(&stream).read_line(&mut reply).unwrap();
    assert!(reply.contains(r#""id":7"#), "{reply}");
    let mut prefix = [0; 20];
    File::open(path.with_extension("log.1")).unwrap().read_exact(&mut prefix).unwrap();
    assert_eq!(&prefix, b"previous daemon log\n");
    let current = fs::read(&path).unwrap();
    assert!(!current.contains(&0), "the inherited stderr wrote a sparse hole after truncation");
    assert!(!path.with_extension("log.tmp").exists());
}
