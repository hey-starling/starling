//! `doctor` against wiring that setup did and something broke since, with no real HOME, CLI, service, or team; and
//! `doctor` with no daemon running, which it says and doesn't start.
#![cfg(unix)]

use std::{
    fs,
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Command, Stdio},
};

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from("/tmp").join(format!("rn-dw-{}", ulid::Ulid::generate()));
        for dir in ["home", "state", "codex"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("state/config.toml"), "reason=false\nlan=false\ntray=false\nauto_update=false\n").unwrap();
        Self { root }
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
            .stdin(Stdio::null());
        for name in [
            "CLAUDE",
            "CODEX",
            "GROK",
            "CURSOR-AGENT",
            "ZCODE",
            "GEMINI",
            "COPILOT",
            "OPENCODE",
            "PI",
            "DSH",
            "REASON",
            "OSASCRIPT",
            "OPEN",
            "XDG-OPEN",
            "NOTIFY-SEND",
            "GH",
        ] {
            c.env(format!("REASON_NETWORK_{name}_BIN"), self.root.join("missing-cli"));
        }
        c
    }

    fn run(&self, args: &[&str]) -> String {
        let out = self.command().args(args).output().unwrap();
        assert!(out.status.success(), "{:?}: {}", args, String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    fn hooks(&self) -> PathBuf {
        self.root.join("codex/hooks.json")
    }

    /// Whether a daemon takes connections on this state folder's socket.
    fn daemon_up(&self) -> bool {
        UnixStream::connect(self.root.join("state/network.sock")).is_ok()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if self.daemon_up() {
            let _ = self.command().arg("stop").output();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn doctor_says_the_daemon_isnt_running_and_doesnt_start_one() {
    let f = Fixture::new();
    f.run(&["setup", "--no-service"]);
    let doctor = f.run(&["doctor"]);
    assert!(doctor.contains("✗ daemon not running (doctor doesn't start one)"), "{doctor}");
    assert!(doctor.contains("- no daemon running"), "{doctor}");
    assert!(!doctor.contains("✓ daemon running"), "{doctor}");
    assert!(!f.daemon_up(), "doctor started a daemon");
    // As setup left it, Codex is wired up.
    assert!(doctor.contains("✓ Codex: wired up"), "{doctor}");
}

#[test]
fn doctor_says_what_keeps_codexs_wiring_from_working() {
    let f = Fixture::new();
    f.run(&["setup", "--no-service"]);
    let setup_hooks = fs::read_to_string(f.hooks()).unwrap();
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_reason-network")).canonicalize().unwrap();
    let exe = exe.display().to_string();
    assert!(setup_hooks.contains(&exe), "{setup_hooks}");

    // The program the hooks run moved since.
    let gone = f.root.join("moved/reason-network").display().to_string();
    fs::write(f.hooks(), setup_hooks.replace(&exe, &gone)).unwrap();
    let doctor = f.run(&["doctor"]);
    assert!(doctor.contains("✗ Codex: set up, but:"), "{doctor}");
    assert!(doctor.contains(&format!("Codex's Starling hooks run {gone}, which isn't there")), "{doctor}");
    assert!(!doctor.contains("✓ Codex: wired up"), "{doctor}");
    fs::write(f.hooks(), &setup_hooks).unwrap();

    // A hook's command that can't run (a quote opened and never closed), all else as setup left it.
    let mut v: serde_json::Value = serde_json::from_str(&setup_hooks).unwrap();
    let stop = &mut v["hooks"]["Stop"][0]["hooks"][0]["command"];
    *stop = serde_json::json!(format!("'{}", stop.as_str().unwrap()));
    fs::write(f.hooks(), serde_json::to_string(&v).unwrap()).unwrap();
    let doctor = f.run(&["doctor"]);
    assert!(doctor.contains("✗ Codex: set up, but:"), "{doctor}");
    assert!(doctor.contains("✗ Codex's Starling Stop hook can't run"), "{doctor}");
    fs::write(f.hooks(), &setup_hooks).unwrap();

    // Codex runs no hooks at all.
    let config = f.root.join("codex/config.toml");
    let setup_config = fs::read_to_string(&config).unwrap();
    let mut off: toml::Table = toml::from_str(&setup_config).unwrap();
    let features = off.entry("features").or_insert(toml::Value::Table(Default::default()));
    features.as_table_mut().unwrap().insert("hooks".into(), toml::Value::Boolean(false));
    fs::write(&config, toml::to_string(&off).unwrap()).unwrap();
    let doctor = f.run(&["doctor"]);
    assert!(doctor.contains("✗ Codex runs no hooks (`[features] hooks = false`"), "{doctor}");
    fs::write(&config, &setup_config).unwrap();

    // Only its SessionStart hook left: the ones it lost are named.
    let mut v: serde_json::Value = serde_json::from_str(&setup_hooks).unwrap();
    let events = v["hooks"].as_object_mut().unwrap();
    events.retain(|e, _| e == "SessionStart");
    fs::write(f.hooks(), serde_json::to_string(&v).unwrap()).unwrap();
    let doctor = f.run(&["doctor"]);
    assert!(doctor.contains("! Codex: set up, but:"), "{doctor}");
    for event in ["UserPromptSubmit", "PostToolUse", "Stop", "SessionEnd"] {
        assert!(doctor.contains(&format!("Codex has no {event} hook of ours")), "{event}: {doctor}");
    }
    fs::write(f.hooks(), &setup_hooks).unwrap();
    assert!(f.run(&["doctor"]).contains("✓ Codex: wired up"));
    assert!(!f.daemon_up(), "doctor started a daemon");
}

/// A Claude Code as doctor meets it: `claude mcp get` checks a server by starting it (`reason-network mcp`), which
/// starts the daemon. Setup adds the server (here, to `.claude.json` as Claude Code does); doctor then says Claude Code is
/// wired up from its config, and never asks `claude mcp get`.
#[test]
fn doctor_doesnt_start_a_daemon_through_claude_code() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let engine = env!("CARGO_BIN_EXE_reason-network");
    let (claude, log, config) = (f.root.join("claude-cli"), f.root.join("claude.log"), f.root.join("claude"));
    fs::create_dir_all(&config).unwrap();
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"health","version":"1"}}}"#;
    let script = format!(
        r#"#!/bin/sh
echo "$*" >> '{log}'
case "$1 $2" in
  "mcp get") [ -f '{cfg}/.claude.json' ] || exit 1
    printf '%s\n' '{init}' | '{engine}' mcp >/dev/null 2>&1
    echo "Status: Connected" ;;
  "mcp add") printf '%s\n' '{{"mcpServers":{{"reason-network":{{"type":"stdio","command":"{engine}","args":["mcp"]}}}}}}' > '{cfg}/.claude.json' ;;
  "plugin list") echo "[]" ;;
  *) echo '{{"outcome":"ok"}}' ;;
esac
"#,
        log = log.display(),
        cfg = config.display()
    );
    fs::write(&claude, script).unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
    let with_claude = |args: &[&str]| {
        let out = f.command().env("REASON_NETWORK_CLAUDE_BIN", &claude).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    };
    with_claude(&["setup", "--no-service"]);
    assert!(fs::read_to_string(config.join(".claude.json")).unwrap().contains("reason-network"));
    if f.daemon_up() {
        f.command().arg("stop").output().unwrap();
    }
    assert!(!f.daemon_up());
    let _ = fs::remove_file(&log);
    let doctor = with_claude(&["doctor"]);
    assert!(doctor.contains("✓ Claude Code: wired up"), "{doctor}");
    let asked = fs::read_to_string(&log).unwrap_or_default();
    assert!(!asked.contains("mcp get"), "doctor asked Claude Code to start the server: {asked}");
    assert!(!f.daemon_up(), "doctor started a daemon");
}
