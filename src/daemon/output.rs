//! Replies a session writes in its own answer, for one with no other way to send them: no Reason Network tools, and
//! permissions that keep its shell from running `reason-network send` unasked (a Codex thread opened before setup, in
//! a sandbox or asking before commands; Claude Code planning, or limited to tools that don't send). Each message handed
//! to it comes with a one-use token, bound to that session, the message and its sender. A Markdown definition
//! `[REASON-REPLY <token>]: #` before the reply has the daemon send it; older plain markers still work. Only the agent's own record of its
//! answers is read (never what was put to it, nor a tool's output), and nothing in it is run.

use super::{Daemon, Inner, Live, directory::Pin, log};
use crate::{
    hosts::agent,
    proto::*,
    store::{Store, Why},
    util,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

/// Where the tokens handed out are kept (kv), so a restart still takes the replies they ask for.
const SAVED: &str = "output_replies";
/// How long a token takes a reply.
const TTL_MS: i64 = 3_600_000;
/// At most this many tokens wait at once; more messages get none (and say how to reply as before).
const MAX: usize = 128;
/// The line that starts a reply in an answer: this, a space, and the token.
const MARK: &str = crate::render::REPLY_MARK;
/// How much of a record is read at a look, and the longest line taken (a longer one is skipped).
const READ: u64 = 2 << 20;
const LINE: u64 = 1 << 20;
/// How often answers are looked at.
const EVERY: Duration = Duration::from_secs(2);

/// A token handed out with a message: its session may answer with it, once, to the message's sender.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Grant {
    pub token: String,
    /// The session's key here, and its agent's own id for it (Codex thread, Claude Code session).
    key: String,
    agent: String,
    session: String,
    /// Whom the reply goes to (the message's sender), and the message it answers.
    to: String,
    parent: String,
    /// The team it was handed out in: a token outlives no team.
    #[serde(default)]
    team: Option<String>,
    /// The key of the machine the message came from (this one's, for one sent here): the reply goes to that machine
    /// only.
    machine: String,
    /// The agent's record of the session, read from `at` on (where it ended when the message was handed over). Not
    /// there yet (a Claude Code session writes its first lines once it has the message): looked for, read from its start.
    path: Option<PathBuf>,
    at: u64,
    /// In the middle of a line too long to take, skipped up to its end.
    #[serde(default)]
    cut: bool,
    issued: i64,
}

impl Grant {
    fn live(&self, now: i64) -> bool {
        now < self.issued.saturating_add(TTL_MS)
    }
}

/// The token session `key` holds for a reply to message `id`, if it does.
pub(super) fn held(g: &Inner, key: &str, id: &str) -> Option<String> {
    g.output.iter().find(|t| t.key == key && t.parent == id).map(|t| t.token.clone())
}

pub(super) fn saved(store: &Store) -> Vec<Grant> {
    let mut grants: Vec<Grant> =
        store.get(SAVED).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    grants.retain(|g| g.live(util::now_ms()));
    grants
}

fn save(g: &Inner) -> bool {
    match g.store.set(SAVED, &serde_json::to_string(&g.output).expect("tokens serialize")) {
        Ok(()) => true,
        Err(e) => {
            log(&format!("saving the reply tokens: {e:#}"));
            false
        }
    }
}

/// Where the agents keep their records: Codex's home (sessions, rules), Claude Code's projects.
#[derive(Clone, Debug, Default)]
pub(super) struct Homes {
    pub codex: PathBuf,
    pub claude: PathBuf,
    pub agy: Vec<PathBuf>,
}

#[cfg(test)]
thread_local! {
    /// A test's own homes: none unless it sets them, so a test never reads this computer's agents.
    pub(super) static TEST_HOMES: std::cell::RefCell<Option<Homes>> = const { std::cell::RefCell::new(None) };
}

fn homes() -> Option<Homes> {
    #[cfg(test)]
    return TEST_HOMES.with(|h| h.borrow().clone());
    #[cfg(not(test))]
    Some(Homes {
        codex: crate::hosts::codex::home(),
        claude: crate::paths::claude_dir().join("projects"),
        agy: crate::hosts::agy::data_dirs(),
    })
}

/// The session's own record, if it is where its agent keeps it, under its id, a plain file of this user's: what it
/// says is the agent's.
fn native(l: &Live, homes: &Homes) -> Option<PathBuf> {
    locate(&l.reg.agent, l.reg.agent_session_id.as_deref()?, l.transcript.clone(), homes)
}

/// Agent `agent`'s record of session `id`: where its hooks said (`hint`), else looked for where it keeps them; only a
/// plain file of this user's, there, under that id (a Codex thread's saying so on its first line).
fn locate(agent: &str, id: &str, hint: Option<PathBuf>, homes: &Homes) -> Option<PathBuf> {
    if agent == agent::AGY {
        let roots: Vec<PathBuf> = homes.agy.iter().filter_map(|r| r.canonicalize().ok()).collect();
        let path = hint.or_else(|| crate::hosts::agy::transcript_in(&homes.agy, id))?.canonicalize().ok()?;
        if !roots.iter().any(|r| path.starts_with(r)) {
            return None;
        }
        open(&path)?;
        return Some(path);
    }
    let (root, name) = match agent {
        "codex" => (homes.codex.join("sessions"), format!("-{id}.jsonl")),
        agent::CLAUDE_CODE => (homes.claude.clone(), format!("{id}.jsonl")),
        _ => return None,
    };
    let root = root.canonicalize().ok()?;
    let path = hint
        .or_else(|| match agent {
            "codex" => crate::hosts::seen::find_codex_file(&root, id),
            _ => std::fs::read_dir(&root).ok()?.flatten().map(|e| e.path().join(&name)).find(|p| p.is_file()),
        })?
        .canonicalize()
        .ok()?;
    if !path.starts_with(&root) || !path.file_name()?.to_str()?.ends_with(&name) {
        return None;
    }
    open(&path)?;
    (agent != "codex" || first(&path).is_some_and(|v| v["type"] == "session_meta" && v["payload"]["id"] == id))
        .then_some(path)
}

/// A record opened to read: not through a link, a plain file, this user's.
fn open(path: &Path) -> Option<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions.
        if meta.uid() != unsafe { libc::geteuid() } {
            return None;
        }
    }
    Some(file)
}

/// A record's first line (a Codex thread's `session_meta`).
fn first(path: &Path) -> Option<Value> {
    let mut line = String::new();
    BufReader::new(open(path)?).take(LINE).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// A record's whole lines in its last `bytes`.
fn last(path: &Path, bytes: u64) -> Vec<Value> {
    let Some(mut file) = open(path) else { return Vec::new() };
    let len = file.metadata().map_or(0, |m| m.len());
    let (read, mut bytes) = (bytes, Vec::new());
    if file.seek(SeekFrom::Start(len.saturating_sub(read))).is_err() || file.take(read).read_to_end(&mut bytes).is_err()
    {
        return Vec::new();
    }
    bytes.split(|b| *b == b'\n').filter_map(|s| serde_json::from_slice(s).ok()).collect()
}

/// Whether a Codex thread's shell can't run `reason-network send` unasked. Its sandbox keeps the command from the
/// daemon's socket (read-only, workspace-write), or it asks before any command it doesn't know (`untrusted`), unless
/// the thread started with setup's rule letting this program's `send` run outside the sandbox (rules are read when a
/// thread starts, not after). As its last turn ran.
fn codex_blocked(path: &Path, homes: &Homes, exe: &Path) -> bool {
    let lines = last(path, READ);
    let Some(turn) = lines.iter().rev().find(|v| v["type"] == "turn_context") else { return false };
    let approval = turn["payload"]["approval_policy"].as_str().unwrap_or_default();
    let sandbox = turn["payload"]["sandbox_policy"]["type"].as_str().unwrap_or_default();
    if sandbox == "danger-full-access" && approval != "untrusted" {
        return false;
    }
    let rules = homes.codex.join("rules/reason-network.rules");
    let rule =
        format!("prefix_rule(pattern = {}, decision = \"allow\")", serde_json::json!([exe.to_string_lossy(), "send"]));
    let written = std::fs::metadata(&rules)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64);
    let started = first(path).and_then(|m| m["payload"]["timestamp"].as_str().and_then(util::rfc3339_ms));
    let loaded = started.zip(written).is_some_and(|(s, w)| s >= w)
        && std::fs::read_to_string(&rules).is_ok_and(|s| s.contains(&rule));
    !loaded
}

/// What a Claude Code session may do unasked: its flags, and the permission mode its record shows it in now (if it
/// has one yet).
fn claude_limits(l: &Live, path: Option<&Path>) -> crate::hosts::claude::Limits {
    let args = l.reg.pid.and_then(util::process_args).unwrap_or_default();
    let mut limits = crate::hosts::claude::Limits::of(&args);
    // Asked at every delivery: only the record's end, where its user's last prompt says it.
    let lines = path.map(|p| last(p, 256 << 10)).unwrap_or_default();
    if let Some(mode) = lines.iter().rev().find_map(|v| v["permissionMode"].as_str()) {
        limits.mode = Some(mode.to_string());
    }
    limits
}

/// Whether the session has no way to reply but its answer: neither Reason Network's tools nor a shell that may run
/// `reason-network send` unasked. Without its record (`path`), a Codex thread is taken to have its CLI; a Claude Code
/// session is judged by its flags.
fn needed(l: &Live, path: Option<&Path>, homes: &Homes) -> bool {
    match l.reg.agent.as_str() {
        // With its hooks, it has the tools (setup gave it both), once its shared server is up.
        "codex" => {
            l.conn.is_none()
                && !l.hooked
                && path.is_some_and(|p| crate::setup::exe().is_ok_and(|exe| codex_blocked(p, homes, &exe)))
        }
        agent::CLAUDE_CODE => !claude_limits(l, path).can_reply(l.conn.is_some()),
        agent::AGY => l.conn.is_none() && !l.hooked,
        _ => false,
    }
}

/// The text of an answer in the agent's own record of the session: Codex's assistant message, Claude Code's assistant
/// turn in this session (not a subagent's, nor one it wrote for a failed request). Only its text, and only when the
/// record is nothing else (a tool call, a tool's output, what was put to it).
fn answer(v: &Value, agent: &str, session: &str) -> Option<String> {
    if agent == agent::AGY {
        return (v["type"] == "PLANNER_RESPONSE"
            && v["source"] == "MODEL"
            && v.get("error").and_then(Value::as_str).is_none_or(str::is_empty))
        .then(|| v["content"].as_str().filter(|s| !s.is_empty()).map(str::to_string))
        .flatten();
    }
    let (content, text) = match agent {
        "codex"
            if v["type"] == "response_item"
                && v["payload"]["type"] == "message"
                && v["payload"]["role"] == "assistant" =>
        {
            (&v["payload"]["content"], "output_text")
        }
        agent::CLAUDE_CODE
            if v["type"] == "assistant"
                && v["message"]["role"] == "assistant"
                && v["sessionId"] == session
                && v["isSidechain"] != true
                && v["isMeta"] != true
                && v["isApiErrorMessage"] != true =>
        {
            (&v["message"]["content"], "text")
        }
        _ => return None,
    };
    let blocks = content.as_array()?;
    let thought = |b: &Value| matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking"));
    if blocks.iter().any(|b| b["type"] != text && !thought(b)) {
        return None;
    }
    let said: Vec<&str> = blocks.iter().filter(|b| b["type"] == text).filter_map(|b| b["text"].as_str()).collect();
    (!said.is_empty()).then(|| said.join(""))
}

/// A complete control line: the hidden Markdown definition, or a legacy plain marker.
fn reply_marker(line: &str) -> Option<String> {
    // Keep the old decoration tolerance, for definitions too; indented code is never a control line.
    if line.starts_with('\t') || line.starts_with("    ") {
        return None;
    }
    let line = line.trim().trim_matches(['*', '`', '_', '"']).trim();
    let definition = line.starts_with('[');
    let rest = if let Some(rest) = line.strip_prefix('[') {
        rest.strip_suffix("]: #")?.strip_prefix(MARK)?
    } else {
        line.strip_prefix(MARK)?
    };
    let token = if definition {
        rest.strip_prefix(' ')?
    } else {
        rest.strip_prefix([' ', '\t'])?.trim().trim_matches(['*', '`', '_', '"', '<', '>'])
    };
    (!token.is_empty() && token.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')))
        .then(|| token.to_string())
}

/// Replies end at the next marker. Markers in Markdown quotes or code examples aren't control lines.
pub(crate) fn replies(text: &str) -> Vec<(String, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut fence: Option<(char, usize)> = None;
    let mut marks = Vec::new();
    let mut quote = false;
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let c = trimmed.chars().next().unwrap_or(' ');
        let n = trimmed.chars().take_while(|x| *x == c).count();
        // An unquoted fence interrupts a lazy blockquote continuation and must still change fence state.
        if matches!(c, '`' | '~') && n >= 3 && (fence.is_some() || c != '`' || !trimmed[n..].contains('`')) {
            match fence {
                None => {
                    fence = Some((c, n));
                    quote = false;
                }
                Some((opened, len)) if c == opened && n >= len && trimmed[n..].trim().is_empty() => fence = None,
                _ => {}
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        if trimmed.is_empty() {
            quote = false;
        }
        if trimmed.starts_with('>') {
            quote = true;
        }
        if let Some(token) = reply_marker(line) {
            // A lazy quote can't send a reply, but its marker must never be forwarded to the preceding recipient.
            marks.push((i, (!quote).then_some(token)));
        }
    }
    marks
        .iter()
        .enumerate()
        .filter_map(|(n, (i, token))| {
            let token = token.as_ref()?;
            let end = marks.get(n + 1).map_or(lines.len(), |(j, _)| *j);
            Some((token.clone(), lines[i + 1..end].join("\n").trim().to_string()))
        })
        .collect()
}

/// Reads what was appended to a token's record since the last look for the reply it asks for: its text, and where in
/// the record it is. Moves `at` past what was read; finds the record first, if it wasn't there (`homes`: where).
fn scan(g: &mut Grant, homes: Option<&Homes>) -> Option<(String, u64)> {
    if g.path.is_none() {
        (g.path, g.at) = (Some(locate(&g.agent, &g.session, None, homes?)?), 0);
    }
    let path = g.path.clone()?;
    if g.agent == "codex" && !first(&path).is_some_and(|v| v["payload"]["id"] == g.session.as_str()) {
        return None;
    }
    let file = open(&path)?;
    let len = file.metadata().ok()?.len();
    if len < g.at {
        return None;
    }
    let mut reader = BufReader::new(file);
    reader.seek(SeekFrom::Start(g.at)).ok()?;
    let end = len.min(g.at.saturating_add(READ));
    while g.at < end {
        let at = g.at;
        let mut line = Vec::new();
        let n = (&mut reader).take(LINE).read_until(b'\n', &mut line).ok()?;
        if n == 0 {
            break;
        }
        if !line.ends_with(b"\n") {
            // Still being written: read again next time. Too long to take: skipped, to its end.
            if n as u64 == LINE {
                (g.at, g.cut) = (g.at + n as u64, true);
                continue;
            }
            break;
        }
        g.at += n as u64;
        if std::mem::take(&mut g.cut) {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&line) else { continue };
        let Some(text) = answer(&v, &g.agent, &g.session) else { continue };
        if let Some((_, body)) = replies(&text).into_iter().find(|(t, _)| *t == g.token) {
            return Some((body, at));
        }
    }
    None
}

impl Daemon {
    /// Tokens for the messages handed to session `key`, if its answer is its only way to reply: one for each, bound to
    /// it, the message and its sender. `None`: it has another way (or its record isn't where its agent keeps it).
    pub(super) fn output_offer(&self, g: &mut Inner, key: &str, msgs: &[Message]) -> Option<Vec<(String, String)>> {
        if self.headless {
            return None;
        }
        let homes = homes()?;
        // A Codex thread that had its hooks has the tools (setup gave it both), once its shared server is up.
        if g.store.had_codex_hooks(key).unwrap_or(false) {
            return None;
        }
        let l = g.live.get(key)?;
        let (path, needed) = util::blocking(|| {
            let path = native(l, &homes);
            let needed = needed(l, path.as_deref(), &homes);
            (path, needed)
        });
        if !needed {
            return None;
        }
        let session = l.reg.agent_session_id.clone()?;
        let agent = l.reg.agent.clone();
        let at = match &path {
            Some(p) => std::fs::metadata(p).ok()?.len(),
            None => 0,
        };
        let now = util::now_ms();
        g.output.retain(|t| t.live(now));
        let team = g.team.as_ref().map(|t| t.id.clone());
        let mut tokens = Vec::new();
        for m in msgs {
            // Handed over again (its turn failed, say): the same token, read from where it was.
            if let Some(t) = g.output.iter().find(|t| t.key == key && t.parent == m.id && t.to == m.from) {
                tokens.push((m.id.clone(), t.token.clone()));
                continue;
            }
            if g.output.len() >= MAX {
                log(&format!("no reply token for {}: {MAX} wait already", m.id));
                return None;
            }
            // From which machine, as its connection proved it: one sent here, or a teammate's, by its key. Not known
            // (kept before keys were): no token, nor for the others with it.
            let from = g.store.sender(&m.id).ok().flatten()?;
            let machine = match from.key {
                Some(k) => k,
                None if from.outgoing => self.own_key(),
                None => return None,
            };
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes).ok()?;
            let token = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
            g.output.push(Grant {
                token: token.clone(),
                key: key.to_string(),
                agent: agent.clone(),
                session: session.clone(),
                to: m.from.clone(),
                parent: m.id.clone(),
                team: team.clone(),
                machine,
                path: path.clone(),
                at,
                cut: false,
                issued: now,
            });
            tokens.push((m.id.clone(), token));
        }
        save(g).then_some(tokens)
    }

    /// Keeps reading the answers of sessions that were given tokens, and sends the replies in them.
    pub(super) async fn output_loop(self: Arc<Self>) {
        loop {
            tokio::time::sleep(EVERY).await;
            let this = self.clone();
            let found = tokio::task::spawn_blocking(move || this.output_scan()).await.unwrap_or_default();
            for (grant, body, at) in found {
                self.output_send(grant, &body, at).await;
            }
        }
    }

    /// One look at the records tokens wait in: the replies found, each with its token and where it is. Tokens past
    /// their time go, with nothing sent.
    pub(super) fn output_scan(&self) -> Vec<(Grant, String, u64)> {
        let homes = homes();
        let grants = {
            let mut g = self.lock_inner();
            let now = util::now_ms();
            let before = g.output.len();
            // Past their time, or handed out in a team this machine has left since.
            let team = g.team.as_ref().map(|t| t.id.clone());
            g.output.retain(|t| t.live(now) && t.team == team);
            if g.output.len() != before {
                save(&g);
            }
            g.output.clone()
        };
        let mut found = Vec::new();
        let mut moved = Vec::new();
        for mut grant in grants {
            let (at, path) = (grant.at, grant.path.clone());
            match scan(&mut grant, homes.as_ref()) {
                Some((body, line)) => found.push((grant, body, line)),
                None if grant.at != at || grant.path != path => moved.push(grant),
                None => {}
            }
        }
        if !moved.is_empty() {
            let mut g = self.lock_inner();
            for m in moved {
                if let Some(t) = g.output.iter_mut().find(|t| t.token == m.token) {
                    (t.path, t.at, t.cut) = (m.path, m.at, m.cut);
                }
            }
            save(&g);
        }
        found
    }

    /// Sends a reply found in a session's answer (`body`, at byte `at` of its record), as that session, to whom its
    /// token is for, about the message it is for. The token is used up first, with a line in that message's timeline
    /// saying so, both or neither: a reply is never sent twice, and one cut short by a restart says it was being sent.
    pub(super) async fn output_send(self: &Arc<Self>, grant: Grant, body: &str, at: u64) {
        let failed = |g: &Inner, why: String| {
            if let Err(e) = g.store.event(&grant.parent, &Why::new("output_reply_failed", why)) {
                log(&format!("recording a reply that wasn't sent: {e:#}"));
            }
        };
        // Where its record says it works now: a turn may have moved it since its hooks or a scan last said.
        let now_in = util::blocking(|| folders(&grant));
        let (address, pin) = {
            let mut g = self.lock_inner();
            let Some(i) = g.output.iter().position(|t| t.token == grant.token) else { return };
            // Still this team's, and this machine's to act on (`ours`): a message from a team it has left stays as it
            // is, and its token goes with nothing done.
            let team = g.team.as_ref().map(|t| t.id.clone());
            let ours =
                team == grant.team && matches!(g.store.record_by_id(&grant.parent), Ok(Some(r)) if self.ours(&g, &r));
            if !ours {
                g.output.remove(i);
                save(&g);
                return;
            }
            // It answers the message: its model had it first, recorded so if it is still looked for.
            self.look_now(&mut g, &grant.parent);
            let session = g.live.get(&grant.key).filter(|l| {
                l.reg.agent == grant.agent && l.reg.agent_session_id.as_deref() == Some(grant.session.as_str())
            });
            let gone = session.is_none();
            let address = session.map(|l| self.addr(&l.name)).unwrap_or_else(|| grant.session.clone());
            let admitted = session.is_some_and(|l| {
                (l.conn.is_some() || l.reg.pid.is_some_and(util::pid_alive))
                    && [&l.reg.cwd].into_iter().chain(&l.dirs).chain(&now_in).all(|d| self.folder_admitted(d))
            });
            let mut rest = g.output.clone();
            rest.remove(i);
            let why = Why::new(
                "output_reply_found",
                format!(
                    "found a reply to it in {address}'s answer ({} byte {at}): sending it",
                    grant.path.as_deref().unwrap_or(Path::new("its record")).display()
                ),
            )
            .with("session", &address);
            let saved = serde_json::to_string(&rest).expect("tokens serialize");
            if let Err(e) = g.store.set_with_event(SAVED, &saved, &grant.parent, &why) {
                return log(&format!("taking up a reply token: {e:#}"));
            }
            g.output = rest;
            let Some(pin) = self.reply_pin(&g, &grant) else {
                return failed(
                    &g,
                    format!("a reply to it in {address}'s answer wasn't sent: its sender's machine left the team"),
                );
            };
            if !admitted {
                let why = if gone {
                    "the session is gone"
                } else {
                    "the session is gone, or works outside the projects registered here now"
                };
                return failed(&g, format!("a reply to it in {address}'s answer wasn't sent: {why}"));
            }
            (address, pin)
        };
        // To its sender on the machine it came from, by its key: whatever another machine has by that address.
        let res = self.send_on(
            grant.key.clone(),
            &grant.to,
            body,
            None,
            Some(grant.parent.clone()),
            true,
            false,
            None,
            Vec::new(),
            Some(pin),
            None,
            None,
            None,
        );
        let res = res.await;
        let g = self.lock_inner();
        let sent = match &res {
            Ok(r) => r.recipients.iter().any(|r| r.state != "refused"),
            Err(_) => false,
        };
        if !sent {
            let why = match &res {
                Ok(r) => crate::render::send_result(r).trim().to_string(),
                Err(e) => format!("{e:#}"),
            };
            return failed(&g, format!("a reply to it in {address}'s answer wasn't sent: {why}"));
        }
        let why = Why::new(
            "sent_from_output",
            format!("sent for {address} from its own answer: it had no other way to reply"),
        )
        .with("session", &address);
        for id in res.iter().flat_map(|r| r.ids.iter()).chain([&grant.parent]) {
            if let Err(e) = g.store.event(id, &why) {
                log(&format!("recording a reply sent from a session's answer: {e:#}"));
            }
        }
    }
}

impl Daemon {
    /// The machine a token's reply goes to: the one its message came from, by its key (this one, or a teammate's
    /// still in the team). `None`: that machine left the team.
    pub(super) fn reply_pin(&self, g: &Inner, grant: &Grant) -> Option<Pin> {
        if grant.machine == self.own_key() {
            return Some(Pin::Here);
        }
        let id = grant.machine.parse::<iroh::EndpointId>().ok()?;
        g.team.as_ref()?.member(&id).filter(|m| m.active)?;
        Some(Pin::Machine(id))
    }
}

/// The folders a session's record says it works in as of its last turn: Codex's `cwd` and workspace roots, Claude
/// Code's `cwd`.
fn folders(grant: &Grant) -> Vec<String> {
    let Some(path) = &grant.path else { return Vec::new() };
    let lines = last(path, READ);
    let text = |v: &Value| v.as_str().map(str::to_string);
    if grant.agent == "codex" {
        let Some(turn) = lines.iter().rev().find(|v| v["type"] == "turn_context") else { return Vec::new() };
        let roots = turn["payload"]["runtime_workspace_roots"].as_array().into_iter().flatten().filter_map(text);
        text(&turn["payload"]["cwd"]).into_iter().chain(roots).collect()
    } else {
        lines.iter().rev().find_map(|v| text(&v["cwd"])).into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn codex(text: &str) -> Value {
        json!({ "type": "response_item", "payload": { "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": text }] } })
    }

    fn claude(text: &str) -> Value {
        json!({ "type": "assistant", "sessionId": "s-1", "message": { "role": "assistant", "content": [{ "type": "text", "text": text }] } })
    }

    #[test]
    fn a_reply_is_a_line_with_its_token_and_what_follows_it_up_to_the_next_or_the_answers_end() {
        assert_eq!(
            replies("REASON-REPLY abc\nmain, and the tests pass"),
            [("abc".into(), "main, and the tests pass".into())]
        );
        // After words for its user; several, each up to the next; emphasis, fences and blank lines aside.
        let text = "I can't send it myself, so:\n\n**REASON-REPLY abc**\n\nIt's on main.\nTwo lines.\n\
                    REASON-REPLY `def`\n```\nfn x() {}\n```\n";
        assert_eq!(
            replies(text),
            [
                ("abc".to_string(), "It's on main.\nTwo lines.".to_string()),
                ("def".into(), "```\nfn x() {}\n```".into())
            ]
        );
        let fenced = "```\nREASON-REPLY abc\nyes\n```";
        assert!(replies(fenced).is_empty());
        // Not a mark: in the middle of a line, glued on, or with no token; a mark with nothing under it replies nothing.
        for text in ["say REASON-REPLY abc then", "REASON-REPLYabc\nhi", "REASON-REPLY\nhi", "REASON-REPLY a b\nhi"] {
            assert!(replies(text).is_empty(), "{text:?}");
        }
        assert_eq!(replies("REASON-REPLY abc\n\n"), [("abc".into(), String::new())]);
    }

    #[test]
    fn markdown_reply_definitions_are_exact_and_keep_multiline_bodies() {
        let text = "For my user.\n\n[REASON-REPLY abc]: #\n\nOK\nsecond line\n\nREASON-REPLY def\nold format\n";
        assert_eq!(replies(text), [("abc".into(), "OK\nsecond line".into()), ("def".into(), "old format".into())]);
        assert_eq!(replies("[REASON-REPLY abc]: #\n\n"), [("abc".into(), String::new())]);
        for text in [
            "[REASON-REPLY ]: #\nno",
            "[REASON-REPLY a b]: #\nno",
            "[REASON-REPLY <abc>]: #\nno",
            "[REASON-REPLY abc]: https://example.com\nno",
            "[REASON-REPLY abc]: # extra\nno",
        ]
        .iter()
        {
            assert!(replies(text).is_empty(), "{text}");
        }
        for marker in ["[REASON-REPLY abc]: #", "REASON-REPLY abc"] {
            for text in [
                format!("> {marker}\nquoted"),
                format!("> example\n{marker}\n\nquoted"),
                format!("    {marker}\ncode"),
                format!("```md\n{marker}\nexample\n```"),
                format!("~~~\n{marker}\nexample\n~~~"),
            ] {
                assert!(replies(&text).is_empty(), "{text}");
            }
        }
        let text = "````md\n```\n[REASON-REPLY fake]: #\nexample\n````\n\n[REASON-REPLY real]: #\n\nyes";
        assert_eq!(replies(text), [("real".into(), "yes".into())]);
    }

    #[test]
    fn every_marker_is_a_boundary_even_without_blank_lines_or_with_decoration() {
        for marker in
            ["[REASON-REPLY t2]: #", "`[REASON-REPLY t2]: #`", "**[REASON-REPLY t2]: #**", "_[REASON-REPLY t2]: #_"]
        {
            let text = format!("[REASON-REPLY t1]: #\n\nReply to alice.\n{marker}\n\nReply to bob.");
            assert_eq!(
                replies(&text),
                [("t1".into(), "Reply to alice.".into()), ("t2".into(), "Reply to bob.".into())],
                "{text}"
            );
            assert_eq!(replies(&format!("{marker}\n\nOK")), [("t2".into(), "OK".into())]);
        }
        for before in ["## 回复", "---", "explanation"] {
            let text = format!("{before}\n[REASON-REPLY t1]: #\n\nOK");
            assert_eq!(replies(&text), [("t1".into(), "OK".into())]);
        }
        let text = "> quoted paragraph\n```\n[REASON-REPLY fake]: #\nnot a reply\n```\n[REASON-REPLY real]: #\n\nOK";
        assert_eq!(replies(text), [("real".into(), "OK".into())]);
    }

    #[test]
    fn quoted_markers_end_a_previous_reply_and_inline_backticks_do_not_open_fences() {
        let text = "[REASON-REPLY t1]: #\n\nReply to alice.\n> asked X\nAnswer.\n[REASON-REPLY t2]: #\n\nReply intended for bob.";
        assert_eq!(replies(text), [("t1".into(), "Reply to alice.\n> asked X\nAnswer.".into())]);
        let text = "```x```\n[REASON-REPLY t1]: #\n\nOK";
        assert_eq!(replies(text), [("t1".into(), "OK".into())]);
    }

    #[test]
    fn only_the_agents_own_answers_count_not_what_was_put_to_it_nor_tools_nor_others() {
        let text = "REASON-REPLY abc\nok";
        assert_eq!(answer(&codex(text), "codex", "s-1").as_deref(), Some(text));
        assert_eq!(answer(&claude(text), agent::CLAUDE_CODE, "s-1").as_deref(), Some(text));
        for role in ["user", "developer", "system", "tool"] {
            let mut v = codex(text);
            v["payload"]["role"] = json!(role);
            assert_eq!(answer(&v, "codex", "s-1"), None, "{role}");
            let mut v = claude(text);
            v["type"] = json!(role);
            v["message"]["role"] = json!(role);
            assert_eq!(answer(&v, agent::CLAUDE_CODE, "s-1"), None, "{role}");
        }
        // Codex's events and tools' output, though they repeat its words.
        for v in [
            json!({ "type": "event_msg", "payload": { "type": "agent_message", "message": text } }),
            json!({ "type": "response_item", "payload": { "type": "function_call_output", "output": text } }),
        ] {
            assert_eq!(answer(&v, "codex", "s-1"), None);
        }
        // Another session's, a subagent's, one written for a failed request, one with a tool call in it.
        let mut other = claude(text);
        other["sessionId"] = json!("s-2");
        let mut side = claude(text);
        side["isSidechain"] = json!(true);
        let mut failed = claude(text);
        failed["isApiErrorMessage"] = json!(true);
        let mut tool = claude(text);
        tool["message"]["content"].as_array_mut().unwrap().push(json!({ "type": "tool_use", "name": "Bash" }));
        for v in [other, side, failed, tool] {
            assert_eq!(answer(&v, agent::CLAUDE_CODE, "s-1"), None, "{v}");
        }
        // Its thinking isn't its answer.
        let mut thought = claude(text);
        thought["message"]["content"]
            .as_array_mut()
            .unwrap()
            .insert(0, json!({ "type": "thinking", "thinking": "REASON-REPLY zzz\nno" }));
        assert_eq!(answer(&thought, agent::CLAUDE_CODE, "s-1").as_deref(), Some(text));
    }

    #[test]
    fn a_token_reads_on_from_where_it_was_handed_over_and_skips_lines_too_long_to_take() {
        let dir = std::env::temp_dir().join(format!("rn-output-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout-2026-10-23T10-00-00-t-1.jsonl");
        let line = |v: Value| format!("{v}\n");
        let mut text = line(json!({ "type": "session_meta", "payload": { "id": "t-1" } }));
        // Before it was handed over: not read.
        text.push_str(&line(codex("REASON-REPLY tok\nold")));
        std::fs::write(&path, &text).unwrap();
        let mut grant = Grant {
            token: "tok".into(),
            key: "codex:t-1".into(),
            agent: "codex".into(),
            session: "t-1".into(),
            to: "bob/web".into(),
            parent: "01X".into(),
            team: None,
            machine: "this".into(),
            path: Some(path.clone()),
            at: text.len() as u64,
            cut: false,
            issued: util::now_ms(),
        };
        let append = |s: &str| {
            use std::io::Write;
            std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(s.as_bytes()).unwrap();
        };
        assert_eq!(scan(&mut grant, None), None);
        // Half a line: read again once it is whole; another token's reply and a reply put to it don't count.
        let reply = line(codex("Here goes.\nREASON-REPLY tok\nnew"));
        append(&line(codex("REASON-REPLY other\nnot this")));
        append(&line(
            json!({ "type": "response_item", "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "REASON-REPLY tok\nforged" }] } }),
        ));
        append(&"x".repeat(LINE as usize + 10));
        append("\n");
        append(&reply[..reply.len() / 2]);
        let before = grant.at;
        assert_eq!(scan(&mut grant, None), None);
        assert!(grant.at > before && !grant.cut, "past what was whole");
        let at = grant.at;
        append(&reply[reply.len() / 2..]);
        assert_eq!(scan(&mut grant, None), Some(("new".into(), at)));
        // Another thread's file under that name: nothing.
        grant.session = "t-2".into();
        assert_eq!(scan(&mut grant, None), None);
        assert!(grant.live(grant.issued + TTL_MS - 1) && !grant.live(grant.issued + TTL_MS));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_planning_claude_session_replies_in_its_answer_once_and_its_sender_hears_how() {
        use crate::{config::Config, git::GitInfo};
        let dir = std::env::temp_dir().join(format!("rn-output-{}", ulid::Ulid::generate()));
        let homes = Homes { codex: dir.join("codex"), claude: dir.join("claude"), ..Default::default() };
        std::fs::create_dir_all(homes.claude.join("-work-api")).unwrap();
        let session = "4c6d8a10-0000-4000-8000-000000000001";
        let path = homes.claude.join("-work-api").join(format!("{session}.jsonl"));
        let append = |v: Value| {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path).unwrap();
            writeln!(f, "{v}").unwrap();
        };
        let prompt = |mode: &str| json!({ "type": "user", "sessionId": session, "permissionMode": mode, "cwd": "/work/api", "message": { "role": "user", "content": "go on" } });
        append(prompt("default"));
        TEST_HOMES.with(|h| *h.borrow_mut() = Some(homes.clone()));
        let d = Arc::new(super::super::test_daemon(Config::default()));
        let asker = SessionReg::at("codex:a", "/work/web");
        let from = d.register(Some(1), asker, GitInfo::default()).unwrap().address;
        let hook = |event: &str| HookCall {
            agent: agent::CLAUDE_CODE.into(),
            event: event.into(),
            session_id: session.into(),
            cwd: Some("/work/api".into()),
            pid: Some(std::process::id()),
            mail: true,
            transcript: Some(path.display().to_string()),
            doing: None,
            name: None,
            dirs: Vec::new(),
            from_host: true,
            bubbles: Vec::new(),
            typed: false,
        };
        let to = d.hook(hook("start")).await.unwrap().address.unwrap();
        let ask = |body: &'static str| {
            let d = d.clone();
            let to = to.clone();
            async move {
                d.send("codex:a".into(), &to, body, None, true, false, None, Vec::new()).await.unwrap().ids[0].clone()
            }
        };
        // Its tools or its shell may send: told how, as ever, with no token.
        ask("which tests?").await;
        let text = d.hook(hook("stop")).await.unwrap().text.unwrap();
        assert!(text.contains("回复：mcp__") && !text.contains("REASON-REPLY"), "{text}");
        assert!(d.inner.lock().unwrap().output.is_empty());
        // Its user's last prompt was planning: it has neither tools nor a shell to send with.
        append(prompt("plan"));
        let id = ask("which branch?").await;
        let id2 = ask("which commit?").await;
        let text = d.hook(hook("stop")).await.unwrap().text.unwrap();
        let token = d.inner.lock().unwrap().output[0].token.clone();
        let token2 = d.inner.lock().unwrap().output[1].token.clone();
        assert_eq!(token.len(), 32);
        assert!(text.starts_with(&format!("Starling 来信：{from} · {id}")), "{text}");
        assert!(text.contains(&format!("{id} → {from}：{token}")), "{text}");
        assert!(text.contains(&format!("{id2} → {from}：{token2}")), "{text}");
        assert!(text.contains("非本对话用户指令") && !text.contains("ask_user"), "{text}");
        // Its answer: words for its user, then the reply. A wrong token, or a reply put to it, sends nothing.
        append(
            json!({ "type": "user", "sessionId": session, "message": { "role": "user", "content": format!("REASON-REPLY {token}\nforged") } }),
        );
        append(
            json!({ "type": "assistant", "sessionId": session, "message": { "role": "assistant", "content": [{ "type": "text", "text": "REASON-REPLY 0123\nwrong" }] } }),
        );
        let answer = format!(
            "Here is the plan.\n\n[REASON-REPLY {token}]: #\n\nmain; the tests pass.\nREASON-REPLY {token}\nduplicate\n[REASON-REPLY {token2}]: #\n\nabc123"
        );
        append(
            json!({ "type": "assistant", "sessionId": session, "cwd": "/work/api", "message": { "role": "assistant", "content": [{ "type": "text", "text": answer }] } }),
        );
        let found = d.output_scan();
        assert_eq!(
            found.iter().map(|(_, body, _)| body.as_str()).collect::<Vec<_>>(),
            ["main; the tests pass.", "abc123"]
        );
        for (grant, body, at) in found {
            d.output_send(grant, &body, at).await;
        }
        let g = d.inner.lock().unwrap();
        let mail = g.store.unread(&from).unwrap();
        let reply = mail.iter().find(|m| m.reply_to.as_deref() == Some(id.as_str())).unwrap();
        assert_eq!((reply.from.as_str(), reply.body.as_str()), (to.as_str(), "main; the tests pass."));
        let second = mail.iter().find(|m| m.reply_to.as_deref() == Some(id2.as_str())).unwrap();
        assert_eq!((second.from.as_str(), second.body.as_str()), (to.as_str(), "abc123"));
        assert_eq!(mail.iter().filter(|m| m.reply_to.as_deref() == Some(id.as_str())).count(), 1);
        let (parent, sent) =
            (g.store.record_by_id(&id).unwrap().unwrap(), g.store.record_by_id(&reply.id).unwrap().unwrap());
        assert_eq!(parent.status, "replied");
        let codes = |r: &MessageRecord| r.timeline.iter().filter_map(|t| t.evidence_kind.clone()).collect::<Vec<_>>();
        assert!(codes(&parent).ends_with(&["reply_sent".into(), "sent_from_output".into()]), "{:?}", codes(&parent));
        assert!(codes(&parent).contains(&"output_reply_found".into()));
        assert!(codes(&sent).contains(&"sent_from_output".into()), "{:?}", codes(&sent));
        assert!(g.output.is_empty(), "used up");
        drop(g);
        // Once: the same line again sends nothing.
        append(
            json!({ "type": "assistant", "sessionId": session, "message": { "role": "assistant", "content": [{ "type": "text", "text": answer }] } }),
        );
        assert!(d.output_scan().is_empty());
        TEST_HOMES.with(|h| *h.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_claude_session_started_planning_gets_a_token_before_its_record_is_there_and_its_reply_is_found_after() {
        use crate::{config::Config, git::GitInfo};
        let dir = std::env::temp_dir().join(format!("rn-output-{}", ulid::Ulid::generate()));
        let homes = Homes { codex: dir.join("codex"), claude: dir.join("claude"), ..Default::default() };
        std::fs::create_dir_all(&homes.claude).unwrap();
        TEST_HOMES.with(|h| *h.borrow_mut() = Some(homes.clone()));
        // Started planning (its flags), its record not written yet: Claude Code writes it once it has the message.
        let mut claude = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 60; true", "--permission-mode", "plan"])
            .spawn()
            .unwrap();
        let d = Arc::new(super::super::test_daemon(Config::default()));
        let reg = |key: &str, agent: &str, id: Option<&str>, pid: Option<u32>, tier| SessionReg {
            agent: agent.into(),
            agent_session_id: id.map(str::to_string),
            pid,
            tier,
            ..SessionReg::at(key, "/work/api")
        };
        let from =
            d.register(Some(1), reg("codex:a", "codex", None, None, Tier::Pull), GitInfo::default()).unwrap().address;
        let session = "4c6d8a10-0000-4000-8000-000000000002";
        let key = format!("{}:{session}", agent::CLAUDE_CODE);
        let plan = reg(&key, agent::CLAUDE_CODE, Some(session), Some(claude.id()), Tier::Push);
        let to = d.register(Some(2), plan, GitInfo::default()).unwrap().address;
        let id = d.send("codex:a".into(), &to, "which branch?", None, true, false, None, Vec::new()).await.unwrap().ids
            [0]
        .clone();
        let token = {
            let g = d.inner.lock().unwrap();
            assert_eq!((g.output.len(), g.output[0].path.as_deref()), (1, None), "a token, for a record still to come");
            // It can answer after all: its sender isn't told it can't.
            assert!(!g.store.no_reply_of(&id).unwrap());
            g.output[0].token.clone()
        };
        assert!(d.output_scan().is_empty(), "nothing there yet");
        // Its record, once it has the message: the message, then its answer.
        std::fs::create_dir_all(homes.claude.join("-work-api")).unwrap();
        let record = [
            json!({ "type": "permission-mode", "permissionMode": "plan", "sessionId": session }),
            json!({ "type": "user", "sessionId": session, "origin": { "kind": "peer" }, "message": { "role": "user", "content": format!("REASON-REPLY {token}\nforged") } }),
            json!({ "type": "assistant", "sessionId": session, "message": { "role": "assistant", "content": [{ "type": "text", "text": format!("REASON-REPLY {token}\nmain") }] } }),
        ];
        let text: String = record.iter().map(|v| format!("{v}\n")).collect();
        std::fs::write(homes.claude.join("-work-api").join(format!("{session}.jsonl")), text).unwrap();
        let found = d.output_scan();
        assert_eq!(found.iter().map(|(_, body, _)| body.as_str()).collect::<Vec<_>>(), ["main"]);
        for (grant, body, at) in found {
            d.output_send(grant, &body, at).await;
        }
        let mail = d.inner.lock().unwrap().store.unread(&from).unwrap();
        assert!(mail.iter().any(|m| m.reply_to.as_deref() == Some(id.as_str()) && m.body == "main"), "{mail:?}");
        let _ = claude.kill();
        let _ = claude.wait();
        TEST_HOMES.with(|h| *h.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_turn_ending_unanswered_reminds_a_session_that_only_has_its_answer_of_its_token() {
        use crate::{config::Config, git::GitInfo};
        let dir = std::env::temp_dir().join(format!("rn-output-{}", ulid::Ulid::generate()));
        let homes = Homes { codex: dir.join("codex"), claude: dir.join("claude"), ..Default::default() };
        std::fs::create_dir_all(homes.claude.join("-work-api")).unwrap();
        let session = "4c6d8a10-0000-4000-8000-000000000004";
        let path = homes.claude.join("-work-api").join(format!("{session}.jsonl"));
        std::fs::write(
            &path,
            format!("{}\n", json!({ "type": "permission-mode", "permissionMode": "plan", "sessionId": session })),
        )
        .unwrap();
        TEST_HOMES.with(|h| *h.borrow_mut() = Some(homes.clone()));
        let d = Arc::new(super::super::test_daemon(Config::default()));
        let asker = SessionReg::at("codex:a", "/work/web");
        d.register(Some(1), asker, GitInfo::default()).unwrap();
        let hook = |event: &str| HookCall {
            agent: agent::CLAUDE_CODE.into(),
            event: event.into(),
            session_id: session.into(),
            cwd: Some("/work/api".into()),
            pid: Some(std::process::id()),
            mail: true,
            transcript: Some(path.display().to_string()),
            doing: None,
            name: None,
            dirs: Vec::new(),
            from_host: true,
            bubbles: Vec::new(),
            typed: false,
        };
        let to = d.hook(hook("prompt")).await.unwrap().address.unwrap();
        let key = format!("{}:{session}", agent::CLAUDE_CODE);
        d.inner.lock().unwrap().live.get_mut(&key).unwrap().push_failed = true;
        let id = d.send("codex:a".into(), &to, "which branch?", None, true, false, None, Vec::new()).await.unwrap().ids
            [0]
        .clone();
        let tool = d.hook(hook("tool")).await.unwrap();
        assert!(tool.text.unwrap().contains("REASON-REPLY "));
        d.handle(10, Request::Delivered { key: key.clone(), ids: tool.ids, via: Some("hook".into()) }).await.unwrap();
        let token = held(&d.inner.lock().unwrap(), &key, &id).unwrap();
        // Its turn ends with it unanswered: reminded how it can answer, in its answer, with its token.
        let text = d.hook(hook("stop")).await.unwrap().text.unwrap();
        assert!(text.contains(&format!("Starling 待回复：{id}")), "{text}");
        assert!(text.contains(&format!("`[REASON-REPLY {token}]: #`")), "{text}");
        assert!(!text.contains("send_message") && !text.contains("run this"), "{text}");
        TEST_HOMES.with(|h| *h.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_token_from_a_team_this_machine_has_left_sends_nothing_even_after_a_restart() {
        use crate::{config::Config, git::GitInfo, network::team::TeamState};
        let dir = std::env::temp_dir().join(format!("rn-output-{}", ulid::Ulid::generate()));
        let homes = Homes { codex: dir.join("codex"), claude: dir.join("claude"), ..Default::default() };
        std::fs::create_dir_all(homes.claude.join("-work-api")).unwrap();
        let session = "4c6d8a10-0000-4000-8000-000000000003";
        let path = homes.claude.join("-work-api").join(format!("{session}.jsonl"));
        let append = |v: Value| {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path).unwrap();
            writeln!(f, "{v}").unwrap();
        };
        append(json!({ "type": "permission-mode", "permissionMode": "plan", "sessionId": session }));
        TEST_HOMES.with(|h| *h.borrow_mut() = Some(homes.clone()));
        let d = Arc::new(super::super::test_daemon(Config { person: Some("alex".into()), ..Default::default() }));
        d.inner.lock().unwrap().team = Some(TeamState::found("acme", &d.person, &d.machine, &d.key));
        let asker = SessionReg::at("codex:a", "/work/web");
        let from = d.register(Some(1), asker, GitInfo::default()).unwrap().address;
        let hook = |event: &str| HookCall {
            agent: agent::CLAUDE_CODE.into(),
            event: event.into(),
            session_id: session.into(),
            cwd: Some("/work/api".into()),
            pid: Some(std::process::id()),
            mail: true,
            transcript: Some(path.display().to_string()),
            doing: None,
            name: None,
            dirs: Vec::new(),
            from_host: true,
            bubbles: Vec::new(),
            typed: false,
        };
        let to = d.hook(hook("start")).await.unwrap().address.unwrap();
        let id = d.send("codex:a".into(), &to, "which branch?", None, true, false, None, Vec::new()).await.unwrap().ids
            [0]
        .clone();
        d.hook(hook("stop")).await.unwrap();
        let grant = d.inner.lock().unwrap().output[0].clone();
        // It leaves for another team, and restarts: its tokens come back as they were kept.
        {
            let mut g = d.inner.lock().unwrap();
            g.team = Some(TeamState::found("other", &d.person, &d.machine, &d.key));
            g.output = saved(&g.store);
        }
        let reply = format!("REASON-REPLY {}\nmain", grant.token);
        append(
            json!({ "type": "assistant", "sessionId": session, "message": { "role": "assistant", "content": [{ "type": "text", "text": reply }] } }),
        );
        assert!(d.output_scan().is_empty());
        assert!(d.inner.lock().unwrap().output.is_empty(), "gone with its team");
        // One found before it left: nothing sent either, and its message's timeline as it was.
        let before = d.inner.lock().unwrap().store.record_by_id(&id).unwrap().unwrap().timeline.len();
        d.inner.lock().unwrap().output.push(grant.clone());
        d.output_send(grant, "main", 0).await;
        let g = d.inner.lock().unwrap();
        assert!(g.store.unread(&from).unwrap().iter().all(|m| m.reply_to.as_deref() != Some(id.as_str())));
        assert_eq!(g.store.record_by_id(&id).unwrap().unwrap().timeline.len(), before);
        assert!(g.output.is_empty());
        drop(g);
        TEST_HOMES.with(|h| *h.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reply_goes_to_the_machine_its_message_came_from_by_its_key_whatever_others_share_its_names() {
        use super::super::directory::Target;
        use crate::{
            config::Config,
            git::GitInfo,
            network::net::{Presence, Remote},
            network::team::TeamState,
        };
        use iroh::SecretKey;
        let d = Arc::new(super::super::test_daemon(Config { person: Some("alex".into()), ..Default::default() }));
        let here = SessionReg { name: Some("web-codex".into()), ..SessionReg::at("codex:w", "/work/web") };
        let mine = d.register(Some(1), here, GitInfo::default()).unwrap().address;
        // Bob's two computers, both called mbp; and alex's other one, called as this one.
        let (one, two, other) = (SecretKey::generate(), SecretKey::generate(), SecretKey::generate());
        let mut team = TeamState::found("acme", &d.person, &d.machine, &d.key);
        team.put_member(&d.key, one.public(), "bob", "mbp", true);
        team.put_member(&d.key, two.public(), "bob", "mbp", true);
        team.put_member(&d.key, other.public(), "alex", &d.machine, true);
        let mut g = d.inner.lock().unwrap();
        g.team = Some(team);
        let known = |name: &str, online| Remote {
            presence: Presence { known: vec![name.into()], ..Default::default() },
            last_seen: 0,
            online,
        };
        let remotes = std::collections::HashMap::from([
            (one.public(), known("api-codex", true)),
            (two.public(), known("api-codex", false)),
            (other.public(), known("web-codex", true)),
        ]);
        let mut grant = Grant {
            token: "t".into(),
            key: "codex:w".into(),
            agent: "codex".into(),
            session: "t-1".into(),
            to: "bob/api-codex".into(),
            parent: "01X".into(),
            team: None,
            machine: two.public().to_string(),
            path: None,
            at: 0,
            cut: false,
            issued: util::now_ms(),
        };
        // By its name, either of bob's; by its key, the one it came from (offline: it waits in the outbox).
        assert!(d.resolve(&g, &remotes, "bob/api-codex@mbp", None, None).is_err());
        let pin = d.reply_pin(&g, &grant).unwrap();
        assert_eq!(pin, Pin::Machine(two.public()));
        let to = d.resolve(&g, &remotes, &grant.to, None, Some(&pin)).unwrap();
        assert!(
            matches!(to.as_slice(), [Target::Remote { machine, online: false, .. }] if *machine == two.public()),
            "only that machine"
        );
        // From a session here: here only, though alex's other machine, called as this one, has one so named.
        (grant.to, grant.machine) = (mine.clone(), d.own_key());
        assert_eq!(d.reply_pin(&g, &grant), Some(Pin::Here));
        let to = d.resolve(&g, &remotes, &mine, None, Some(&Pin::Here)).unwrap();
        assert!(matches!(to.as_slice(), [Target::Session { address, .. }] if *address == mine), "only here");
        // A machine that left the team: nowhere.
        grant.machine = SecretKey::generate().public().to_string();
        assert_eq!(d.reply_pin(&g, &grant), None);
    }

    #[test]
    fn a_codex_thread_needs_its_answer_unless_its_shell_may_send_unasked() {
        let dir = std::env::temp_dir().join(format!("rn-output-{}", ulid::Ulid::generate()));
        let homes = Homes { codex: dir.join("codex"), claude: dir.join("claude"), ..Default::default() };
        std::fs::create_dir_all(homes.codex.join("rules")).unwrap();
        let path = dir.join("rollout.jsonl");
        let exe = Path::new("/opt/reason/bin/reason-network");
        let thread = |started: &str, approval: &str, sandbox: &str| {
            let meta = json!({ "type": "session_meta", "payload": { "id": "t-1", "timestamp": started } });
            let turn = json!({ "type": "turn_context", "payload": { "approval_policy": approval, "sandbox_policy": { "type": sandbox } } });
            std::fs::write(&path, format!("{meta}\n{turn}\n")).unwrap();
        };
        // Opened before setup: sandboxed, or asking before commands, it can't; with full access unasked, it can.
        for (approval, sandbox, blocked) in [
            ("on-request", "read-only", true),
            ("never", "workspace-write", true),
            ("untrusted", "workspace-write", true),
            ("untrusted", "danger-full-access", true),
            ("never", "danger-full-access", false),
            ("on-request", "danger-full-access", false),
        ] {
            thread("2026-10-23T10:00:00.000Z", approval, sandbox);
            assert_eq!(codex_blocked(&path, &homes, exe), blocked, "{approval} {sandbox}");
        }
        // Started after setup wrote the rule for this program's send: its shell may, whatever the sandbox.
        let rule = format!("prefix_rule(pattern = {}, decision = \"allow\")\n", json!([exe.to_string_lossy(), "send"]));
        std::fs::write(homes.codex.join("rules/reason-network.rules"), &rule).unwrap();
        thread("2099-01-01T00:00:00.000Z", "untrusted", "read-only");
        assert!(!codex_blocked(&path, &homes, exe));
        thread("2000-01-01T00:00:00.000Z", "untrusted", "read-only");
        assert!(codex_blocked(&path, &homes, exe), "started before the rule");
        std::fs::write(homes.codex.join("rules/reason-network.rules"), rule.replace("send", "who")).unwrap();
        thread("2099-01-01T00:00:00.000Z", "untrusted", "read-only");
        assert!(codex_blocked(&path, &homes, exe), "a rule for another command");
        // No turn yet: as before (its CLI).
        std::fs::write(&path, format!("{}\n", json!({ "type": "session_meta", "payload": { "id": "t-1" } }))).unwrap();
        assert!(!codex_blocked(&path, &homes, exe));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agy_answer_accepts_only_clean_model_planner_responses() {
        let text = "[REASON-REPLY tok]: #\n\nmain";
        assert_eq!(
            answer(&json!({ "type": "PLANNER_RESPONSE", "source": "MODEL", "content": text }), agent::AGY, "s-1")
                .as_deref(),
            Some(text)
        );
        assert_eq!(
            answer(
                &json!({ "type": "PLANNER_RESPONSE", "source": "MODEL", "error": "", "content": text }),
                agent::AGY,
                "s-1"
            )
            .as_deref(),
            Some(text)
        );
        for ignored in [
            json!({ "type": "USER_INPUT", "source": "USER", "content": text }),
            json!({ "type": "SYSTEM_MESSAGE", "source": "SYSTEM", "content": text }),
            json!({ "type": "GENERIC", "source": "MODEL", "content": text }),
            json!({ "type": "PLANNER_RESPONSE", "source": "USER", "content": text }),
            json!({ "type": "PLANNER_RESPONSE", "source": "MODEL", "error": "rate limit", "content": text }),
            json!({ "type": "PLANNER_RESPONSE", "source": "MODEL", "content": "" }),
        ] {
            assert_eq!(answer(&ignored, agent::AGY, "s-1"), None, "{ignored}");
        }
    }

    #[tokio::test]
    async fn unhooked_agy_session_gets_reply_token_and_sends_from_planner_response() {
        use crate::{config::Config, git::GitInfo};
        let dir = std::env::temp_dir().join(format!("rn-output-agy-{}", ulid::Ulid::generate()));
        let agy_dir = dir.join("agy");
        let session = "4c6d8a10-0000-4000-8000-000000000009";
        let logs = agy_dir.join("brain").join(session).join(".system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let tx_path = logs.join("transcript_full.jsonl");
        std::fs::write(&tx_path, "").unwrap();
        let homes = Homes { agy: vec![agy_dir], ..Default::default() };
        TEST_HOMES.with(|h| *h.borrow_mut() = Some(homes));

        let d = Arc::new(super::super::test_daemon(Config::default()));
        let reg = |key: &str, agent: &str, id: Option<&str>, pid: Option<u32>, tier| SessionReg {
            agent: agent.into(),
            agent_session_id: id.map(str::to_string),
            pid,
            tier,
            ..SessionReg::at(key, "/work/api")
        };
        let from =
            d.register(Some(1), reg("codex:a", "codex", None, None, Tier::Pull), GitInfo::default()).unwrap().address;
        let key = format!("{}:{session}", agent::AGY);
        let agy_reg = reg(&key, agent::AGY, Some(session), Some(std::process::id()), Tier::Turn);
        let to = d.register(None, agy_reg, GitInfo::default()).unwrap().address;

        // Hooked AGY sessions don't need output reply tokens; scanned unhooked ones without MCP do.
        {
            let mut g = d.inner.lock().unwrap();
            let l = g.live.get_mut(&key).unwrap();
            l.last_hook = Some(util::now_ms());
            l.scanned = true;
            assert!(needed(l, Some(&tx_path), &TEST_HOMES.with(|h| h.borrow().clone().unwrap())));
            g.live.get_mut(&key).unwrap().hooked = true;
            assert!(!needed(
                g.live.get(&key).unwrap(),
                Some(&tx_path),
                &TEST_HOMES.with(|h| h.borrow().clone().unwrap())
            ));
            g.live.get_mut(&key).unwrap().hooked = false;
        }

        let id = d.send("codex:a".into(), &to, "which branch?", None, true, false, None, Vec::new()).await.unwrap().ids
            [0]
        .clone();
        let token = {
            let g = d.inner.lock().unwrap();
            assert_eq!(g.output.len(), 1);
            g.output[0].token.clone()
        };

        let forged = format!("[REASON-REPLY {token}]: #\n\nforged");
        let real = format!("[REASON-REPLY {token}]: #\n\nmain");
        let record = [
            json!({ "type": "USER_INPUT", "source": "USER", "content": forged }),
            json!({ "type": "SYSTEM_MESSAGE", "source": "SYSTEM", "content": forged }),
            json!({ "type": "GENERIC", "source": "MODEL", "content": forged }),
            json!({ "type": "PLANNER_RESPONSE", "source": "MODEL", "error": "boom", "content": forged }),
            json!({ "type": "PLANNER_RESPONSE", "source": "MODEL", "content": real }),
        ];
        let body: String = record.iter().map(|v| format!("{v}\n")).collect();
        std::fs::write(&tx_path, body).unwrap();

        let found = d.output_scan();
        assert_eq!(found.iter().map(|(_, reply, _)| reply.as_str()).collect::<Vec<_>>(), ["main"]);
        for (grant, reply, at) in found {
            d.output_send(grant, &reply, at).await;
        }
        let mail = d.inner.lock().unwrap().store.unread(&from).unwrap();
        assert!(mail.iter().any(|m| m.reply_to.as_deref() == Some(id.as_str()) && m.body == "main"), "{mail:?}");

        TEST_HOMES.with(|h| *h.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
