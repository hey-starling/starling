//! End-to-end tests for daemon startup auto-wiring, host_agents status reporting, and one-click `agy` CLI install.
#![cfg(unix)]

use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Fixture {
    root: PathBuf,
    daemon: Option<Child>,
}

impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from("/tmp").join(format!("rn-ha-{}", ulid::Ulid::generate()));
        for dir in ["home/.gemini/antigravity", "home/.cursor", "state", "codex", "claude"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(
            root.join("state/config.toml"),
            "person = \"alex\"\nreason = false\nlan = false\ntray = false\nauto_update = false\n",
        )
        .unwrap();
        Self { root, daemon: None }
    }

    fn command(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_reason-network"));
        c.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/zsh")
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

    fn start_daemon(&mut self, install_cmd: Option<&str>) {
        let mut c = self.command();
        c.arg("daemon").stdout(Stdio::null()).stderr(Stdio::piped());
        if let Some(cmd) = install_cmd {
            c.env("REASON_NETWORK_AGY_INSTALL_CMD", cmd);
        }
        self.daemon = Some(c.spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if UnixStream::connect(self.root.join("state/network.sock")).is_ok() {
                return;
            }
            if let Some(child) = self.daemon.as_mut()
                && let Ok(Some(status)) = child.try_wait()
            {
                let out = self.daemon.take().unwrap().wait_with_output().unwrap();
                panic!("daemon exited early ({status}): {}", String::from_utf8_lossy(&out.stderr));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let log = fs::read_to_string(self.root.join("state/daemon.log")).unwrap_or_default();
        panic!("daemon socket did not come up; log:\n{log}");
    }

    fn rpc(&self, body: &str) -> Value {
        let mut s = UnixStream::connect(self.root.join("state/network.sock")).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        writeln!(s, "{body}").unwrap();
        s.flush().unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Ok(mut s) = UnixStream::connect(self.root.join("state/network.sock")) {
            let _ = writeln!(s, r#"{{"id":999,"op":"shutdown"}}"#);
        }
        if let Some(mut child) = self.daemon.take() {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if child.try_wait().ok().flatten().is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn desktop_agy_auto_wires_on_joined_daemon_startup_and_installs_cli_on_demand() {
    let mut fx = Fixture::new();
    let fake_install = r#"mkdir -p "$HOME/.local/bin" && printf '#!/bin/sh\necho "agy 1.2.3"\n' > "$HOME/.local/bin/agy" && chmod +x "$HOME/.local/bin/agy""#;

    // 1. Before joining a team, starting daemon does not silently mutate AGY config, and host_agents shows AGY unwired.
    fx.start_daemon(Some(fake_install));
    let before = fx.rpc(r#"{"id":1,"op":"host_agents"}"#);
    assert_eq!(before["ok"], true, "{before}");
    let ids: Vec<&str> =
        before["result"]["agents"].as_array().unwrap().iter().filter_map(|a| a["id"].as_str()).collect();
    assert_eq!(ids, vec!["codex", "claude", "agy"], "host_agents panel should only expose supported primary hosts");
    let agy_before = before["result"]["agents"].as_array().unwrap().iter().find(|a| a["id"] == "agy").unwrap();
    assert_eq!(agy_before["installed"], true);
    assert_eq!(agy_before["wired"], false);
    assert_eq!(agy_before["cli_installed"], false);
    assert_eq!(agy_before["can_spawn"], false);
    assert_eq!(agy_before["can_install_cli"], true);
    assert_eq!(agy_before["needs_attention"], true);

    // 2. Create a team (simulating desktop room creation), restart daemon, and confirm startup auto-wires AGY config
    //    without silently downloading agy CLI.
    let created = fx.rpc(r#"{"id":2,"op":"create_team","name":"testroom","person":"alex"}"#);
    assert_eq!(created["ok"], true, "{created}");
    if let Some(mut child) = fx.daemon.take() {
        let _ = child.wait();
    }
    fx.start_daemon(Some(fake_install));

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut agy_after_auto = Value::Null;
    while Instant::now() < deadline {
        let snap = fx.rpc(r#"{"id":3,"op":"host_agents"}"#);
        let agy = snap["result"]["agents"].as_array().unwrap().iter().find(|a| a["id"] == "agy").unwrap().clone();
        if agy["wired"] == true {
            agy_after_auto = agy;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(agy_after_auto["wired"], true, "startup should auto-wire installed AGY once in a team");
    assert_eq!(agy_after_auto["cli_installed"], false, "startup auto-wire must never silently download agy CLI");
    assert_eq!(agy_after_auto["can_install_cli"], true);
    assert_eq!(agy_after_auto["needs_attention"], true);
    assert!(fx.root.join("home/.gemini/config/mcp_config.json").is_file());
    assert!(fx.root.join("home/.gemini/config/hooks.json").is_file());

    // 3. Explicit one-click install_cli downloads agy into ~/.local/bin, updates ~/.zshrc PATH, and makes AGY spawn-ready.
    let setup = fx.rpc(r#"{"id":4,"op":"setup_agents","agent":"agy","install_cli":true}"#);
    assert_eq!(setup["ok"], true, "{setup}");
    assert_eq!(setup["result"]["cli_installed_now"], true);
    assert_eq!(setup["result"]["path_updated"], true);
    assert_eq!(setup["result"]["needs_login"], true);
    let agy_ready = setup["result"]["agents"].as_array().unwrap().iter().find(|a| a["id"] == "agy").unwrap();
    assert_eq!(agy_ready["wired"], true);
    assert_eq!(agy_ready["cli_installed"], true);
    assert_eq!(agy_ready["can_spawn"], true);
    assert_eq!(agy_ready["can_install_cli"], false);
    assert_eq!(agy_ready["needs_attention"], false);
    let zshrc = fs::read_to_string(fx.root.join("home/.zshrc")).unwrap();
    assert!(zshrc.contains(".local/bin"), "{zshrc}");
}
