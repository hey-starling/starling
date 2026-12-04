//! What `doctor` says of the desktop apps: Claude's runs a Claude Code it downloads for itself, ChatGPT's (Codex) one it
//! ships, each its own version beside the terminal's; both read the same settings as the terminal by default
//! (`~/.claude`, `~/.codex`). Whether a prompt picked or typed there is sent comes down to our plugin and our prompt
//! hook in those settings, and, for Codex, the hook being trusted.

use crate::{AGENT_NAME, CLI, hosts::agent, paths};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

/// The desktop apps' lines, for `doctor` (none for an app that isn't there).
pub fn report() -> Vec<String> {
    let mut out = Vec::new();
    if let Some(app) = app(&["Claude.app"]) {
        out.extend(claude(&app));
    }
    if let Some(app) = app(&["Codex.app", "ChatGPT.app"])
        .filter(|a| bundle(a, "CFBundleIdentifier").is_some_and(|id| id.contains("codex")))
    {
        out.extend(codex(&app));
    }
    if let Some(app) = app(&["Antigravity.app"])
        .filter(|a| bundle(a, "CFBundleIdentifier").is_some_and(|id| id.contains("antigravity")))
    {
        out.extend(agy(&app));
    }
    out
}

/// The first of `names` in the Applications folders (macOS's alone).
pub(crate) fn app(names: &[&str]) -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let roots = [PathBuf::from("/Applications"), paths::user_home().join("Applications")];
    roots.iter().flat_map(|r| names.iter().map(move |n| r.join(n))).find(|p| p.join("Contents/Info.plist").is_file())
}

/// The `codex` Reason Network runs Codex with (a session started for a message, a model's pick): the one
/// `REASON_NETWORK_CODEX_BIN` names, when it is set (tests set it to their fake); else the one Codex's desktop app
/// ships, which updates with the app, signs in and runs the models the app does, and writes the threads the app opens;
/// else one on the `PATH` or in the usual places. One installed by itself or with npm may be months behind the app, and
/// the models its account runs.
pub(crate) fn codex_cli() -> Option<PathBuf> {
    if paths::env_var_os("CODEX_BIN").is_some() {
        return agent::find_bin("codex");
    }
    app_codex().or_else(|| agent::find_bin("codex"))
}

/// The Codex CLI Codex's desktop app ships, if the app is here (`Codex.app`, or `ChatGPT.app` that has it).
fn app_codex() -> Option<PathBuf> {
    ["Codex.app", "ChatGPT.app"].into_iter().filter_map(|n| app(&[n])).find_map(|a| shipped_codex(&a.join(CODEX_CLI)))
}

/// Where in a Codex desktop app its own Codex CLI is.
const CODEX_CLI: &str = "Contents/Resources/codex-cli";

/// The Codex CLI package in `dir`, as its `codex-package.json` describes it (`version`, `entrypoint`).
fn codex_package(dir: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(dir.join("codex-package.json")).ok()?).ok()
}

/// The program the Codex CLI package in `dir` runs (its `entrypoint`), if it is there to run.
fn shipped_codex(dir: &Path) -> Option<PathBuf> {
    let bin = dir.join(codex_package(dir)?["entrypoint"].as_str()?);
    agent::executable(&bin).then_some(bin)
}

/// A key of an app's Info.plist.
fn bundle(app: &Path, key: &str) -> Option<String> {
    let out = Command::new("/usr/bin/plutil")
        .args(["-extract", key, "raw", "-o", "-"])
        .arg(app.join("Contents/Info.plist"))
        .output()
        .ok()?;
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !v.is_empty()).then_some(v)
}

/// What `<bin> --version` says first (`2.1.310`), for the terminal's own.
fn version_of(bin: &str) -> Option<String> {
    let bin = agent::find_bin(bin)?;
    // Under a time limit: one that hangs doesn't hold doctor up.
    let out = super::claude_plugin::run(&bin, &["--version"]).ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.split_whitespace().find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit())).map(String::from)
}

/// Version names, the newest first (`2.1.308` before `2.1.304`).
pub(super) fn newest_first(mut versions: Vec<String>) -> Vec<String> {
    let key = |v: &String| v.split(['.', '-']).map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    versions.sort_by_key(|v| std::cmp::Reverse(key(v)));
    versions
}

fn claude(app: &Path) -> Vec<String> {
    let ver = bundle(app, "CFBundleShortVersionString").unwrap_or_else(|| "?".into());
    // It downloads the Claude Code it runs into a folder of its own, a version each (a session started before an update
    // may still run the one before: `/status` there says).
    let kept = paths::user_home().join("Library/Application Support/Claude/claude-code");
    let versions = newest_first(
        std::fs::read_dir(&kept)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(String::from))
            .filter(|n| n.chars().next().is_some_and(|c| c.is_ascii_digit()))
            .collect(),
    );
    let engine = match versions.as_slice() {
        [] => "a Claude Code of its own".to_string(),
        [one] => format!("its own Claude Code {one}"),
        [newest, older @ ..] => format!("its own Claude Code {newest} (older kept: {})", older.join(", ")),
    };
    let terminal =
        version_of("claude").map_or_else(|| "none in the terminal".into(), |v| format!("the terminal's: {v}"));
    let dir = desktop_claude_dir();
    let settings = crate::setup::read_json(&dir.join("settings.json")).unwrap_or(Value::Null);
    let mut out = vec![format!("Claude desktop app {ver}: runs {engine}, {terminal}; reads {}", tilde(&dir))];
    if std::env::var_os("CLAUDE_CONFIG_DIR").is_some() {
        out.push(format!(
            "  ! CLAUDE_CONFIG_DIR is set here; the desktop app reads {} unless it was started with it too",
            tilde(&dir)
        ));
    }
    out.push(if plugin_on(&settings) {
        format!("  ✓ {AGENT_NAME} plugin on: a prompt led by @person (or @person/project) is sent as typed")
    } else {
        format!("  - {AGENT_NAME} plugin not on there (`{CLI} setup` adds it); the prompt hook still sends")
    });
    out.push(if prompt_hooked(&settings["hooks"]["UserPromptSubmit"], agent::CLAUDE_CODE).is_some() {
        "  ✓ prompt hook (UserPromptSubmit) set".to_string()
    } else {
        format!("  ✗ no prompt hook (UserPromptSubmit) of ours: `{CLI} setup` adds it")
    });
    // Its @ in a conversation: what it lists itself, not its engine's answer (`claude_at::desktop_report`).
    out.extend(super::claude_at::desktop_report());
    out
}

/// The Claude Code the desktop app keeps in `version` (a folder per version, then one per build).
pub(super) fn engine_in(version: &Path) -> Option<PathBuf> {
    let builds = std::fs::read_dir(version).ok()?.flatten();
    builds.map(|b| b.path().join("claude.app/Contents/MacOS/claude")).find(|bin| bin.is_file())
}

/// The settings folder Claude's desktop app reads: `~/.claude` (it isn't started from a shell that sets
/// `CLAUDE_CONFIG_DIR`).
fn desktop_claude_dir() -> PathBuf {
    paths::user_home().join(".claude")
}

/// Whether Claude Code's settings turn our plugin on.
fn plugin_on(settings: &Value) -> bool {
    settings["enabledPlugins"][crate::setup::claude_plugin::PLUGIN] == true
}

/// Where among an event's hook groups ours for `agent` is: the group's index and the handler's in it.
fn prompt_hooked(groups: &Value, agent: &str) -> Option<(usize, usize)> {
    groups.as_array()?.iter().enumerate().find_map(|(g, group)| {
        let handlers = group["hooks"].as_array()?;
        handlers.iter().position(|h| crate::setup::ours_for(h, agent)).map(|h| (g, h))
    })
}

/// Whether Codex's desktop/CLI prompt hook needs the user to trust or enable it in Codex settings.
pub(crate) fn codex_hook_trust_issue() -> Option<String> {
    let home = crate::hosts::codex::home();
    let hooks_file = home.join("hooks.json");
    let hooks = std::fs::read_to_string(&hooks_file).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok())?;
    let at = prompt_hooked(&hooks["hooks"]["UserPromptSubmit"], "codex")?;
    let config = std::fs::read_to_string(home.join("config.toml")).unwrap_or_default();
    match trust(&config, &hooks_file, at) {
        Trust::Recorded => None,
        Trust::Off => Some("Codex 的 Hook 已被关闭，请在 Codex 设置 → Hooks 中开启".into()),
        Trust::No => Some("Codex 的 Hook 尚未信任，请在 Codex 设置 → Hooks（或 /hooks）中确认信任".into()),
    }
}

fn codex(app: &Path) -> Vec<String> {
    let name = app.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ver = bundle(app, "CFBundleShortVersionString").unwrap_or_else(|| "?".into());
    let shipped = codex_package(&app.join(CODEX_CLI)).and_then(|v| v["version"].as_str().map(String::from));
    let engine = shipped.map_or_else(|| "a Codex of its own".into(), |v| format!("its own Codex {v}"));
    let terminal =
        version_of("codex").map_or_else(|| "none in the terminal".into(), |v| format!("the terminal's: {v}"));
    // `CODEX_HOME` as the app has it, which is `~/.codex` unless it was started with another.
    let home = paths::user_home().join(".codex");
    let mut out = vec![format!("Codex desktop app ({name} {ver}): runs {engine}, {terminal}; reads {}", tilde(&home))];
    if std::env::var_os("CODEX_HOME").is_some_and(|h| Path::new(&h) != home) {
        out.push(format!(
            "  ! CODEX_HOME is set here; the desktop app reads {} unless it was started with it too",
            tilde(&home)
        ));
    }
    let hooks_file = home.join("hooks.json");
    let hooks = std::fs::read_to_string(&hooks_file).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let Some(at) = hooks.as_ref().and_then(|h| prompt_hooked(&h["hooks"]["UserPromptSubmit"], "codex")) else {
        out.push(format!(
            "  ✗ no prompt hook (UserPromptSubmit) of ours in {}: `{CLI} setup` adds it",
            tilde(&hooks_file)
        ));
        return out;
    };
    out.push(
        "  ✓ prompt hook (UserPromptSubmit) set: a person picked from its @ list, or @person (or @person/project) typed, then the message, is sent".into(),
    );
    let config = std::fs::read_to_string(home.join("config.toml")).unwrap_or_default();
    out.push(match trust(&config, &hooks_file, at) {
        Trust::Recorded => "  ✓ trusted (if Codex shows it as changed, review it again in Settings → Hooks)".into(),
        Trust::Off => "  ! turned off in Codex: turn it on in the app's Settings → Hooks (or /hooks in codex)".into(),
        Trust::No => {
            "  ! not trusted yet: Codex runs it once it is reviewed, in the app's Settings → Hooks (or /hooks in codex)"
                .into()
        }
    });
    out
}

fn agy(app: &Path) -> Vec<String> {
    let ver = bundle(app, "CFBundleShortVersionString").unwrap_or_else(|| "?".into());
    let terminal = version_of("agy").map_or_else(|| "none in the terminal".into(), |v| format!("the terminal's: {v}"));
    let dir = paths::agy_config_dir();
    let hooks_file = dir.join("hooks.json");
    let mcp_file = dir.join("mcp_config.json");
    let mut out = vec![format!("Antigravity desktop app {ver}: {terminal}; reads {}", tilde(&dir))];
    let hooks = super::read_json(&hooks_file).ok();
    if hooks.as_ref().is_some_and(super::agy_sends_in) {
        out.push(
            "  ✓ PreInvocation hook set: a person picked from @ or typed @person/@person/project sends without calling the model"
                .into(),
        );
    } else {
        out.push(format!("  ✗ no PreInvocation hook of ours in {}: `{CLI} setup` adds it", tilde(&hooks_file)));
    }
    let mcp = super::read_json(&mcp_file).ok();
    if mcp.as_ref().is_some_and(|v| v["mcpServers"][AGENT_NAME].is_object()) {
        out.push(format!("  ✓ MCP server {AGENT_NAME} registered in {}", tilde(&mcp_file)));
    } else {
        out.push(format!("  ✗ no MCP server {AGENT_NAME} in {}: `{CLI} setup` adds it", tilde(&mcp_file)));
    }
    let sidecar_file = dir.join("sidecars").join(AGENT_NAME).join("sidecar.json");
    let cfg_file = dir.join("config.json");
    let sidecar_ok = super::read_json(&sidecar_file).is_ok_and(|v| {
        v["args"].as_array().and_then(|a| a.first()).and_then(serde_json::Value::as_str) == Some("agy-sidecar")
    });
    let sidecar_on =
        super::read_json(&cfg_file).is_ok_and(|v| v["sidecars"][AGENT_NAME]["enabled"].as_bool() == Some(true));
    if sidecar_ok && sidecar_on {
        out.push(format!(
            "  ✓ desktop sidecar enabled in {} (wakes idle Antigravity conversations via agentapi)",
            tilde(&sidecar_file)
        ));
    } else if !sidecar_ok {
        out.push(format!("  ✗ no desktop sidecar of ours in {}: `{CLI} setup` adds it", tilde(&sidecar_file)));
    } else {
        out.push(format!("  ✗ desktop sidecar disabled in {}: `{CLI} setup` enables it", tilde(&cfg_file)));
    }
    out
}

#[derive(Debug, PartialEq)]
enum Trust {
    /// A trusted hash is kept for it (for its definition then: Codex says if it changed since).
    Recorded,
    /// Turned off.
    Off,
    No,
}

/// What Codex keeps of our prompt hook in `config.toml`: under `[hooks.state."<hooks.json>:user_prompt_submit:<group>:
/// <handler>"]`, its trusted hash, and whether it is on.
fn trust(config: &str, hooks_file: &Path, (group, handler): (usize, usize)) -> Trust {
    let Ok(doc) = config.parse::<toml_edit::DocumentMut>() else { return Trust::No };
    let key = format!("{}:user_prompt_submit:{group}:{handler}", hooks_file.display());
    let Some(state) = doc.get("hooks").and_then(|h| h.get("state")).and_then(|s| s.get(&key)) else {
        return Trust::No;
    };
    if state.get("enabled").and_then(|e| e.as_bool()) == Some(false) {
        Trust::Off
    } else if state.get("trusted_hash").and_then(|h| h.as_str()).is_some() {
        Trust::Recorded
    } else {
        Trust::No
    }
}

fn tilde(p: &Path) -> String {
    crate::util::tilde(&p.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_codex_a_desktop_app_ships_is_its_packages_entrypoint() {
        let dir = std::env::temp_dir().join(format!("reason-network-codex-cli-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        // No package: none.
        assert_eq!(shipped_codex(&dir), None);
        let package = json!({ "layoutVersion": 1, "version": "0.164.0-alpha.11.1", "entrypoint": "bin/codex" });
        std::fs::write(dir.join("codex-package.json"), package.to_string()).unwrap();
        // Its entrypoint not there to run: none.
        assert_eq!(shipped_codex(&dir), None);
        let bin = dir.join("bin/codex");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        crate::util::chmod(&bin, 0o755).unwrap();
        assert_eq!(shipped_codex(&dir), Some(bin));
        assert_eq!(codex_package(&dir).unwrap()["version"], "0.164.0-alpha.11.1");
        // A package that names no entrypoint: none.
        std::fs::write(dir.join("codex-package.json"), json!({ "version": "1" }).to_string()).unwrap();
        assert_eq!(shipped_codex(&dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_newest_engine_comes_first() {
        let v = newest_first(vec!["2.1.304".into(), "2.1.308".into(), "2.1.31".into(), "2.1.4".into()]);
        assert_eq!(v, ["2.1.308", "2.1.304", "2.1.31", "2.1.4"]);
    }

    #[test]
    fn our_prompt_hook_and_plugin_are_found_in_the_settings() {
        let ours = |agent: &str| json!({ "type": "command", "command": format!("/x/reason-network hook {agent} user-prompt-submit"), "timeout": 10 });
        let groups = json!([{ "hooks": [{ "type": "command", "command": "other" }] }, { "hooks": [{ "command": "x" }, ours("codex")] }]);
        assert_eq!(prompt_hooked(&groups, "codex"), Some((1, 1)));
        assert_eq!(prompt_hooked(&groups, agent::CLAUDE_CODE), None);
        assert_eq!(prompt_hooked(&Value::Null, "codex"), None);
        assert!(plugin_on(&json!({ "enabledPlugins": { "reason-network@reason-network": true } })));
        assert!(!plugin_on(&json!({ "enabledPlugins": { "reason-network@reason-network": false } })));
        assert!(!plugin_on(&json!({})));
    }

    #[test]
    fn codexs_record_of_our_hook_says_whether_it_is_trusted() {
        let file = Path::new("/Users/a/.codex/hooks.json");
        let config = r#"
[hooks.state."/Users/a/.codex/hooks.json:user_prompt_submit:1:0"]
trusted_hash = "sha256:abc"

[hooks.state."/Users/a/.codex/hooks.json:stop:0:0"]
enabled = false
"#;
        assert_eq!(trust(config, file, (1, 0)), Trust::Recorded);
        assert_eq!(trust(config, file, (0, 0)), Trust::No);
        let off = config.replace("trusted_hash = \"sha256:abc\"", "trusted_hash = \"sha256:abc\"\nenabled = false");
        assert_eq!(trust(&off, file, (1, 0)), Trust::Off);
        assert_eq!(trust("not toml [", file, (1, 0)), Trust::No);
    }
}
