//! No MCP/hooks, no real CLI or model: a process named codex holds its live rollouts while a fake queue records delivery.
#![cfg(unix)]
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const A: &str = "01a16844-0031-7a62-856c-ee1750a4f6f2";
const B: &str = "01a16844-0031-7a62-856c-ee1750a4f6f3";
const EXEC: &str = "01a16844-0031-7a62-856c-ee1750a4f6f4";

#[test]
#[ignore = "fixture child, invoked only by the isolated parent"]
fn codex_process() {
    let root = PathBuf::from(std::env::var_os("CODEX_DISCOVERY_FIXTURE").expect("fixture only"));
    let paths: Vec<PathBuf> = serde_json::from_str(&fs::read_to_string(root.join("held.json")).unwrap()).unwrap();
    let locks = root.join("codex/thread-writer-locks");
    fs::create_dir_all(&locks).unwrap();
    let mut held: HashMap<String, (File, PathBuf)> = paths
        .iter()
        .map(|path| {
            let file = if path.file_name().unwrap().to_string_lossy().contains("f6f8") {
                File::open(path).unwrap() // A rollout preview is not a live writer.
            } else {
                OpenOptions::new().append(true).open(path).unwrap()
            };
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let id = &name[name.len() - 42..name.len() - 6];
            let lock = locks.join(format!("{id}.lock"));
            fs::write(&lock, "").unwrap();
            (name, (file, lock))
        })
        .collect();
    fs::write(root.join("ready"), "ready").unwrap();
    loop {
        held.retain(|name, (_, lock)| {
            if root.join(format!("drop-{name}")).exists() {
                fs::remove_file(lock).unwrap();
                false
            } else {
                true
            }
        });
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Fixture {
    root: PathBuf,
    children: Vec<Child>,
}
impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from("/tmp").join(format!("rn-discovery-{}", ulid::Ulid::generate()));
        for d in ["home", "state", "tmp", "project", "private", "codex/sessions/2026/10/23"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(root.join("state/config.toml"), format!(
            "person=\"test\"\nreason=false\nlan=false\ntray=false\nauto_update=false\n[[project]]\npath={}\nname=\"project\"\npick=false\n", json!(root.join("project"))
        )).unwrap();
        let queue = root.join("fake-queue");
        fs::write(&queue, "#!/bin/sh\n[ \"$1\" = --warm ] && exit 0\nprintf '%s\\n' \"$@\" >> \"$QUEUE_LOG\"\n")
            .unwrap();
        fs::set_permissions(&queue, fs::Permissions::from_mode(0o700)).unwrap();
        // Run once now: macOS checks a program the first time it runs, which takes seconds while a test run makes many.
        assert!(while_busy(|| Command::new(&queue).arg("--warm").status()).is_ok_and(|s| s.success()));
        Self { root, children: Vec::new() }
    }
    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut c = Command::new(program);
        c.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.root.join("home"))
            .env("TMPDIR", self.root.join("tmp"))
            .env("REASON_NETWORK_HOME", self.root.join("state"))
            .env("CLAUDE_CONFIG_DIR", self.root.join("claude"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("REASON_NETWORK_CODEX_BIN", self.root.join("fake-queue"))
            .env("REASON_NETWORK_CLAUDE_BIN", self.root.join("missing-cli"))
            .env("REASON_NETWORK_NO_SERVICE", "1")
            .env("REASON_NETWORK_NO_TRAY", "1")
            .env("REASON_NETWORK_NO_UPDATE", "1")
            .env("REASON_NETWORK_NO_MDNS", "1")
            .env("CODEX_DISCOVERY_FIXTURE", &self.root)
            .env("QUEUE_LOG", self.root.join("queue.log"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c
    }
    fn rollout(&self, id: &str, cwd: &str, source: Value) -> PathBuf {
        let path = self.root.join(format!("codex/sessions/2026/10/23/rollout-2026-10-23T10-00-00-{id}.jsonl"));
        fs::write(
            &path,
            format!(
                "{}\n",
                json!({"type":"session_meta","payload":{
                    "id":id,"cwd":self.root.join(cwd),"originator":"codex-tui","source":source,"thread_source":"user"
                }})
            ),
        )
        .unwrap();
        path
    }
    fn spawn(&mut self, command: &mut Command) {
        let log = File::create(self.root.join(format!("child-{}.log", self.children.len()))).unwrap();
        command.stdout(log.try_clone().unwrap()).stderr(log);
        self.children.push(while_busy(|| command.spawn()).unwrap());
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if std::thread::panicking() {
            for p in fs::read_dir(&self.root).unwrap().flatten() {
                if p.path().extension().is_some_and(|s| s == "log") {
                    eprintln!("{}", fs::read_to_string(p.path()).unwrap_or_default());
                }
            }
        }
        for c in &mut self.children {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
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

struct Rpc {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
    id: u64,
}
impl Rpc {
    fn new(path: &std::path::Path) -> Self {
        let stream = UnixStream::connect(path).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        Self { reader: BufReader::new(stream.try_clone().unwrap()), stream, id: 0 }
    }
    fn request(&mut self, mut request: Value) -> Value {
        self.id += 1;
        request["id"] = json!(self.id);
        writeln!(self.stream, "{request}").unwrap();
        loop {
            let mut line = String::new();
            self.reader.read_line(&mut line).unwrap();
            let result: Value = serde_json::from_str(&line).unwrap();
            if result["id"] == self.id {
                return result;
            }
        }
    }
    fn call(&mut self, request: Value) -> Value {
        let result = self.request(request);
        assert_eq!(result["ok"], true, "{result}");
        result["result"].clone()
    }
    fn codex(&mut self) -> Vec<Value> {
        self.call(json!({"op":"who"}))["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["agent"] == "codex")
            .cloned()
            .collect()
    }
}
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(25);
    while !done() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn cli_senders_are_discovered_before_rejection_without_a_directory_poll_and_stay_in_registered_projects() {
    for agent in ["codex", "claude"] {
        let mut f = Fixture::new();
        let registry = f.root.join("claude/sessions");
        fs::create_dir_all(&registry).unwrap();
        fs::write(f.root.join("claude/.claude.json"), r#"{"mcpServers":{"reason-network":{}}}"#).unwrap();
        f.spawn(f.command(env!("CARGO_BIN_EXE_reason-network")).arg("daemon"));
        let socket = f.root.join("state/network.sock");
        until("daemon", || UnixStream::connect(&socket).is_ok());
        let mut rpc = Rpc::new(&socket);
        rpc.call(json!({"op":"register","session":{
            "key":"cli:sink","agent":"cli","cwd":f.root.join("project"),"pid":std::process::id(),
            "tier":"pull","name":"sink"
        }}));
        // Prime the Codex scan cache while no host is running. The CLI must refresh that snapshot too.
        assert!(rpc.codex().is_empty());
        let from = if agent == "codex" {
            let live = f.rollout(A, "project", json!("cli"));
            let private = f.rollout(B, "private", json!("cli"));
            fs::write(f.root.join("held.json"), serde_json::to_vec(&vec![live, private]).unwrap()).unwrap();
            let codex = f.root.join("codex-process/codex");
            fs::create_dir_all(codex.parent().unwrap()).unwrap();
            fs::copy(std::env::current_exe().unwrap(), &codex).unwrap();
            f.spawn(f.command(&codex).args(["--ignored", "--exact", "codex_process", "--nocapture"]));
            until("Codex writer", || f.root.join("ready").exists());
            "project-codex"
        } else {
            for (id, cwd, name) in [(A, "project", "startup-claude"), (B, "private", "private-claude")] {
                fs::write(
                    registry.join(format!("{id}.json")),
                    serde_json::to_vec(&json!({"pid":std::process::id(),"sessionId":id,"cwd":f.root.join(cwd),
                        "name":name,"nameSource":"user"}))
                    .unwrap(),
                )
                .unwrap();
            }
            "startup-claude"
        };
        // No who/list_team call after the host appears, and no retry of Send.
        let output = f
            .command(env!("CARGO_BIN_EXE_reason-network"))
            .args(["send", "test/sink", "first reply after startup", "--from", &format!("test/{from}"), "--fyi"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert!(output.status.success(), "{agent}: {}", String::from_utf8_lossy(&output.stderr));
        let outside = f
            .command(env!("CARGO_BIN_EXE_reason-network"))
            .args(["send", "test/sink", "must not send", "--from", &format!("test/private-{agent}"), "--fyi"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert!(!outside.status.success(), "{agent}: unregistered project was admitted");
        assert!(
            String::from_utf8_lossy(&outside.stderr).contains("this session isn't registered"),
            "{agent}: {}",
            String::from_utf8_lossy(&outside.stderr)
        );
        let unknown = rpc.request(json!({"op":"send","from":"test/missing","to":"test/sink","body":"no host"}));
        assert_eq!(unknown["ok"], false, "{unknown}");
        let db = rusqlite::Connection::open_with_flags(
            f.root.join("state/network.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let messages: (u32, String, String) = db
            .query_row("select count(*),sender,recipient from messages", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        assert_eq!(messages, (1, format!("test/{from}"), "test/sink".into()), "{agent}: Send ran more than once");
    }
}

#[test]
fn preexisting_codex_threads_are_discovered_queued_and_removed_without_mcp_or_hooks() {
    let mut f = Fixture::new();
    let a = f.rollout(A, "project", json!("cli"));
    let b = f.rollout(B, "project", json!("vscode")); // Same shared process, another thread.
    let exec = f.rollout(EXEC, "project", json!("exec"));
    writeln!(
        OpenOptions::new().append(true).open(&exec).unwrap(),
        "{}",
        json!({"type":"event_msg","payload":{
            "type":"task_started","turn_id":"exec-turn","turn_attribution":{"turn_trigger":"exec"}
        }})
    )
    .unwrap();
    let private = f.rollout("01a16844-0031-7a62-856c-ee1750a4f6f5", "private", json!("cli"));
    let subagent = f.rollout("01a16844-0031-7a62-856c-ee1750a4f6f6", "project", json!({"subagent":{}}));
    let _history = f.rollout("01a16844-0031-7a62-856c-ee1750a4f6f7", "project", json!("cli"));
    let preview = f.rollout("01a16844-0031-7a62-856c-ee1750a4f6f8", "project", json!("cli"));
    fs::write(
        f.root.join("held.json"),
        serde_json::to_vec(&vec![a, b.clone(), exec.clone(), private, subagent, preview]).unwrap(),
    )
    .unwrap();
    let codex = f.root.join("codex-process/codex");
    fs::create_dir_all(codex.parent().unwrap()).unwrap();
    fs::copy(std::env::current_exe().unwrap(), &codex).unwrap();
    f.spawn(f.command(&codex).args(["--ignored", "--exact", "codex_process", "--nocapture"]));
    until("pre-install Codex writer", || f.root.join("ready").exists());
    f.spawn(f.command(env!("CARGO_BIN_EXE_reason-network")).arg("daemon"));
    let socket = f.root.join("state/network.sock");
    until("daemon", || UnixStream::connect(&socket).is_ok());
    let mut rpc = Rpc::new(&socket);
    // An old MCP guessing a folder outside the projects is refused; that does not hide the actual Codex writer.
    let refused = rpc.request(json!({"op":"register","session":{
        "key":"proc:old-mcp","agent":"codex","cwd":f.root.join("private"),"pid":std::process::id(),"tier":"pull"
    }}));
    assert_eq!(refused["ok"], false, "{refused}");
    until("three admitted live threads", || rpc.codex().len() == 3);
    let db = rusqlite::Connection::open_with_flags(
        f.root.join("state/network.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let name = |id: &str| {
        db.query_row("select name from sessions where key=?1", [format!("codex:{id}")], |r| r.get::<_, String>(0))
            .unwrap()
    };
    let target = format!("test/{}", name(A));
    let exec_target = format!("test/{}", name(EXEC));
    rpc.call(json!({"op":"register","version":"1.0.4","session":{
        "key":"cli:sender","agent":"cli","cwd":f.root.join("project"),"pid":std::process::id(),"tier":"pull","name":"sender"
    }}));
    let sent = rpc.call(json!({"op":"send","from":"cli:sender","to":target,"body":"reply please"}));
    until("fake queue call", || fs::read_to_string(f.root.join("queue.log")).is_ok_and(|s| s.contains("reply please")));
    let queued = fs::read_to_string(f.root.join("queue.log")).unwrap();
    assert!(queued.contains(&format!("queue\n--thread\n{A}\n--message\n")), "{queued}");
    assert!(
        queued.contains(&format!("send test/sender --from {target} --reply-to {}", sent["ids"][0].as_str().unwrap())),
        "{queued}"
    );
    assert!(!queued.contains("mcp__reason_network__send_message"));
    let executable = PathBuf::from(env!("CARGO_BIN_EXE_reason-network")).canonicalize().unwrap();
    assert!(queued.contains(&format!("{} send test/sender", executable.display())), "{queued}");
    assert!(queued.contains(&json!([executable, "send"]).to_string()), "{queued}");
    assert!(queued.contains("Approve it once") && queued.contains("Do not allow all shell commands"));
    let result = rpc.call(json!({"op":"send","from":"cli:sender","to":exec_target,"body":"during exec"}));
    assert_eq!(result["recipients"][0]["state"], "queued");
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(fs::read_to_string(f.root.join("queue.log")).unwrap(), queued, "never queue into an exec turn");
    writeln!(
        OpenOptions::new().append(true).open(&exec).unwrap(),
        "{}",
        json!({"type":"event_msg","payload":{
            "type":"task_complete","turn_id":"exec-turn"
        }})
    )
    .unwrap();
    until("the same thread becomes interactive", || {
        rpc.codex().iter().any(|s| s["address"] == exec_target && s["tier"] == "push")
    });
    until("mail held during exec is delivered without a new send", || {
        fs::read_to_string(f.root.join("queue.log")).is_ok_and(|s| s.contains("during exec"))
    });
    rpc.call(json!({"op":"send","from":"cli:sender","to":exec_target,"body":"interactive again"}));
    until("interactive queue restored", || {
        fs::read_to_string(f.root.join("queue.log")).is_ok_and(|s| s.contains("interactive again"))
    });
    // A shared app-server registers MCP only on first tool use. Hooks have already registered this thread,
    // so an absent MCP connection must not turn its queue delivery into a sandboxed CLI reply instruction.
    let hook = json!({"op":"hook","agent":"codex","event":"start","session_id":A,
        "cwd":f.root.join("project"),"pid":f.children[0].id(),"mail":false,"from_host":true});
    rpc.call(hook.clone());
    let sent = rpc.call(json!({"op":"send","from":"cli:sender","to":target,"body":"before first MCP use"}));
    let id = sent["ids"][0].as_str().unwrap().to_string();
    until("hooked thread's queue delivery", || {
        fs::read_to_string(f.root.join("queue.log")).is_ok_and(|s| s.contains("before first MCP use"))
    });
    let text = fs::read_to_string(f.root.join("queue.log")).unwrap();
    let latest = text.rsplit_once("--message\n").unwrap().1;
    // Codex shows what it queues as its person's input: a thread whose hooks run is queued who sent it and what they
    // said...
    let bubble = format!(
        "[reason-network-message {id}]: #\n\n📨 **Starling 来信** · test/sender\n\n---\n\nbefore first MCP use"
    );
    assert!(latest.starts_with(&bubble), "{latest}");
    assert!(!latest.contains("send_message") && !latest.contains("回复：执行"), "{latest}");
    // ...and its model is told how to answer as the turn that starts begins: with its tools, not from the shell.
    let mut prompt = hook.clone();
    prompt["event"] = json!("prompt");
    prompt["mail"] = json!(true);
    prompt["bubbles"] = json!([id]);
    let reply = rpc.call(prompt.clone());
    let note = reply["text"].as_str().unwrap();
    assert!(
        note.contains(&format!("reply_to=\"{id}\"")) && note.contains("mcp__reason_network__send_message"),
        "{note}"
    );
    assert!(!note.contains("回复：执行"), "{note}");
    assert!(rpc.call(prompt)["text"].is_null(), "told once");
    rpc.call(json!({"op":"send","from":"cli:sender","to":target,"body":"through the hook","wake":false}));
    let mut stop = hook;
    stop["event"] = json!("stop");
    stop["mail"] = json!(true);
    let reply = rpc.call(stop.clone());
    let text = reply["text"].as_str().unwrap();
    assert!(text.contains("through the hook") && text.contains("mcp__reason_network__send_message"), "{text}");
    assert!(!text.contains("回复：执行"), "{text}");
    let mut ended = stop;
    ended["event"] = json!("end");
    rpc.call(ended);
    until("same thread registered again before fresh hooks or MCP use", || {
        rpc.codex().iter().any(|s| s["address"] == target)
    });
    let active_hooks: Option<i64> =
        db.query_row("select hooked_at from sessions where key=?1", [format!("codex:{A}")], |r| r.get(0)).unwrap();
    assert!(active_hooks.is_none(), "remembering hooks must not pretend a new hook fired");
    rpc.call(json!({"op":"send","from":"cli:sender","to":target,"body":"after shared app-server restart"}));
    until("MCP reply instruction survives app-server restart", || {
        fs::read_to_string(f.root.join("queue.log")).is_ok_and(|s| s.contains("after shared app-server restart"))
    });
    let text = fs::read_to_string(f.root.join("queue.log")).unwrap();
    let latest = text.rsplit_once("--message\n").unwrap().1;
    assert!(latest.contains("mcp__reason_network__send_message") && !latest.contains("回复：执行"), "{latest}");
    let queued = fs::read_to_string(f.root.join("queue.log")).unwrap();
    rpc.call(json!({"op":"register","version":"1.0.4","session":{
        "key":format!("codex:{A}"),"agent":"codex","cwd":f.root.join("project"),"pid":f.children[0].id(),
        "agent_session_id":A,"tier":"push"
    }}));
    assert_eq!(name(A), target.trim_start_matches("test/"), "MCP takes over the same name");
    fs::write(f.root.join(format!("drop-{}", b.file_name().unwrap().to_string_lossy())), "").unwrap();
    until("writer lock removed", || !f.root.join(format!("codex/thread-writer-locks/{B}.lock")).exists());
    rpc.call(json!({"op":"send","from":"cli:sender","to":format!("test/{}",name(B)),"body":"after unload"}));
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(
        fs::read_to_string(f.root.join("queue.log")).unwrap(),
        queued,
        "an unloaded thread is not restored from a cached online row"
    );
    until("one thread unloaded while its process stays alive", || rpc.codex().len() == 2);
    assert!(f.children[0].try_wait().unwrap().is_none());
    assert!(!rpc.codex().iter().any(|s| s["name"] == name(B)));
    fs::remove_file(f.root.join(format!("drop-{}", b.file_name().unwrap().to_string_lossy()))).unwrap();
    fs::write(f.root.join("held.json"), serde_json::to_vec(&vec![b]).unwrap()).unwrap();
    f.spawn(f.command(&codex).args(["--ignored", "--exact", "codex_process", "--nocapture"]));
    until("a user reopened the old thread; its waiting mail wakes it without a new send", || {
        fs::read_to_string(f.root.join("queue.log")).is_ok_and(|s| s.contains("after unload"))
    });
    assert_eq!(rpc.codex().len(), 3);
    assert!(!f.root.join("codex/hooks.json").exists());
}
