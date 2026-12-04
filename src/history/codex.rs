//! Codex's session files: `sessions/YYYY/MM/DD/rollout-<time>-<thread>.jsonl` under `$CODEX_HOME` (`~/.codex`), older
//! ones compressed (`.jsonl.zst`), and `archived_sessions/`. A line is `{timestamp, type, payload}`: `session_meta`
//! first (the thread, its folder, what started it, the git branch; a subagent's `source` names its parent),
//! `response_item`s with what was said (`message`, by `role`) and done (`function_call`, `custom_tool_call`, …),
//! `compacted` with the summary that replaced what came before. Files written before Codex wrapped lines in
//! `payload` have the item itself on each line, and the thread in a first line without a `type`.

use super::{Entry, Meta, Role, entry, injected, relayed, tool_line};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::borrow::Cow;

#[derive(Deserialize)]
struct Line<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    payload: Option<&'a RawValue>,
}

/// A payload's fields this reads; any of them may be missing, or another shape in another version (then it is left).
#[derive(Deserialize, Default)]
#[serde(default)]
struct Item<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow)]
    role: Option<Cow<'a, str>>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    #[serde(borrow)]
    name: Option<Cow<'a, str>>,
    #[serde(borrow)]
    arguments: Option<&'a RawValue>,
    #[serde(borrow)]
    input: Option<&'a RawValue>,
    #[serde(borrow)]
    action: Option<&'a RawValue>,
    #[serde(borrow)]
    message: Option<&'a RawValue>,
    #[serde(borrow)]
    author: Option<&'a RawValue>,
    #[serde(borrow)]
    recipient: Option<&'a RawValue>,
    // session_meta
    #[serde(borrow)]
    id: Option<&'a RawValue>,
    #[serde(borrow)]
    cwd: Option<&'a RawValue>,
    #[serde(borrow)]
    originator: Option<&'a RawValue>,
    #[serde(borrow)]
    source: Option<&'a RawValue>,
    #[serde(borrow)]
    git: Option<&'a RawValue>,
    #[serde(borrow)]
    timestamp: Option<&'a RawValue>,
}

fn string(v: Option<&RawValue>) -> Option<String> {
    serde_json::from_str::<String>(v?.get()).ok().filter(|s| !s.is_empty())
}

fn value(v: Option<&RawValue>) -> Value {
    v.and_then(|v| serde_json::from_str(v.get()).ok()).unwrap_or(Value::Null)
}

/// The texts of a message's `content`: `[{type: input_text|output_text|text, text}]`, or a string.
fn texts(content: Option<&RawValue>) -> Vec<String> {
    match value(content) {
        Value::String(s) => vec![s],
        Value::Array(parts) => parts
            .iter()
            .filter(|p| matches!(p["type"].as_str(), Some("input_text" | "output_text" | "text") | None))
            .filter_map(|p| p["text"].as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// Reads line `no` of a session's file into `meta` and `out`.
pub(super) fn line(meta: &mut Meta, bytes: &[u8], no: u64, out: &mut Vec<Entry>) {
    let Ok(l) = serde_json::from_slice::<Line>(bytes) else { return };
    let at = l.timestamp.as_deref().and_then(crate::util::rfc3339_ms);
    let (kind, payload) = match (l.kind.as_deref(), l.payload) {
        (Some(k), Some(p)) => (k.to_string(), p.get()),
        // Before `payload`: the item is the line; the first line, with no type, the thread.
        (k, None) => (k.unwrap_or("session_meta").to_string(), std::str::from_utf8(bytes).unwrap_or_default()),
        (None, Some(_)) => return,
    };
    let Ok(item) = serde_json::from_str::<Item>(payload) else { return };
    let mut said: Vec<(Role, String)> = Vec::new();
    match kind.as_str() {
        "session_meta" => {
            // A thread forked from another carries the other's lines (and its session_meta) after its own.
            if meta.id.is_some() {
                return;
            }
            meta.id = string(item.id);
            if meta.cwd.is_none() {
                meta.cwd = string(item.cwd);
            }
            meta.originator = string(item.originator);
            if let Some(b) = value(item.git)["branch"].as_str().filter(|b| !b.is_empty()) {
                meta.branch = Some(b.to_string());
            }
            let source = value(item.source);
            if let Some(sub) = source.get("subagent") {
                let spawn = &sub["thread_spawn"];
                meta.parent = spawn["parent_thread_id"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| sub.as_str().map(|s| format!("({s})")))
                    .or_else(|| Some("(subagent)".into()));
            }
            let started = string(item.timestamp).as_deref().and_then(crate::util::rfc3339_ms).or(at);
            if meta.started.is_none() {
                meta.started = started;
            }
        }
        "turn_context" if meta.cwd.is_none() => meta.cwd = string(item.cwd),
        "compacted" => said.extend(string(item.message).map(|m| (Role::Summary, m))),
        // The item itself: a `response_item`'s payload, or a line from before `payload`.
        "response_item" | "message" | "function_call" | "custom_tool_call" | "local_shell_call" | "web_search_call"
        | "agent_message" => item_entry(&mut meta.cwd, &item, &mut |role, text| said.push((role, text))),
        _ => {}
    }
    for (role, text) in said {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let e = entry(at, role, text, no, false);
        meta.took(&e, text);
        out.push(e);
    }
}

fn item_entry(cwd: &mut Option<String>, item: &Item, push: &mut impl FnMut(Role, String)) {
    match item.kind.as_deref() {
        Some("message") => match item.role.as_deref() {
            Some("user") => {
                for t in texts(item.content) {
                    // Codex's own context (`<environment_context>`, AGENTS.md): where it runs, for files without it.
                    if injected(&t) {
                        if cwd.is_none()
                            && let Some(at) = between(&t, "<cwd>", "</cwd>")
                        {
                            *cwd = Some(at.trim().to_string());
                        }
                        continue;
                    }
                    push(if relayed(&t) { Role::Relayed } else { Role::User }, t);
                }
            }
            Some("assistant") => {
                for t in texts(item.content) {
                    push(Role::Assistant, t);
                }
            }
            _ => {}
        },
        Some("function_call") => {
            let args = value(item.arguments);
            // Arguments come as a JSON document in a string.
            let args = args.as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(args);
            push(Role::Tool, tool_line(item.name.as_deref().unwrap_or("tool"), &args));
        }
        Some("custom_tool_call") => {
            let name = item.name.as_deref().unwrap_or("tool");
            let input = value(item.input);
            let text = input.as_str().unwrap_or_default();
            // A patch: the files it touches.
            let files: Vec<&str> = text
                .lines()
                .filter_map(|l| {
                    ["*** Update File: ", "*** Add File: ", "*** Delete File: "].iter().find_map(|p| l.strip_prefix(p))
                })
                .collect();
            let said = if files.is_empty() {
                tool_line(name, &input)
            } else {
                tool_line(name, &Value::String(files.join(", ")))
            };
            push(Role::Tool, said);
        }
        Some("local_shell_call") => push(Role::Tool, tool_line("shell", &value(item.action))),
        Some("web_search_call") => push(Role::Tool, tool_line("web_search", &value(item.action))),
        // Between a thread and its subagents.
        Some("agent_message") => {
            let who = |v| string(v).unwrap_or_else(|| "agent".into());
            for t in texts(item.content).into_iter().chain(string(item.message)) {
                push(Role::Assistant, format!("[{} → {}] {t}", who(item.author), who(item.recipient)));
            }
        }
        _ => {}
    }
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let a = text.find(open)? + open.len();
    let b = a + text[a..].find(close)?;
    Some(&text[a..b])
}

/// Whether what was read of the file says where the session is: enough to place it in a project.
pub(super) fn placed(meta: &Meta) -> bool {
    meta.id.is_some() && meta.cwd.is_some()
}
