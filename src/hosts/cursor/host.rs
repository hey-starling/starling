//! `Host`, `Hooks`, and `Runner` implementation for Cursor CLI (`cursor-agent` / `agent`).

use crate::hosts::registry::{Hooks, Host, OfflineResume, PickReq, Runner, SpawnReq};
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

    fn own_picker_model(&self) -> Option<String> {
        own_model_from_cli_config(
            &std::fs::read_to_string(crate::paths::user_home().join(".cursor/cli-config.json")).unwrap_or_default(),
        )
    }

    fn picker_args(&self, req: &PickReq<'_>) -> Option<Vec<String>> {
        let mut args: Vec<String> =
            ["-p", "--mode", "ask", "--output-format", "json", "--workspace", &req.dir.display().to_string()]
                .into_iter()
                .map(String::from)
                .collect();
        if let Some(model) = req.model.map(str::trim).filter(|m| !m.is_empty()) {
            args.extend(["--model".into(), model.into()]);
        }
        Some(args)
    }
}

pub(crate) fn own_model_from_cli_config(config: &str) -> Option<String> {
    let v: Value = serde_json::from_str(config).ok()?;
    let raw = v["model"]
        .as_str()
        .or_else(|| v["model"]["modelId"].as_str())
        .or_else(|| v["defaultModel"].as_str())
        .map(str::trim)?;
    (!raw.is_empty() && !raw.eq_ignore_ascii_case("auto") && !raw.eq_ignore_ascii_case("default"))
        .then(|| raw.to_string())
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

    #[test]
    fn cursor_picker_args_and_own_model_parsing() {
        let req = PickReq {
            dir: Path::new("/tmp/empty"),
            schema_path: Path::new(""),
            answer_path: Path::new(""),
            schema: &Value::Null,
            system: "",
            model: Some("claude-4-sonnet"),
            effort: "high",
        };
        assert_eq!(
            CursorHost.picker_args(&req).unwrap(),
            [
                "-p",
                "--mode",
                "ask",
                "--output-format",
                "json",
                "--workspace",
                "/tmp/empty",
                "--model",
                "claude-4-sonnet"
            ]
        );
        assert_eq!(own_model_from_cli_config(r#"{"model":"claude-4-sonnet"}"#).as_deref(), Some("claude-4-sonnet"));
        assert_eq!(own_model_from_cli_config(r#"{"model":{"modelId":"gpt-5"}}"#).as_deref(), Some("gpt-5"));
        assert_eq!(own_model_from_cli_config(r#"{"model":"auto"}"#), None);
        assert_eq!(own_model_from_cli_config("{}"), None);
    }
}
