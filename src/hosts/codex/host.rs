//! `Host`, `Hooks`, and `Runner` implementation for Codex.

use crate::hosts::registry::{Hooks, Host, OfflineResume, PickReq, Runner, SpawnReq};
use serde_json::json;
use std::path::{Path, PathBuf};

/// Codex features turned off when running a tool-less headless picker.
pub(crate) const PICKER_FEATURES_OFF: &[&str] = &[
    "shell_tool",
    "unified_exec",
    "unified_exec_tty",
    "shell_snapshot",
    "view_image",
    "image_generation",
    "apps",
    "plugins",
    "remote_plugin",
    "tool_suggest",
    "skill_search",
    "skill_mcp_dependency_install",
    "browser_use",
    "browser_use_external",
    "browser_use_full_cdp_access",
    "in_app_browser",
    "computer_use",
    "multi_agent",
    "multi_agent_v2",
    "memories",
    "sleep_tool",
    "goals",
    "workspace_dependencies",
    "worktrees",
    "code_mode_host",
    "hooks",
];

pub struct CodexHost;

impl Host for CodexHost {
    fn id(&self) -> &'static str {
        "codex"
    }

    fn display_name(&self) -> &'static str {
        "Codex"
    }

    fn multiplexed_mcp(&self) -> bool {
        true
    }

    fn matches_env(&self) -> bool {
        std::env::var_os("CODEX_THREAD_ID").is_some() || std::env::var_os("CODEX_SESSION_ID").is_some()
    }

    fn matches_client_name(&self, lower_name: &str) -> bool {
        lower_name.contains("codex")
    }

    fn env_session_id(&self) -> Option<String> {
        std::env::var("CODEX_THREAD_ID").ok().filter(|s| !s.is_empty())
    }

    fn find_bin(&self, configured: Option<&str>) -> Option<PathBuf> {
        if let Some(c) = configured.map(str::trim).filter(|c| !c.is_empty()) {
            let p = PathBuf::from(c);
            return p.is_file().then_some(p).or_else(|| crate::hosts::agent::find_bin(c));
        }
        crate::setup::desktop::codex_cli().or_else(|| crate::hosts::agent::find_bin("codex"))
    }

    fn wired(&self, _exe: &Path) -> bool {
        let path = super::home().join("config.toml");
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let Ok(doc) = text.parse::<toml::Table>() else { return false };
        doc.get("mcp_servers")
            .and_then(|s| s.get(crate::AGENT_NAME))
            .and_then(|t| t.as_table())
            .is_some_and(|t| t.get("enabled").and_then(|e| e.as_bool()) != Some(false))
    }

    fn hooks(&self) -> Option<&dyn Hooks> {
        Some(self)
    }

    fn runner(&self) -> Option<&dyn Runner> {
        Some(self)
    }
}

impl Hooks for CodexHost {
    fn format_output(&self, _event: &str, ev: &str, text: &str) -> Option<String> {
        let specific =
            |name: &str| json!({ "hookSpecificOutput": { "hookEventName": name, "additionalContext": text } });
        let v = match ev {
            "start" => specific("SessionStart"),
            "prompt" => specific("UserPromptSubmit"),
            "tool" => specific("PostToolUse"),
            "stop" => json!({ "decision": "block", "reason": text }),
            _ => return None,
        };
        Some(v.to_string())
    }
}

impl Runner for CodexHost {
    fn spawn_args(&self, req: &SpawnReq<'_>) -> Vec<String> {
        let mut out = Vec::new();
        let told = req.told.map(|p| p.display().to_string());
        if req.headless {
            if req.no_subagents {
                out.extend(super::app_server::NO_SUBAGENT_ARGS.map(String::from));
            }
            if let (true, Some(id)) = (req.resume, req.id) {
                out.extend(["exec", "resume", id, "--json", "--skip-git-repo-check"].map(String::from));
            } else {
                out.extend(["exec", "--json", "--skip-git-repo-check", "-s", "read-only"].map(String::from));
                out.extend(["-C".to_string(), req.cwd.to_string()]);
            }
            if let Some(model) = req.model.map(str::trim).filter(|m| !m.is_empty()) {
                out.extend(["-m".to_string(), model.to_string()]);
            }
            out.push("-".into());
        } else {
            out.extend(["codex-turn".to_string(), "--codex".to_string(), req.bin.display().to_string()]);
            out.extend(["--cwd".to_string(), req.cwd.to_string()]);
            if req.read_only {
                out.push("--read-only".into());
            }
            if req.no_subagents {
                out.push("--no-subagents".into());
            }
            for dir in req.dirs {
                out.extend(["--add-dir".to_string(), dir.clone()]);
            }
            if let (true, Some(id)) = (req.resume, req.id) {
                out.extend(["--resume".to_string(), id.to_string()]);
            }
            if let Some(model) = req.model.map(str::trim).filter(|m| !m.is_empty()) {
                out.extend(["--model".to_string(), model.to_string()]);
            }
            if let Some(told) = told {
                out.extend(["--instructions".to_string(), told]);
            }
            if let (false, Some(title)) = (req.resume, req.title) {
                out.extend(["--name".to_string(), title.to_string()]);
            }
        }
        out
    }

    fn parse_started_id(&self, line: &str) -> Option<String> {
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        (v["type"] == "thread.started")
            .then(|| v["thread_id"].as_str())
            .flatten()
            .filter(|id| super::uuid(id))
            .map(String::from)
    }

    #[cfg(test)]
    fn resume_hint(&self, id: &str) -> String {
        format!("codex resume {id}")
    }

    fn is_archived(&self, id: &str) -> bool {
        super::archived(&super::home(), id)
    }

    fn offline_resume_mode(&self) -> OfflineResume {
        OfflineResume::CustomQueue
    }

    fn own_picker_model(&self) -> Option<String> {
        own_model_from_toml(&std::fs::read_to_string(super::home().join("config.toml")).unwrap_or_default())
    }

    fn picker_args(&self, req: &PickReq<'_>) -> Option<Vec<String>> {
        let path = |p: &Path| p.display().to_string();
        let mut args: Vec<String> = vec!["--ignore-user-config".into(), "--ignore-rules".into()];
        for f in PICKER_FEATURES_OFF {
            args.extend(["-c".into(), format!("features.{f}=false")]);
        }
        args.extend(["-c", "agents.enabled=false", "-c", "web_search=\"disabled\""].map(String::from));
        args.extend(["-s", "read-only", "--skip-git-repo-check", "--ephemeral", "--color", "never"].map(String::from));
        args.extend(["-c".into(), format!("model_reasoning_effort=\"{}\"", req.effort)]);
        args.extend([
            "-C".into(),
            path(req.dir),
            "--output-schema".into(),
            path(req.schema_path),
            "-o".into(),
            path(req.answer_path),
        ]);
        if let Some(model) = req.model {
            args.extend(["-m".into(), model.into()]);
        }
        args.push("-".into());
        Some(args)
    }
}

pub(crate) fn own_model_from_toml(config: &str) -> Option<String> {
    let doc = config.parse::<toml_edit::DocumentMut>().ok()?;
    let profile = doc.get("profile").and_then(|p| p.as_str());
    let of_profile = profile.and_then(|p| doc.get("profiles")?.get(p)?.get("model")?.as_str());
    of_profile.or_else(|| doc.get("model")?.as_str()).map(str::trim).filter(|m| !m.is_empty()).map(String::from)
}
