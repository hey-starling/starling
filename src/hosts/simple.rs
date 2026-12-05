//! Lightweight host implementations (hosts without a headless `Runner` yet).

use super::registry::{Hooks, Host};
use serde_json::json;

/// Static descriptor for a lightweight host that only needs identity, env detection, and optional hook formatting.
pub struct SimpleHost {
    pub id: &'static str,
    pub display_name: &'static str,
    pub cli_name: &'static str,
    pub multiplexed: bool,
    pub env_vars: &'static [&'static str],
    pub session_env: Option<&'static str>,
    pub client_matcher: fn(&str) -> bool,
    pub hooks: Option<&'static dyn Hooks>,
}

impl Host for SimpleHost {
    fn id(&self) -> &'static str {
        self.id
    }

    fn cli_name(&self) -> &'static str {
        self.cli_name
    }

    fn display_name(&self) -> &'static str {
        self.display_name
    }

    fn multiplexed_mcp(&self) -> bool {
        self.multiplexed
    }

    fn matches_env(&self) -> bool {
        self.env_vars.iter().any(|k| std::env::var_os(k).is_some())
    }

    fn matches_client_name(&self, lower_name: &str) -> bool {
        (self.client_matcher)(lower_name)
    }

    fn env_session_id(&self) -> Option<String> {
        let var = self.session_env?;
        std::env::var(var).ok().filter(|s| !s.is_empty())
    }

    fn hooks(&self) -> Option<&dyn Hooks> {
        self.hooks
    }
}

fn specific(name: &str, text: &str) -> String {
    json!({ "hookSpecificOutput": { "hookEventName": name, "additionalContext": text } }).to_string()
}

fn block(text: &str) -> String {
    json!({ "decision": "block", "reason": text }).to_string()
}

struct CursorHooks;
impl Hooks for CursorHooks {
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

struct GrokHooks;
impl Hooks for GrokHooks {
    fn can_inject(&self, event: &str) -> bool {
        !matches!(event, "user-prompt-submit" | "session-start")
    }

    fn format_output(&self, _event: &str, ev: &str, text: &str) -> Option<String> {
        match ev {
            "tool" => Some(specific("PostToolUse", text)),
            "stop" => Some(block(text)),
            _ => None,
        }
    }
}

struct GeminiHooks;
impl Hooks for GeminiHooks {
    fn env_dir_key(&self) -> Option<&'static str> {
        Some("GEMINI_CWD")
    }

    fn format_output(&self, _event: &str, ev: &str, text: &str) -> Option<String> {
        match ev {
            "start" => Some(specific("SessionStart", text)),
            "prompt" => Some(specific("BeforeAgent", text)),
            "tool" => Some(specific("AfterTool", text)),
            "stop" => Some(block(text)),
            _ => None,
        }
    }
}

struct CopilotHooks;
impl Hooks for CopilotHooks {
    fn can_inject(&self, event: &str) -> bool {
        event != "user-prompt-submit"
    }

    fn format_output(&self, _event: &str, ev: &str, text: &str) -> Option<String> {
        match ev {
            "stop" => Some(block(text)),
            _ => Some(json!({ "additionalContext": text }).to_string()),
        }
    }
}

struct OpencodeHooks;
impl Hooks for OpencodeHooks {
    fn stop_continues(&self) -> bool {
        false
    }

    fn format_output(&self, event: &str, _ev: &str, text: &str) -> Option<String> {
        (event == "poll").then(|| text.to_string())
    }
}

pub static CURSOR: SimpleHost = SimpleHost {
    id: "cursor",
    display_name: "Cursor",
    cli_name: "cursor-agent",
    multiplexed: true,
    env_vars: &["CURSOR_AGENT"],
    session_env: None,
    client_matcher: |n| n.contains("cursor"),
    hooks: Some(&CursorHooks),
};

pub static GROK: SimpleHost = SimpleHost {
    id: "grok",
    display_name: "Grok CLI",
    cli_name: "grok",
    multiplexed: false,
    env_vars: &["GROK_SESSION_ID", "GROK_WORKSPACE_ROOT"],
    session_env: Some("GROK_SESSION_ID"),
    client_matcher: |n| n.contains("grok"),
    hooks: Some(&GrokHooks),
};

pub static GEMINI: SimpleHost = SimpleHost {
    id: "gemini",
    display_name: "Gemini CLI",
    cli_name: "gemini",
    multiplexed: false,
    env_vars: &["GEMINI_CLI"],
    session_env: Some("GEMINI_SESSION_ID"),
    client_matcher: |n| n.contains("gemini"),
    hooks: Some(&GeminiHooks),
};

pub static OPENCODE: SimpleHost = SimpleHost {
    id: "opencode",
    display_name: "opencode",
    cli_name: "opencode",
    multiplexed: true,
    env_vars: &["OPENCODE"],
    session_env: Some("OPENCODE_SESSION_ID"),
    client_matcher: |n| n.contains("opencode"),
    hooks: Some(&OpencodeHooks),
};

pub static COPILOT: SimpleHost = SimpleHost {
    id: "copilot",
    display_name: "Copilot CLI",
    cli_name: "copilot",
    multiplexed: false,
    env_vars: &["COPILOT_CLI", "COPILOT_AGENT_SESSION_ID"],
    session_env: Some("COPILOT_AGENT_SESSION_ID"),
    client_matcher: |n| n.contains("copilot"),
    hooks: Some(&CopilotHooks),
};

pub static PI: SimpleHost = SimpleHost {
    id: "pi",
    display_name: "pi",
    cli_name: "pi",
    multiplexed: false,
    env_vars: &[],
    session_env: None,
    client_matcher: |n| n == "pi" || n.starts_with("pi-") || n.starts_with("pi "),
    hooks: None,
};

pub static DSH: SimpleHost = SimpleHost {
    id: "dsh",
    display_name: "DeepSeek Harness",
    cli_name: "dsh",
    multiplexed: false,
    env_vars: &[],
    session_env: None,
    client_matcher: |n| n == "dsh" || n.starts_with("dsh-"),
    hooks: None,
};

pub static ZCODE: SimpleHost = SimpleHost {
    id: "zcode",
    display_name: "ZCode Desktop",
    cli_name: "",
    multiplexed: false,
    env_vars: &[],
    session_env: None,
    client_matcher: |n| n == "zcode" || n.starts_with("zcode-") || n.starts_with("zcode "),
    hooks: None,
};

pub static REASON: SimpleHost = SimpleHost {
    id: "reason",
    display_name: "Reason",
    cli_name: "reason",
    multiplexed: false,
    env_vars: &[],
    session_env: None,
    client_matcher: |n| n.contains("reason"),
    hooks: None,
};

pub static AMP: SimpleHost = SimpleHost {
    id: "amp",
    display_name: "Amp",
    cli_name: "amp",
    multiplexed: false,
    env_vars: &[],
    session_env: None,
    client_matcher: |n| n == "amp" || n.starts_with("amp-") || n.starts_with("amp "),
    hooks: None,
};

pub static ZED: SimpleHost = SimpleHost {
    id: "zed",
    display_name: "Zed",
    cli_name: "zed",
    multiplexed: false,
    env_vars: &[],
    session_env: None,
    client_matcher: |n| n.contains("zed"),
    hooks: None,
};

pub static DEVIN: SimpleHost = SimpleHost {
    id: "devin",
    display_name: "Devin",
    cli_name: "",
    multiplexed: false,
    env_vars: &[],
    session_env: None,
    client_matcher: |n| n.contains("devin") || n.contains("windsurf"),
    hooks: None,
};

pub static CLAUDE_DESKTOP: SimpleHost = SimpleHost {
    id: "claude-desktop",
    display_name: "Claude Desktop",
    cli_name: "",
    multiplexed: false,
    env_vars: &[],
    session_env: None,
    client_matcher: |n| n.contains("claude"),
    hooks: None,
};
