//! Unified host extension traits (`Host`, `Hooks`, `Runner`, `HistoryProvider`) and the static host registry.
//!
//! Each supported coding agent implements `Host` once and opts into capabilities by returning `Some(self)` from
//! `hooks()`, `runner()`, and `history()`. Core modules (`setup`, `hook`, `daemon`, `history`) query the registry
//! instead of scattering per-agent enums and `match` branches.

use serde_json::Value;
use std::path::{Path, PathBuf};

/// Parameters passed to `Runner::spawn_args` when starting or resuming a session.
pub struct SpawnReq<'a> {
    pub bin: &'a Path,
    pub cwd: &'a str,
    pub dirs: &'a [String],
    pub id: Option<&'a str>,
    pub resume: bool,
    pub name: Option<&'a str>,
    pub read_only: bool,
    pub headless: bool,
    pub no_subagents: bool,
    pub title: Option<&'a str>,
    pub model: Option<&'a str>,
    pub told: Option<&'a Path>,
}

/// Parameters passed to `Runner::picker_args` when running a tool-less headless picker.
pub struct PickReq<'a> {
    pub dir: &'a Path,
    pub schema_path: &'a Path,
    pub answer_path: &'a Path,
    pub schema: &'a Value,
    pub system: &'a str,
    pub model: Option<&'a str>,
    pub effort: &'a str,
}

/// How an offline session of this host is woken for incoming mail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfflineResume {
    /// Offline sessions are not automatically resumed.
    None,
    /// Resumed via the host's headless `Runner::spawn_args` with `resume = true`.
    HeadlessSpawn,
    /// Resumed via a host-specific queue command (e.g. Codex's `codex queue --resume`).
    CustomQueue,
}

/// Lifecycle hook protocol adapter for a host.
pub trait Hooks: Send + Sync {
    /// Host-specific project-folder environment variable (e.g. `CURSOR_PROJECT_DIR`, `CLAUDE_PROJECT_DIR`).
    fn env_dir_key(&self) -> Option<&'static str> {
        None
    }

    /// Whether returning text from the stop hook continues the agent's turn.
    fn stop_continues(&self) -> bool {
        true
    }

    /// Whether this hook `event` can inject context into the agent's turn.
    fn can_inject(&self, _event: &str) -> bool {
        true
    }

    /// Formats `text` as the JSON/plain payload expected by the host for `(event, normalized_ev)`.
    /// Returning `None` falls back to returning `text` verbatim.
    fn format_output(&self, _event: &str, _ev: &str, _text: &str) -> Option<String> {
        None
    }
}

/// Headless runner / session lifecycle adapter for a first-class host.
pub trait Runner: Send + Sync {
    /// Whether the daemon must preallocate a UUID before spawning (Claude Code: `true`; Codex/AGY/Cursor: `false`).
    fn preallocates_id(&self) -> bool {
        false
    }

    /// Builds CLI arguments for starting or resuming a session.
    fn spawn_args(&self, req: &SpawnReq<'_>) -> Vec<String>;

    /// Extracts the newly started session/thread/conversation id from one line of runner stdout.
    fn parse_started_id(&self, _line: &str) -> Option<String> {
        None
    }

    /// Terminal command shown to the person for manually resuming `id`.
    #[cfg(test)]
    fn resume_hint(&self, id: &str) -> String;

    /// Whether session `id` is archived in the host's local state.
    fn is_archived(&self, _id: &str) -> bool {
        false
    }

    /// How an offline session of this host is woken when mail arrives.
    fn offline_resume_mode(&self) -> OfflineResume {
        OfflineResume::HeadlessSpawn
    }

    /// The model the person configured in this host's own settings, when picker skips user config.
    fn own_picker_model(&self) -> Option<String> {
        None
    }

    /// Builds CLI arguments for a tool-less headless picker turn, if supported.
    fn picker_args(&self, _req: &PickReq<'_>) -> Option<Vec<String>> {
        None
    }
}

/// Primary extension interface implemented once per supported coding agent.
pub trait Host: Send + Sync {
    /// Wire/session identifier (e.g. `"codex"`, `"claude-code"`, `"agy"`, `"cursor"`).
    fn id(&self) -> &'static str;

    /// Accepted config/CLI aliases (e.g. `["claude"]` for `"claude-code"`).
    fn aliases(&self) -> &'static [&'static str] {
        &[]
    }

    /// Default CLI binary name searched on `PATH` (empty if desktop-only).
    fn cli_name(&self) -> &'static str {
        self.id()
    }

    /// Human-readable display name (e.g. `"Codex"`, `"Claude Code"`, `"AGY"`, `"Cursor"`).
    fn display_name(&self) -> &'static str;

    /// Whether one MCP server process serves multiple sessions.
    fn multiplexed_mcp(&self) -> bool {
        false
    }

    /// Whether the current process environment indicates it is running under this host.
    fn matches_env(&self) -> bool {
        false
    }

    /// Whether an MCP `clientInfo.name` (already lowercased) identifies this host.
    fn matches_client_name(&self, lower_name: &str) -> bool;

    /// Session id exported by this host in its process environment, if any.
    fn env_session_id(&self) -> Option<String> {
        None
    }

    /// Discovers the default CLI binary path when no explicit path is configured.
    fn default_bin(&self) -> Option<PathBuf> {
        let name = self.cli_name();
        if name.is_empty() { None } else { crate::hosts::agent::find_bin(name) }
    }

    /// Resolves the CLI binary path, preferring `configured` when non-empty.
    fn find_bin(&self, configured: Option<&str>) -> Option<PathBuf> {
        if let Some(c) = configured.map(str::trim).filter(|c| !c.is_empty()) {
            let p = PathBuf::from(c);
            return p.is_file().then_some(p).or_else(|| crate::hosts::agent::find_bin(c));
        }
        self.default_bin()
    }

    /// Whether Reason Network is wired into this host (MCP + hooks/config).
    fn wired(&self, _exe: &Path) -> bool {
        false
    }

    /// Optional lifecycle hooks capability.
    fn hooks(&self) -> Option<&dyn Hooks> {
        None
    }

    /// Optional headless runner / spawn / picker capability.
    fn runner(&self) -> Option<&dyn Runner> {
        None
    }
}

/// All registered hosts in discovery / preference order.
static HOSTS: &[&'static dyn Host] = &[
    &crate::hosts::codex::CodexHost,
    &crate::hosts::claude::ClaudeHost,
    &crate::hosts::agy::AgyHost,
    &crate::hosts::cursor::CursorHost,
    &crate::hosts::simple::GROK,
    &crate::hosts::simple::GEMINI,
    &crate::hosts::simple::OPENCODE,
    &crate::hosts::simple::COPILOT,
    &crate::hosts::simple::PI,
    &crate::hosts::simple::DSH,
    &crate::hosts::simple::ZCODE,
    &crate::hosts::simple::REASON,
    &crate::hosts::simple::AMP,
    &crate::hosts::simple::ZED,
    &crate::hosts::simple::DEVIN,
    &crate::hosts::simple::CLAUDE_DESKTOP,
];

/// Looks up a host by its canonical `id` or any of its `aliases`.
pub fn get(name: &str) -> Option<&'static dyn Host> {
    HOSTS.iter().copied().find(|h| h.id() == name || h.aliases().contains(&name))
}

/// Iterates over all hosts that implement `Runner`, in preference order.
pub fn runners() -> impl Iterator<Item = (&'static dyn Host, &'static dyn Runner)> {
    HOSTS.iter().copied().filter_map(|h| h.runner().map(|r| (h, r)))
}

/// Detects the current host from process environment variables.
pub fn detect_env() -> Option<&'static dyn Host> {
    HOSTS.iter().copied().find(|h| h.matches_env())
}

/// Identifies a host from its MCP `clientInfo.name`.
pub fn from_client_name(name: &str) -> Option<&'static dyn Host> {
    let lower = name.to_ascii_lowercase();
    HOSTS.iter().copied().find(|h| h.matches_client_name(&lower))
}
