//! What `doctor` checks of an agent's wiring beyond its settings naming Reason Network: that each of our hooks runs a
//! program that is there, that every event setup puts a hook on has one, that Codex runs hooks at all, and that Claude
//! Code's plugin, when it is on, has its files (and runs a program that is there). Setup's own idea of "wired up"
//! (`Agent::wired`) is left as it is: this only says what would keep the wiring from working.

use super::{CLI, read_json};
use crate::AGENT_NAME;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The events setup puts a hook of ours on, Claude Code's and Codex's alike, and what each one does.
pub const EVENTS: [(&str, &str); 5] = [
    ("SessionStart", "put a new session on the network"),
    ("UserPromptSubmit", "send a prompt led by @ and a teammate's name"),
    ("PostToolUse", "hand a message over while a turn runs"),
    ("Stop", "hand a message over when a turn ends"),
    ("SessionEnd", "take a session off the network when it ends"),
];

/// Antigravity hook events (`hooks.json`): `(event, cli_subcommand, description, timeout_secs)`.
pub const AGY_EVENTS: [(&str, &str, &str, u64); 6] = [
    ("SessionStart", "session-start", "put a new session on the network", 10),
    ("PreInvocation", "pre-invocation", "send a prompt led by @ and deliver mail at each turn", 30),
    ("PostInvocation", "post-invocation", "hand a message over while a turn runs", 10),
    ("PreToolUse", "pre-tool-use", concat!("allow ", crate::brand!(), " tools without blocking prompts"), 10),
    ("PostToolUse", "post-tool-use", "track active tool progress", 10),
    ("Stop", "stop", "hand a message over when a turn ends", 15),
];

/// The program a hook command runs: `command` itself where it runs with `args` (no shell), else the first word of its
/// command line, unquoted the way `shell_cmd` quotes it (`'…'` with `'\''` inside, or PowerShell's `& '…'` with `''`).
pub fn program(hook: &Value) -> Option<PathBuf> {
    let command = hook["command"].as_str()?.trim();
    if hook["args"].is_array() {
        return (!command.is_empty()).then(|| PathBuf::from(command));
    }
    if let Some(rest) = command.strip_prefix("& '") {
        let mut out = String::new();
        let mut chars = rest.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    out.push('\'');
                    continue;
                }
                return Some(PathBuf::from(out));
            }
            out.push(c);
        }
        return None;
    }
    let (mut out, mut quoted) = (String::new(), false);
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => quoted = !quoted,
            '\\' if !quoted && !cfg!(windows) => out.push(chars.next()?),
            c if c.is_whitespace() && !quoted => break,
            c => out.push(c),
        }
    }
    (!out.is_empty() && !quoted).then(|| PathBuf::from(out))
}

/// Whether `program` is there to run: a path that is a file, or a bare name found on PATH.
fn there(program: &Path) -> bool {
    if program.components().count() > 1 || program.is_absolute() {
        return program.is_file();
    }
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|d| d.join(program).is_file()))
}

/// Our hooks in an agent's `hooks` (an object by event, each a list of groups of hooks), as (event, program) pairs: no
/// program where its command can't be read as one (a quote left open, say), which then can't run.
fn ours(hooks: &Value, agent: &str) -> Vec<(String, Option<PathBuf>)> {
    let Some(events) = hooks.as_object() else { return Vec::new() };
    let mut out = Vec::new();
    for (event, groups) in events {
        let hooks = groups.as_array().into_iter().flatten().filter_map(|g| g["hooks"].as_array()).flatten();
        for h in hooks.filter(|h| super::ours_for(h, agent)) {
            out.push((event.clone(), program(h)));
        }
    }
    out
}

/// What keeps `name`'s hooks of ours (in `hooks`, its `hooks` object) from working: commands that run no program,
/// programs that aren't there, and events setup puts one on that have none. Lines for `doctor`, each with its mark.
pub fn hook_problems(name: &str, hooks: &Value, agent: &str) -> Vec<String> {
    let ours = ours(hooks, agent);
    let events: Vec<(&str, &str)> = EVENTS.to_vec();
    report_hook_problems(name, &ours, &events)
}

fn report_hook_problems(name: &str, ours: &[(String, Option<PathBuf>)], events: &[(&str, &str)]) -> Vec<String> {
    let mut out = Vec::new();
    // A command that names no program it can run is no hook for its event, though it is there.
    for (event, _) in ours.iter().filter(|(_, p)| p.is_none()) {
        out.push(format!(
            "✗ {name}'s {} {event} hook can't run: its command names no program (a quote left open?): \
             `{CLI} setup` writes it again",
            crate::BRAND
        ));
    }
    let mut gone: Vec<PathBuf> = ours.iter().filter_map(|(_, p)| p.clone()).filter(|p| !there(p)).collect();
    gone.dedup();
    for p in gone {
        out.push(format!(
            "✗ {name}'s {} hooks run {}, which isn't there (moved, or installed somewhere else since?): \
             `{CLI} setup` points them at this one",
            crate::BRAND,
            p.display()
        ));
    }
    for (event, does) in events {
        // One that can't run is said above.
        if !ours.iter().any(|(e, _)| e == event) {
            out.push(format!("! {name} has no {event} hook of ours, so it doesn't {does}: `{CLI} setup` adds it"));
        }
    }
    out
}

/// Our AGY hooks in `hooks.json` (top-level group name → event → list of flat handlers or matcher groups).
fn agy_ours(hooks: &Value) -> Vec<(String, Option<PathBuf>)> {
    let Some(groups) = hooks.as_object() else { return Vec::new() };
    let mut out = Vec::new();
    for events in groups.values().filter_map(Value::as_object) {
        for (event, list) in events {
            let Some(entries) = list.as_array() else { continue };
            for item in entries {
                if let Some(nested) = item.get("hooks").and_then(Value::as_array) {
                    for h in nested.iter().filter(|h| super::ours_for(h, crate::hosts::agent::AGY)) {
                        out.push((event.clone(), program(h)));
                    }
                } else if super::ours_for(item, crate::hosts::agent::AGY) {
                    out.push((event.clone(), program(item)));
                }
            }
        }
    }
    out
}

/// What keeps Antigravity's wiring from working, for `doctor`.
pub fn agy_problems(config_dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mcp_path = config_dir.join("mcp_config.json");
    if let Ok(mcp) = read_json(&mcp_path)
        && let Some(entry) = mcp["mcpServers"][AGENT_NAME].as_object()
    {
        if entry.get("enabled").and_then(Value::as_bool) == Some(false)
            || entry.get("disabled").and_then(Value::as_bool) == Some(true)
        {
            out.push(format!(
                "✗ Antigravity's {} MCP server is turned off in {}",
                crate::BRAND,
                crate::util::tilde(&mcp_path.display().to_string())
            ));
        }
        if let Some(cmd) = entry.get("command").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            let p = PathBuf::from(cmd);
            if !there(&p) {
                out.push(format!(
                    "✗ Antigravity's {} MCP server runs {}, which isn't there: `{CLI} setup` points it at \
                     this one",
                    crate::BRAND,
                    p.display()
                ));
            }
        }
    }
    let hooks = read_json(&config_dir.join("hooks.json")).unwrap_or_default();
    let events: Vec<(&str, &str)> = AGY_EVENTS.iter().map(|(e, _, d, _)| (*e, *d)).collect();
    out.extend(report_hook_problems("Antigravity (AGY)", &agy_ours(&hooks), &events));
    let sidecar_path = config_dir.join("sidecars").join(AGENT_NAME).join("sidecar.json");
    if let Ok(sidecar) = read_json(&sidecar_path)
        && let Some(cmd) = sidecar.get("command").and_then(Value::as_str).filter(|s| !s.is_empty())
    {
        let p = PathBuf::from(cmd);
        if !there(&p) {
            out.push(format!(
                "✗ Antigravity's {} sidecar runs {}, which isn't there: `{CLI} setup` points it at this one",
                crate::BRAND,
                p.display()
            ));
        }
    } else {
        out.push(format!(
            "! Antigravity has no {} desktop sidecar in {}, so idle desktop conversations wait for the \
             next turn: `{CLI} setup` adds it",
            crate::BRAND,
            crate::util::tilde(&sidecar_path.display().to_string())
        ));
    }
    let cfg_path = config_dir.join("config.json");
    if let Ok(cfg) = read_json(&cfg_path)
        && cfg["sidecars"][AGENT_NAME]["enabled"].as_bool() != Some(true)
    {
        out.push(format!(
            "! Antigravity's {} sidecar is not enabled in {}: `{CLI} setup` enables it",
            crate::BRAND,
            crate::util::tilde(&cfg_path.display().to_string())
        ));
    }
    out
}

/// Whether Codex's config turns its hooks off (`[features] hooks = false`): then none of ours run.
pub fn codex_hooks_off(config: &str) -> bool {
    config.parse::<toml::Table>().ok().and_then(|t| t.get("features")?.get("hooks")?.as_bool()).is_some_and(|on| !on)
}

/// What keeps Codex's wiring from working, for `doctor`.
pub fn codex_problems(codex_home: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let config = codex_home.join("config.toml");
    if std::fs::read_to_string(&config).is_ok_and(|t| codex_hooks_off(&t)) {
        out.push(format!(
            "✗ Codex runs no hooks (`[features] hooks = false` in {}): messages wait until it checks its inbox, and a \
             prompt led by @ isn't sent; take that line out (or set it to true)",
            crate::util::tilde(&config.display().to_string())
        ));
    }
    let hooks = read_json(&codex_home.join("hooks.json")).unwrap_or_default();
    out.extend(hook_problems("Codex", &hooks["hooks"], "codex"));
    out
}

/// What keeps Claude Code's hooks of ours from working, for `doctor`.
pub fn claude_problems(settings: &Path) -> Vec<String> {
    let v = read_json(settings).unwrap_or_default();
    hook_problems("Claude Code", &v["hooks"], crate::hosts::agent::CLAUDE_CODE)
}

/// What keeps Claude Code's plugin from working when it is on: its files gone from `dir` (the daemon puts them back
/// when it starts), or its hooks module running a program that isn't there.
pub fn plugin_problems(dir: &Path, files: &[(PathBuf, String)]) -> Vec<String> {
    let missing: Vec<&PathBuf> = files.iter().map(|(p, _)| p).filter(|p| !dir.join(p).is_file()).collect();
    if !missing.is_empty() {
        return vec![format!(
            "✗ Claude Code: the {AGENT_NAME} plugin is on, but its files are gone from {} ({} of {}), so @ doesn't list \
             teammates: they come back when the daemon starts again, or with `{CLI} setup`",
            crate::util::tilde(&dir.display().to_string()),
            missing.len(),
            files.len()
        )];
    }
    let module = std::fs::read_to_string(dir.join(AGENT_NAME).join("hooks/register.ts")).unwrap_or_default();
    let engine = module.lines().find_map(|l| l.trim().strip_prefix("const ENGINE = \"")?.strip_suffix('"'));
    match engine.map(|e| PathBuf::from(e.replace("\\\\", "\\"))) {
        Some(p) if !there(&p) => vec![format!(
            "✗ Claude Code: the {AGENT_NAME} plugin runs {}, which isn't there: it is rewritten for this one when the \
             daemon starts again, or with `{CLI} setup`",
            p.display()
        )],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("rn-wiring-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Our hooks for every event, running `exe` as setup writes them.
    fn hooks(exe: &Path, agent: &str, events: &[&str]) -> Value {
        let mut out = serde_json::Map::new();
        for e in events {
            let cmd = super::super::shell_cmd(exe, &format!("hook {agent} {}", e.to_lowercase()));
            out.insert(e.to_string(), json!([{ "hooks": [{ "type": "command", "command": cmd }] }]));
        }
        Value::Object(out)
    }

    #[test]
    fn a_hooks_program_is_read_back_as_setup_wrote_it() {
        let cmd = |exe: &str| json!({ "command": super::super::shell_cmd(Path::new(exe), "hook codex stop") });
        for exe in ["/usr/local/bin/reason-network", "/Users/Alex Smith/bin/reason-network", "/tmp/it's/reason-network"]
        {
            assert_eq!(program(&cmd(exe)), Some(PathBuf::from(exe)), "{exe}");
        }
        // Run with its arguments, through no shell (Claude Code on Windows); and PowerShell's quoting.
        let exec =
            json!({ "command": r"C:\Users\Alex Smith\reason-network.exe", "args": ["hook", "claude-code", "stop"] });
        assert_eq!(program(&exec), Some(PathBuf::from(r"C:\Users\Alex Smith\reason-network.exe")));
        let ps = json!({ "command": r"& 'C:\Users\O''Brien\reason-network.exe' hook codex stop" });
        assert_eq!(program(&ps), Some(PathBuf::from(r"C:\Users\O'Brien\reason-network.exe")));
        assert_eq!(program(&json!({ "command": "'/unterminated hook codex stop" })), None);
    }

    #[test]
    fn hooks_that_run_a_program_gone_since_or_miss_an_event_are_said() {
        let d = temp();
        let exe = d.join("reason network");
        std::fs::write(&exe, "").unwrap();
        let all: Vec<&str> = EVENTS.iter().map(|(e, _)| *e).collect();
        assert!(hook_problems("Codex", &hooks(&exe, "codex", &all), "codex").is_empty());
        // The program moved: one line for it, whatever the events.
        let gone = d.join("old/reason-network");
        let p = hook_problems("Codex", &hooks(&gone, "codex", &all), "codex");
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].starts_with("✗ Codex's Starling hooks run ") && p[0].contains("old/reason-network"), "{p:?}");
        // Only SessionStart left: each event it lost, with what it did.
        let p = hook_problems("Codex", &hooks(&exe, "codex", &["SessionStart"]), "codex");
        assert_eq!(p.len(), 4, "{p:?}");
        assert!(p.iter().any(|l| l.contains("no UserPromptSubmit hook") && l.contains("@")), "{p:?}");
        assert!(p.iter().any(|l| l.contains("no Stop hook") && l.contains("when a turn ends")), "{p:?}");
        // A command left unreadable (a quote opened before its program and never closed: so in either shell), every
        // event and program there besides: it can't run.
        let mut broken = hooks(&exe, "codex", &all);
        let open = format!("'{} hook codex stop", exe.display());
        assert_eq!(program(&json!({ "command": open })), None, "{open}");
        broken["Stop"][0]["hooks"][0]["command"] = json!(open);
        let p = hook_problems("Codex", &broken, "codex");
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].starts_with("✗ Codex's Starling Stop hook can't run"), "{p:?}");
        // Another agent's hooks, or a hook of the person's own, aren't ours.
        let theirs = json!({ "Stop": [{ "hooks": [{ "type": "command", "command": "/gone/other-tool stop" }] }] });
        assert_eq!(hook_problems("Codex", &theirs, "codex").len(), EVENTS.len());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn codex_with_its_hooks_turned_off_is_said() {
        assert!(codex_hooks_off("[features]\nhooks = false\n"));
        for on in ["", "[features]\nhooks = true\n", "[features]\nother = false\n", "hooks = false\n", "not toml ["] {
            assert!(!codex_hooks_off(on), "{on}");
        }
        let d = temp();
        std::fs::write(d.join("config.toml"), "model = \"x\"\n[features]\nhooks = false\n").unwrap();
        let p = codex_problems(&d);
        assert!(p[0].starts_with("✗ Codex runs no hooks (`[features] hooks = false`"), "{p:?}");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_plugin_whose_files_are_gone_or_run_a_program_gone_is_said() {
        let d = temp();
        let exe = d.join("reason-network");
        std::fs::write(&exe, "").unwrap();
        let files = super::super::claude_plugin::files(&exe);
        let dir = d.join("claude-plugin");
        for (p, text) in &files {
            std::fs::create_dir_all(dir.join(p).parent().unwrap()).unwrap();
            std::fs::write(dir.join(p), text).unwrap();
        }
        assert!(plugin_problems(&dir, &files).is_empty());
        // Its module runs a program gone since.
        std::fs::remove_file(&exe).unwrap();
        let p = plugin_problems(&dir, &files);
        assert!(p.len() == 1 && p[0].contains("runs ") && p[0].contains("which isn't there"), "{p:?}");
        // Its files gone.
        std::fs::remove_dir_all(&dir).unwrap();
        let p = plugin_problems(&dir, &files);
        assert!(p.len() == 1 && p[0].contains("its files are gone") && p[0].contains("@ doesn't list"), "{p:?}");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn agy_wiring_problems_catch_missing_hooks_and_disabled_mcp() {
        let d = temp();
        let exe = d.join("reason-network");
        std::fs::write(&exe, "").unwrap();
        let cfg = d.join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(
            cfg.join("mcp_config.json"),
            serde_json::json!({
                "mcpServers": {
                    AGENT_NAME: { "command": exe.display().to_string(), "enabled": false }
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            cfg.join("hooks.json"),
            serde_json::json!({
                AGENT_NAME: {
                    "PreInvocation": [{ "command": format!("{} hook agy pre-invocation", exe.display()) }]
                }
            })
            .to_string(),
        )
        .unwrap();
        let p = agy_problems(&cfg);
        assert!(p.iter().any(|l| l.contains("MCP server is turned off")), "{p:?}");
        assert!(p.iter().any(|l| l.contains("has no Stop hook of ours")), "{p:?}");
        assert!(!p.iter().any(|l| l.contains("has no PreInvocation hook")), "{p:?}");
        assert!(p.iter().any(|l| l.contains("desktop sidecar")), "{p:?}");

        super::super::agy_in(&cfg, &exe, false, false).unwrap();
        let p = agy_problems(&cfg);
        assert!(p.is_empty(), "{p:?}");
        let _ = std::fs::remove_dir_all(d);
    }
}
