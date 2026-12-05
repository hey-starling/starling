//! `Host`, `Hooks`, and `Runner` implementation for Cursor CLI (`cursor-agent` / `agent`).

use crate::hosts::registry::{Hooks, Host, OfflineResume, Runner, SpawnReq};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub struct CursorHost;

impl Host for CursorHost {
    fn id(&self) -> &'static str {
        "cursor"
    }

    fn cli_name(&self) -> &'static str {
        "cursor-agent"
    }

    fn display_name(&self) -> &'static str {
        "Cursor"
    }

    fn multiplexed_mcp(&self) -> bool {
        true
    }

    fn matches_env(&self) -> bool {
        std::env::var_os("CURSOR_AGENT").is_some()
    }

    fn matches_client_name(&self, lower_name: &str) -> bool {
        lower_name.contains("cursor")
    }

    fn find_bin(&self, configured: Option<&str>) -> Option<PathBuf> {
        if let Some(c) = configured.map(str::trim).filter(|c| !c.is_empty()) {
            let p = PathBuf::from(c);
            return p.is_file().then_some(p).or_else(|| crate::hosts::agent::find_bin(c));
        }
        super::find_bin()
    }

    fn wired(&self, exe: &Path) -> bool {
        super::wired(exe)
    }

    fn hooks(&self) -> Option<&dyn Hooks> {
        Some(self)
    }

    fn runner(&self) -> Option<&dyn Runner> {
        Some(self)
    }
}

impl Hooks for CursorHost {
    fn env_dir_key(&self) -> Option<&'static str> {
        Some("CURSOR_PROJECT_DIR")
    }

    fn can_inject(&self, event: &str) -> bool {
        event != "user-prompt-submit"
    }

    fn format_output(&self, _event: &str, ev: &str, text: &str) -> Option<String> {
        let v = if ev == "stop" { json!({ "followup_message": text }) } else { json!({ "additional_context": text }) };
        Some(v.to_string())
    }
}

impl Runner for CursorHost {
    fn spawn_args(&self, req: &SpawnReq<'_>) -> Vec<String> {
        let mut out: Vec<String> =
            ["-p", "--output-format", "stream-json", "--trust", "--approve-mcps"].map(String::from).into();
        if let Some(model) = req.model.map(str::trim).filter(|m| !m.is_empty()) {
            out.extend(["--model".to_string(), model.to_string()]);
        }
        if let (true, Some(id)) = (req.resume, req.id) {
            out.extend(["--resume".to_string(), id.to_string()]);
        }
        out
    }

    fn parse_started_id(&self, line: &str) -> Option<String> {
        let v: Value = serde_json::from_str(line).ok()?;
        let is_init = v["type"] == "system" && v["subtype"] == "init";
        if !is_init {
            return None;
        }
        v["session_id"]
            .as_str()
            .or_else(|| v["chat_id"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    }

    #[cfg(test)]
    fn resume_hint(&self, id: &str) -> String {
        format!("cursor-agent --resume {id}")
    }

    fn offline_resume_mode(&self) -> OfflineResume {
        OfflineResume::HeadlessSpawn
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_spawn_args_for_new_and_resumed_sessions() {
        let req = SpawnReq {
            bin: Path::new("/usr/local/bin/cursor-agent"),
            cwd: "/work/api",
            dirs: &[],
            id: None,
            resume: false,
            name: None,
            read_only: false,
            headless: false,
            no_subagents: false,
            title: None,
            model: Some("sonnet-4"),
            told: None,
        };
        let new_args = CursorHost.spawn_args(&req);
        assert_eq!(
            new_args,
            ["-p", "--output-format", "stream-json", "--trust", "--approve-mcps", "--model", "sonnet-4"]
        );

        let resumed = SpawnReq { id: Some("chat-123"), resume: true, model: None, ..req };
        let resumed_args = CursorHost.spawn_args(&resumed);
        assert_eq!(
            resumed_args,
            ["-p", "--output-format", "stream-json", "--trust", "--approve-mcps", "--resume", "chat-123"]
        );
    }

    #[test]
    fn cursor_parses_session_id_from_stream_json_init() {
        let init = r#"{"type":"system","subtype":"init","session_id":"8f1c9a2e-1234-4567-89ab-cdef01234567"}"#;
        assert_eq!(CursorHost.parse_started_id(init).as_deref(), Some("8f1c9a2e-1234-4567-89ab-cdef01234567"));
        let non_init = r#"{"type":"assistant","session_id":"8f1c9a2e-1234-4567-89ab-cdef01234567"}"#;
        assert_eq!(CursorHost.parse_started_id(non_init), None);
    }
}
