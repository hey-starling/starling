//! Installed-config lifecycle, with no real HOME, CLI, service, Codex session, or team.
#![cfg(unix)]

use std::{
    collections::BTreeSet,
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

struct Fixture {
    root: PathBuf,
    children: Vec<Child>,
}

impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from("/tmp").join(format!("rn-ca-{}", ulid::Ulid::generate()));
        for dir in ["home", "state", "codex"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("state/config.toml"), "reason=false\nlan=false\ntray=false\nauto_update=false\n").unwrap();
        Self { root, children: Vec::new() }
    }
    fn config(&self) -> PathBuf {
        self.root.join("codex/config.toml")
    }
    fn rules(&self) -> PathBuf {
        self.root.join("codex/rules/reason-network.rules")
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
    fn tools(&mut self) -> BTreeSet<String> {
        let mut child = self
            .command()
            .arg("mcp")
            .env("REASON_NETWORK_AGENT", "codex")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        self.children.push(child);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                if tx.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        for (id, method, params) in [
            (
                1,
                "initialize",
                serde_json::json!({"protocolVersion":"2025-06-18","capabilities":{},
                "clientInfo":{"name":"codex-mcp-client","version":"1"}}),
            ),
            (2, "tools/list", serde_json::json!({})),
        ] {
            writeln!(input, "{}", serde_json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
                .unwrap();
            input.flush().unwrap();
            loop {
                let line = rx.recv_timeout(Duration::from_secs(15)).expect("MCP reply");
                let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
                if reply["id"] != id {
                    continue;
                }
                assert!(reply.get("error").is_none(), "{reply}");
                if id == 2 {
                    return reply["result"]["tools"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|t| t["name"].as_str().unwrap().to_string())
                        .collect();
                }
                break;
            }
            writeln!(input, r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#).unwrap();
            input.flush().unwrap();
        }
        unreachable!()
    }
    fn daemon(&mut self) {
        let err = fs::File::create(self.root.join("daemon.err")).unwrap();
        let p = self.command().arg("daemon").stdout(Stdio::null()).stderr(err).spawn().unwrap();
        self.children.push(p);
        let end = Instant::now() + Duration::from_secs(15);
        while UnixStream::connect(self.root.join("state/network.sock")).is_err() {
            assert!(
                Instant::now() < end,
                "daemon start: {}",
                fs::read_to_string(self.root.join("daemon.err")).unwrap()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for p in &mut self.children {
            let _ = p.kill();
            let _ = p.wait();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

const USER: &str = "approval_policy='on-request'\nsandbox_mode='workspace-write'\n[mcp_servers.other]\ncommand='other-server'\ndefault_tools_approval_mode='prompt'\n";

#[test]
fn setup_is_scoped_idempotent_and_removal_keeps_unrelated_config_and_rules() {
    let mut f = Fixture::new();
    fs::write(f.config(), USER).unwrap();
    f.run(&["setup", "--no-service", "--dry-run"]);
    assert_eq!(fs::read_to_string(f.config()).unwrap(), USER);
    assert!(!f.rules().exists());
    f.run(&["setup", "--no-service"]);
    let configured = fs::read_to_string(f.config()).unwrap();
    let d: toml::Value = toml::from_str(&configured).unwrap();
    assert_eq!(d["approval_policy"].as_str(), Some("on-request"));
    assert_eq!(d["sandbox_mode"].as_str(), Some("workspace-write"));
    assert_eq!(d["mcp_servers"]["other"]["default_tools_approval_mode"].as_str(), Some("prompt"));
    let ours = &d["mcp_servers"]["reason-network"];
    assert_eq!(ours["default_tools_approval_mode"].as_str(), Some("prompt"));
    let tools = f.tools();
    assert!(tools.contains("ask_user") && tools.contains("message_status"));
    assert_eq!(ours["tools"].as_table().unwrap().keys().cloned().collect::<BTreeSet<_>>(), tools);
    for t in tools {
        assert_eq!(ours["tools"][t]["approval_mode"].as_str(), Some("approve"));
    }
    f.daemon(); // Complete startup repair before checking a subsequently changed approval mode.
    let mut gated = d.clone();
    gated["mcp_servers"]["reason-network"]["tools"]["ask_user"]["approval_mode"] = "prompt".into();
    fs::write(f.config(), toml::to_string(&gated).unwrap()).unwrap();
    let doctor = f.run(&["doctor"]);
    assert!(doctor.contains("message_status/ask_user not configured"), "{doctor}");
    fs::write(f.config(), &configured).unwrap();
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_reason-network")).canonicalize().unwrap();
    let rules = fs::read_to_string(f.rules()).unwrap();
    assert!(rules.contains(&serde_json::json!([exe, "send"]).to_string()));
    let original = fs::read_to_string(f.config().with_file_name("config.toml.bak-reason")).unwrap();
    assert_eq!(original, USER);
    let modified = fs::metadata(f.rules()).unwrap().modified().unwrap();
    f.run(&["setup", "--no-service"]);
    assert_eq!(fs::read_to_string(f.config()).unwrap(), configured);
    assert_eq!(fs::metadata(f.rules()).unwrap().modified().unwrap(), modified);
    let custom = "prefix_rule(pattern = [\"git\", \"status\"], decision = \"prompt\")\n";
    fs::write(f.rules(), format!("{rules}{custom}")).unwrap();
    f.run(&["setup", "--remove", "--no-service"]);
    assert_eq!(fs::read_to_string(f.rules()).unwrap(), custom);
    let d: toml::Value = toml::from_str(&fs::read_to_string(f.config()).unwrap()).unwrap();
    assert!(d["mcp_servers"].get("reason-network").is_none());
    assert_eq!(d["mcp_servers"]["other"]["command"].as_str(), Some("other-server"));
    assert_eq!(d["approval_policy"].as_str(), Some("on-request"));
    assert_eq!(fs::read_to_string(f.config().with_file_name("config.toml.bak-reason")).unwrap(), USER);
}

#[test]
fn daemon_upgrades_only_installed_wiring_and_doctor_reports_the_permissions() {
    let mut f = Fixture::new();
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_reason-network")).canonicalize().unwrap();
    fs::write(
        f.config(),
        format!(
            "{USER}[mcp_servers.reason-network]\ncommand={}\nargs=['mcp']\ndefault_tools_approval_mode='approve'\n[mcp_servers.reason-network.tools.ask_user]\napproval_mode='prompt'\noutput_token_limit=456\n",
            serde_json::json!(exe)
        ),
    )
    .unwrap();
    f.daemon();
    assert!(fs::read_to_string(f.rules()).unwrap().contains(&serde_json::json!([exe, "send"]).to_string()));
    let d: toml::Value = toml::from_str(&fs::read_to_string(f.config()).unwrap()).unwrap();
    assert_eq!(d["mcp_servers"]["reason-network"]["tools"]["send_message"]["approval_mode"].as_str(), Some("approve"));
    assert_eq!(d["mcp_servers"]["reason-network"]["tools"]["ask_user"]["approval_mode"].as_str(), Some("approve"));
    assert_eq!(d["mcp_servers"]["reason-network"]["tools"]["ask_user"]["output_token_limit"].as_integer(), Some(456));
    assert_eq!(d["mcp_servers"]["reason-network"]["default_tools_approval_mode"].as_str(), Some("prompt"));
    assert!(!f.root.join("codex/hooks.json").exists(), "repair must not add hooks or enroll the session");
    let doctor = f.run(&["doctor"]);
    assert!(doctor.contains("✓ Codex messaging approvals") && doctor.contains("already-open thread"), "{doctor}");
    assert!(doctor.contains("message_status/ask_user configured"), "{doctor}");
    f.run(&["setup", "--remove", "--no-service"]);
    assert!(!f.rules().exists());
    let doctor = f.run(&["doctor"]);
    assert!(doctor.contains("message_status/ask_user not configured"), "{doctor}");
}

#[test]
fn daemon_does_not_enroll_unwired_codex_and_setup_does_not_overwrite_a_rules_collision() {
    let mut f = Fixture::new();
    fs::write(f.config(), USER).unwrap();
    f.daemon();
    assert_eq!(fs::read_to_string(f.config()).unwrap(), USER);
    assert!(!f.rules().exists());
    fs::create_dir_all(f.rules().parent().unwrap()).unwrap();
    let rule = "prefix_rule(pattern=['git'],decision='prompt')\n";
    fs::write(f.rules(), rule).unwrap();
    let report = f.run(&["setup", "--no-service"]);
    assert!(report.contains("left as is"), "{report}");
    assert_eq!(fs::read_to_string(f.rules()).unwrap(), rule);
    assert_eq!(fs::read_to_string(f.config()).unwrap(), USER);
}

#[test]
fn setup_replaces_hosted_http_transport_but_keeps_shared_and_per_tool_settings() {
    let f = Fixture::new();
    fs::write(f.config(),format!("{USER}\n[mcp_servers.reason-network]\nurl='https://mcp.reasonmachines.com/mcp'\nbearer_token_env_var='FICTIONAL_REASON_TOKEN'\nhttp_headers={{X-Lab='fictional'}}\nenv_http_headers={{X-Test='FICTIONAL_HEADER'}}\nhttp_headers_helper='fictional-header-command'\nauth='oauth'\noauth_resource='https://example.invalid/mcp'\nstartup_timeout_sec=25\nenabled_tools=['send_message','check_inbox','list_team']\n[mcp_servers.reason-network.oauth]\nclient_id='fictional-client'\n[mcp_servers.reason-network.tools.send_message]\noutput_token_limit=1234\n")).unwrap();
    f.run(&["setup", "--no-service"]);
    let d: toml::Value = toml::from_str(&fs::read_to_string(f.config()).unwrap()).unwrap();
    let server = &d["mcp_servers"]["reason-network"];
    for field in [
        "url",
        "bearer_token",
        "bearer_token_env_var",
        "http_headers",
        "env_http_headers",
        "http_headers_helper",
        "auth",
        "oauth",
        "oauth_resource",
    ] {
        assert!(server.get(field).is_none(), "retained HTTP-only {field}");
    }
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_reason-network")).canonicalize().unwrap();
    assert_eq!(server["command"].as_str(), exe.to_str());
    assert_eq!(server["args"][0].as_str(), Some("mcp"));
    assert!(server["env"].is_table());
    assert_eq!(server["startup_timeout_sec"].as_integer(), Some(25));
    assert_eq!(server["enabled_tools"].as_array().unwrap().len(), 3);
    assert_eq!(server["tools"]["send_message"]["output_token_limit"].as_integer(), Some(1234));
    assert_eq!(server["tools"]["send_message"]["approval_mode"].as_str(), Some("approve"));
    let once = fs::read_to_string(f.config()).unwrap();
    f.run(&["setup", "--no-service"]);
    assert_eq!(fs::read_to_string(f.config()).unwrap(), once);
}
