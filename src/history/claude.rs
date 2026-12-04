//! Claude Code's session files: `projects/<its folder, encoded>/<session>.jsonl` under `$CLAUDE_CONFIG_DIR`
//! (`~/.claude`), a subagent's in `<session>/subagents/agent-<id>.jsonl` beside it. A line is a record with a `type`:
//! `user` and `assistant` ones carry the `message` (and the folder, `cwd`, and branch, `gitBranch`, it was said in);
//! `attachment`s what was put in front of the model besides (a message queued mid-turn, what a hook added);
//! `ai-title`, `custom-title` (and in older files `summary`) the session's title. Some are the agent's, not anyone's
//! words: `isMeta` ones, a compaction's summary (`isCompactSummary`, kept as one), an error written in place of an
//! answer. A subagent's turns kept in the session's own file are `isSidechain`. A message another session posted into
//! this one (Reason Network mail, by `origin.kind` `peer`) is relayed, `isMeta` or not.

use super::{Entry, Meta, Role, entry, injected, relayed, tool_line, without_reminders};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::borrow::Cow;

#[derive(Deserialize, Default)]
#[serde(default)]
struct Line<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(borrow)]
    cwd: Option<&'a RawValue>,
    #[serde(rename = "gitBranch", borrow)]
    branch: Option<&'a RawValue>,
    #[serde(rename = "isSidechain")]
    sidechain: Option<bool>,
    #[serde(rename = "isMeta")]
    is_meta: Option<bool>,
    #[serde(rename = "isCompactSummary")]
    compact: Option<bool>,
    #[serde(rename = "isApiErrorMessage")]
    api_error: Option<bool>,
    #[serde(borrow)]
    origin: Option<&'a RawValue>,
    #[serde(borrow)]
    message: Option<&'a RawValue>,
    #[serde(borrow)]
    attachment: Option<&'a RawValue>,
    #[serde(rename = "aiTitle", borrow)]
    ai_title: Option<&'a RawValue>,
    #[serde(rename = "customTitle", borrow)]
    custom_title: Option<&'a RawValue>,
    #[serde(borrow)]
    summary: Option<&'a RawValue>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Message<'a> {
    #[serde(borrow)]
    model: Option<Cow<'a, str>>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
}

/// A content block; a tool result's own content is left unread.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Block<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<Cow<'a, str>>,
    text: Option<String>,
    #[serde(borrow)]
    name: Option<Cow<'a, str>>,
    #[serde(borrow)]
    input: Option<&'a RawValue>,
}

fn string(v: Option<&RawValue>) -> Option<String> {
    serde_json::from_str::<String>(v?.get()).ok().filter(|s| !s.is_empty())
}

fn origin_kind(v: Option<&RawValue>) -> Option<String> {
    serde_json::from_str::<Value>(v?.get()).ok()?.get("kind")?.as_str().map(str::to_string)
}

/// A message's content: its text blocks (or the string it is) and its tool calls, in order.
fn blocks(content: Option<&RawValue>) -> Vec<(Role, String)> {
    let Some(raw) = content else { return Vec::new() };
    if let Ok(s) = serde_json::from_str::<String>(raw.get()) {
        return vec![(Role::User, s)];
    }
    let Ok(blocks) = serde_json::from_str::<Vec<Block>>(raw.get()) else { return Vec::new() };
    blocks
        .into_iter()
        .filter_map(|b| match b.kind.as_deref() {
            Some("text") => b.text.map(|t| (Role::User, t)),
            Some("tool_use" | "server_tool_use") => {
                let input = b.input.and_then(|i| serde_json::from_str(i.get()).ok()).unwrap_or(Value::Null);
                Some((Role::Tool, tool_line(b.name.as_deref().unwrap_or("tool"), &input)))
            }
            _ => None,
        })
        .collect()
}

/// What a person typed, as Claude Code records it: a slash command as `/name args`, its output and other context it
/// added as nothing.
fn typed(text: &str) -> Option<String> {
    let t = without_reminders(text);
    if t.is_empty() || t.starts_with("[Request interrupted") {
        return None;
    }
    if t.starts_with("<command-") {
        let name = between(&t, "<command-name>", "</command-name>").unwrap_or_default();
        let args = between(&t, "<command-args>", "</command-args>").unwrap_or_default();
        return Some(format!("{name} {args}").trim().to_string()).filter(|s| !s.is_empty());
    }
    (!injected(&t)).then_some(t)
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let a = text.find(open)? + open.len();
    let b = a + text[a..].find(close)?;
    Some(&text[a..b])
}

/// Reads line `no` of a session's file into `meta` and `out`.
pub(super) fn line(meta: &mut Meta, bytes: &[u8], no: u64, out: &mut Vec<Entry>) {
    let Ok(l) = serde_json::from_slice::<Line>(bytes) else { return };
    let at = l.timestamp.as_deref().and_then(crate::util::rfc3339_ms);
    if meta.cwd.is_none() {
        meta.cwd = string(l.cwd);
    }
    if let Some(b) = string(l.branch).filter(|b| b != "HEAD") {
        meta.branch = Some(b);
    }
    // In a subagent's own file every line is; in the session's, those are the subagent's.
    let sidechain = l.sidechain == Some(true) && meta.parent.is_none();
    let mut said: Vec<(Role, String)> = Vec::new();
    match l.kind.as_deref() {
        Some("user") => {
            let peer = origin_kind(l.origin).as_deref() == Some("peer");
            let msg: Message = l.message.and_then(|m| serde_json::from_str(m.get()).ok()).unwrap_or_default();
            for (_, text) in blocks(msg.content).into_iter().filter(|(r, _)| *r == Role::User) {
                if l.compact == Some(true) {
                    said.push((Role::Summary, text));
                } else if peer || relayed(&text) {
                    said.push((Role::Relayed, without_reminders(&text)));
                } else if l.is_meta != Some(true)
                    && let Some(t) = typed(&text)
                {
                    said.push((Role::User, t));
                }
            }
        }
        Some("assistant") => {
            let msg: Message = l.message.and_then(|m| serde_json::from_str(m.get()).ok()).unwrap_or_default();
            // An error Claude Code wrote in place of an answer.
            if l.api_error == Some(true) || msg.model.as_deref() == Some("<synthetic>") {
                return;
            }
            for (role, text) in blocks(msg.content) {
                said.push((if role == Role::User { Role::Assistant } else { role }, text));
            }
        }
        Some("attachment") => {
            let a: Value = l.attachment.and_then(|a| serde_json::from_str(a.get()).ok()).unwrap_or_default();
            let text = |v: &Value| match v {
                Value::String(s) => s.clone(),
                Value::Array(a) => {
                    a.iter().filter_map(|x| x.as_str().or(x["text"].as_str())).collect::<Vec<_>>().join("\n")
                }
                _ => String::new(),
            };
            match a["type"].as_str() {
                // Typed (or posted by another session) while a turn ran, shown at the next pause.
                Some("queued_command") => {
                    let t = text(&a["prompt"]);
                    if a["origin"]["kind"] == "peer" || relayed(&t) {
                        said.push((Role::Relayed, t));
                    } else if let Some(t) = typed(&t) {
                        said.push((Role::User, t));
                    }
                }
                // Reason Network's hook hands a session its mail this way.
                Some("hook_additional_context") => {
                    let t = text(&a["content"]);
                    if relayed(&t) {
                        said.push((Role::Relayed, t));
                    }
                }
                _ => {}
            }
        }
        Some("custom-title") => {
            if let Some(t) = string(l.custom_title) {
                meta.title = Some(super::redact::redact(&t));
                meta.named = true;
            }
        }
        Some("ai-title") if !meta.named => {
            meta.title = string(l.ai_title).map(|t| super::redact::redact(&t)).or(meta.title.take())
        }
        // Files from before titles: a summary of the session, when it was continued.
        Some("summary") if meta.title.is_none() => meta.title = string(l.summary).map(|t| super::redact::redact(&t)),
        _ => {}
    }
    for (role, text) in said {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let e = entry(at, role, text, no, sidechain);
        meta.took(&e, text);
        out.push(e);
    }
}

/// Whether what was read of the file says where the session is.
pub(super) fn placed(meta: &Meta) -> bool {
    meta.cwd.is_some()
}
