//! Cursor CLI (`cursor-agent` / `agent`) host adapter.

pub(crate) mod host;
pub(crate) use host::CursorHost;

use crate::{hosts::agent, paths};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

/// Resolves the Cursor CLI binary: tries `cursor-agent` first, then `agent` verified to be Cursor CLI via `--version`.
pub fn find_bin() -> Option<PathBuf> {
    if let Some(p) = agent::find_bin("cursor-agent") {
        return Some(p);
    }
    agent::find_bin("agent").filter(|p| is_cursor_agent_bin(p))
}

fn is_cursor_agent_bin(bin: &Path) -> bool {
    let Ok(out) = Command::new(bin).arg("--version").output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
        .to_ascii_lowercase();
    text.contains("cursor")
}

/// Whether `~/.cursor/mcp.json` has Reason Network wired in.
pub fn wired(exe: &Path) -> bool {
    let path = paths::user_home().join(".cursor/mcp.json");
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let exe_str = exe.display().to_string();
    let escaped = serde_json::json!(exe_str).to_string();
    let needle = &escaped[1..escaped.len() - 1];
    text.contains(needle) || text.contains(&exe_str)
}
