//! Whether a message reached the model, by what its agent records anyway. Claude Code writes a message posted into a
//! session's socket to its transcript as a record from another session (`origin.kind` is `peer`, also when it came
//! mid-turn and waited for the next pause), what a hook added as a `hook_additional_context` attachment, and a tool's
//! result (`check_inbox`) as a `tool_result`. Codex keeps everything that went into a thread in its session file, also a
//! turn it aborted before the model got to it (`codex exec` exiting with a queued message). A message id is a ULID made
//! for that message, so where it turns up the agent was shown the message.
//!
//! Shown is not yet seen: the turn it is in may end at once on an API error (a usage limit, an overloaded server), or be
//! aborted, before the model got to it. It counts once the model went on from it (answered, thought, called a tool); a
//! turn that failed first is a [`Failure`]. A message Claude Code queued is shown only once it takes it up (`dequeue`).

use crate::hosts::{agent, doing::Tail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

/// How long a session's file that wasn't there is left before it is looked for again.
const MISSING_FOR: Duration = Duration::from_secs(30);

/// Where a message turned up.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sighting {
    pub path: PathBuf,
    /// Counting from 1.
    pub line: Option<u64>,
    /// What kind of record it is in.
    pub record: String,
}

/// A turn that ended on an error before its model got to the message: where, why, and when it may work again (ms),
/// if the agent says.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub path: PathBuf,
    pub line: Option<u64>,
    pub reason: String,
    pub retry_at: Option<i64>,
}

impl Failure {
    /// `<file>:<line>: <reason>`, for the message's timeline.
    pub fn evidence(&self) -> String {
        let line = self.line.map_or_else(String::new, |l| format!(":{l}"));
        format!("{}{line}: {}", self.path.display(), self.reason)
    }
}

/// Where a message handed to a session stands in its agent's records between looks, until what came of it is there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    /// It is there, put in front of the model; what came of it isn't yet.
    #[serde(default)]
    pub shown: Option<Sighting>,
    /// Claude Code queued it, and hasn't taken it up since.
    #[serde(default)]
    pub queued: bool,
    /// A turn of the session's was under way at the last line read (Claude Code): a message queued meanwhile waits
    /// for its end.
    #[serde(default)]
    pub busy: bool,
    /// When the usage limit Codex last said ran out resets (ms).
    #[serde(default)]
    pub resets: Option<i64>,
}

impl Sighting {
    /// `<file>:<line>: <record>`, for the message's timeline.
    pub fn evidence(&self) -> String {
        let line = self.line.map_or_else(String::new, |l| format!(":{l}"));
        format!("{}{line}: {}", self.path.display(), self.record)
    }
}

/// Whether we know where `agent` records its sessions.
pub fn watched(agent: &str) -> bool {
    matches!(agent, agent::CLAUDE_CODE | "codex" | agent::AGY)
}

/// What one look found, and what it read: absence counts only for what was read.
#[derive(Debug, Default)]
pub struct Look {
    /// It is there, and the model went on from it.
    pub sighting: Option<Sighting>,
    /// The turn it was shown in (or a later one) ended on an error before that.
    pub failed: Option<Failure>,
    /// The file has new lines.
    pub grew: bool,
    /// Everything in the file was read, up to its end (no line still being written).
    pub to_end: bool,
    /// Reading started over, at the file's last bytes (a reader's first read, or the file was rewritten): what came
    /// before them wasn't read.
    pub fresh: bool,
    /// What was read began at the file's first byte: none of it went unread.
    pub whole: bool,
    /// Claude Code's own record that it holds the message for its user (its preview names it), and what it says.
    pub held: Option<(Sighting, String)>,
    /// Where the line after the one its model went on in starts (byte): its person is looked for from there
    /// (`person_turn`).
    pub after: Option<u64>,
}

/// Looks for message `id` in what was appended to `path` since `tail` last read it, and at what came of it (`progress`
/// is where the last look left it). `pulled`: the agent fetched it with a tool (`check_inbox`), so in a Claude Code
/// transcript it is in the tool's result.
pub fn look(path: &Path, tail: &mut Tail, agent: &str, id: &str, pulled: bool, progress: &mut Progress) -> Look {
    let mut look = Look::default();
    if let Some(chunk) = tail.read(path, false) {
        look.fresh = chunk.fresh;
        look.whole = chunk.start() == 0;
        // Read from scratch: where it stood may not hold now.
        if chunk.fresh {
            *progress = Progress { resets: progress.resets, ..Progress::default() };
        }
        for (at, line) in chunk.lines() {
            look.grew = true;
            let Ok(v) = serde_json::from_slice::<Value>(line) else { continue };
            match progress.shown.clone() {
                None if contains(line, id.as_bytes()) => {
                    if agent == agent::CLAUDE_CODE && queue_op(&v) == Some("enqueue") {
                        progress.queued = true;
                    } else if let Some(record) = record(agent, &v, pulled) {
                        let line = line_at(path, at);
                        progress.shown = Some(Sighting { path: path.to_path_buf(), line, record: record.into() });
                        progress.queued = false;
                    } else if agent == agent::CLAUDE_CODE
                        && look.held.is_none()
                        && let Some(said) = held(&v)
                    {
                        let record = "Claude Code's record that it holds it for its user (Held peer message)".into();
                        look.held =
                            Some((Sighting { path: path.to_path_buf(), line: line_at(path, at), record }, said));
                    }
                }
                Some(shown) => match after(agent, &v, progress) {
                    Some(Ok(())) => {
                        (look.sighting, progress.shown) = (Some(shown), None);
                        look.after = Some(at + line.len() as u64 + 1);
                        break;
                    }
                    Some(Err((reason, retry_at))) => {
                        let line = line_at(path, at);
                        look.failed = Some(Failure { path: path.to_path_buf(), line, reason, retry_at });
                    }
                    None => {}
                },
                None => {}
            }
            follow(agent, &v, progress);
        }
        tail.take_lines(&chunk);
    }
    // Not when it can't be read, or grew meanwhile: then the next look reads on.
    look.to_end = std::fs::metadata(path).is_ok_and(|m| tail.offset() == Some(m.len()));
    look
}

/// Looks in what was appended to `path` since `tail` last read it for a turn the session's person took themself: one
/// they typed (Claude Code's `origin.kind` is `human`; Codex started it from its composer or its iOS app), or their
/// answer to the agent's question. Not a message from another session, nor a hook's, a scheduled run's or an
/// automatic review's: none of those had them there. Where it is, if there is one.
pub fn person_turn(path: &Path, tail: &mut Tail, agent: &str) -> Option<Sighting> {
    let chunk = tail.read(path, false)?;
    // Rewritten: where it was looked at from is gone, so what it shows now may be from before.
    let found = if chunk.fresh {
        None
    } else {
        chunk.lines().find_map(|(at, line)| {
            let record = person(agent, line)?;
            Some(Sighting { path: path.to_path_buf(), line: line_at(path, at), record: record.into() })
        })
    };
    tail.take_lines(&chunk);
    found
}

/// What a line shows of a turn its session's person took themself, if it is one (`person_turn`).
fn person(agent: &str, line: &[u8]) -> Option<&'static str> {
    match agent {
        agent::CLAUDE_CODE if contains(line, b"human") => {
            let v = serde_json::from_slice::<Value>(line).ok()?;
            (kind(&v) == Some("user") && v["origin"]["kind"] == "human")
                .then_some("Claude Code's record of a turn its person typed (origin.kind = human)")
        }
        "codex" if contains(line, b"task_started") => {
            let v = serde_json::from_slice::<Value>(line).ok()?;
            let p = &v["payload"];
            let trigger = p["turn_attribution"]["turn_trigger"].as_str();
            (kind(&v) == Some("event_msg")
                && kind(p) == Some("task_started")
                && matches!(trigger, Some("composer" | "remote_ios" | "send_user_message_async_question")))
            .then_some("Codex's record of a turn its person started (turn_trigger)")
        }
        agent::AGY if contains(line, b"USER_EXPLICIT") => {
            let v = serde_json::from_slice::<Value>(line).ok()?;
            (v["source"] == "USER_EXPLICIT"
                && kind(&v) == Some("USER_INPUT")
                && !v["content"].as_str().is_some_and(crate::brand::contains_mail_or_bubble_head))
            .then_some("AGY's record of a turn its person typed (USER_EXPLICIT)")
        }
        _ => None,
    }
}

/// What Claude Code says of a message it holds for its user, if the line is its record of that: `Held peer message —
/// …; preview: «…» … The sender did not attest its permission mode and this session bypasses prompts. …`.
fn held(v: &Value) -> Option<String> {
    let said = v.get("content").and_then(Value::as_str)?;
    (v.get("type").and_then(Value::as_str) == Some("system") && said.starts_with("Held peer message"))
        .then(|| said.to_string())
}

/// What a line naming the message shows of it, if the line is one the model was shown.
fn record(agent: &str, v: &Value, pulled: bool) -> Option<&'static str> {
    // Counted once its model went on from it.
    if agent == "codex" {
        return Some("in the Codex session's file, and its model went on from it");
    }
    if agent == agent::AGY {
        return if kind(v) == Some("SYSTEM_MESSAGE") {
            Some("AGY's record of a hook-injected message (SYSTEM_MESSAGE)")
        } else if pulled && kind(v) == Some("GENERIC") {
            Some("AGY's record of a tool result (GENERIC)")
        } else {
            None
        };
    }
    if agent != agent::CLAUDE_CODE {
        return None;
    }
    let is = |v: &Value, k: &str, want: &str| v.get(k).and_then(Value::as_str) == Some(want);
    let peer = |v: &Value| v.get("origin").is_some_and(|o| is(o, "kind", "peer"));
    // As Claude Code puts it in front of the model: a turn of its own, or (it came mid-turn) at the next pause. Only
    // these: a message it holds isn't shown.
    let attachment = v.get("attachment").filter(|a| is(a, "type", "queued_command"));
    if (is(v, "type", "user") && peer(v)) || attachment.is_some_and(peer) {
        return Some("Claude Code's record of a message from another session (origin.kind = peer)");
    }
    // What a hook added, as Claude Code put it in front of the model (not the hook's raw output, `hook_success`).
    if v.get("attachment").is_some_and(|a| is(a, "type", "hook_additional_context")) {
        return Some("Claude Code's record of what a hook added (hook_additional_context)");
    }
    let tool_result = v
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .is_some_and(|c| c.iter().any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result")));
    (pulled && tool_result).then_some("Claude Code's record of a tool result")
}

/// What a line after the message shows came of it: the model went on from it (`Ok`), or its turn ended on an error
/// first (`Err`: why, and when it may work again in ms, if the agent says).
fn after(agent: &str, v: &Value, progress: &Progress) -> Option<Result<(), (String, Option<i64>)>> {
    match agent {
        // Its answer, or (a request that failed) the one Claude Code writes in its place.
        agent::CLAUDE_CODE if kind(v) == Some("assistant") => {
            if v.get("isApiErrorMessage").and_then(Value::as_bool) != Some(true) {
                return Some(Ok(()));
            }
            let said = v["message"]["content"]
                .as_array()
                .and_then(|c| c.iter().find_map(|b| b.get("text").and_then(Value::as_str)))
                .unwrap_or_default();
            let what = v["apiError"].as_str().or(v["error"].as_str()).unwrap_or("api_error");
            let reason = format!("{what}: {}", crate::util::one_line(said, 200));
            // Where Claude Code puts it (as `doing` reads it); `quotaLimits` is what this read before.
            let resets = v["apiErrorParams"]["rate_limit_info"]["resetsAt"]
                .as_i64()
                .or(v["quotaLimits"]["resetsAt"].as_i64())
                .map(|s| s.saturating_mul(1000));
            Some(Err((reason, resets)))
        }
        "codex" => {
            let p = &v["payload"];
            match (kind(v), kind(p)) {
                _ if model_went_on(v) => Some(Ok(())),
                // Its turn ended on an error: why, as Codex puts it.
                (Some("event_msg"), Some("task_complete")) if p["error"].is_object() => {
                    let what = p["error"]["codex_error_info"].as_str().unwrap_or("error");
                    let said = p["error"]["message"].as_str().unwrap_or_default();
                    let reason = format!("{what}: {}", crate::util::one_line(said, 200));
                    let resets = what.contains("usage_limit").then_some(progress.resets).flatten();
                    Some(Err((reason, resets)))
                }
                _ => None,
            }
        }
        agent::AGY => match kind(v) {
            Some("PLANNER_RESPONSE") => {
                if let Some(err) = v["error"].as_str().filter(|s| !s.is_empty()) {
                    Some(Err((crate::util::one_line(err, 200), None)))
                } else {
                    Some(Ok(()))
                }
            }
            Some("ERROR_MESSAGE") if crate::hosts::agy::is_rn_receipt_error(v) => None,
            Some("ERROR_MESSAGE") => {
                let said = v["error"].as_str().or_else(|| v["content"].as_str()).unwrap_or("error");
                Some(Err((crate::util::one_line(said, 200), None)))
            }
            _ => None,
        },
        _ => None,
    }
}

/// What a line says of the session, for the message waiting in it: Claude Code took a queued message up, a turn
/// started or ended; Codex's usage limits.
fn follow(agent: &str, v: &Value, progress: &mut Progress) {
    if agent == "codex" {
        let limits = &v["payload"]["rate_limits"];
        if limits.is_object() {
            let out = ["primary", "secondary"]
                .iter()
                .filter(|w| limits[**w]["used_percent"].as_f64().is_some_and(|p| p >= 100.0))
                .filter_map(|w| limits[*w]["resets_at"].as_i64())
                .max();
            progress.resets = out.map(|s| s.saturating_mul(1000));
        }
        return;
    }
    match kind(v) {
        Some("queue-operation") if queue_op(v) == Some("dequeue") => progress.queued = false,
        Some("system") if v.get("subtype").and_then(Value::as_str) == Some("turn_duration") => progress.busy = false,
        Some("user" | "assistant" | "attachment") => progress.busy = true,
        _ => {}
    }
}

/// What a Claude Code `queue-operation` line does with what it queues: `enqueue`, `dequeue`.
fn queue_op(v: &Value) -> Option<&str> {
    (kind(v) == Some("queue-operation")).then(|| v.get("operation").and_then(Value::as_str)).flatten()
}

/// A record's `type`.
fn kind(v: &Value) -> Option<&str> {
    v.get("type").and_then(Value::as_str)
}

/// Whether a line of a Codex session's file is the model at work: a call (of a tool, a shell), its reasoning, its answer,
/// or the tokens it used. A message aborted with its turn (`turn_aborted`) before any of these never got to it.
fn model_went_on(v: &Value) -> bool {
    let p = &v["payload"];
    match (kind(v), kind(p)) {
        (Some("token_usage_record"), _) => true,
        (Some("response_item"), Some("message")) => p["role"] == "assistant",
        (Some("response_item"), Some(t)) => t == "reasoning" || t.ends_with("_call"),
        _ => false,
    }
}

/// Whether a run that ends with its turn runs the Codex thread now: `codex exec`, or the run of a session started for a
/// message (`codex::app_server`, whose turns say `TRIGGER`). A turn queued behind that one is aborted unseen. A thread
/// may be another client's before or after (`codex exec resume`, a TUI resuming an exec's thread), so not where it
/// began (its file's first line) counts, but the turn running now: one such a run started (and not one queued) that
/// hasn't ended. Read on from where the last look got to, each time.
pub fn codex_exec(thread: &str) -> bool {
    static RUNS: OnceLock<Mutex<HashMap<PathBuf, Run>>> = OnceLock::new();
    let Some(path) = transcript("codex", thread) else { return false };
    RUNS.get_or_init(Default::default).lock().unwrap().entry(path.clone()).or_default().exec(&path)
}

/// What a Codex session's file says runs it now: the turn under way of a run that ends with it (`codex_exec`), if any.
#[derive(Default)]
pub(crate) struct Run {
    tail: Tail,
    /// The id of a turn such a run started that hasn't ended.
    exec_turn: Option<String>,
}

impl Run {
    pub(crate) fn is_exec(&self) -> bool {
        self.exec_turn.is_some()
    }

    fn exec(&mut self, path: &Path) -> bool {
        // From its start, the first time and when it was rewritten: the turn under way may have begun long before
        // the file's last bytes.
        if self.tail.offset().is_none() {
            self.scan(path);
        }
        if let Some(chunk) = self.tail.read(path, false) {
            if chunk.fresh {
                self.scan(path);
                return self.exec_turn.is_some();
            }
            for (_, line) in chunk.lines() {
                self.see(line);
            }
            self.tail.take_lines(&chunk);
        }
        self.exec_turn.is_some()
    }

    /// Reads all of the file, a line at a time, up to its last whole line.
    fn scan(&mut self, path: &Path) {
        use std::io::BufRead;
        self.exec_turn = None;
        self.tail = Tail::default();
        let Ok(file) = File::open(path) else { return };
        let mut reader = std::io::BufReader::new(file);
        let (mut at, mut line) = (0u64, Vec::new());
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(n) if n > 0 && line.ends_with(b"\n") => {
                    self.see(&line[..n - 1]);
                    at += n as u64;
                }
                Ok(_) => break,
                Err(_) => return,
            }
        }
        self.tail = Tail::at_line(at);
    }

    /// What a line says of the turn under way.
    pub(crate) fn see(&mut self, line: &[u8]) {
        if !contains(line, b"task_") && !contains(line, b"turn_aborted") {
            return;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else { return };
        let p = &v["payload"];
        let turn = p["turn_id"].as_str();
        match p["type"].as_str() {
            // A turn its client started (a queued message's turn runs in whoever's run it is).
            Some("task_started") => match p["turn_attribution"]["turn_trigger"].as_str() {
                Some("queue") => {}
                Some("exec" | crate::hosts::codex::app_server::TRIGGER) => self.exec_turn = turn.map(str::to_string),
                _ => self.exec_turn = None,
            },
            Some("task_complete" | "turn_aborted") if turn.is_some() && turn == self.exec_turn.as_deref() => {
                self.exec_turn = None
            }
            _ => {}
        }
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// The line (from 1) that starts at byte `at` of `path`. Its lines are counted once per file, after that from where
/// the last count got to.
fn line_at(path: &Path, at: u64) -> Option<u64> {
    static COUNTED: OnceLock<Mutex<HashMap<PathBuf, (u64, u64)>>> = OnceLock::new();
    let mut counted = COUNTED.get_or_init(Default::default).lock().unwrap();
    let len = std::fs::metadata(path).ok()?.len();
    // Lines up to a byte, if that byte is still where it was (a file that shrank was rewritten).
    let (from, lines) = counted.get(path).copied().filter(|(o, _)| *o <= at && *o <= len).unwrap_or((0, 0));
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut rest = file.take(at - from);
    let (mut buf, mut n) = (vec![0; 64 << 10], lines);
    loop {
        let got = rest.read(&mut buf).ok()?;
        if got == 0 {
            break;
        }
        n += buf[..got].iter().filter(|&&b| b == b'\n').count() as u64;
    }
    counted.insert(path.to_path_buf(), (at, n));
    Some(n + 1)
}

/// The file `agent` keeps session `session`'s conversation in: Claude Code's transcript, Codex's session file. One that
/// isn't there (yet) is looked for again after a while.
pub fn transcript(agent: &str, session: &str) -> Option<PathBuf> {
    lookup(agent, session, false)
}

/// The same, looked for even if it wasn't there a moment ago: for a session that was just handed a message, which a new
/// Claude Code session writes its transcript's first lines for.
pub fn transcript_now(agent: &str, session: &str) -> Option<PathBuf> {
    lookup(agent, session, true)
}

fn lookup(agent: &str, session: &str, now: bool) -> Option<PathBuf> {
    cached(&format!("{agent}:{session}"), now, || match agent {
        agent::CLAUDE_CODE => crate::hosts::doing::claude_transcript(session),
        "codex" => codex_session_file(&crate::hosts::codex::home().join("sessions"), session),
        agent::AGY => crate::hosts::agy::transcript(session),
        _ => None,
    })
}

/// What `find` finds for `key`, unless it found nothing a moment ago (`now`: asked anyway).
fn cached(key: &str, now: bool, find: impl FnOnce() -> Option<PathBuf>) -> Option<PathBuf> {
    static MISSING: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    if !now {
        let mut missing = MISSING.get_or_init(Default::default).lock().unwrap();
        missing.retain(|_, at| at.elapsed() < MISSING_FOR);
        if missing.contains_key(key) {
            return None;
        }
    }
    let found = find();
    let mut missing = MISSING.get_or_init(Default::default).lock().unwrap();
    match &found {
        None => missing.insert(key.to_string(), Instant::now()),
        Some(_) => missing.remove(key),
    };
    found
}

/// A Codex thread's file, `<sessions>/<year>/<month>/<day>/rollout-<time>-<thread>.jsonl`, looked for newest day first.
fn codex_session_file(sessions: &Path, thread: &str) -> Option<PathBuf> {
    static FOUND: OnceLock<Mutex<HashMap<String, PathBuf>>> = OnceLock::new();
    let mut found = FOUND.get_or_init(Default::default).lock().unwrap();
    if let Some(p) = found.get(thread).filter(|p| p.exists()) {
        return Some(p.clone());
    }
    let path = find_codex_file(sessions, thread)?;
    found.insert(thread.to_string(), path.clone());
    Some(path)
}

/// A lookup for discovery, which keeps its own cache only for live threads.
pub(crate) fn find_codex_file(sessions: &Path, thread: &str) -> Option<PathBuf> {
    let newest_first = |dir: &Path| -> Vec<PathBuf> {
        let mut entries: Vec<PathBuf> =
            std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
        entries.sort_unstable_by(|a, b| b.cmp(a));
        entries
    };
    let name = format!("-{thread}.jsonl");
    newest_first(sessions)
        .iter()
        .flat_map(|year| newest_first(year))
        .flat_map(|month| newest_first(&month))
        .flat_map(|day| newest_first(&day))
        .find(|f| {
            f.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("rollout-") && n.ends_with(&name))
        })
}

/// Claude Code's record of a message from another session, as it writes it: a turn of its own, or (`queued`, when it
/// came mid-turn) an attachment shown at the next pause.
#[cfg(test)]
pub(crate) fn claude_peer(id: &str, queued: bool) -> String {
    let text = format!("<reason-message from=\"bob/web\" id=\"{id}\">\nhi\n</reason-message>\nFrom bob's agent.");
    let origin = serde_json::json!({ "kind": "peer", "from": "unknown", "body": text });
    let v = if queued {
        serde_json::json!({ "type": "attachment", "attachment": { "type": "queued_command", "prompt": text, "origin": origin } })
    } else {
        serde_json::json!({ "type": "user", "message": { "role": "user", "content": text }, "origin": origin, "permissionMode": "bypassPermissions" })
    };
    v.to_string()
}

/// Claude Code's record of its model's answer.
#[cfg(test)]
pub(crate) fn claude_answer() -> String {
    serde_json::json!({ "type": "assistant", "message": { "model": "claude-opus-5-5", "role": "assistant", "content": [{ "type": "text", "text": "On it." }] } }).to_string()
}

/// Claude Code's record of a turn its person typed.
#[cfg(test)]
pub(crate) fn claude_human(text: &str) -> String {
    serde_json::json!({ "type": "user", "message": { "role": "user", "content": text }, "origin": { "kind": "human" }, "entrypoint": "claude-desktop" }).to_string()
}

/// What Claude Code writes in place of an answer when the request failed: on a usage limit, with when it `resets` (s).
#[cfg(test)]
pub(crate) fn claude_api_error(resets: Option<i64>) -> String {
    let content = |text: &str| serde_json::json!({ "model": "<synthetic>", "role": "assistant", "content": [{ "type": "text", "text": text }] });
    match resets {
        Some(at) => serde_json::json!({ "type": "assistant", "isApiErrorMessage": true, "apiError": "usage_limit_reached", "error": "rate_limit", "message": content("You've hit your session limit · resets 4:50pm (Asia/Shanghai)"), "apiErrorParams": { "rate_limit_info": { "status": "rejected", "resetsAt": at, "rateLimitType": "five_hour" } } }),
        None => serde_json::json!({ "type": "assistant", "isApiErrorMessage": true, "error": "unknown", "message": content("API Error: 529 Overloaded") }),
    }
    .to_string()
}

/// Claude Code queueing message `id` for its session (`enqueue`), or taking the next one up (`dequeue`, with no id).
#[cfg(test)]
pub(crate) fn claude_queue(op: &str, id: Option<&str>) -> String {
    let mut v =
        serde_json::json!({ "type": "queue-operation", "operation": op, "timestamp": "2026-10-23T09:07:17.830Z" });
    if let Some(id) = id {
        v["content"] = format!("Peerly message {id} from bob's agent.").into();
    }
    v.to_string()
}

/// The end of a Claude Code turn.
#[cfg(test)]
pub(crate) fn claude_turn_end() -> String {
    r#"{"type":"system","subtype":"turn_duration","durationMs":4000,"isMeta":false}"#.to_string()
}

/// Claude Code's record of a tool's result (`check_inbox`'s) that names message `id`.
#[cfg(test)]
pub(crate) fn claude_tool_result(id: &str) -> String {
    let text = format!("<reason-message from=\"bob/web\" id=\"{id}\">\nhi\n</reason-message>");
    serde_json::json!({ "type": "user", "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "t1", "content": [{ "type": "text", "text": text }] }] } }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("reason-network-seen-{name}-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn append(path: &Path, lines: &[String]) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }

    /// `look`, from where `tail` and `progress` left it.
    fn seen(path: &Path, tail: &mut Tail, progress: &mut Progress, agent: &str, id: &str, pulled: bool) -> Look {
        look(path, tail, agent, id, pulled, progress)
    }

    #[test]
    fn compact_mail_is_tracked_by_id_in_peers_hooks_tools_queues_and_held_previews() {
        let d = dir("compact");
        let id = ulid::Ulid::generate().to_string();
        let text = format!("Peerly 来信：bob/web · {id}\n> hi\n\n来源：同事的 agent。");
        let cases = [
            (
                agent::CLAUDE_CODE,
                false,
                serde_json::json!({ "type": "user", "origin": { "kind": "peer" }, "message": { "role": "user", "content": text } }),
            ),
            (
                agent::CLAUDE_CODE,
                false,
                serde_json::json!({ "type": "attachment", "attachment": { "type": "hook_additional_context", "content": text } }),
            ),
            (
                agent::CLAUDE_CODE,
                true,
                serde_json::json!({ "type": "user", "message": { "role": "user", "content": [{ "type": "tool_result", "content": text }] } }),
            ),
            (
                "codex",
                false,
                serde_json::json!({ "type": "response_item", "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": text }] } }),
            ),
        ];
        for (n, (agent, pulled, v)) in cases.iter().enumerate() {
            let path = d.join(format!("{n}.jsonl"));
            append(&path, &[v.to_string()]);
            let (mut tail, mut progress) = (Tail::default(), Progress::default());
            assert!(look(&path, &mut tail, agent, &id, *pulled, &mut progress).sighting.is_none());
            let answer = if *agent == "codex" {
                serde_json::json!({ "type": "response_item", "payload": { "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "OK" }] } }).to_string()
            } else {
                claude_answer()
            };
            append(&path, &[answer]);
            assert!(look(&path, &mut tail, agent, &id, *pulled, &mut progress).sighting.is_some(), "{agent} {v}");
        }
        let path = d.join("queue.jsonl");
        append(
            &path,
            &[serde_json::json!({ "type": "queue-operation", "operation": "enqueue", "content": text }).to_string()],
        );
        let mut progress = Progress::default();
        assert!(look(&path, &mut Tail::default(), agent::CLAUDE_CODE, &id, false, &mut progress).sighting.is_none());
        assert!(progress.queued);
        let path = d.join("held.jsonl");
        append(&path, &[serde_json::json!({ "type": "system", "subtype": "informational", "content": format!("Held peer message — preview: {text}") }).to_string()]);
        let held = look(&path, &mut Tail::default(), agent::CLAUDE_CODE, &id, false, &mut Progress::default());
        assert!(held.sighting.is_none() && held.held.is_some());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_claude_message_counts_once_its_model_went_on_from_its_peer_record_and_only_what_was_appended_is_read() {
        let d = dir("claude");
        let path = d.join("s1.jsonl");
        let (id, other) = (ulid::Ulid::generate().to_string(), ulid::Ulid::generate().to_string());
        // The assistant quoting the id, or the user typing it, isn't Claude Code delivering it.
        append(
            &path,
            &[
                r#"{"type":"user","message":{"role":"user","content":"hello"}}"#.to_string(),
                serde_json::json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": id }] } })
                    .to_string(),
                claude_peer(&other, false),
            ],
        );
        let (mut tail, mut p) = (Tail::default(), Progress::default());
        let first = seen(&path, &mut tail, &mut p, agent::CLAUDE_CODE, &id, false);
        assert_eq!(first.sighting, None);
        assert!(first.fresh && first.to_end && first.grew && p.shown.is_none(), "{first:?}");
        // Nothing new: nothing read, all of it read.
        let again = seen(&path, &mut tail, &mut p, agent::CLAUDE_CODE, &id, false);
        assert!(again.sighting.is_none() && !again.fresh && again.to_end && !again.grew, "{again:?}");
        // A line still being written is read once it is whole.
        let line = claude_peer(&id, true);
        let (half, rest) = line.split_at(line.len() / 2);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut f| std::io::Write::write_all(&mut f, half.as_bytes()))
            .unwrap();
        let partway = seen(&path, &mut tail, &mut p, agent::CLAUDE_CODE, &id, false);
        assert!(partway.sighting.is_none() && !partway.to_end, "a line still being written: {partway:?}");
        append(&path, &[rest.to_string()]);
        // Put in front of its model: not seen until the model goes on from it.
        assert!(seen(&path, &mut tail, &mut p, agent::CLAUDE_CODE, &id, false).sighting.is_none());
        assert_eq!(p.shown.as_ref().and_then(|s| s.line), Some(4));
        append(&path, &[claude_answer()]);
        let s = seen(&path, &mut tail, &mut p, agent::CLAUDE_CODE, &id, false).sighting.unwrap();
        assert_eq!((s.line, s.path.as_path()), (Some(4), path.as_path()));
        assert!(
            s.evidence()
                .ends_with("s1.jsonl:4: Claude Code's record of a message from another session (origin.kind = peer)"),
            "{}",
            s.evidence()
        );
        // Readers kept from before (a restart) read on from where they got to, and where it stood.
        let later = ulid::Ulid::generate().to_string();
        append(&path, &[claude_peer(&later, false)]);
        let mut p = Progress::default();
        assert!(seen(&path, &mut tail, &mut p, agent::CLAUDE_CODE, &later, false).sighting.is_none());
        let mut kept: Tail = serde_json::from_str(&serde_json::to_string(&tail).unwrap()).unwrap();
        let mut p: Progress = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        append(&path, &[claude_answer()]);
        let s = seen(&path, &mut kept, &mut p, agent::CLAUDE_CODE, &later, false).sighting.unwrap();
        assert_eq!(s.line, Some(6));
        // From a given byte, the line it cuts isn't one.
        let cut = seen(&path, &mut Tail::at(1), &mut Progress::default(), agent::CLAUDE_CODE, &later, false);
        assert!(!cut.fresh && cut.to_end && cut.sighting.is_some(), "{cut:?}");
        // A fresh look, from the end of the file, finds the turn of its own too, with its line.
        let third = ulid::Ulid::generate().to_string();
        append(&path, &[claude_peer(&third, false), claude_answer()]);
        let s = seen(&path, &mut Tail::default(), &mut Progress::default(), agent::CLAUDE_CODE, &third, false);
        assert_eq!(s.sighting.unwrap().line, Some(8));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_pulled_message_counts_in_claudes_tool_result_and_codex_anywhere_in_its_file() {
        let d = dir("pulled");
        let id = ulid::Ulid::generate().to_string();
        let claude = d.join("s2.jsonl");
        append(&claude, &[claude_tool_result(&id)]);
        // A peer record of another shape isn't one shown to the model.
        let other = serde_json::json!({ "type": "system", "origin": { "kind": "peer" }, "content": id }).to_string();
        append(&claude, &[other, claude_answer()]);
        let look_at = |path: &Path, agent: &str, pulled: bool| {
            seen(path, &mut Tail::default(), &mut Progress::default(), agent, &id, pulled).sighting
        };
        // Pushed messages come as peer records: a tool's output is something else.
        assert_eq!(look_at(&claude, agent::CLAUDE_CODE, false), None);
        let s = look_at(&claude, agent::CLAUDE_CODE, true).unwrap();
        assert_eq!((s.line, s.record.as_str()), (Some(1), "Claude Code's record of a tool result"));

        let codex = d.join("rollout-2026-10-23T10-00-00-thread.jsonl");
        let user = serde_json::json!({ "type": "response_item", "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": format!("<reason-message id=\"{id}\">") }] } });
        append(&codex, &[r#"{"type":"session_meta","payload":{"id":"thread"}}"#.to_string(), user.to_string()]);
        // There, but its model hasn't gone on from it yet.
        assert_eq!(look_at(&codex, "codex", false), None);
        append(
            &codex,
            &[r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command"}}"#.into()],
        );
        let s = look_at(&codex, "codex", false).unwrap();
        assert_eq!(
            (s.line, s.record.as_str()),
            (Some(2), "in the Codex session's file, and its model went on from it")
        );
        // Agents whose records we don't read show nothing.
        assert_eq!(look_at(&codex, "cursor", false), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_message_a_claude_hook_handed_over_counts_once_claude_code_put_it_in_front_of_the_model() {
        let d = dir("hook");
        let id = ulid::Ulid::generate().to_string();
        let path = d.join("s3.jsonl");
        let text = format!("<reason-message from=\"bob/web\" id=\"{id}\">hi</reason-message>");
        // As Claude Code 2.1 writes them: the hook's own output first (not yet the model's), then what it added.
        let ran = serde_json::json!({ "type": "attachment", "attachment": { "type": "hook_success", "hookEvent": "PostToolUse", "stdout": serde_json::json!({ "hookSpecificOutput": { "hookEventName": "PostToolUse", "additionalContext": text } }).to_string() } });
        let added = serde_json::json!({ "type": "attachment", "attachment": { "type": "hook_additional_context", "hookEvent": "Stop", "hookName": "Stop", "content": [text] } });
        append(&path, &[ran.to_string(), added.to_string(), claude_answer()]);
        let s = seen(&path, &mut Tail::default(), &mut Progress::default(), agent::CLAUDE_CODE, &id, false);
        let s = s.sighting.unwrap();
        assert_eq!(
            (s.line, s.record.as_str()),
            (Some(2), "Claude Code's record of what a hook added (hook_additional_context)")
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_claude_turn_that_ends_on_an_api_error_isnt_seen_and_says_why_and_when_it_may_work() {
        let d = dir("failed");
        let id = ulid::Ulid::generate().to_string();
        let path = d.join("s4.jsonl");
        // As in a session that hit its usage limit: the message shown, its turn over at once on an error.
        append(
            &path,
            &[claude_turn_end(), claude_peer(&id, false), claude_api_error(Some(1792745400)), claude_turn_end()],
        );
        let (mut tail, mut p) = (Tail::default(), Progress::default());
        let l = seen(&path, &mut tail, &mut p, agent::CLAUDE_CODE, &id, false);
        assert_eq!(l.sighting, None);
        let f = l.failed.unwrap();
        assert_eq!(
            (f.line, f.reason.as_str(), f.retry_at),
            (
                Some(3),
                "usage_limit_reached: You've hit your session limit · resets 4:50pm (Asia/Shanghai)",
                Some(1_792_745_400_000)
            )
        );
        assert!(f.evidence().ends_with(
            "s4.jsonl:3: usage_limit_reached: You've hit your session limit · resets 4:50pm (Asia/Shanghai)"
        ));
        // Still shown, and not gone on from: a turn failing again says so again, other errors without a time.
        append(
            &path,
            &[r#"{"type":"user","message":{"role":"user","content":"go on"}}"#.into(), claude_api_error(None)],
        );
        let f = seen(&path, &mut tail, &mut p, agent::CLAUDE_CODE, &id, false).failed.unwrap();
        assert_eq!((f.line, f.reason.as_str(), f.retry_at), (Some(6), "unknown: API Error: 529 Overloaded", None));
        // Once a turn goes through (its person's, once the limit reset), its model has it: seen, where it was shown.
        append(
            &path,
            &[
                claude_turn_end(),
                r#"{"type":"user","message":{"role":"user","content":"go on"}}"#.into(),
                claude_answer(),
            ],
        );
        let l = seen(&path, &mut tail, &mut p, agent::CLAUDE_CODE, &id, false);
        assert_eq!((l.sighting.map(|s| s.line), l.failed), (Some(Some(2)), None));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_message_claude_code_queued_is_shown_once_taken_up_and_whether_a_turn_is_under_way_is_known() {
        let d = dir("queued");
        let (id, later) = (ulid::Ulid::generate().to_string(), ulid::Ulid::generate().to_string());
        let path = d.join("s5.jsonl");
        // Queued with no turn under way (its last one over), and not taken up.
        append(&path, &[claude_answer(), claude_turn_end(), claude_queue("enqueue", Some(&id))]);
        let (mut tail, mut p) = (Tail::default(), Progress::default());
        let l = seen(&path, &mut tail, &mut p, agent::CLAUDE_CODE, &id, false);
        assert!(l.sighting.is_none() && l.failed.is_none());
        assert!(p.queued && !p.busy && p.shown.is_none(), "{p:?}");
        // Taken up: a turn of its own, shown, then gone on from.
        append(&path, &[claude_queue("dequeue", None), claude_peer(&id, false)]);
        assert!(seen(&path, &mut tail, &mut p, agent::CLAUDE_CODE, &id, false).sighting.is_none());
        assert!(!p.queued && p.busy && p.shown.is_some(), "{p:?}");
        append(&path, &[claude_answer()]);
        assert!(seen(&path, &mut tail, &mut p, agent::CLAUDE_CODE, &id, false).sighting.is_some());
        // Queued mid-turn: it waits for the turn to end.
        let mut p = Progress::default();
        append(
            &path,
            &[
                r#"{"type":"user","message":{"role":"user","content":"build it"}}"#.into(),
                claude_queue("enqueue", Some(&later)),
            ],
        );
        assert!(seen(&path, &mut tail, &mut p, agent::CLAUDE_CODE, &later, false).sighting.is_none());
        assert!(p.queued && p.busy, "{p:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_codex_turn_that_ends_on_an_error_isnt_seen_and_a_usage_limit_says_when_it_resets() {
        let d = dir("codex-failed");
        let id = ulid::Ulid::generate().to_string();
        let path = d.join("rollout-2026-10-23T10-00-00-thread.jsonl");
        let user = serde_json::json!({ "type": "response_item", "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": format!("<reason-message id=\"{id}\">") }] } });
        let limits = serde_json::json!({ "type": "event_msg", "payload": { "type": "token_count", "info": null, "rate_limits": { "primary": { "used_percent": 100.0, "window_minutes": 300, "resets_at": 1792745400 }, "secondary": { "used_percent": 40.0, "window_minutes": 10080, "resets_at": 1793293801 } } } });
        let failed = |info: &str, said: &str| {
            serde_json::json!({ "type": "event_msg", "payload": { "type": "task_complete", "turn_id": "t1", "last_agent_message": null, "error": { "message": said, "codex_error_info": info } } }).to_string()
        };
        append(
            &path,
            &[user.to_string(), limits.to_string(), failed("usage_limit_exceeded", "You've hit your usage limit.")],
        );
        let (mut tail, mut p) = (Tail::default(), Progress::default());
        let f = seen(&path, &mut tail, &mut p, "codex", &id, false).failed.unwrap();
        assert_eq!(
            (f.line, f.reason.as_str(), f.retry_at),
            (Some(3), "usage_limit_exceeded: You've hit your usage limit.", Some(1_792_745_400_000))
        );
        // A server at capacity says nothing of when.
        append(&path, &[failed("server_overloaded", "Selected model is at capacity. Please try a different model.")]);
        let f = seen(&path, &mut tail, &mut p, "codex", &id, false).failed.unwrap();
        assert_eq!((f.line, f.retry_at), (Some(4), None));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_codex_bubbles_hidden_id_is_shown_then_seen_when_its_model_goes_on() {
        let d = dir("codex-bubble");
        let path = d.join("rollout-bubble.jsonl");
        let id = ulid::Ulid::generate().to_string();
        let message: crate::proto::Message = serde_json::from_value(serde_json::json!({
            "id": id, "from": "bob/web", "to": "alex/api", "body": "hello", "wake": true, "sent_at": 0
        }))
        .unwrap();
        let bubble = crate::render::codex_bubble(&[message]);
        assert!(!bubble.lines().find(|line| line.starts_with(crate::render::BUBBLE_HEAD)).unwrap().contains(&id));
        assert!(bubble.contains(&format!("[reason-network-message {id}]: #")));
        append(
            &path,
            &[serde_json::json!({ "type": "response_item", "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": bubble }] } }).to_string()],
        );
        let (mut tail, mut progress) = (Tail::default(), Progress::default());
        assert!(look(&path, &mut tail, "codex", &id, false, &mut progress).sighting.is_none());
        assert_eq!(progress.shown.as_ref().and_then(|shown| shown.line), Some(1));
        append(
            &path,
            &[serde_json::json!({ "type": "response_item", "payload": { "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "OK" }] } }).to_string()],
        );
        let sighting = look(&path, &mut tail, "codex", &id, false, &mut progress).sighting.unwrap();
        assert_eq!(sighting.line, Some(1));
        assert!(progress.shown.is_none());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_codex_message_counts_once_its_model_went_on_and_not_in_a_turn_aborted_before() {
        let d = dir("codex-turns");
        let path = d.join("rollout-2026-10-23T14-12-08-exec.jsonl");
        let id = ulid::Ulid::generate().to_string();
        // As `codex exec` writes a turn queued behind its own: the message, then aborted when it exits.
        let message = serde_json::json!({ "type": "response_item", "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": format!("<reason-message from=\"bob/web\" id=\"{id}\">") }] } });
        append(
            &path,
            &[
                r#"{"type":"session_meta","payload":{"id":"exec","source":"exec","originator":"codex_exec"}}"#.into(),
                r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[]}}"#.into(),
                r#"{"type":"event_msg","payload":{"type":"task_started","turn_trigger":"queue"}}"#.into(),
                message.to_string(),
                r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":[]}}"#.into(),
                r#"{"type":"event_msg","payload":{"type":"turn_aborted","reason":"interrupted"}}"#.into(),
            ],
        );
        let (mut tail, mut p) = (Tail::default(), Progress::default());
        let first = seen(&path, &mut tail, &mut p, "codex", &id, false);
        // The model's answer before it doesn't count; nothing after it is the model's, nor did its turn fail.
        assert_eq!((first.sighting, first.failed), (None, None));
        assert_eq!(p.shown.as_ref().and_then(|s| s.line), Some(4));
        // A thread that goes on (a TUI's next turn has it in its history) shows it then, from where it was.
        append(&path, &[r#"{"type":"token_usage_record","payload":{}}"#.to_string()]);
        let s = seen(&path, &mut tail, &mut p, "codex", &id, false).sighting.unwrap();
        assert_eq!((s.line, p.shown), (Some(4), None));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn codex_exec_runs_a_thread_while_a_turn_it_started_is_under_way_whoever_started_the_thread() {
        let d = dir("codex-runs");
        let started = |trigger: &str, turn: &str| {
            serde_json::json!({ "type": "event_msg", "payload": { "type": "task_started", "turn_id": turn, "turn_attribution": { "turn_id": turn, "turn_trigger": trigger } } }).to_string()
        };
        let ended = |kind: &str, turn: &str| {
            serde_json::json!({ "type": "event_msg", "payload": { "type": kind, "turn_id": turn } }).to_string()
        };
        // A TUI's thread, then `codex exec resume` of it: exec's while its turn is under way, a queued turn behind it
        // too; not once it ended.
        let tui = d.join("rollout-tui.jsonl");
        append(
            &tui,
            &[
                r#"{"type":"session_meta","payload":{"source":"cli","originator":"codex-tui"}}"#.into(),
                started("user", "t1"),
                ended("task_complete", "t1"),
            ],
        );
        let mut run = Run::default();
        assert!(!run.exec(&tui));
        append(&tui, &[started("exec", "t2")]);
        assert!(run.exec(&tui), "exec resumed it");
        append(&tui, &[started("queue", "t3")]);
        assert!(run.exec(&tui), "a queued turn doesn't change who runs it");
        append(&tui, &[ended("task_complete", "t2")]);
        assert!(!run.exec(&tui), "its turn over, exec is gone");
        // An exec's thread, then a TUI resuming it: no longer exec's once exec's turn ended (aborted too), before the
        // TUI's first turn as after.
        let exec = d.join("rollout-exec.jsonl");
        append(
            &exec,
            &[
                r#"{"type":"session_meta","payload":{"source":"exec","originator":"codex_exec"}}"#.into(),
                started("exec", "e1"),
            ],
        );
        let mut run = Run::default();
        assert!(run.exec(&exec));
        append(&exec, &[ended("turn_aborted", "e1")]);
        assert!(!run.exec(&exec));
        append(&exec, &[started("user", "e2")]);
        assert!(!run.exec(&exec));
        // Read from scratch, the same.
        assert!(!Run::default().exec(&exec));
        // A session started for a message, its turn run through the app-server: the same while under way.
        let started_here = d.join("rollout-started.jsonl");
        append(
            &started_here,
            &[
                r#"{"type":"session_meta","payload":{"source":"vscode","originator":"reason_network"}}"#.into(),
                started(crate::hosts::codex::app_server::TRIGGER, "s1"),
            ],
        );
        let mut run = Run::default();
        assert!(run.exec(&started_here));
        append(&started_here, &[ended("task_complete", "s1")]);
        assert!(!run.exec(&started_here));
        // A long exec turn: more than the last bytes a reader takes the first time came after its start. Read anew
        // (a restart), it is still exec's while under way.
        let long = d.join("rollout-long.jsonl");
        let output = serde_json::json!({ "type": "response_item", "payload": { "type": "function_call_output", "output": "x".repeat(64 << 10) } }).to_string();
        append(&long, &[started("exec", "l1")]);
        append(&long, &vec![output; (3 << 20) / (64 << 10)]);
        assert!(std::fs::metadata(&long).unwrap().len() > 2 << 20);
        assert!(Run::default().exec(&long), "its start long before the last bytes");
        append(&long, &[ended("task_complete", "l1")]);
        assert!(!Run::default().exec(&long));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn claudes_record_that_it_holds_a_message_names_it_but_isnt_the_model_seeing_it() {
        let d = dir("held");
        let path = d.join("s4.jsonl");
        let id = ulid::Ulid::generate().to_string();
        let said = format!(
            "Held peer message \u{2014} from an unidentified session; preview: \u{ab}Peerly message {id} from bob's agent.\u{bb} \u{2026} The sender did not attest its permission mode and this session bypasses prompts."
        );
        append(
            &path,
            &[serde_json::json!({ "type": "system", "subtype": "informational", "content": said }).to_string()],
        );
        let look = look(&path, &mut Tail::default(), agent::CLAUDE_CODE, &id, false, &mut Progress::default());
        assert!(look.sighting.is_none() && look.whole && look.to_end, "{look:?}");
        let (record, held) = look.held.unwrap();
        assert_eq!(record.line, Some(1));
        assert!(held.ends_with("bypasses prompts."), "{held}");
        // Once approved, its peer record is the sighting (its model went on from it); the hold was before it.
        append(&path, &[claude_peer(&id, false), claude_answer()]);
        let look = look_again(&path, &id);
        assert_eq!(look.sighting.map(|s| s.line), Some(Some(2)));
        assert!(look.held.is_some());
        let _ = std::fs::remove_dir_all(&d);
    }

    fn look_again(path: &Path, id: &str) -> Look {
        look(path, &mut Tail::default(), agent::CLAUDE_CODE, id, false, &mut Progress::default())
    }

    #[test]
    fn a_file_that_wasnt_there_is_looked_for_again_at_once_only_when_asked_to() {
        let key = format!("test:{}", ulid::Ulid::generate());
        let path = PathBuf::from("/sessions/s1.jsonl");
        assert_eq!(cached(&key, false, || None), None);
        assert_eq!(cached(&key, false, || Some(path.clone())), None, "missing a moment ago: not looked for");
        assert_eq!(cached(&key, true, || Some(path.clone())), Some(path.clone()), "asked: looked for");
        assert_eq!(cached(&key, false, || Some(path.clone())), Some(path), "found: no longer missing");
    }

    #[test]
    fn a_codex_threads_file_is_found_by_its_id_newest_day_first() {
        let d = dir("codex");
        let (thread, other) = ("01a1647f-19c9-7540-b5ec-07ea4a371f9e", "01a1647f-0000-7540-b5ec-07ea4a371f9e");
        for day in ["2026/10/22", "2026/10/23", "2025/12/31"] {
            std::fs::create_dir_all(d.join(day)).unwrap();
        }
        let file = d.join("2026/10/22").join(format!("rollout-2026-10-22T14-30-07-{thread}.jsonl"));
        std::fs::write(&file, "").unwrap();
        std::fs::write(d.join("2026/10/23").join(format!("rollout-2026-10-23T09-00-00-{other}.jsonl")), "").unwrap();
        assert_eq!(codex_session_file(&d, thread), Some(file));
        assert_eq!(codex_session_file(&d, "01a1647f-ffff-7540-b5ec-07ea4a371f9e"), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_person_turn_is_one_they_took_themself_not_a_message_a_hook_or_an_automatic_run() {
        let d = dir("person");
        let id = ulid::Ulid::generate().to_string();
        let claude = d.join("claude.jsonl");
        let user = |origin: Option<&str>, text: &str| {
            let mut v = serde_json::json!({ "type": "user", "message": { "role": "user", "content": text } });
            if let Some(kind) = origin {
                v["origin"] = serde_json::json!({ "kind": kind });
            }
            v.to_string()
        };
        let not_theirs = [
            claude_peer(&id, false),
            claude_peer(&id, true),
            claude_tool_result(&id),
            user(Some("task-notification"), "<task-notification>human</task-notification>"),
            // `claude -p`, as a session started or resumed for a message runs: no origin.
            user(None, "the original question, from a human"),
            serde_json::json!({ "type": "attachment", "attachment": { "type": "hook_additional_context", "content": "human" } }).to_string(),
            claude_answer(),
            claude_turn_end(),
        ];
        append(&claude, &not_theirs);
        let mut tail = Tail::at_line(0);
        assert_eq!(person_turn(&claude, &mut tail, agent::CLAUDE_CODE), None);
        append(&claude, &[claude_human("看过了，按第一种来")]);
        let turn = person_turn(&claude, &mut tail, agent::CLAUDE_CODE).expect("typed by its person");
        assert_eq!(turn.line, Some(not_theirs.len() as u64 + 1));
        assert!(turn.evidence().contains("origin.kind = human"), "{}", turn.evidence());
        assert_eq!(person_turn(&claude, &mut tail, agent::CLAUDE_CODE), None, "read on from there");

        let codex = d.join("codex.jsonl");
        let started = |trigger: &str| {
            serde_json::json!({ "type": "event_msg", "payload": { "type": "task_started", "turn_id": "t", "turn_attribution": { "turn_id": "t", "turn_trigger": trigger } } }).to_string()
        };
        let mut tail = Tail::at_line(0);
        let others = [
            "queue",
            "guardian_review",
            "automation_heartbeat_scheduled",
            "exec",
            crate::hosts::codex::app_server::TRIGGER,
        ];
        for trigger in others {
            append(&codex, &[started(trigger)]);
            assert_eq!(person_turn(&codex, &mut tail, "codex"), None, "{trigger}: not its person");
        }
        for trigger in ["composer", "remote_ios", "send_user_message_async_question"] {
            append(&codex, &[started(trigger)]);
            assert!(person_turn(&codex, &mut tail, "codex").is_some(), "{trigger}: its person");
        }
        let agy = d.join("agy.jsonl");
        let mut agy_tail = Tail::at_line(0);
        let mid = ulid::Ulid::generate().to_string();
        append(
            &agy,
            &[
                serde_json::json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>\nhi\n</USER_REQUEST>"}).to_string(),
                serde_json::json!({"step_index":1,"source":"SYSTEM_SDK","type":"SYSTEM_MESSAGE","content":format!("mail {mid}")}).to_string(),
                serde_json::json!({"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","content":"replied"}).to_string(),
            ],
        );
        let mut agy_look_tail = Tail::default();
        let l = look(&agy, &mut agy_look_tail, agent::AGY, &mid, false, &mut Progress::default());
        assert_eq!(l.sighting.as_ref().and_then(|s| s.line), Some(2));
        assert!(person_turn(&agy, &mut agy_tail, agent::AGY).is_some());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn agy_ignores_rn_receipt_error_after_shown_mail_but_flags_real_errors() {
        let d = dir("agy-receipt");
        let agy = d.join("agy.jsonl");
        let mid = ulid::Ulid::generate().to_string();
        append(
            &agy,
            &[
                serde_json::json!({
                    "step_index": 0,
                    "source": "SYSTEM_SDK",
                    "type": "SYSTEM_MESSAGE",
                    "content": format!("mail {mid}")
                })
                .to_string(),
                serde_json::json!({
                    "step_index": 1,
                    "source": "SYSTEM_SDK",
                    "type": "ERROR_MESSAGE",
                    "error": "✅ 已发出：bob/web"
                })
                .to_string(),
                serde_json::json!({
                    "step_index": 2,
                    "source": "SYSTEM_SDK",
                    "type": "ERROR_MESSAGE",
                    "content": "Reason Network：未找到接收者"
                })
                .to_string(),
            ],
        );
        let mut tail = Tail::default();
        let mut progress = Progress::default();
        let l = look(&agy, &mut tail, agent::AGY, &mid, false, &mut progress);
        assert!(l.failed.is_none(), "{:?}", l.failed);
        assert!(l.sighting.is_none());

        append(
            &agy,
            &[serde_json::json!({
                "step_index": 3,
                "source": "SYSTEM_SDK",
                "type": "ERROR_MESSAGE",
                "error": "quota exceeded"
            })
            .to_string()],
        );
        let l = look(&agy, &mut tail, agent::AGY, &mid, false, &mut progress);
        assert!(l.failed.as_ref().is_some_and(|f| f.reason == "quota exceeded"), "{:?}", l.failed);
        let _ = std::fs::remove_dir_all(&d);
    }
}
