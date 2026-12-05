//! `Host`, `Hooks`, and `Runner` implementation for Antigravity (AGY).

use crate::hosts::agent;
use crate::hosts::registry::{Hooks, Host, OfflineResume, PickReq, Runner, SpawnReq};
use serde_json::json;
use std::path::Path;

pub struct AgyHost;

impl Host for AgyHost {
    fn id(&self) -> &'static str {
        agent::AGY
    }

    fn display_name(&self) -> &'static str {
        "AGY"
    }

    fn multiplexed_mcp(&self) -> bool {
        true
    }

    fn matches_env(&self) -> bool {
        std::env::var_os("ANTIGRAVITY_AGENT").is_some() || std::env::var_os("ANTIGRAVITY_CONVERSATION_ID").is_some()
    }

    fn matches_client_name(&self, lower_name: &str) -> bool {
        lower_name.contains("antigravity") || lower_name == "agy" || lower_name.starts_with("agy-")
    }

    fn env_session_id(&self) -> Option<String> {
        std::env::var("ANTIGRAVITY_CONVERSATION_ID").ok().filter(|s| !s.is_empty())
    }

    fn wired(&self, exe: &Path) -> bool {
        crate::setup::agy_wired(exe)
    }

    fn hooks(&self) -> Option<&dyn Hooks> {
        Some(self)
    }

    fn runner(&self) -> Option<&dyn Runner> {
        Some(self)
    }
}

impl Hooks for AgyHost {
    fn can_inject(&self, event: &str) -> bool {
        event != "post-tool-use"
    }

    fn format_output(&self, event: &str, ev: &str, text: &str) -> Option<String> {
        let v = if ev == "stop" {
            json!({ "decision": "continue", "reason": text })
        } else {
            crate::hook::agy_step_output(event, text)
        };
        Some(v.to_string())
    }
}

impl Runner for AgyHost {
    fn spawn_args(&self, req: &SpawnReq<'_>) -> Vec<String> {
        let mut out: Vec<String> =
            ["-p", "", "--input-format", "stream-json", "--output-format", "stream-json"].map(String::from).into();
        if let Some(model) = req.model.map(str::trim).filter(|m| !m.is_empty()) {
            out.extend(["--model".to_string(), model.to_string()]);
        }
        for dir in req.dirs {
            out.extend(["--add-dir".into(), dir.clone()]);
        }
        if req.read_only {
            out.push("--sandbox".into());
        }
        if let (true, Some(id)) = (req.resume, req.id) {
            out.extend(["--conversation".into(), id.into()]);
        }
        out
    }

    fn parse_started_id(&self, line: &str) -> Option<String> {
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        (v["event"] == "init")
            .then(|| v["conversation_id"].as_str())
            .flatten()
            .filter(|id| crate::hosts::codex::uuid(id))
            .map(String::from)
    }

    #[cfg(test)]
    fn resume_hint(&self, id: &str) -> String {
        format!("agy --conversation {id}")
    }

    fn is_archived(&self, id: &str) -> bool {
        super::archived(id)
    }

    fn offline_resume_mode(&self) -> OfflineResume {
        OfflineResume::HeadlessSpawn
    }

    fn own_picker_model(&self) -> Option<String> {
        Some("gemini-3.8-flash-low".into())
    }

    fn picker_args(&self, req: &PickReq<'_>) -> Option<Vec<String>> {
        let mut args: Vec<String> = [
            "-p",
            "",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--disable-slash-commands",
            "--sandbox",
            "--settings",
            r#"{"permissions":{"deny":["*"]}}"#,
        ]
        .into_iter()
        .map(String::from)
        .collect();
        if let Some(model) = req.model {
            args.extend(["--model".into(), model.into()]);
        }
        args.extend(["--json-schema".into(), req.schema.to_string()]);
        Some(args)
    }
}
