//! Antigravity (`agy` CLI and desktop app) session histories: metadata (`title`, `workspace_uris`, subagent links)
//! comes read-only from `<data_dir>/conversation_summaries.db` and turns from
//! `<data_dir>/brain/<id>/.system_generated/logs/transcript_full.jsonl` (falling back to `transcript.jsonl`).

use super::{Entry, Meta, Role, cache, entry, injected, redact, relayed, tool_line, without_reminders};
use serde_json::Value;
use std::path::PathBuf;

/// Every non-killed AGY conversation across `dirs` whose transcript file exists.
pub(super) fn sources(dirs: &[PathBuf], failed: &mut Vec<(PathBuf, String)>) -> Vec<cache::Source> {
    let mut out = Vec::new();
    for dir in dirs {
        let summaries = match crate::hosts::agy::history_summaries(dir) {
            Ok(s) => s,
            Err(e) => {
                failed.push((dir.join("conversation_summaries.db"), e));
                continue;
            }
        };
        for s in summaries {
            let Some(path) = crate::hosts::agy::transcript_in(std::slice::from_ref(dir), &s.id) else {
                continue;
            };
            let title = (!s.title.trim().is_empty()).then(|| redact(&s.title));
            out.push(cache::Source {
                path,
                tool: super::Tool::Agy,
                parent: s.parent,
                id: Some(s.id),
                cwd: Some(s.cwd),
                title,
            });
        }
    }
    out
}

/// Reads step `no` of an AGY `transcript{_full,}.jsonl` file into `meta` and `out`.
pub(super) fn line(meta: &mut Meta, bytes: &[u8], no: u64, out: &mut Vec<Entry>) {
    let Ok(v) = serde_json::from_slice::<Value>(bytes) else { return };
    let at =
        v.get("created_at").or_else(|| v.get("timestamp")).and_then(Value::as_str).and_then(crate::util::rfc3339_ms);
    let mut said: Vec<(Role, String)> = Vec::new();
    match v.get("type").and_then(Value::as_str) {
        Some("USER_INPUT") if v.get("source").and_then(Value::as_str) == Some("USER_EXPLICIT") => {
            let Some(content) = v.get("content").and_then(Value::as_str) else { return };
            if content.contains(crate::render::BUBBLE_HEAD) {
                return;
            }
            let own = without_reminders(crate::at::own_text(content, false).unwrap_or(content));
            let trimmed = own.trim();
            if trimmed.is_empty() {
                return;
            }
            if relayed(trimmed) {
                said.push((Role::Relayed, trimmed.to_string()));
            } else if !injected(trimmed) {
                said.push((Role::User, trimmed.to_string()));
            }
        }
        Some("SYSTEM_MESSAGE") => {
            if let Some(content) = v.get("content").and_then(Value::as_str)
                && relayed(content)
            {
                said.push((Role::Relayed, without_reminders(content)));
            }
        }
        Some("PLANNER_RESPONSE") => {
            if let Some(content) = v.get("content").and_then(Value::as_str)
                && !content.trim().is_empty()
            {
                said.push((Role::Assistant, content.to_string()));
            }
            if let Some(calls) = v.get("tool_calls").and_then(Value::as_array) {
                for tc in calls {
                    let name = tc.get("name").and_then(Value::as_str).unwrap_or("tool");
                    let args = tc.get("args").unwrap_or(&Value::Null);
                    said.push((Role::Tool, tool_line(name, args)));
                }
            }
        }
        _ => {}
    }
    for (role, whole) in said {
        let trimmed = whole.trim();
        if trimmed.is_empty() {
            continue;
        }
        let e = entry(at, role, trimmed, no, meta.parent.is_some());
        meta.took(&e, trimmed);
        out.push(e);
    }
}

/// Whether `meta` already knows which project folder the AGY session belongs to.
pub(super) fn placed(meta: &Meta) -> bool {
    meta.cwd.is_some()
}
