//! `setup` then `setup --remove`, in a home of its own (no real HOME, agent, service or team): what removal leaves is
//! what was there before. Files setup made go whole, shells of ours included; files the person had are as they were.
#![cfg(unix)]

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

struct Home {
    root: PathBuf,
}

impl Home {
    /// A home where Codex, Cursor, Gemini CLI, Copilot CLI and opencode are installed (their folders are there, which
    /// is how setup finds them with their programs missing), and Claude Code isn't.
    fn new() -> Self {
        let root = PathBuf::from("/tmp").join(format!("rn-sr-{}", ulid::Ulid::generate()));
        for dir in ["home/.codex", "home/.cursor", "home/.gemini", "home/.copilot", "home/.config/opencode", "state"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("state/config.toml"), "reason=false\nlan=false\ntray=false\nauto_update=false\n").unwrap();
        Home { root }
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    /// What setup recorded adding to the agents' files (`setup-made.json` in its own folder), by file.
    fn made(&self) -> serde_json::Map<String, serde_json::Value> {
        let text = fs::read_to_string(self.root.join("state/setup-made.json")).unwrap_or_else(|_| "{}".into());
        serde_json::from_str(&text).unwrap()
    }

    fn run(&self, args: &[&str]) -> String {
        let mut c = Command::new(env!("CARGO_BIN_EXE_reason-network"));
        c.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.home())
            .env("REASON_NETWORK_HOME", self.root.join("state"))
            .env("REASON_NETWORK_NO_SERVICE", "1")
            .env("REASON_NETWORK_NO_TRAY", "1")
            .env("REASON_NETWORK_NO_UPDATE", "1")
            .env("REASON_NETWORK_NO_MDNS", "1")
            .current_dir(self.home())
            .stdin(Stdio::null());
        for name in ["CLAUDE", "CODEX", "GROK", "CURSOR-AGENT", "ZCODE", "GEMINI", "COPILOT", "OPENCODE", "PI", "DSH"] {
            c.env(format!("REASON_NETWORK_{name}_BIN"), self.root.join("missing-cli"));
        }
        let out = c.args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    /// Every file in the home, by its path there, with what it says.
    fn files(&self) -> BTreeMap<String, String> {
        fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, String>) {
            for e in fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, root, out);
                } else {
                    let name = p.strip_prefix(root).unwrap().display().to_string();
                    out.insert(name, fs::read_to_string(&p).unwrap_or_default());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.home(), &self.home(), &mut out);
        out
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = Command::new(env!("CARGO_BIN_EXE_reason-network"))
            .env_clear()
            .env("HOME", self.home())
            .env("REASON_NETWORK_HOME", self.root.join("state"))
            .arg("stop")
            .output();
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// None of the agents' configs there before: setup writes each, and removal takes each out whole, with nothing of ours
/// left in an empty shell (an empty hooks.json, an empty config.toml).
#[test]
fn setup_then_remove_leaves_a_home_without_these_files_as_it_was() {
    let h = Home::new();
    let before = h.files();
    assert!(before.is_empty(), "{before:?}");
    h.run(&["setup", "--no-service"]);
    let set_up = h.files();
    for file in [
        ".codex/config.toml",
        ".codex/hooks.json",
        ".cursor/mcp.json",
        ".cursor/hooks.json",
        ".gemini/settings.json",
        ".copilot/mcp-config.json",
        ".config/opencode/opencode.json",
    ] {
        assert!(set_up.get(file).is_some_and(|t| t.contains("reason-network")), "{file} set up: {set_up:?}");
        let path = h.home().join(file).display().to_string();
        assert_eq!(h.made()[&path]["file"], true, "{file} recorded as setup's");
    }
    let said = h.run(&["setup", "--remove", "--no-service"]);
    assert!(said.contains("removed ~/.codex/hooks.json") && said.contains("removed ~/.cursor/hooks.json"), "{said}");
    assert_eq!(h.files(), before, "what removal left");
    assert!(h.made().is_empty(), "nothing of setup's left to know of: {:?}", h.made());
}

/// The person's own configs there before: each is as it was after removal (their keys, their servers, their empty
/// ones, and the empty ones they added after setup), and what setup added beside them goes. Only setup's backups of
/// them are left besides.
#[test]
fn setup_then_remove_gives_the_persons_own_files_back_as_they_were() {
    let h = Home::new();
    let own = [
        (".gemini/settings.json", r#"{ "theme": "Default", "general": {} }"#),
        (".cursor/mcp.json", r#"{ "mcpServers": { "mine": { "command": "/bin/echo" } } }"#),
        (".cursor/hooks.json", r#"{ "hooks": { "stop": [{ "command": "/bin/echo mine" }] } }"#),
        (".copilot/mcp-config.json", r#"{ "mcpServers": { "mine": { "command": "/bin/echo" } } }"#),
        (".config/opencode/opencode.json", r#"{ "theme": "opencode" }"#),
    ];
    for (file, text) in own {
        fs::write(h.home().join(file), text).unwrap();
    }
    let codex = "model = \"gpt-mine\"\n\n[mcp_servers.mine]\ncommand = \"/bin/echo\"\n";
    fs::write(h.home().join(".codex/config.toml"), codex).unwrap();
    h.run(&["setup", "--no-service"]);
    // Empty keys the person adds after setup are theirs, though setup's backup of the file hasn't them.
    let settings = h.home().join(".gemini/settings.json");
    let mut edited: serde_json::Value = serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    edited["later"] = serde_json::json!({});
    fs::write(&settings, edited.to_string()).unwrap();
    h.run(&["setup", "--remove", "--no-service"]);
    let after = h.files();
    for (file, text) in own {
        let mut was: serde_json::Value = serde_json::from_str(text).unwrap();
        if file == ".gemini/settings.json" {
            was["later"] = serde_json::json!({});
        }
        let now: serde_json::Value = serde_json::from_str(&after[file]).unwrap();
        assert_eq!(now, was, "{file}");
    }
    let lines = |t: &str| t.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect::<Vec<_>>();
    assert_eq!(lines(&after[".codex/config.toml"]), lines(codex));
    // Besides theirs: setup's backups of them, and nothing else.
    let mut others: Vec<&String> = after.keys().filter(|k| !own.iter().any(|(f, _)| f == k)).collect();
    others.retain(|k| *k != ".codex/config.toml" && !k.ends_with(".bak-reason"));
    assert!(others.is_empty(), "{others:?}");
}

/// Removal where setup never ran: every file is left exactly as it is, empty ones and empty keys included, and none is
/// made. Only what setup recorded adding ever goes.
#[test]
fn remove_without_setup_leaves_every_file_as_it_is() {
    let h = Home::new();
    let own = [
        (".gemini/settings.json", r#"{"general": {}}"#),
        (".codex/config.toml", ""),
        (".codex/hooks.json", r#"{"hooks": {}}"#),
        (".cursor/hooks.json", r#"{"version": 1, "hooks": {}}"#),
        (".cursor/mcp.json", "{}"),
        (".copilot/mcp-config.json", r#"{"mcpServers": {}}"#),
        (".config/opencode/opencode.json", "{}"),
    ];
    for (file, text) in own {
        fs::write(h.home().join(file), text).unwrap();
    }
    let before = h.files();
    h.run(&["setup", "--remove", "--no-service"]);
    assert_eq!(h.files(), before);
    assert!(h.made().is_empty());
}

/// Removal in a home where the agents are installed and have no config yet (Codex, and Grok CLI by its folder): it
/// makes none, and says no file changed.
#[test]
fn remove_without_setup_makes_no_file_where_there_was_none() {
    let h = Home::new();
    fs::create_dir_all(h.home().join(".grok")).unwrap();
    let said = h.run(&["setup", "--remove", "--no-service"]);
    assert_eq!(h.files(), BTreeMap::new(), "{said}");
    assert!(!said.contains("updated"), "{said}");
    assert!(h.made().is_empty());
}
