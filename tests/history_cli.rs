//! `history` from an agent's shell reads only its own project's history; from a terminal, any registered project's.
//! No real HOME, agent history, or daemon.
#![cfg(unix)]

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

struct Lab {
    root: PathBuf,
    aster: PathBuf,
}

impl Lab {
    fn new() -> Lab {
        let root = PathBuf::from("/tmp").join(format!("rn-hist-{}", ulid::Ulid::generate()));
        let mut real = Vec::new();
        for name in ["aster", "boreal"] {
            let dir = root.join("work").join(name);
            fs::create_dir_all(&dir).unwrap();
            git(&dir, &["init", "-q"]);
            git(&dir, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "x"]);
            real.push(fs::canonicalize(&dir).unwrap());
        }
        fs::create_dir_all(root.join("state")).unwrap();
        let config = format!(
            "lan = false\ntray = false\nreason = false\nauto_update = false\n\n[[project]]\npath = \"{}\"\nname = \"aster\"\n\n[[project]]\npath = \"{}\"\nname = \"boreal\"\n",
            real[0].display(),
            real[1].display()
        );
        fs::write(root.join("state/config.toml"), config).unwrap();
        Lab { aster: real[0].clone(), root }
    }

    fn run(&self, agent: Option<(&str, &str)>, args: &[&str]) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_reason-network"));
        c.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.root.join("home"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("CLAUDE_CONFIG_DIR", self.root.join("claude"))
            .env("REASON_NETWORK_HOME", self.root.join("state"))
            .current_dir(&self.aster)
            .arg("history")
            .args(args);
        if let Some((k, v)) = agent {
            c.env(k, v);
        }
        c.output().unwrap()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn an_agents_shell_reads_only_its_own_projects_history_and_a_terminal_any() {
    let lab = Lab::new();
    let text = |o: &Output| format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let out = lab.run(None, &["overview", "--project", "boreal"]);
    assert!(out.status.success() && text(&out).contains("Project boreal"), "{}", text(&out));
    for agent in
        [("CODEX_SANDBOX", "seatbelt"), ("CLAUDECODE", "1"), ("AI_AGENT", "pi"), ("REASON_NETWORK_AGENT", "codex")]
    {
        let out = lab.run(Some(agent), &["overview", "--project", "boreal"]);
        assert!(!out.status.success(), "{agent:?}: {}", text(&out));
        assert!(text(&out).contains("--project can't name another"), "{agent:?}: {}", text(&out));
        assert!(!text(&out).contains("Project boreal"), "{agent:?}: {}", text(&out));
        let out = lab.run(Some(agent), &["sessions", "--json"]);
        assert!(out.status.success(), "{agent:?}: {}", text(&out));
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["project"]["name"], "aster", "{agent:?}");
    }
}

/// What setup lets agents do without asking, as it writes it into their own settings: the four history tools, never
/// the history command (a prefix rule for it would let `--project` through, which reads any project).
#[test]
fn setup_lets_agents_use_the_history_tools_without_asking_but_never_the_command() {
    use std::os::unix::fs::PermissionsExt;
    const TOOLS: [&str; 4] = ["history_overview", "history_sessions", "history_search", "history_read"];
    let lab = Lab::new();
    let (claude_dir, codex_dir) = (lab.root.join("claude"), lab.root.join("codex"));
    fs::create_dir_all(&claude_dir).unwrap();
    fs::create_dir_all(&codex_dir).unwrap();
    // A Claude Code CLI that says yes to what setup asks of it.
    let claude = lab.root.join("claude-cli");
    fs::write(
        &claude,
        "#!/bin/sh\ncase \"$1 $2\" in\n  \"plugin list\") echo \"[]\" ;;\n  *) echo '{\"outcome\":\"ok\"}' ;;\nesac\n",
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_reason-network"));
    c.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", lab.root.join("home"))
        .env("CODEX_HOME", &codex_dir)
        .env("CLAUDE_CONFIG_DIR", &claude_dir)
        .env("REASON_NETWORK_HOME", lab.root.join("state"))
        .env("REASON_NETWORK_NO_SERVICE", "1")
        .env("REASON_NETWORK_NO_TRAY", "1")
        .env("REASON_NETWORK_NO_UPDATE", "1")
        .env("REASON_NETWORK_NO_MDNS", "1")
        .env("REASON_NETWORK_CLAUDE_BIN", &claude);
    for name in ["CODEX", "GROK", "CURSOR-AGENT", "ZCODE", "GEMINI", "COPILOT", "OPENCODE", "PI", "DSH", "REASON", "GH"]
    {
        c.env(format!("REASON_NETWORK_{name}_BIN"), lab.root.join("missing-cli"));
    }
    let out = c.args(["setup", "--no-service"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    // Claude Code: the tools are allowed; of the commands, only `send`.
    let settings: serde_json::Value =
        serde_json::from_slice(&fs::read(claude_dir.join("settings.json")).unwrap()).unwrap();
    let allow: Vec<&str> =
        settings["permissions"]["allow"].as_array().unwrap().iter().filter_map(|r| r.as_str()).collect();
    for t in TOOLS {
        assert!(allow.contains(&format!("mcp__reason-network__{t}").as_str()), "{t}: {allow:?}");
    }
    // Judged by each rule's shape: the binary's path in a command rule can say anything.
    let commands: Vec<&&str> = allow.iter().filter(|r| r.starts_with("Bash(")).collect();
    assert!(!commands.is_empty() && commands.iter().all(|r| r.ends_with(" send:*)")), "{allow:?}");

    // Codex: the tools are approved, everything else of ours asks; its rules let through only `send`.
    let config: toml::Value = toml::from_str(&fs::read_to_string(codex_dir.join("config.toml")).unwrap()).unwrap();
    let ours = &config["mcp_servers"]["reason-network"];
    assert_eq!(ours["default_tools_approval_mode"].as_str(), Some("prompt"));
    for t in TOOLS {
        assert_eq!(ours["tools"][t]["approval_mode"].as_str(), Some("approve"), "{t}");
    }
    let rules = fs::read_to_string(codex_dir.join("rules/reason-network.rules")).unwrap();
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_reason-network")).canonicalize().unwrap();
    let patterns: Vec<serde_json::Value> = rules
        .lines()
        .filter_map(|l| l.strip_prefix("prefix_rule(pattern = ")?.split_once(", decision")?.0.parse().ok())
        .collect();
    assert_eq!(patterns, [serde_json::json!([exe, "send"])], "{rules}");
}
