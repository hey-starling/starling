//! `Host`, `Hooks`, and `Runner` implementation for Claude Code.

use crate::hosts::agent;
use crate::hosts::registry::{Hooks, Host, OfflineResume, PickReq, Runner, SpawnReq};
use serde_json::{Value, json};
use std::path::Path;

const PICKER_BUDGET_USD: &str = "0.50";

pub struct ClaudeHost;

impl Host for ClaudeHost {
    fn id(&self) -> &'static str {
        agent::CLAUDE_CODE
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["claude"]
    }

    fn cli_name(&self) -> &'static str {
        "claude"
    }

    fn display_name(&self) -> &'static str {
        "Claude Code"
    }

    fn matches_env(&self) -> bool {
        std::env::var_os("CLAUDECODE").is_some() || std::env::var_os("CLAUDE_CODE_SESSION_ID").is_some()
    }

    fn matches_client_name(&self, lower_name: &str) -> bool {
        lower_name.contains("claude-code") || lower_name.contains("claude code")
    }

    fn env_session_id(&self) -> Option<String> {
        if let Some(id) =
            agent::claude_pid().and_then(|pid| agent::registry_session_id(&crate::paths::claude_sessions(), pid))
        {
            return Some(id);
        }
        std::env::var("CLAUDE_CODE_SESSION_ID").ok().filter(|s| !s.is_empty())
    }

    fn wired(&self, _exe: &Path) -> bool {
        super::wired()
    }

    fn hooks(&self) -> Option<&dyn Hooks> {
        Some(self)
    }

    fn runner(&self) -> Option<&dyn Runner> {
        Some(self)
    }
}

impl Hooks for ClaudeHost {
    fn env_dir_key(&self) -> Option<&'static str> {
        Some("CLAUDE_PROJECT_DIR")
    }

    fn format_output(&self, _event: &str, ev: &str, text: &str) -> Option<String> {
        let name = match ev {
            "start" => "SessionStart",
            "prompt" => "UserPromptSubmit",
            "tool" => "PostToolUse",
            "stop" => "Stop",
            _ => return None,
        };
        Some(json!({ "hookSpecificOutput": { "hookEventName": name, "additionalContext": text } }).to_string())
    }
}

impl Runner for ClaudeHost {
    fn preallocates_id(&self) -> bool {
        true
    }

    fn spawn_args(&self, req: &SpawnReq<'_>) -> Vec<String> {
        let mut out = vec!["-p".into()];
        match (req.resume, req.id) {
            (true, Some(id)) => out.extend(["--resume".to_string(), id.to_string()]),
            (false, Some(id)) => {
                out.extend(["--session-id".to_string(), id.to_string()]);
                if let Some(name) = req.title.or(req.name) {
                    out.extend(["--name".to_string(), name.to_string()]);
                }
            }
            _ => {}
        }
        if let Some(model) = req.model.map(str::trim).filter(|m| !m.is_empty()) {
            out.extend(["--model".to_string(), model.to_string()]);
        }
        for dir in req.dirs {
            out.extend(["--add-dir".to_string(), dir.clone()]);
        }
        if let Some(told) = req.told {
            out.extend(["--append-system-prompt-file".to_string(), told.display().to_string()]);
        }
        out.extend(["--output-format", "json"].map(String::from));
        out
    }

    #[cfg(test)]
    fn resume_hint(&self, id: &str) -> String {
        format!("claude --resume {id}")
    }

    fn is_archived(&self, id: &str) -> bool {
        super::desktop_conversation(&crate::paths::claude_desktop_sessions(), id).is_some_and(|c| c.is_archived)
    }

    fn offline_resume_mode(&self) -> OfflineResume {
        OfflineResume::None
    }

    fn own_picker_model(&self) -> Option<String> {
        own_model_from_settings(
            &std::fs::read_to_string(crate::paths::claude_dir().join("settings.json")).unwrap_or_default(),
        )
    }

    fn picker_args(&self, req: &PickReq<'_>) -> Option<Vec<String>> {
        let model = req.model.map(|m| ["--model", m]).into_iter().flatten();
        Some(
            [
                "-p",
                "--tools",
                "",
                "--safe-mode",
                "--setting-sources",
                "project",
                "--strict-mcp-config",
                "--no-session-persistence",
                "--max-budget-usd",
                PICKER_BUDGET_USD,
                "--output-format",
                "json",
                "--system-prompt",
                req.system,
            ]
            .into_iter()
            .chain(model)
            .chain(["--effort", req.effort, "--json-schema"])
            .map(String::from)
            .chain([req.schema.to_string()])
            .collect(),
        )
    }
}

pub(crate) fn own_model_from_settings(settings: &str) -> Option<String> {
    let v: Value = serde_json::from_str(settings).ok()?;
    v["model"].as_str().map(str::trim).filter(|m| !m.is_empty() && *m != "default").map(String::from)
}
