//! A machine whose state is in the upstream engine's folder (`~/.reason/network`, run there by an earlier build of this
//! engine) moves it to `~/.peerly` at its first command: the daemon on it stopped, its identity kept, and sessions
//! opened before still reach the daemon through the folder they know.
#![cfg(unix)]

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Fixture {
    root: PathBuf,
    children: Vec<Child>,
}

impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from("/tmp").join(format!("rn-state-{}", ulid::Ulid::generate()));
        fs::create_dir_all(root.join("home/.reason/network")).unwrap();
        fs::write(
            root.join("home/.reason/network/config.toml"),
            "reason = false\nlan = false\ntray = false\nauto_update = false\n",
        )
        .unwrap();
        Self { root, children: Vec::new() }
    }

    fn user(&self) -> PathBuf {
        self.root.join("home")
    }

    fn previous(&self) -> PathBuf {
        self.user().join(".reason/network")
    }

    fn home(&self) -> PathBuf {
        self.user().join(".peerly")
    }

    /// The engine, on the default state folder, or on `explicit` (as an earlier build ran on the previous one).
    fn command(&self, arg: &str, explicit: Option<&Path>) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_reason-network"));
        cmd.arg(arg)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.user())
            .env("CLAUDE_CONFIG_DIR", self.root.join("claude"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("REASON_NETWORK_CLAUDE_BIN", self.root.join("no-cli"))
            .env("REASON_NETWORK_CODEX_BIN", self.root.join("no-cli"))
            .env("REASON_NETWORK_NO_SERVICE", "1")
            .env("REASON_NETWORK_NO_TRAY", "1")
            .env("REASON_NETWORK_NO_UPDATE", "1")
            .env("REASON_NETWORK_NO_MDNS", "1")
            .stdin(Stdio::null());
        if let Some(home) = explicit {
            cmd.env("REASON_NETWORK_HOME", home);
        }
        cmd
    }

    fn daemon(&mut self, explicit: Option<&Path>) -> usize {
        let log = fs::File::create(self.root.join(format!("daemon-{}.log", self.children.len()))).unwrap();
        let child = self.command("daemon", explicit).stdout(log.try_clone().unwrap()).stderr(log).spawn().unwrap();
        self.children.push(child);
        self.children.len() - 1
    }

    fn endpoint(&self, explicit: Option<&Path>) -> String {
        let out = self.command("endpoint", explicit).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The pid of the daemon answering on `socket`.
fn pid_at(socket: &Path) -> u64 {
    let mut stream = UnixStream::connect(socket).unwrap();
    stream.write_all(b"{\"id\":1,\"op\":\"version\"}\n").unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    reply["result"]["pid"].as_u64().unwrap_or_else(|| panic!("no pid in {line}"))
}

#[test]
fn our_state_moves_out_of_the_upstream_engines_folder_once_and_open_sessions_still_reach_the_daemon() {
    let mut f = Fixture::new();
    let previous = f.previous();
    let earlier = f.daemon(Some(&previous));
    until("the earlier build's daemon", || UnixStream::connect(previous.join("network.sock")).is_ok());
    let identity = f.endpoint(Some(&previous));

    assert_eq!(f.endpoint(None), identity, "the first command moves the state, with its identity");
    until("the earlier build's daemon to stop", || f.children[earlier].try_wait().unwrap().is_some());
    assert!(f.home().join("network.db").exists() && f.home().join("config.toml").exists());
    assert!(!previous.join("network.db").exists(), "nothing of the team is left in the upstream engine's folder");
    assert_eq!(fs::read_link(previous.join("network.sock")).unwrap(), f.home().join("network.sock"));

    let now = f.daemon(None);
    let pid = f.children[now].id() as u64;
    until("this build's daemon", || UnixStream::connect(f.home().join("network.sock")).is_ok());
    assert_eq!(pid_at(&previous.join("network.sock")), pid, "a session opened before reaches it where it looked");
    assert_eq!(f.endpoint(None), identity);
}

#[test]
fn the_upstream_engines_state_stays_and_this_engine_starts_its_own() {
    let mut f = Fixture::new();
    let previous = f.previous();
    let theirs = f.daemon(Some(&previous));
    until("the upstream engine's daemon", || UnixStream::connect(previous.join("network.sock")).is_ok());
    let identity = f.endpoint(Some(&previous));
    // The Reason CLI's engine runs it.
    fs::create_dir_all(f.user().join(".reason/bin")).unwrap();
    fs::write(f.user().join(".reason/bin/reason-network"), "").unwrap();

    let ours = f.endpoint(None);
    assert_ne!(ours, identity, "a machine of its own on the network");
    assert!(f.children[theirs].try_wait().unwrap().is_none(), "the upstream engine's daemon keeps running");
    assert!(previous.join("network.db").exists());
    assert!(f.home().join("machine.key").exists());
}
