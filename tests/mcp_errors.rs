//! MCP error paths through stdio and an isolated daemon; no real agent, team, notification or user config.
#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

struct Fixture {
    root: PathBuf,
    daemon: Option<Child>,
}

impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from("/tmp").join(format!("rn-mcp-{}", ulid::Ulid::generate()));
        for dir in ["home", "state", "codex", "claude", "app"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(
            root.join("state/config.toml"),
            format!(
                "person='alex'\nreason=false\nlan=false\ntray=false\nauto_update=false\n\
                 [[project]]\npath='{}'\nname='api'\n[picker]\ncommand='{}'\n\
                 [new_session]\noff=['api']\ncodex='{}'\nclaude='{}'\n",
                root.join("app").display(),
                root.join("fake-agent").display(),
                root.join("fake-agent").display(),
                root.join("fake-agent").display(),
            ),
        )
        .unwrap();
        for (name, body) in [
            ("fake-agent", "[ \"$1\" = --version ] && { echo test-agent; exit 0; }\nexit 1".to_string()),
            (
                "popup",
                format!("[ \"$1\" = --version ] && exit 0\necho called >> '{}'", root.join("popup-called").display()),
            ),
        ] {
            let path = root.join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            assert!(
                while_busy(|| Command::new(&path).arg("--version").stdout(Stdio::null()).status()).unwrap().success()
            );
        }
        let mut f = Self { root, daemon: None };
        assert!(f.command().arg("--version").stdout(Stdio::null()).status().unwrap().success());
        let log = fs::File::create(f.root.join("daemon.log")).unwrap();
        f.daemon = Some(f.command().arg("daemon").stdout(log.try_clone().unwrap()).stderr(log).spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(30);
        while UnixStream::connect(f.root.join("state/network.sock")).is_err() {
            assert!(f.daemon.as_mut().unwrap().try_wait().unwrap().is_none(), "{}", f.logs());
            assert!(Instant::now() < deadline, "{}", f.logs());
            std::thread::sleep(Duration::from_millis(25));
        }
        f
    }

    fn command(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_reason-network"));
        c.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.root.join("home"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("CLAUDE_CONFIG_DIR", self.root.join("claude"))
            .env("REASON_NETWORK_HOME", self.root.join("state"))
            .env("REASON_NETWORK_NO_SERVICE", "1")
            .env("REASON_NETWORK_NO_TRAY", "1")
            .env("REASON_NETWORK_NO_UPDATE", "1")
            .env("REASON_NETWORK_NO_MDNS", "1")
            .env("REASON_NETWORK_CODEX_BIN", self.root.join("fake-agent"))
            .env("REASON_NETWORK_CLAUDE_BIN", self.root.join("fake-agent"))
            .env("REASON_NETWORK_OSASCRIPT_BIN", self.root.join("popup"))
            .env("REASON_NETWORK_NOTIFY-SEND_BIN", self.root.join("popup"))
            .current_dir(self.root.join("app"))
            .stdin(Stdio::null());
        c
    }

    fn local(&self) -> Local {
        let stream = UnixStream::connect(self.root.join("state/network.sock")).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        Local { stream: BufReader::new(stream), seq: 0 }
    }

    fn sink(&self) -> Local {
        let mut local = self.local();
        local.call(json!({"op":"register", "session":{
            "key":"sink", "agent":"cli", "cwd":self.root.join("app"), "name":"sink", "tier":"pull"
        }}));
        local
    }

    fn count(&self) -> i64 {
        let db = rusqlite::Connection::open_with_flags(
            self.root.join("state/network.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        db.query_row("SELECT count(*) FROM messages", [], |r| r.get(0)).unwrap()
    }

    fn signal(&self, signal: i32) {
        // Only this fixture's daemon is stopped or resumed, including on an assertion failure (Drop kills it).
        assert_eq!(unsafe { libc::kill(self.daemon.as_ref().unwrap().id() as libc::pid_t, signal) }, 0);
    }

    fn logs(&self) -> String {
        fs::read_to_string(self.root.join("daemon.log")).unwrap_or_default()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(child) = &mut self.daemon {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct Local {
    stream: BufReader<UnixStream>,
    seq: u64,
}

impl Local {
    fn call(&mut self, mut req: Value) -> Value {
        self.seq += 1;
        req["id"] = self.seq.into();
        writeln!(self.stream.get_mut(), "{req}").unwrap();
        loop {
            let mut line = String::new();
            assert!(self.stream.read_line(&mut line).unwrap() > 0);
            let reply: Value = serde_json::from_str(&line).unwrap();
            if reply["id"] == self.seq {
                assert_eq!(reply["ok"], true, "{reply}");
                return reply["result"].clone();
            }
        }
    }
}

struct Mcp {
    child: Child,
    input: ChildStdin,
    lines: mpsc::Receiver<String>,
    id: u64,
    meta: Value,
}

impl Mcp {
    fn new(f: &Fixture, agent: &str, id: &str) -> Self {
        let mut child = f
            .command()
            .arg("mcp")
            .env("CLAUDE_CODE_SESSION_ID", id)
            .env("CODEX_THREAD_ID", id)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                if tx.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut m = Self { child, input, lines, id: 1, meta: json!({"sessionId":id,"threadId":id}) };
        m.write(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":agent,"version":"test"}
        }}));
        m.reply(1);
        m.write(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        m
    }

    fn write(&mut self, req: Value) {
        writeln!(self.input, "{req}").unwrap();
        self.input.flush().unwrap();
    }

    fn send(&mut self, name: &str, args: Value) -> u64 {
        self.id += 1;
        self.write(json!({"jsonrpc":"2.0","id":self.id,"method":"tools/call",
            "params":{"name":name,"arguments":args,"_meta":self.meta}}));
        self.id
    }

    fn reply(&mut self, id: u64) -> Value {
        let end = Instant::now() + Duration::from_secs(45);
        loop {
            let line =
                self.lines.recv_timeout(end.saturating_duration_since(Instant::now())).expect("MCP reply deadline");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == id {
                assert!(v.get("error").is_none(), "{v}");
                return v["result"].clone();
            }
        }
    }

    fn tool(&mut self, name: &str, args: Value) -> Value {
        let id = self.send(name, args);
        self.reply(id)
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn text(result: &Value) -> String {
    result["content"].as_array().unwrap().iter().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n")
}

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

#[test]
fn wrong_message_ids_and_empty_questions_explain_how_to_recover_without_side_effects() {
    let f = Fixture::new();
    let mut sink = f.sink();
    for agent in ["claude-code", "codex-mcp-client"] {
        let mut m = Mcp::new(&f, agent, agent);
        let empty = m.tool("message_status", json!({}));
        assert_ne!(empty["isError"], true, "{empty}");
        assert!(text(&empty).contains("No messages sent from this session."));
        let sent = m.tool("send_message", json!({"to":"alex/sink","message":"a valid new request"}));
        assert_ne!(sent["isError"], true, "{sent}");
        let sent_text = text(&sent);
        let id = sent_text.lines().find_map(|l| l.strip_prefix("message id ")).expect("sent id");
        for field in ["id", "message_id"] {
            let status = m.tool("message_status", json!({field:id}));
            assert_ne!(status["isError"], true, "{status}");
            assert!(text(&status).contains(id), "{status}");
        }
        let recent = m.tool("message_status", json!({}));
        assert!(text(&recent).contains(id), "{recent}");
        for args in [json!({"id":"not-recorded"}), json!({"message_id":"not-recorded"})] {
            let status = m.tool("message_status", args);
            let said = text(&status);
            assert_eq!(status["isError"], true, "{status}");
            assert!(said.contains("No message not-recorded") && said.contains("without an id"), "{said}");
        }
        let typo = m.tool("message_status", json!({"message_ids":id}));
        assert_eq!(typo["isError"], true, "{typo}");
        assert!(text(&typo).contains("unknown field"), "{typo}");
        let before = f.count();
        let invalid = m.tool("send_message", json!({"to":"alex/sink","message":"bad parent","reply_to":"missing"}));
        assert_eq!(invalid["isError"], true, "{invalid}");
        assert!(
            text(&invalid).contains("omit reply_to") && text(&invalid).contains("No message was sent"),
            "{invalid}"
        );
        assert_eq!(f.count(), before, "a rejected reply must not send anything");
        let received = sink.call(json!({"op":"inbox","key":"sink","wait_secs":0}));
        assert!(received["messages"].as_array().unwrap().iter().any(|v| v["id"] == id));
        let reply = m.tool("send_message", json!({"to":"alex/sink","message":"valid explicit reply","reply_to":id}));
        assert_ne!(reply["isError"], true, "{reply}");
        let mut local = f.local();
        let db = rusqlite::Connection::open_with_flags(
            f.root.join("state/network.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let address: String = db.query_row("SELECT sender FROM messages WHERE id=?1", [id], |r| r.get(0)).unwrap();
        let incoming = local.call(json!({"op":"send", "from":"sink", "to":address, "body":"an incoming question"}));
        let parent = incoming["ids"][0].as_str().unwrap();
        let received = m.tool("check_inbox", json!({}));
        assert!(text(&received).contains(parent), "{received}");
        let reply =
            m.tool("send_message", json!({"to":"alex/sink", "message":"answering incoming mail", "reply_to":parent}));
        assert_ne!(reply["isError"], true, "{reply}");
        for question in ["", " \t\n", "\u{200B}\u{FEFF}"] {
            let result = m.tool("ask_user", json!({"question":question}));
            assert_eq!(result["isError"], true, "{result}");
            assert!(
                text(&result).contains("question is empty") && text(&result).contains("call ask_user again"),
                "{result}"
            );
        }
        assert!(!f.root.join("popup-called").exists(), "invalid questions must not launch the popup helper");
    }
}

#[test]
fn a_paused_daemon_returns_tool_errors_within_one_budget_and_can_recover() {
    let f = Fixture::new();
    let _sink = f.sink();
    let mut calls = Vec::new();
    for agent in ["claude-code", "codex-mcp-client"] {
        for name in ["list_team", "message_status", "send_message"] {
            let mut m = Mcp::new(&f, agent, &format!("{agent}-{name}"));
            let registered = m.tool("message_status", json!({}));
            assert_ne!(registered["isError"], true, "{registered}");
            calls.push((name, m, 0));
        }
    }
    f.signal(libc::SIGSTOP);
    // Created only after the pause: even Claude's eager registration cannot have completed already.
    for agent in ["claude-code", "codex-mcp-client"] {
        calls.push(("first-registration", Mcp::new(&f, agent, &format!("{agent}-fresh")), 0));
    }
    let start = Instant::now();
    for (name, m, id) in &mut calls {
        *id = m.send(
            if *name == "first-registration" { "list_team" } else { name },
            if *name == "send_message" {
                json!({"to":"alex/sink","message":"accepted after the timeout"})
            } else {
                json!({})
            },
        );
    }
    for (name, m, id) in &mut calls {
        let result = m.reply(*id);
        let said = text(&result);
        assert_eq!(result["isError"], true, "{result}");
        assert!(said.contains("30s") && said.contains("unresponsive") && said.contains("daemon log"), "{said}");
        assert!(!said.contains("older version"), "{said}");
        if *name == "send_message" {
            assert!(said.contains("message_status before resending"), "{said}");
        }
    }
    assert!(start.elapsed() < Duration::from_secs(45), "the calls must not accumulate per-request timeouts");
    f.signal(libc::SIGCONT);
    for (_, m, _) in &mut calls {
        let result = m.tool("message_status", json!({}));
        assert_ne!(result["isError"], true, "the same MCP connection recovers: {result}");
    }
    assert_eq!(f.count(), 2, "each timed-out send is accepted once; the MCP server never auto-resends it");
}
