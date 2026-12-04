//! SIGTERM during a pick must clean up its CLI tree and private files, leaving the message for restart.
#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        net::UnixStream,
    },
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

/// Runs `run` again while the program it starts is busy (ETXTBSY, 26 on Linux and macOS): one written just now can't be
/// run while a process another test's thread forked meanwhile still holds it open for writing, until that process
/// execs and lets go, a moment later.
fn while_busy<T>(mut run: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    for _ in 0..100 {
        match run() {
            Err(e) if e.raw_os_error() == Some(26) => std::thread::sleep(Duration::from_millis(20)),
            r => return r,
        }
    }
    run()
}

struct Fixture {
    root: PathBuf,
    daemon: Option<Child>,
}

impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from("/tmp").join(format!("rn-term-{}", ulid::Ulid::generate()));
        for folder in ["home", "state", "tmp", "project"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        let config = format!(
            "person = 'alex'\nreason = false\nlan = false\ntray = false\nauto_update = false\n\
             [picker]\ncli = 'codex'\ncommand = '{}'\ntimeout_secs = 120\n\
             [[project]]\npath = '{}'\nname = 'api'\n",
            root.join("picker").display(),
            root.join("project").display(),
        );
        fs::write(root.join("state/config.toml"), config).unwrap();
        Self { root, daemon: None }
    }

    fn script(&self, body: &str) {
        let bin = self.root.join("picker");
        // Asked its version first, as a real CLI is.
        let version = "[ \"$1\" = --version ] && { echo 'codex-cli 0.0.0-test'; exit 0; }";
        fs::write(&bin, format!("#!/bin/sh\n{version}\n{body}\n")).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        // Run once now: macOS checks a program the first time it runs, which takes seconds while a test run makes many.
        let ran =
            while_busy(|| Command::new(&bin).arg("--version").stdin(Stdio::null()).stdout(Stdio::null()).status());
        assert!(ran.as_ref().is_ok_and(|s| s.success()), "{ran:?}");
    }

    fn start(&mut self) {
        let log = fs::OpenOptions::new().create(true).append(true).open(self.root.join("daemon.log")).unwrap();
        self.daemon = Some(
            Command::new(env!("CARGO_BIN_EXE_reason-network"))
                .arg("daemon")
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", self.root.join("home"))
                .env("REASON_NETWORK_HOME", self.root.join("state"))
                .env("CLAUDE_CONFIG_DIR", self.root.join("claude"))
                .env("TMPDIR", self.root.join("tmp"))
                .env("REASON_NETWORK_NO_SERVICE", "1")
                .env("REASON_NETWORK_NO_TRAY", "1")
                .env("REASON_NETWORK_NO_UPDATE", "1")
                .env("REASON_NETWORK_NO_MDNS", "1")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(log)
                .spawn()
                .unwrap(),
        );
        until("daemon listening", || {
            assert!(self.daemon.as_mut().unwrap().try_wait().unwrap().is_none(), "{}", self.logs());
            UnixStream::connect(self.root.join("state/network.sock")).is_ok()
        });
    }

    fn logs(&self) -> String {
        fs::read_to_string(self.root.join("daemon.log")).unwrap_or_default()
    }

    fn terminate(&mut self) {
        let child = self.daemon.as_mut().unwrap();
        // Only the child owned by this fixture receives the signal.
        assert_eq!(unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) }, 0);
        let mut status = None;
        until_for("SIGTERM exit", Duration::from_secs(6), || {
            status = self.daemon.as_mut().unwrap().try_wait().unwrap();
            status.is_some()
        });
        assert!(status.unwrap().success(), "SIGTERM bypassed normal exit: {}", self.logs());
        self.daemon.take();
    }

    fn register(&self, name: &str) -> Local {
        let stream = UnixStream::connect(self.root.join("state/network.sock")).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut local = Local { stream: BufReader::new(stream), seq: 0 };
        local.call(json!({"op": "register", "session": {
            "key": format!("codex:{name}"), "agent": "codex", "agent_session_id": name,
            "cwd": self.root.join("project"), "name": name, "tier": "pull",
        }}));
        local
    }

    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open_with_flags(
            self.root.join("state/network.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(child) = &mut self.daemon {
            let _ = child.kill();
            let _ = child.wait();
        }
        // Also clean up when testing an unfixed daemon, whose picker outlives SIGTERM.
        if let Ok(pid) = fs::read_to_string(self.root.join("picker.pid"))
            && let Ok(pid) = pid.trim().parse::<libc::pid_t>()
        {
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct Local {
    stream: BufReader<UnixStream>,
    seq: u64,
}

impl Local {
    fn call(&mut self, mut request: Value) -> Value {
        self.seq += 1;
        request["id"] = self.seq.into();
        writeln!(self.stream.get_mut(), "{request}").unwrap();
        loop {
            let mut line = String::new();
            assert!(self.stream.read_line(&mut line).unwrap() > 0, "daemon closed the connection");
            let reply: Value = serde_json::from_str(&line).unwrap();
            if reply["id"] == self.seq {
                assert_eq!(reply["ok"], true, "{reply}");
                return reply["result"].clone();
            }
        }
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    until_for(what, Duration::from_secs(45), &mut done);
}

fn until_for(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + timeout;
    while !done() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn sigterm_exits_even_while_a_blocking_directory_scan_waits_for_input() {
    let mut fixture = Fixture::new();
    fixture.script(&format!(
        "echo $$ > '{0}/picker.pid'\npwd > '{0}/scratch'\nsleep 120 &\necho $! > '{0}/child.pid'\nwait",
        fixture.root.display()
    ));
    fixture.start();
    let mut sender = fixture.register("sender");
    let a = fixture.register("worker-a");
    let b = fixture.register("worker-b");
    sender.call(json!({"op": "send", "from": "codex:sender", "to": "alex/api",
                       "body": "pick and blocking scan interrupted together", "wake": false}));
    until("picker child started", || fixture.root.join("child.pid").is_file());
    let pids: Vec<libc::pid_t> = ["picker.pid", "child.pid"]
        .iter()
        .map(|name| fs::read_to_string(fixture.root.join(name)).unwrap().trim().parse().unwrap())
        .collect();
    let scratch = fs::read_to_string(fixture.root.join("scratch")).unwrap();
    let sessions = fixture.root.join("claude/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let fifo = sessions.join("blocked.json");
    let path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // The real Claude registry scan runs read_to_string in spawn_blocking; a FIFO keeps that read pending.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let mut request = UnixStream::connect(fixture.root.join("state/network.sock")).unwrap();
    writeln!(request, r#"{{"id":99,"op":"who"}}"#).unwrap();
    let mut writer = None;
    until("blocking scan opened the registry FIFO", || {
        writer = fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&fifo).ok();
        writer.is_some()
    });
    // An open writer with no data/EOF proves the scan is still blocked throughout shutdown.
    let held = writer.unwrap();
    let started = Instant::now();
    fixture.terminate();
    assert!(started.elapsed() < Duration::from_secs(6));
    until("picker process group stopped", || pids.iter().all(|p| unsafe { libc::kill(*p, 0) } != 0));
    fs::remove_file(fixture.root.join("picker.pid")).unwrap();
    assert!(!PathBuf::from(scratch.trim()).exists());
    assert_eq!(fs::read_dir(fixture.root.join("tmp")).unwrap().count(), 0);
    drop(held);
    drop((sender, a, b));
}

#[test]
fn sigterm_cleans_up_a_pending_pick_and_restart_places_its_message_once() {
    let mut fixture = Fixture::new();
    fixture.script(&format!(
        "echo $$ > '{0}/picker.pid'\npwd > '{0}/scratch'\nsleep 120 &\necho $! > '{0}/child.pid'\nwait",
        fixture.root.display()
    ));
    fixture.start();
    let mut sender = fixture.register("sender");
    let a = fixture.register("worker-a");
    let b = fixture.register("worker-b");
    let sent = sender.call(json!({"op": "send", "from": "codex:sender", "to": "alex/api",
                                 "body": "kept through SIGTERM", "wake": false}));
    let id = sent["ids"][0].as_str().unwrap();
    until("picker child started", || fixture.root.join("child.pid").is_file());
    let pid = |name| fs::read_to_string(fixture.root.join(name)).unwrap().trim().parse::<libc::pid_t>().unwrap();
    let pids = [pid("picker.pid"), pid("child.pid")];
    let scratch = fs::read_to_string(fixture.root.join("scratch")).unwrap();
    assert!(PathBuf::from(scratch.trim()).join("question.txt").exists());
    fixture.terminate();
    until("picker process group stopped", || pids.iter().all(|p| unsafe { libc::kill(*p, 0) } != 0));
    fs::remove_file(fixture.root.join("picker.pid")).unwrap();
    assert!(!PathBuf::from(scratch.trim()).exists(), "the pick's private files survived SIGTERM");
    assert_eq!(fs::read_dir(fixture.root.join("tmp")).unwrap().count(), 0);
    let status: String =
        fixture.db().query_row("SELECT status FROM messages WHERE id = ?", [id], |r| r.get(0)).unwrap();
    assert_eq!(status, "routing", "an interrupted pick must stay available for restart");
    drop((sender, a, b));

    fixture.script(
        "out=''\nwhile [ $# -gt 0 ]; do [ \"$1\" = -o ] && out=\"$2\"; shift; done\n\
         printf '%s' '{\"session\":\"alex/worker-a\",\"confidence\":\"high\",\"reason\":\"test\"}' > \"$out\"",
    );
    fixture.start();
    let mut a = fixture.register("worker-a");
    let mut b = fixture.register("worker-b");
    until("interrupted message resumed", || {
        fixture
            .db()
            .query_row("SELECT delivered_session FROM messages WHERE id = ?", [id], |r| r.get::<_, Option<String>>(0))
            .unwrap()
            .as_deref()
            == Some("alex/worker-a")
    });
    let inbox = a.call(json!({"op": "inbox", "key": "codex:worker-a", "peek": true}));
    assert_eq!(inbox["messages"].as_array().unwrap().iter().filter(|m| m["id"] == id).count(), 1);
    let other = b.call(json!({"op": "inbox", "key": "codex:worker-b", "peek": true}));
    assert!(other["messages"].as_array().unwrap().is_empty());
    let picked: i64 = fixture
        .db()
        .query_row(
            "SELECT count(*) FROM message_status WHERE message_id = ? AND evidence_kind = 'model_picked'",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(picked, 1);
    fixture.terminate();
    assert_eq!(fs::read_dir(fixture.root.join("tmp")).unwrap().count(), 0);
}
