//! A daemon of an older engine holding the state folder (as a session opened before the switch starts one whenever none
//! answers it) doesn't keep it: this one asks it to exit, stops it if it stays, and takes its place. One of its own
//! keeps it. The older daemon here is a stand-in: it holds the lock, and answers as 0.12.3 does (a request it doesn't
//! know is a bad one; `shutdown`, it exits), or, stubborn, takes no `shutdown` nor SIGTERM.
#![cfg(unix)]

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const STAND_IN: &str = include_str!("../src/testdata/stand-in-daemon.py");

struct Home {
    dir: PathBuf,
    children: Vec<Child>,
}

impl Home {
    fn new(name: &str) -> Home {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos();
        // Short: a Unix socket's path has room for about 100 bytes.
        let dir = PathBuf::from("/tmp").join(format!("rn-{name}-{}-{nanos}", std::process::id()));
        for d in ["home", "state"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        std::fs::write(dir.join("state/config.toml"), "person = 'alex'\nlan = false\ntray = false\nreason = false\n")
            .unwrap();
        Home { dir, children: Vec::new() }
    }

    fn state(&self) -> PathBuf {
        self.dir.join("state")
    }

    /// The older daemon's stand-in, once it holds the lock and listens.
    fn older(&mut self, stubborn: bool) -> u32 {
        let child = Command::new("python3")
            .args(["-c", STAND_IN, &self.state().display().to_string(), if stubborn { "stubborn" } else { "polite" }])
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        self.children.push(child);
        until("the stand-in listens", Duration::from_secs(10), || self.state().join(format!("{pid}.ready")).exists());
        pid
    }

    /// This engine's daemon (`service`: as its login service starts it).
    fn daemon(&mut self, service: bool) -> u32 {
        let log = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join("daemon.log")).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_reason-network"))
            .arg("daemon")
            .args(service.then_some("--service"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.dir.join("home"))
            .env("REASON_NETWORK_HOME", self.state())
            .env("CLAUDE_CONFIG_DIR", self.dir.join("claude"))
            .env("REASON_NETWORK_NO_SERVICE", "1")
            .env("REASON_NETWORK_NO_TRAY", "1")
            .env("REASON_NETWORK_NO_UPDATE", "1")
            .env("REASON_NETWORK_NO_MDNS", "1")
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        let pid = child.id();
        self.children.push(child);
        pid
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("daemon.log")).unwrap_or_default()
    }

    /// What the daemon serving this state answers to `version`, if one does.
    fn version(&self) -> Option<serde_json::Value> {
        let mut s = UnixStream::connect(self.state().join("network.sock")).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        writeln!(s, r#"{{"id":1,"op":"version"}}"#).ok()?;
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).ok()?;
        serde_json::from_str(&line).ok()
    }

    /// The pid in the lock file (whoever wrote it last).
    fn lock_pid(&self) -> Option<u32> {
        std::fs::read_to_string(self.state().join("daemon.lock")).ok()?.trim().parse().ok()
    }

    fn exited(&mut self, pid: u32) -> bool {
        let child = self.children.iter_mut().find(|c| c.id() == pid).unwrap();
        child.try_wait().unwrap().is_some()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        for c in &mut self.children {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn until(what: &str, wait: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + wait;
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn serves_this_engine(home: &Home, pid: u32) -> bool {
    home.version().is_some_and(|v| v["result"]["engine"] == "maxgent-ai/reason" && v["result"]["pid"] == pid)
}

#[test]
fn the_service_takes_over_from_an_older_daemon_that_exits_when_asked() {
    let mut home = Home::new("takeover");
    let older = home.older(false);
    let ours = home.daemon(true);
    until("this engine serves", Duration::from_secs(20), || serves_this_engine(&home, ours));
    assert!(home.exited(older), "the older daemon is gone");
    assert_eq!(home.lock_pid(), Some(ours));
    let log = home.log();
    assert!(log.contains(&format!("the daemon running (pid {older}")), "{log}");
    assert!(log.contains("is not this engine") && log.contains("asking it to exit"), "{log}");
    assert!(log.contains(&format!("took over the lock from pid {older}")) && !log.contains("stopping it"), "{log}");
}

#[test]
fn a_daemon_started_by_hand_takes_over_from_an_older_one_that_stays_by_stopping_it() {
    let mut home = Home::new("stubborn");
    let older = home.older(true);
    let ours = home.daemon(false);
    // It is asked, given a few seconds, sent SIGTERM (which it ignores), then killed.
    until("this engine serves", Duration::from_secs(30), || serves_this_engine(&home, ours));
    assert!(home.exited(older), "the older daemon is gone");
    let log = home.log();
    assert!(log.contains("it didn't exit when asked; stopping it"), "{log}");
    assert!(log.contains(&format!("took over the lock from pid {older}")), "{log}");
}

#[test]
fn a_daemon_of_this_engine_keeps_the_lock_from_another_of_the_same_version() {
    let mut home = Home::new("ours");
    let first = home.daemon(false);
    until("the first serves", Duration::from_secs(20), || serves_this_engine(&home, first));
    // Started by hand: it says another daemon runs, and exits; the first stays.
    let second = home.daemon(false);
    until("the second exits", Duration::from_secs(20), || home.exited(second));
    assert!(home.log().contains("another daemon is already running"), "{}", home.log());
    // As a service: it waits its turn, and takes over once the first is gone.
    let waiting = home.daemon(true);
    std::thread::sleep(Duration::from_secs(2));
    assert!(!home.exited(first) && !home.exited(waiting), "{}", home.log());
    assert!(serves_this_engine(&home, first));
    assert!(!home.log().contains("asking it to exit"), "{}", home.log());
    let child = home.children.iter_mut().find(|c| c.id() == first).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    until("the waiting one serves", Duration::from_secs(20), || serves_this_engine(&home, waiting));
}
