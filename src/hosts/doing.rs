//! What a session is doing, read from what its agent records anyway, so agents never have to report it: the
//! session's title (Claude Code's `ai-title`, Codex's thread name) and the task in progress on its own todo list
//! (Claude Code's tasks or TodoWrite, Codex's update_plan, Gemini's write_todos, Cursor's todo_write). Also when it last
//! really worked, and whether its last turn ended in an error (`activity`).

use crate::{hosts::agent, paths, util};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::SystemTime,
};

/// How much of a transcript we read the first time we see it; after that, only what was appended.
const FIRST_READ: u64 = 2 << 20;
const MAX_LEN: usize = 120;

/// Where to look for one session.
pub struct Source {
    pub agent: String,
    /// The agent's own session id (Claude Code session, Codex thread).
    pub session: Option<String>,
    /// The transcript its hooks told us about.
    pub transcript: Option<PathBuf>,
}

/// The host's conversation title, without its task text or address transliteration.
pub fn title(s: &Source) -> Option<String> {
    let session = s.session.as_deref()?;
    let title = if s.agent == "codex" {
        codex_title(session)
    } else if s.agent == agent::CLAUDE_CODE {
        let named = crate::hosts::claude::scan()
            .into_iter()
            .find(|c| c.session_id.as_deref() == Some(session))
            .filter(|c| matches!(c.name_source.as_deref(), Some("user" | "peer" | "hook" | "auto")))
            .and_then(|c| c.name);
        named.or_else(|| {
            let path = s.transcript.clone().or_else(|| claude_transcript(session))?;
            let seen = scan(&path);
            seen.custom_title.or(seen.title)
        })
    } else if s.agent == agent::AGY {
        crate::hosts::agy::title(session).or_else(|| {
            let path = s.transcript.clone().or_else(|| crate::hosts::agy::transcript(session))?;
            let seen = scan(&path);
            seen.custom_title.or(seen.title)
        })
    } else {
        None
    };
    title.filter(|t| !t.trim().is_empty()).map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn transcript_of(s: &Source) -> Option<PathBuf> {
    s.transcript.clone().or_else(|| {
        let session = s.session.as_deref()?;
        if s.agent == agent::CLAUDE_CODE {
            claude_transcript(session)
        } else if s.agent == agent::AGY {
            crate::hosts::agy::transcript(session)
        } else {
            None
        }
    })
}

/// `title · task in progress`, either alone, or nothing.
pub fn of(s: &Source) -> Option<String> {
    let claude = s.agent == agent::CLAUDE_CODE;
    let transcript = transcript_of(s);
    let seen = transcript.as_deref().map(scan).unwrap_or_default();
    let task = claude.then(|| claude_task(s.session.as_deref()?)).flatten().or(seen.task.flatten());
    let title = seen.title.or_else(|| {
        let session = s.session.as_deref()?;
        match s.agent.as_str() {
            "codex" => codex_title(session),
            a if a == agent::AGY => crate::hosts::agy::title(session),
            _ => None,
        }
    });
    let line = match (title, task) {
        (Some(t), Some(k)) if !t.eq_ignore_ascii_case(&k) => format!("{t} · {k}"),
        (Some(t), _) => t,
        (None, Some(k)) => k,
        (None, None) => return None,
    };
    Some(clip(&line))
}

fn clip(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= MAX_LEN { s } else { format!("{}…", s.chars().take(MAX_LEN - 1).collect::<String>()) }
}

/// When the session `s` last really worked, and whether its last turn ended in an error since, as its transcript says.
pub fn activity(s: &Source) -> Activity {
    let transcript = transcript_of(s);
    transcript.as_deref().map(scan).unwrap_or_default().activity
}

/// What a transcript says of a session's work: what `activity` gives.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Activity {
    /// When its model last answered (ms): not an error its agent wrote in its place, nor a message queued for it.
    pub worked_at: Option<i64>,
    /// The error its last turn ended in, when one did after that.
    pub failed: Option<Failure>,
}

/// An error a turn ended in, as the agent wrote it in the model's place.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub at: i64,
    /// As the agent showed it (`You've hit your session limit · resets 4:50pm`).
    pub text: String,
    /// It doesn't pass by itself, as a dropped connection does: out of usage (until `resets_at`), or signed out.
    pub lasting: bool,
    /// When usage comes back (ms), if the agent says.
    pub resets_at: Option<i64>,
}

impl Activity {
    /// Takes the next record of a transcript: Claude Code's `assistant` entries (`<synthetic>` ones are its own: an
    /// error when `isApiErrorMessage`), Codex's `response_item`s from the model and its `error` events.
    pub fn note(&mut self, v: &Value) {
        let Some(at) =
            v.get("timestamp").or_else(|| v.get("created_at")).and_then(Value::as_str).and_then(util::rfc3339_ms)
        else {
            return;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("assistant") if v.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true) => {
                let text = v["message"]["content"]
                    .as_array()
                    .and_then(|c| c.iter().find_map(|b| b.get("text").and_then(Value::as_str)))
                    .unwrap_or("an error");
                let limit = &v["apiErrorParams"]["rate_limit_info"];
                let usage = str_at(v, &["apiError"]) == Some("usage_limit_reached")
                    || limit.get("status").and_then(Value::as_str) == Some("rejected");
                let signed_out = str_at(v, &["error"]) == Some("authentication_failed");
                let resets_at = limit.get("resetsAt").and_then(Value::as_i64).map(|s| s * 1000);
                self.failed =
                    Some(Failure { at, text: util::one_line(text, 200), lasting: usage || signed_out, resets_at });
            }
            Some("assistant") if str_at(v, &["message", "model"]) != Some("<synthetic>") => self.worked(at),
            Some("PLANNER_RESPONSE") => {
                if let Some(err) = v.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    let lasting = err.to_lowercase().contains("limit") || err.to_lowercase().contains("quota");
                    self.failed = Some(Failure { at, text: util::one_line(err, 200), lasting, resets_at: None });
                } else {
                    self.worked(at);
                }
            }
            Some("ERROR_MESSAGE") if crate::hosts::agy::is_rn_receipt_error(v) => {}
            Some("ERROR_MESSAGE") => {
                let text = v.get("error").or_else(|| v.get("content")).and_then(Value::as_str).unwrap_or("an error");
                let lasting = text.to_lowercase().contains("limit") || text.to_lowercase().contains("quota");
                self.failed = Some(Failure { at, text: util::one_line(text, 200), lasting, resets_at: None });
            }
            Some("response_item") => {
                let p = &v["payload"];
                let from_model = match p.get("type").and_then(Value::as_str) {
                    Some("message") => p.get("role").and_then(Value::as_str) == Some("assistant"),
                    Some(t) => matches!(t, "reasoning" | "function_call" | "custom_tool_call" | "local_shell_call"),
                    None => false,
                };
                if from_model {
                    self.worked(at);
                }
            }
            Some("event_msg") if str_at(v, &["payload", "type"]) == Some("error") => {
                let text = str_at(v, &["payload", "message"]).unwrap_or("an error");
                let lasting = text.to_lowercase().contains("usage limit");
                self.failed = Some(Failure { at, text: util::one_line(text, 200), lasting, resets_at: None });
            }
            _ => {}
        }
    }

    fn worked(&mut self, at: i64) {
        self.worked_at = Some(self.worked_at.map_or(at, |w| w.max(at)));
        self.failed = None;
    }
}

/// The string at `path` in `v`.
fn str_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    path.iter().try_fold(v, |v, k| v.get(*k)).and_then(Value::as_str)
}

/// What a transcript says so far. `task` is `Some(None)` when its latest todo list has nothing in progress.
#[derive(Clone, Default)]
struct Seen {
    title: Option<String>,
    custom_title: Option<String>,
    task: Option<Option<String>>,
    activity: Activity,
}

impl Seen {
    fn visit(&mut self, v: &Value) {
        match v {
            Value::Object(o) => {
                if o.get("type").and_then(Value::as_str) == Some("ai-title")
                    && let Some(t) = o.get("aiTitle").and_then(Value::as_str)
                {
                    self.title = Some(t.to_string());
                }
                if o.get("type").and_then(Value::as_str) == Some("custom-title")
                    && let Some(t) = o.get("customTitle").and_then(Value::as_str)
                {
                    self.custom_title = Some(t.to_string());
                }
                if o.get("name").and_then(Value::as_str) == Some("update_focus")
                    && let Some(focus) = str_at(v, &["args", "focus"])
                {
                    let trimmed = focus.trim();
                    self.task = Some((!trimmed.is_empty()).then(|| trimmed.to_string()));
                }
                for (k, v) in o {
                    match (k.as_str(), v) {
                        ("todos" | "plan" | "steps", Value::Array(items))
                            if items.iter().any(|i| i.get("status").is_some()) =>
                        {
                            self.task = Some(items.iter().find(|i| in_progress(i)).and_then(task_text));
                        }
                        _ => self.visit(v),
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|i| self.visit(i)),
            // Codex keeps tool arguments as a JSON string.
            Value::String(s) if s.starts_with('{') && s.contains("\"status\"") => {
                if let Ok(v) = serde_json::from_str::<Value>(s) {
                    self.visit(&v);
                }
            }
            _ => {}
        }
    }
}

fn in_progress(item: &Value) -> bool {
    matches!(item.get("status").and_then(Value::as_str), Some("in_progress" | "in-progress" | "active"))
}

fn task_text(item: &Value) -> Option<String> {
    ["activeForm", "content", "step", "description", "subject", "title"]
        .iter()
        .find_map(|k| item.get(*k).and_then(Value::as_str))
        .map(str::to_string)
}

/// Where reading a file that only grows (an agent's transcript) got to, so the next read takes only what was appended.
/// The first read takes just its last `FIRST_READ` bytes; a file that got shorter was rewritten, and is read again.
/// Kept across restarts (without the file's time), a reader goes on where it got to.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Tail {
    #[serde(skip)]
    modified: Option<SystemTime>,
    /// Where the next read starts: just past what was taken. `None` before the first read.
    offset: Option<u64>,
    /// `offset` may be in the middle of a line, which then isn't one.
    #[serde(default)]
    mid: bool,
}

/// What one read of a [`Tail`] got.
pub(crate) struct Chunk {
    /// Where `bytes` start in the file.
    start: u64,
    /// Read from scratch (the first read, or the file was rewritten): what earlier reads found no longer holds.
    pub fresh: bool,
    /// Its first line was cut (by the seek), and isn't one.
    cut: bool,
    /// To the end of the file, the line still being written too.
    pub bytes: Vec<u8>,
}

impl Tail {
    /// A reader that starts at byte `offset` (taking it for the middle of a line unless it is the file's start).
    pub(crate) fn at(offset: u64) -> Tail {
        Tail { modified: None, offset: Some(offset), mid: offset > 0 }
    }

    /// A reader that starts at byte `offset`, the start of a line.
    pub(crate) fn at_line(offset: u64) -> Tail {
        Tail { modified: None, offset: Some(offset), mid: false }
    }

    /// Where the next read starts, once there was one.
    pub(crate) fn offset(&self) -> Option<u64> {
        self.offset
    }

    /// What was appended since the last read; nothing if nothing was (by its length too: Windows' file times are too
    /// coarse to tell appends apart), or the file can't be read. `again`: read it from scratch.
    pub(crate) fn read(&mut self, path: &Path, again: bool) -> Option<Chunk> {
        let meta = std::fs::metadata(path).ok()?;
        let (len, modified) = (meta.len(), meta.modified().ok());
        if self.modified == modified && self.offset == Some(len) {
            return None;
        }
        if again || self.offset.is_some_and(|o| len < o) {
            *self = Tail::default();
        }
        let fresh = self.offset.is_none();
        let start = self.offset.unwrap_or_else(|| len.saturating_sub(FIRST_READ));
        let cut = if fresh { start > 0 } else { self.mid };
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|mut f| {
                f.seek(SeekFrom::Start(start))?;
                f.take(len - start).read_to_end(&mut bytes)
            })
            .ok()?;
        self.modified = modified;
        Some(Chunk { start, fresh, cut, bytes })
    }

    /// Takes `chunk` up to its last complete line: a line still being written is read next time.
    pub(crate) fn take_lines(&mut self, chunk: &Chunk) {
        let end = chunk.lines_end();
        self.offset = Some(chunk.start + end as u64);
        self.mid = chunk.cut && end == 0;
    }

    /// Takes all of `chunk` (a whole document).
    fn take_all(&mut self, chunk: &Chunk) {
        self.offset = Some(chunk.start + chunk.bytes.len() as u64);
        self.mid = false;
    }
}

impl Chunk {
    /// Where its bytes start in the file.
    pub(crate) fn start(&self) -> u64 {
        self.start
    }

    fn lines_end(&self) -> usize {
        self.bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1)
    }

    /// Its complete lines, each with where it starts in the file (a cut first one isn't one).
    pub(crate) fn lines(&self) -> impl Iterator<Item = (u64, &[u8])> {
        let end = self.lines_end();
        let mut at = if self.cut { self.bytes.iter().position(|&b| b == b'\n').map_or(end, |i| i + 1) } else { 0 };
        std::iter::from_fn(move || {
            let len = self.bytes.get(at..end)?.iter().position(|&b| b == b'\n')?;
            let line = (self.start + at as u64, &self.bytes[at..at + len]);
            at += len + 1;
            Some(line)
        })
    }
}

/// A transcript as `scan` last read it.
#[derive(Default)]
struct Doc {
    tail: Tail,
    /// Not JSON lines (Gemini rewrites one JSON document): read whole each time it changes.
    whole: bool,
    seen: Seen,
}

/// Reads what was appended since last time (transcripts only grow), or the whole file if it was rewritten.
fn scan(path: &Path) -> Seen {
    static DOCS: OnceLock<Mutex<HashMap<PathBuf, Doc>>> = OnceLock::new();
    let mut docs = DOCS.get_or_init(Default::default).lock().unwrap();
    let d = docs.entry(path.to_path_buf()).or_default();
    let Some(chunk) = d.tail.read(path, d.whole) else { return d.seen.clone() };
    if chunk.fresh {
        d.seen = Seen::default();
    }
    if d.whole || chunk.start == 0 {
        if let Ok(v) = serde_json::from_slice::<Value>(&chunk.bytes) {
            d.whole = true;
            d.tail.take_all(&chunk);
            d.seen = Seen::default();
            d.seen.visit(&v);
            return d.seen.clone();
        }
        d.whole = false;
    }
    for (_, line) in chunk.lines() {
        if let Ok(v) = serde_json::from_slice::<Value>(line) {
            d.seen.visit(&v);
            d.seen.activity.note(&v);
        }
    }
    d.tail.take_lines(&chunk);
    d.seen.clone()
}

/// `~/.claude/projects/<project>/<session>.jsonl`.
pub(crate) fn claude_transcript(session: &str) -> Option<PathBuf> {
    static FOUND: OnceLock<Mutex<HashMap<String, PathBuf>>> = OnceLock::new();
    let mut found = FOUND.get_or_init(Default::default).lock().unwrap();
    if let Some(p) = found.get(session).filter(|p| p.exists()) {
        return Some(p.clone());
    }
    let file = format!("{session}.jsonl");
    let path = std::fs::read_dir(paths::claude_dir().join("projects"))
        .ok()?
        .flatten()
        .map(|e| e.path().join(&file))
        .find(|p| p.exists())?;
    found.insert(session.to_string(), path.clone());
    Some(path)
}

/// The task in progress on the session's task list (`~/.claude/tasks/<session>/<n>.json`).
fn claude_task(session: &str) -> Option<String> {
    let dir = std::fs::read_dir(paths::claude_dir().join("tasks").join(session)).ok()?;
    dir.flatten()
        .filter_map(|e| serde_json::from_slice::<Value>(&std::fs::read(e.path()).ok()?).ok())
        .filter(in_progress)
        .max_by_key(|t| t.get("id").and_then(Value::as_str).and_then(|i| i.parse::<u64>().ok()))
        .and_then(|t| {
            ["activeForm", "subject"].iter().find_map(|k| t.get(*k).and_then(Value::as_str)).map(str::to_string)
        })
}

/// Codex names its threads in `~/.codex/session_index.jsonl` (appended to; the last entry wins).
fn codex_title(thread: &str) -> Option<String> {
    /// Thread names as of the file's modification time.
    type Names = (Option<SystemTime>, HashMap<String, String>);
    static INDEX: OnceLock<Mutex<Names>> = OnceLock::new();
    let path = crate::hosts::codex::home().join("session_index.jsonl");
    let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok()?;
    let mut index = INDEX.get_or_init(Default::default).lock().unwrap();
    if index.0 != Some(modified) {
        *index = (Some(modified), codex_names(&path)?);
    }
    index.1.get(thread).cloned()
}

fn codex_names(path: &Path) -> Option<HashMap<String, String>> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(1 << 20))).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    // The bounded tail can start inside a Chinese character; only its partial JSON line is discarded.
    let text = String::from_utf8_lossy(&bytes);
    Some(
        text.lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|v| Some((v.get("id")?.as_str()?.to_string(), v.get("thread_name")?.as_str()?.to_string())))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(lines: &[&str]) -> Seen {
        let mut s = Seen::default();
        for l in lines {
            s.visit(&serde_json::from_str(l).unwrap());
        }
        s
    }

    #[test]
    fn reads_titles_and_tasks_from_each_agent() {
        // Claude Code: ai-title entries, TodoWrite calls.
        let s = seen(&[
            r#"{"type":"ai-title","aiTitle":"Old title"}"#,
            r#"{"type":"ai-title","aiTitle":"Auth refresh rework"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"TodoWrite","input":{"todos":[{"content":"Write tests","status":"completed","activeForm":"Writing tests"},{"content":"Run tests","status":"in_progress","activeForm":"Running tests"}]}}]}}"#,
        ]);
        assert_eq!(s.title.as_deref(), Some("Auth refresh rework"));
        assert_eq!(s.task, Some(Some("Running tests".into())));
        // Codex: update_plan with its arguments as a JSON string.
        let s = seen(&[
            r#"{"type":"response_item","payload":{"type":"function_call","name":"update_plan","arguments":"{\"plan\":[{\"step\":\"Map issues\",\"status\":\"completed\"},{\"step\":\"Spawn subagents\",\"status\":\"in_progress\"}]}"}}"#,
        ]);
        assert_eq!(s.task, Some(Some("Spawn subagents".into())));
        // A later list with nothing in progress clears the task.
        let s = seen(&[
            r#"{"input":{"todos":[{"content":"a","status":"in_progress"}]}}"#,
            r#"{"input":{"todos":[{"content":"a","status":"completed"}]}}"#,
        ]);
        assert_eq!(s.task, Some(None));
    }

    #[test]
    fn codex_index_preserves_chinese_names_even_when_the_tail_starts_mid_character() {
        let path = std::env::temp_dir().join(format!("codex-titles-{}.jsonl", ulid::Ulid::generate()));
        let records = "\n{\"id\":\"thread\",\"thread_name\":\"旧标题\"}\n{\"id\":\"thread\",\"thread_name\":\"消息通知与灵动岛交互\"}\n";
        let mut bytes = "中".repeat(1 << 20).into_bytes();
        bytes.extend_from_slice(records.as_bytes());
        // Keep the read boundary on the second byte of a UTF-8 character.
        while (bytes.len() - (1 << 20)) % 3 != 1 {
            bytes.push(b'\n');
        }
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(codex_names(&path).unwrap().get("thread").map(String::as_str), Some("消息通知与灵动岛交互"));
        std::fs::remove_file(path).unwrap();
    }

    fn activity(lines: &[&str]) -> Activity {
        let mut a = Activity::default();
        for l in lines {
            a.note(&serde_json::from_str(l).unwrap());
        }
        a
    }

    /// When a session's model last worked, and the error its last turn ended in since: what Claude Code writes in its
    /// model's place (`<synthetic>`), and what it queues for the session, are no work of its.
    #[test]
    fn reads_when_a_session_last_worked_and_the_error_it_ended_in() {
        let a = activity(&include_str!("../testdata/picks/warehouse-15-claude.jsonl").lines().collect::<Vec<_>>());
        assert_eq!(a.worked_at, util::rfc3339_ms("2026-10-22T07:53:27.251Z"));
        let f = a.failed.unwrap();
        assert_eq!(f.at, util::rfc3339_ms("2026-10-23T08:30:51.101Z").unwrap());
        assert_eq!(f.text, "You've hit your session limit · resets 4:50pm (Asia/Shanghai)");
        assert!(f.lasting);
        assert_eq!(f.resets_at, Some(1_792_745_400_000));
        // Work after an error clears it; a note that isn't an error ("No response requested.") is neither.
        let worked = r#"{"type":"assistant","timestamp":"2026-10-23T09:00:00Z","message":{"model":"claude-opus-5-5"}}"#;
        let note = r#"{"type":"assistant","timestamp":"2026-10-23T09:01:00Z","isApiErrorMessage":false,"message":{"model":"<synthetic>","content":[{"type":"text","text":"No response requested."}]}}"#;
        let error = r#"{"type":"assistant","timestamp":"2026-10-23T08:00:00Z","isApiErrorMessage":true,"error":"server_error","message":{"model":"<synthetic>","content":[{"type":"text","text":"API Error: Connection dropped (ECONNRESET)"}]}}"#;
        let a = activity(&[error, worked, note]);
        assert_eq!((a.worked_at, a.failed), (util::rfc3339_ms("2026-10-23T09:00:00Z"), None));
        let passing = activity(&[worked, error]).failed.unwrap();
        assert!(!passing.lasting && passing.text == "API Error: Connection dropped (ECONNRESET)");
        let signed_out = r#"{"type":"assistant","timestamp":"2026-10-23T09:02:00Z","isApiErrorMessage":true,"error":"authentication_failed","message":{"model":"<synthetic>","content":[{"type":"text","text":"Not logged in · Please run /login"}]}}"#;
        let f = activity(&[worked, signed_out]).failed.unwrap();
        assert!(f.lasting && f.resets_at.is_none());
        // Codex: the model's items are its work, an error event its failure.
        let codex = activity(&[
            r#"{"timestamp":"2026-10-23T09:40:18.000Z","type":"response_item","payload":{"type":"message","role":"user"}}"#,
            r#"{"timestamp":"2026-10-23T09:40:20.000Z","type":"response_item","payload":{"type":"reasoning"}}"#,
            r#"{"timestamp":"2026-10-23T09:40:25.000Z","type":"response_item","payload":{"type":"message","role":"assistant"}}"#,
            r#"{"timestamp":"2026-10-23T09:41:00.000Z","type":"event_msg","payload":{"type":"error","message":"You've hit your usage limit. Try again later."}}"#,
        ]);
        assert_eq!(codex.worked_at, util::rfc3339_ms("2026-10-23T09:40:25Z"));
        assert!(codex.failed.is_some_and(|f| f.lasting));
    }

    #[test]
    fn reads_appended_lines_and_rewritten_documents() {
        let dir = std::env::temp_dir().join(format!("reason-network-doing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.jsonl");
        std::fs::write(&p, "{\"type\":\"ai-title\",\"aiTitle\":\"First\"}\n{\"partial\":").unwrap();
        assert_eq!(scan(&p).title.as_deref(), Some("First"));
        std::fs::write(
            &p,
            "{\"type\":\"ai-title\",\"aiTitle\":\"First\"}\n{\"type\":\"ai-title\",\"aiTitle\":\"Second\"}\n",
        )
        .unwrap();
        assert_eq!(scan(&p).title.as_deref(), Some("Second"));
        // Gemini: one JSON document, rewritten.
        let g = dir.join("chat.json");
        std::fs::write(&g, r#"{"messages":[{"toolCalls":[{"name":"write_todos","args":{"todos":[{"description":"Fix login","status":"in_progress"}]}}]}]}"#).unwrap();
        assert_eq!(scan(&g).task, Some(Some("Fix login".into())));
        // AGY: update_focus, update_steps, PLANNER_RESPONSE and ERROR_MESSAGE.
        let agy_lines = [
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-23T06:00:00Z","tool_calls":[{"name":"update_focus","args":{"focus":"Probing LS hooks"}}]}"#,
            r#"{"step_index":2,"type":"PLANNER_RESPONSE","created_at":"2026-11-23T06:01:00Z","tool_calls":[{"name":"update_steps","args":{"steps":[{"title":"Step 1","status":"done"},{"title":"Wire AGY setup","status":"in_progress"}]}}]}"#,
        ];
        let agy_s = seen(&agy_lines);
        assert_eq!(agy_s.task, Some(Some("Wire AGY setup".into())));
        assert_eq!(activity(&agy_lines).worked_at, util::rfc3339_ms("2026-11-23T06:01:00Z"));
        let agy_err = activity(&[
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-23T06:00:00Z","content":"ok"}"#,
            r#"{"step_index":2,"type":"ERROR_MESSAGE","created_at":"2026-11-23T06:02:00Z","error":"quota exceeded"}"#,
        ]);
        assert!(agy_err.failed.is_some_and(|f| f.lasting && f.text == "quota exceeded"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ignores_rn_receipt_error_messages() {
        for receipt in [
            r#"{"step_index":2,"type":"ERROR_MESSAGE","source":"SYSTEM_SDK","created_at":"2026-11-23T06:02:00Z","error":"✅ 已发出：bob/web (quota limit test)"}"#,
            r#"{"step_index":2,"type":"ERROR_MESSAGE","source":"SYSTEM_SDK","created_at":"2026-11-23T06:02:00Z","content":"Reason Network：未发出（limit / quota）"}"#,
        ] {
            let a = activity(&[
                r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-23T06:00:00Z","content":"ok"}"#,
                receipt,
            ]);
            assert!(a.failed.is_none(), "unexpected failure for {receipt}: {:?}", a.failed);
        }
        let real_err = activity(&[
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-23T06:00:00Z","content":"ok"}"#,
            r#"{"step_index":2,"type":"ERROR_MESSAGE","source":"SYSTEM_SDK","created_at":"2026-11-23T06:02:00Z","error":"rate limit exceeded"}"#,
        ]);
        assert!(real_err.failed.is_some_and(|f| f.lasting && f.text == "rate limit exceeded"));
    }
}
