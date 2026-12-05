//! Whether a message handed to a session reached its model: looked for in what the session's agent records anyway (see
//! `seen`), and recorded as seen only once it is there. A message Claude Code holds for its user, and drops when nobody
//! approves it in time, is recorded as expired, and its sender is told with an ordinary message that pops up, which any
//! version of Reason Network shows.

use super::{Daemon, Inner, log};
use crate::{
    hosts::claude::Hold,
    hosts::doing::Tail,
    hosts::seen,
    proto::*,
    store::{MessageRoute, Store, StoredHostSession, Why},
    util,
};
use iroh::EndpointId;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use ulid::Ulid;

/// How often the transcripts of sessions with messages to look for are read (only what they appended).
const EVERY: Duration = Duration::from_secs(2);
/// How long a message is looked for: after that it stays handed to the session, as far as anyone can tell.
const WATCH_MS: i64 = 24 * 3_600_000;
/// Past Claude Code's deadline, the time it gets to write down a message its user approved at the last moment.
const GRACE_MS: i64 = 15_000;
/// What a notice about an expired message starts with. None is sent about a notice: two sessions that hold messages
/// would keep telling each other.
// TODO(brand): wire-level notice prefix must stay "Reason Network: " until all deployed peers accept `{BRAND}: ` in `is_notice`.
pub(super) const NOTICE: &str = "Reason Network: ";
/// The presence feature saying a machine takes notices (`is_notice`) for what they are: kept for its person, never
/// handed to a session.
pub(super) const NOTICES: &str = "notices";
/// What a notice says of a message given up on after its turns failed (`give_up`). The sender's machine marks the line
/// it adds to that message's timeline by it (`gave_up`), so its page says it was given up on, not that it expired.
pub(super) const GAVE_UP: &str = "wasn't handled: its turn failed";
/// What the other notices say became of their message (`notice_kind`), as every version words it: a banner says it in
/// its person's words by them.
const RETRYING: &str = "but its turn failed before its model got to it";
const PLACED_ANEW: &str = "wasn't taken up by";
const HELD_UNREAD: &str = "held unread";
const NOT_DELIVERED: &str = "wasn't delivered: Claude Code refused";
const EXPIRED_UNREAD: &str = "expired unread";
/// Where the messages looked for are kept (kv), so a restart doesn't forget them, nor what was read of their transcripts.
const SAVED: &str = "watching";
/// Where the messages their models saw are kept (kv) while their people are looked for (`Viewing`).
const SAVED_VIEWING: &str = "viewing";
/// How far before the point a message was handed over its transcript is read too: a client may say it handed a message
/// over only after the agent wrote it down.
const BEFORE: u64 = 2 << 20;
/// How long after a message was handed over a transcript that isn't there is looked for at every look: a new Claude Code
/// session writes its first lines once it has the message.
const FRESH_MS: i64 = 120_000;
/// How long a message Claude Code queued may wait in a session with no turn under way and nothing written, before it
/// counts as not taken: the session started no turn for it.
const STUCK_MS: i64 = 60_000;
/// How long after a limit resets a message whose turn failed on it is handed over again.
const AFTER_RESET_MS: i64 = 60_000;
/// How long after each failed turn a message is handed over again when its agent doesn't say when it may work; as
/// many times as there are.
const RETRY_MS: [i64; 3] = [2 * 60_000, 5 * 60_000, 15 * 60_000];

/// A message handed to a session, until its agent's records show it.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Watch {
    key: String,
    agent: String,
    /// The agent's own id for the session (Claude Code session, Codex thread).
    session: String,
    /// How it was handed over (`pull`: as a tool's result).
    method: String,
    since: i64,
    /// The agent's record of the conversation, once known.
    #[serde(default)]
    transcript: Option<PathBuf>,
    /// How long `transcript` was just before the message was handed over: it can't be before that. Not known, its
    /// absence proves nothing.
    #[serde(default)]
    from: Option<u64>,
    /// How far `transcript` has been read, once it has been.
    #[serde(default)]
    tail: Option<Tail>,
    /// Whether all of `transcript` from `from` to where `tail` got to was read, without a gap.
    #[serde(default)]
    covered: bool,
    #[serde(default)]
    held: Option<Held>,
    /// Where it stands in its transcript between looks.
    #[serde(default)]
    progress: seen::Progress,
    /// When its transcript last grew, as of the looks (ms).
    #[serde(default)]
    quiet_since: Option<i64>,
    /// How many turns failed on it before (it was handed over again after each).
    #[serde(default)]
    failed: u32,
    /// Its turn failed: when it is handed over again, and why it failed.
    #[serde(default)]
    retry: Option<Retry>,
    /// A transcript an earlier hand-over put it in, in full (`full_in`): handed over again into the same one, it is only
    /// brought up, not repeated.
    #[serde(default)]
    shown_in: Option<PathBuf>,
    /// This hand-over only brought it up (its transcript had it in full): where it shows now isn't where it is in full.
    #[serde(default)]
    brought_up: bool,
    /// Handed over again: the next hand-over is looked at anew.
    #[serde(default)]
    again: bool,
    /// A failed turn a look out of turn found (`look_now`), for the next round of looks to act on.
    #[serde(skip)]
    failure: Option<seen::Failure>,
    /// The messages handed over with it at once (written into a session's socket together, say): whatever Claude Code
    /// holds, it holds all of them, though its preview of them may name only the first few.
    #[serde(default)]
    together: Vec<String>,
}

impl Watch {
    /// The conversation this handoff targeted; display addresses can be inherited by another conversation.
    pub(super) fn receiver(&self) -> (&str, &str) {
        (&self.key, &self.session)
    }

    /// When Claude Code drops it unless its person approves it (ms), while it holds it.
    pub(super) fn held_until(&self) -> Option<i64> {
        self.held.as_ref().filter(|h| !h.expired).and_then(|h| h.until)
    }
}

/// A message its model saw, looked at in its session's transcript until its person takes a turn of their own there
/// after it (`seen::person_turn`): they were back in the session it came to, so it is viewed, as a click on the island
/// views it. Looked for as long as a message is (`WATCH_MS`); not found by then, it stays unviewed.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Viewing {
    agent: String,
    transcript: PathBuf,
    /// Read from the line after the one its model went on in.
    tail: Tail,
    since: i64,
}

/// What one look at a message's transcript found.
struct Found {
    id: String,
    path: Option<PathBuf>,
    tail: Tail,
    covered: bool,
    progress: seen::Progress,
    look: seen::Look,
}

/// Reads what the agent appended to message `id`'s transcript since the last look (without the daemon's lock: it is a
/// file).
fn read(id: String, w: Watch, now: i64) -> Found {
    let path = w.transcript.clone().or_else(|| {
        if now - w.since < FRESH_MS {
            seen::transcript_now(&w.agent, &w.session)
        } else {
            seen::transcript(&w.agent, &w.session)
        }
    });
    // The first time, from a little before where the transcript ended when it was handed over.
    let (mut tail, covered) = match (w.tail, w.from) {
        (Some(t), _) => (t, w.covered),
        (None, Some(from)) => (Tail::at(from.saturating_sub(BEFORE)), true),
        (None, None) => (Tail::default(), false),
    };
    let mut progress = w.progress;
    let look = path
        .as_deref()
        .map(|p| seen::look(p, &mut tail, &w.agent, &id, w.method == "pull", &mut progress))
        .unwrap_or_default();
    // Started over at the file's end: what was before it went unread. Read from its first byte (a transcript the session
    // began only once it had the message, say), none of it did.
    let covered = (covered && !look.fresh) || look.whole;
    Found { id, path, tail, covered, progress, look }
}

/// Records what a look found: seen by the model, with where, or how far its transcript was read and where the message
/// stands in it. `read_through` gets it when all of its transcript since it was handed over was read, without it;
/// `failures` a turn that failed on it. Whether the watches changed.
fn found(
    g: &mut Inner,
    f: Found,
    now: i64,
    read_through: &mut HashSet<String>,
    failures: &mut Vec<(String, seen::Failure)>,
) -> bool {
    let Some(w) = g.watching.get_mut(&f.id) else { return false };
    let mut changed = false;
    // Unless its hooks named another transcript meanwhile (what it found there still stands).
    let same = w.transcript.is_none() || w.transcript == f.path;
    if same {
        // What was read of a held one's transcript is kept, so a restart reads on from there; so is where one stands
        // in it.
        let moved = w.tail.as_ref().and_then(Tail::offset) != f.tail.offset();
        let holding = w.held.as_ref().is_some_and(|h| !h.expired);
        changed |= (w.transcript.is_none() && f.path.is_some()) || (moved && holding) || w.progress != f.progress;
        (w.transcript, w.tail, w.covered, w.progress) = (f.path, Some(f.tail), f.covered, f.progress);
        if f.look.grew || w.quiet_since.is_none() {
            w.quiet_since = Some(now);
        }
    }
    // Its model went on from it: seen, however its turn went before (a turn failed, then one its person ran).
    if let Some(s) = f.look.sighting {
        seen_by_model(g, &f.id, &s, f.look.after, now);
        return true;
    }
    if let Some(failure) = f.look.failed.filter(|_| same) {
        failures.push((f.id.clone(), failure));
    }
    if same && f.covered && f.look.to_end {
        read_through.insert(f.id);
    }
    changed
}

/// Whether a look out of turn just found that a turn failed on message `id` (`look_now`): not acted on yet.
pub(super) fn failing(g: &Inner, id: &str) -> bool {
    g.watching.get(id).is_some_and(|w| w.failure.is_some())
}

/// The latest transcript known to have message `w` in full: where this hand-over showed it, unless it only brought it
/// up; else where an earlier one put it.
fn full_in(w: &Watch) -> Option<PathBuf> {
    let shown = w.progress.shown.as_ref().map(|s| s.path.clone()).filter(|_| !w.brought_up);
    shown.or_else(|| w.shown_in.clone())
}

/// Whether two paths are one file (a transcript named one way by hooks, another by its lookup).
pub(super) fn same_file(a: &Path, b: &Path) -> bool {
    a == b || std::fs::canonicalize(a).ok().is_some_and(|a| std::fs::canonicalize(b).ok() == Some(a))
}

/// Records message `id` as seen by its model, where `s` says, and no longer looks for it; its person is looked for
/// instead, in that transcript from byte `after` on (`Viewing`), when that is known.
fn seen_by_model(g: &mut Inner, id: &str, s: &seen::Sighting, after: Option<u64>, now: i64) {
    let watched = g.watching.remove(id);
    if let Err(e) = g.store.status(id, "seen_by_model", now, &Why::new("seen_in_transcript", s.evidence())) {
        log(&format!("recording {id} as seen: {e:#}"));
    }
    if let (Some(w), Some(at)) = (watched, after) {
        let v = Viewing { agent: w.agent, transcript: s.path.clone(), tail: Tail::at_line(at), since: now };
        g.viewing.insert(id.to_string(), v);
    }
}

/// A message taken back from sessions that didn't take it up (`not_taken`): those (keys), never given it again, the
/// last of them, and whether its sender is yet to hear where it went instead.
#[derive(Default)]
pub(super) struct NotTaken {
    pub keys: Vec<String>,
    session: String,
    tell: bool,
}

/// A message whose turn failed, to be handed over again.
#[derive(Clone, Serialize, Deserialize)]
struct Retry {
    at: i64,
    reason: String,
}

/// A message Claude Code holds for its user's approval.
#[derive(Clone, Serialize, Deserialize)]
struct Held {
    /// When it drops it unless approved (ms); `None`: never.
    until: Option<i64>,
    /// How long that is, as people say it.
    wait: Option<String>,
    why: String,
    expired: bool,
    /// Its deadline passed, but its transcript wasn't read through since it was handed over (noted once).
    #[serde(skip)]
    unsure: bool,
}

pub(super) fn saved(store: &Store) -> HashMap<String, Watch> {
    store.get(SAVED).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub(super) fn saved_viewing(store: &Store) -> HashMap<String, Viewing> {
    store.get(SAVED_VIEWING).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save(g: &Inner) {
    if let Err(e) = g.store.set(SAVED, &serde_json::to_string(&g.watching).expect("watches serialize")) {
        log(&format!("saving the messages to look for: {e:#}"));
    }
    if let Err(e) = g.store.set(SAVED_VIEWING, &serde_json::to_string(&g.viewing).expect("viewings serialize")) {
        log(&format!("saving the messages whose people are looked for: {e:#}"));
    }
}

impl Daemon {
    /// A client's word that it handed these messages to session `key`'s agent (`via`: how).
    pub(super) fn delivered(&self, g: &mut Inner, key: &str, ids: &[String], via: Option<&str>) -> anyhow::Result<()> {
        let (method, kind, evidence) = match via {
            Some("push") => (
                Some("session_subprocess"),
                "handed_push",
                "the session's own reason-network mcp wrote it into its Claude Code messaging socket",
            ),
            Some("agy_sidecar") => (
                Some("agy_sidecar"),
                "handed_push",
                "reason-network agy-sidecar pushed it into the Antigravity desktop session via agentapi",
            ),
            Some("pull") => (Some("pull"), "handed_pull", "check_inbox returned it to the agent as the tool's result"),
            Some("hook") => (Some("hooks"), "handed_hook", "the agent's hook printed it for the agent to show"),
            Some("listen") => (Some("pull"), "handed_listen", "reason-network listen printed it"),
            _ => (None, "handed_by_client", "existing client confirmed delivery into its conversation"),
        };
        let before = self.transcript_end(g, key);
        self.handed(g, key, ids, method, &Why::new(kind, evidence), before)?;
        if via == Some("agy_sidecar")
            && let Some(l) = g.live.get_mut(key)
        {
            l.retry = None;
            if l.push_failed {
                l.push_failed = false;
                l.reg.tier = Tier::Push;
                self.presence_changed();
            }
        }
        // A `listen` mailbox is read by what runs it: printed is read. (It keeps no record for a sighting later.)
        if via == Some("listen") {
            let why = Why::new("read_by_listen", "reason-network listen printed it, for whoever reads that mailbox");
            g.store.read_when_handed(ids, util::now_ms(), &why)?;
        }
        Ok(())
    }

    /// Where session `key`'s transcript (or session file) ends now, when it is known: what is handed to it after this
    /// can't be before it.
    pub(super) fn transcript_end(&self, g: &Inner, key: &str) -> Option<(PathBuf, u64)> {
        if self.headless {
            return None;
        }
        let l = g.live.get(key).filter(|l| seen::watched(&l.reg.agent))?;
        let path =
            l.transcript.clone().or_else(|| seen::transcript(&l.reg.agent, l.reg.agent_session_id.as_deref()?))?;
        let len = std::fs::metadata(&path).ok()?.len();
        Some((path, len))
    }

    /// Messages handed to session `key`'s agent: out of its mailbox, recorded as handed to the session (by `method`,
    /// with `evidence`), not as read, and looked for in what the agent records, from where its transcript ended
    /// `before` they were handed over.
    pub(super) fn handed(
        &self,
        g: &mut Inner,
        key: &str,
        ids: &[String],
        method: Option<&str>,
        evidence: &Why,
        before: Option<(PathBuf, u64)>,
    ) -> anyhow::Result<()> {
        // Which of them were only brought up (`framed`): in the transcript they were for, which has them in full.
        let mut briefed = HashMap::new();
        for id in ids {
            g.in_flight.remove(id);
            g.peeked.remove(id);
            if let Some(b) = g.brief.remove(id) {
                briefed.insert(id.clone(), b);
            }
        }
        if let Some(m) = method {
            g.store.delivery_method(ids, m)?;
        }
        let now = util::now_ms();
        g.store.mark_read_with(ids, now, evidence)?;
        self.owe(g, key, ids);
        if self.headless {
            return Ok(());
        }
        // Its session as it is on now; one that went off a moment before the handoff was through (`codex queue` takes a
        // while) by its key, the agent's own session id, all the same: the messages are in it, and their card is its.
        let (agent, session, known) = match g.live.get(key) {
            Some(l) => (l.reg.agent.clone(), l.reg.agent_session_id.clone(), l.transcript.clone()),
            None => match key.split_once(':') {
                Some((agent, id)) if crate::hosts::codex::uuid(id) => {
                    (agent.to_string(), Some(id.to_string()), seen::transcript(agent, id))
                }
                _ => return Ok(()),
            },
        };
        let Some(session) = session.filter(|_| seen::watched(&agent)) else { return Ok(()) };
        let host = StoredHostSession { agent: agent.clone(), session_id: session.clone() };
        let (transcript, from) = match before {
            Some((path, len)) => (Some(path), Some(len)),
            None => (known, None),
        };
        for id in ids {
            // Looked for already, unless handed over again after its turn failed: its failures counted on, and its
            // transcript read on from where that got to (what came before is the failed turn's, with the same id).
            let (failed, tail, shown_in) = match g.watching.get(id) {
                Some(w) if !w.again => continue,
                Some(w) => (
                    w.failed,
                    w.tail.clone().filter(|_| w.transcript.is_some() && w.transcript == transcript),
                    full_in(w),
                ),
                None => (0, None, None),
            };
            g.store.bind_message_session(id, false, &host)?;
            let brought_up = briefed
                .get(id)
                .is_some_and(|(k, _, at)| k == key && transcript.as_deref().is_some_and(|t| same_file(at, t)));
            let w = Watch {
                key: key.to_string(),
                agent: agent.clone(),
                session: session.clone(),
                method: method.unwrap_or_default().to_string(),
                since: now,
                transcript: transcript.clone(),
                from,
                covered: tail.is_some(),
                tail,
                held: None,
                progress: seen::Progress::default(),
                quiet_since: None,
                failed,
                retry: None,
                shown_in,
                brought_up,
                again: false,
                failure: None,
                together: ids.to_vec(),
            };
            g.watching.insert(id.clone(), w);
        }
        save(g);
        Ok(())
    }

    /// Looks for message `id` in its session's transcript now, if it is looked for: its session is answering it, and
    /// its model seeing it comes before that. Shown to its model, it is seen: answering it is going on from it, however
    /// a turn went before.
    pub(super) fn look_now(&self, g: &mut Inner, id: &str) {
        self.look_out_of_turn(g, id, true);
    }

    /// Looks for message `id` in its session's transcript now, at the end of a turn, before it is brought up for an
    /// answer: a turn that just failed on it is found (`failing`) and acted on with the next round of looks.
    pub(super) fn look_at_turn_end(&self, g: &mut Inner, id: &str) {
        self.look_out_of_turn(g, id, false);
    }

    /// Whether message `id` is in front of its session's model now, as its transcript shows (looked at again first):
    /// there, or seen already.
    pub(super) fn shown_now(&self, g: &mut Inner, id: &str) -> bool {
        self.look_out_of_turn(g, id, false);
        match g.watching.get(id) {
            Some(w) => w.progress.shown.is_some(),
            None => g
                .store
                .record_by_id(id)
                .ok()
                .flatten()
                .is_some_and(|r| matches!(r.status.as_str(), "seen_by_model" | "replied")),
        }
    }

    /// A look at message `id` between the rounds of looks; `answering`: its session is answering it.
    fn look_out_of_turn(&self, g: &mut Inner, id: &str, answering: bool) {
        if self.headless {
            return;
        }
        let Some(w) = g.watching.get(id).cloned() else { return };
        let now = util::now_ms();
        // Its session answering it, its hold is over: its sender isn't told of one.
        let (mut read_through, mut failures, mut learned) = (HashSet::new(), Vec::new(), Vec::new());
        let mut changed =
            self.take(g, read(id.to_string(), w, now), now, &mut read_through, &mut failures, &mut learned);
        // A failed turn is acted on with the next round of looks (`check_seen`), which can tell its sender.
        for (id, f) in failures {
            if let Some(w) = g.watching.get_mut(&id) {
                w.failure = Some(f);
            }
        }
        if answering && let Some(s) = g.watching.get(id).and_then(|w| w.progress.shown.clone()) {
            // Answering it now: its person is looked for from where this look read its transcript to.
            let w = g.watching.get(id).filter(|w| w.transcript.as_ref() == Some(&s.path));
            let after = w.and_then(|w| w.tail.as_ref()?.offset());
            seen_by_model(g, id, &s, after, now);
            changed = true;
        }
        if changed {
            save(g);
        }
    }

    /// Records what a look found (see `found`), and, first, that Claude Code holds the message, when its transcript says
    /// so and it wasn't known: a session whose mode wasn't known when it was handed over (no transcript yet, say), or
    /// whose settings the daemon can't read. `learned` gets those, with how Claude Code holds them.
    fn take(
        &self,
        g: &mut Inner,
        f: Found,
        now: i64,
        read_through: &mut HashSet<String>,
        failures: &mut Vec<(String, seen::Failure)>,
        learned: &mut Vec<(Vec<String>, Hold)>,
    ) -> bool {
        let mut changed = false;
        if let Some((record, said)) = &f.look.held
            && let Some(w) = g.watching.get(&f.id).filter(|w| w.held.is_none())
        {
            // All that went in with it, whichever its preview names, in the order they went in.
            let mut ids: Vec<String> = Vec::new();
            for id in w.together.iter().chain(std::iter::once(&f.id)) {
                if !ids.contains(id) && g.watching.get(id).is_some_and(|w| w.held.is_none()) {
                    ids.push(id.clone());
                }
            }
            let session = g.live.get(&w.key).map(|l| (l.reg.pid, l.reg.cwd.clone()));
            let (pid, cwd) = session.map_or((None, None), |(p, c)| (p, Some(c)));
            let hold = crate::hosts::claude::held(said, pid, cwd.as_deref());
            self.held_by_host(g, &ids, &hold, Some(record));
            learned.push((ids, hold));
            changed = true;
        }
        found(g, f, now, read_through, failures) || changed
    }

    /// Messages the daemon wrote into a Claude Code session's socket, which Claude Code holds for its user (`hold`):
    /// recorded so, and looked for until it drops them; its user is told.
    /// `record`: Claude Code's own record of holding it, when that is how the daemon knows.
    pub(super) fn held_by_host(&self, g: &mut Inner, ids: &[String], hold: &Hold, record: Option<&seen::Sighting>) {
        let now = util::now_ms();
        let wait = hold.wait();
        let then = match &wait {
            Some(w) => format!("it drops it unless its user approves it within {w} (dialogExpiry)"),
            None if hold.known => "it keeps it until its user approves it".into(),
            None => "how long it keeps it isn't known: not all of the session's settings could be read".into(),
        };
        let shown = record.map_or_else(String::new, |r| format!(" (as {})", r.evidence()));
        for id in ids {
            let evidence = if hold.refused() {
                format!("Claude Code refuses it, as {}{shown}", hold.why)
            } else {
                format!("Claude Code holds it for its user's approval, as {}; {then}{shown}", hold.why)
            };
            let mut evidence = Why::new("held_by_claude", evidence);
            if let Some(d) = hold.expires {
                evidence = evidence.with("secs", d.as_secs());
            }
            if let Err(e) = g.store.status(id, "held_by_host", now, &evidence) {
                log(&format!("recording {id} as held: {e:#}"));
            }
            if let Some(w) = g.watching.get_mut(id) {
                let until = hold.expires.map(|d| now.saturating_add(d.as_millis() as i64));
                let why = hold.why.to_string();
                w.held = Some(Held { until, wait: wait.clone(), why, expired: false, unsure: false });
            }
        }
        save(g);
        // Nothing for its user to approve.
        if hold.refused() {
            return;
        }
        for m in ids.iter().filter_map(|id| g.store.message(id).ok().flatten()) {
            let session = m.to.split_once('/').map_or(m.to.as_str(), |(_, s)| s);
            let body = match hold.wait_zh() {
                Some(w) => format!("在 {session} 里，{w}内不批准就丢弃"),
                None if hold.known => format!("在 {session} 里，批准前会一直等着"),
                None => format!("在 {session} 里，不批准可能会被丢弃"),
            };
            let from = m.from.split('/').next().unwrap_or_default();
            self.remind(g, &m.id, &format!("held:{from}"), &format!("去 CC 批准 {from} 的消息"), &body);
        }
    }

    /// Keeps looking at what the agents of sessions that were handed messages record, and sends the notices about
    /// messages that expired to their senders' machines.
    pub(super) async fn watch_loop(self: Arc<Self>) {
        loop {
            tokio::time::sleep(EVERY).await;
            let this = self.clone();
            let notices = tokio::task::spawn_blocking(move || {
                let now = util::now_ms();
                let notices = this.check_seen(now);
                this.check_viewed(now);
                notices
            })
            .await
            .unwrap_or_default();
            // Started sessions that left with no one here waiting for them: what they left is seen to.
            self.see_to_left();
            let Some(net) = self.net() else { continue };
            for (machine, msg) in notices {
                let net = net.clone();
                // Its machine's answer takes it out of the outbox; till then, it goes again when the outbox does.
                tokio::spawn(async move { net.send_msg(&machine, &msg).await });
            }
        }
    }

    /// One look: what the agents appended since the last one, for the messages handed to their sessions. The ones there
    /// are recorded as seen by the model, with where. A held one Claude Code has dropped by `now` is recorded as expired,
    /// and its sender told, only when all of its transcript since it was handed over has been read, without it: if that
    /// can't be read, it stays held. One its transcript shows only now Claude Code holds, its sender is told of too: they
    /// were told it was handed over. Returns those notices that go to teammates' machines (in the outbox already), to
    /// send now.
    pub(super) fn check_seen(self: &Arc<Self>, now: i64) -> Vec<(EndpointId, Message)> {
        let looks: Vec<(String, Watch)> = {
            let mut g = self.lock_inner();
            let Inner { watching, live, .. } = &mut *g;
            for w in watching.values_mut() {
                // Its hooks named another transcript since: where in that one the message can be isn't known.
                if let Some(t) = live.get(&w.key).and_then(|l| l.transcript.clone())
                    && w.transcript.as_ref() != Some(&t)
                {
                    (w.transcript, w.from, w.tail, w.covered) = (Some(t), None, None, false);
                    w.progress = seen::Progress::default();
                }
            }
            watching.iter().map(|(id, w)| (id.clone(), w.clone())).collect()
        };
        if looks.is_empty() {
            return Vec::new();
        }
        // Read without the lock: only what was appended, but still files.
        let looked: Vec<Found> = looks.into_iter().map(|(id, w)| read(id, w, now)).collect();

        let mut g = self.lock_inner();
        let mut changed = false;
        let mut read_through = HashSet::new();
        let (mut failures, mut learned) = (Vec::new(), Vec::new());
        for f in looked {
            changed |= self.take(&mut g, f, now, &mut read_through, &mut failures, &mut learned);
        }
        for (id, w) in g.watching.iter_mut() {
            if let Some(f) = w.failure.take() {
                failures.push((id.clone(), f));
            }
        }
        let mut notices = Vec::new();
        for (ids, hold) in learned {
            // Still held: not seen in the same look (approved meanwhile).
            let held = |id: &String| g.watching.get(id).is_some_and(|w| w.held.as_ref().is_some_and(|h| !h.expired));
            let ids: Vec<String> = ids.into_iter().filter(held).collect();
            notices.extend(self.tell_held(&mut g, &ids, &hold, now));
        }
        for (id, f) in failures {
            changed = true;
            if self.still_ours(&mut g, &id) {
                notices.extend(self.turn_failed(&mut g, &id, f, now));
            }
        }
        // Queued by Claude Code while no turn was under way, and nothing written since: the session didn't take it.
        let stuck: Vec<String> = g
            .watching
            .iter()
            .filter(|(_, w)| {
                w.held.is_none()
                    && w.progress.shown.is_none()
                    && w.progress.queued
                    && !w.progress.busy
                    && now - w.quiet_since.unwrap_or(w.since) >= STUCK_MS
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in stuck {
            changed = true;
            if self.still_ours(&mut g, &id) {
                notices.extend(self.not_taken(&mut g, &id, now));
            }
        }
        let due: Vec<String> = g
            .watching
            .iter()
            .filter(|(_, w)| w.retry.as_ref().is_some_and(|r| now >= r.at))
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            changed = true;
            if self.still_ours(&mut g, &id) {
                notices.extend(self.hand_again(&mut g, &id, now));
            }
        }
        let mut dropped = Vec::new();
        for (id, w) in g.watching.iter_mut() {
            let Some(h) = w.held.as_mut().filter(|h| !h.expired) else { continue };
            if !h.until.is_some_and(|u| now >= u.saturating_add(GRACE_MS)) {
                continue;
            }
            let file = w.transcript.as_ref().map_or_else(|| "its transcript".into(), |t| t.display().to_string());
            if !read_through.contains(id) {
                if !h.unsure {
                    h.unsure = true;
                    log(&format!(
                        "{id} is past Claude Code's deadline, but {file} wasn't read through since: still held"
                    ));
                }
                continue;
            }
            h.expired = true;
            let evidence = format!(
                "not in {file}, read through from where it ended when the message was handed over, {} after Claude \
                 Code held it: it drops a held message nobody approves in time (dialogExpiry)",
                h.wait.as_deref().unwrap_or("long")
            );
            dropped.push((id.clone(), evidence, h.wait.clone(), h.why.clone()));
        }
        // Oldest first (ids are ULIDs, by the millisecond), as the notices list them.
        dropped.sort_by(|a, b| a.0.cmp(&b.0));
        let before = g.watching.len();
        // One to be handed over again stays till then, however far off its limit resets.
        g.watching.retain(|_, w| w.retry.is_some() || now - w.since < WATCH_MS);
        changed |= g.watching.len() != before || !dropped.is_empty();
        for (id, evidence, ..) in &dropped {
            if let Err(e) = g.store.status(id, "expired", now, &Why::new("dropped_by_claude", evidence)) {
                log(&format!("recording {id} as expired: {e:#}"));
            }
        }
        let (expired, here) = self.tell_senders(&mut g, &dropped, now);
        notices.extend(expired);
        if changed {
            save(&g);
        }
        drop(g);
        // A sender here waiting in check_inbox gets its notice now (as with any message).
        if here {
            self.arrived.notify_waiters();
        }
        notices
    }

    /// One look for the people of the sessions whose models saw messages (`Viewing`): what their agents appended since
    /// the last one. A turn a person took themself after a message views it, as a click on the island would; one whose
    /// person isn't back in `WATCH_MS` isn't looked for any more, and stays unviewed.
    pub(super) fn check_viewed(&self, now: i64) {
        let looks: Vec<(String, Viewing)> =
            self.lock_inner().viewing.iter().map(|(id, v)| (id.clone(), v.clone())).collect();
        if looks.is_empty() {
            return;
        }
        // Read without the lock: only what was appended, but still files.
        let looked: Vec<(String, Tail, Option<seen::Sighting>)> = looks
            .into_iter()
            .map(|(id, mut v)| {
                let turn = seen::person_turn(&v.transcript, &mut v.tail, &v.agent);
                (id, v.tail, turn)
            })
            .collect();
        let mut g = self.lock_inner();
        let mut viewed = Vec::new();
        for (id, tail, turn) in looked {
            let Some(v) = g.viewing.get_mut(&id) else { continue };
            match turn {
                Some(s) => {
                    log(&format!("{id} viewed: its person took a turn of their own after it, {}", s.evidence()));
                    viewed.push(id);
                }
                None => v.tail = tail,
            }
        }
        let before = g.viewing.len();
        g.viewing.retain(|id, v| !viewed.contains(id) && now - v.since < WATCH_MS);
        if !viewed.is_empty()
            && let Err(e) = g.store.viewed_in_host(&viewed)
        {
            log(&format!("recording {viewed:?} as viewed: {e:#}"));
        }
        if g.viewing.len() != before {
            save(&g);
        }
    }

    /// Whether message `id`, looked for, is still this machine's to act on (`ours`): to its person here, in the team it
    /// is in now. One from a team it has left stays as it is, in the history: it isn't looked for any more, handed over
    /// again, placed anew, or told of.
    fn still_ours(&self, g: &mut Inner, id: &str) -> bool {
        let ours = matches!(g.store.record_by_id(id), Ok(Some(r)) if self.ours(g, &r));
        if !ours {
            g.watching.remove(id);
        }
        ours
    }

    /// The turn message `id` was shown in failed (`f`): it is handed over again once its agent may work (when the limit
    /// it hit resets, else after a while), unless it failed as many times as it is retried. Its sender is told the first
    /// time, and if it is given up on.
    fn turn_failed(
        self: &Arc<Self>,
        g: &mut Inner,
        id: &str,
        f: seen::Failure,
        now: i64,
    ) -> Vec<(EndpointId, Message)> {
        let Some(w) = g.watching.get_mut(id) else { return Vec::new() };
        let after_reset = |t: i64| t.max(now) + AFTER_RESET_MS;
        // To be handed over again already: another turn failing meanwhile (its person trying) may only put that off.
        if let Some(r) = w.retry.as_mut() {
            if let Some(t) = f.retry_at {
                r.at = r.at.max(after_reset(t));
            }
            return Vec::new();
        }
        w.failed += 1;
        let failed = w.failed;
        let is_codex_auth = w.agent == "codex" && crate::hosts::codex::is_auth_error(&f.reason);
        let Some(wait) = RETRY_MS.get(failed as usize - 1) else {
            let why = Why::new("retry_gave_up", format!("{}; its turn failed {failed} times: given up", f.evidence()))
                .with("reason", &f.reason)
                .with("times", failed);
            return self.give_up(g, id, why, &format!(" {failed} times ({})", f.reason), now);
        };
        if is_codex_auth && failed == 1 {
            let given = self.cfg().new_session.codex.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn_blocking(move || {
                    if let Some(bin) = super::offline::resuming_codex(given)
                        && let Err(e) = crate::hosts::codex::restart_managed_daemon(&bin)
                    {
                        log(&format!("codex auth self-heal daemon restart: {e:#}"));
                    }
                });
            }
        }
        let at = if is_codex_auth && failed == 1 { now + 3_000 } else { f.retry_at.map_or(now + wait, after_reset) };
        w.retry = Some(Retry { at, reason: f.reason.clone() });
        let why = Why::new("turn_failed", format!("{}; handed over again in {}", f.evidence(), util::ago(now, at)))
            .with("reason", &f.reason)
            .with("retry_at", at);
        if let Err(e) = g.store.status(id, "turn_failed", now, &why) {
            log(&format!("recording {id}'s failed turn: {e:#}"));
        }
        let Ok(Some(r)) = g.store.record_by_id(id) else { return Vec::new() };
        if failed > 1 || r.message.body.starts_with(NOTICE) {
            return Vec::new();
        }
        let body = format!(
            "{NOTICE}your message {id} reached {}, {RETRYING} ({}). It is handed \
             over again in {}: nothing to do meanwhile.",
            r.message.to,
            f.reason,
            util::ago(now, at)
        );
        let told = self.tell_sender(g, &r, &[id.to_string()], body, false, about(), now);
        self.sent(told)
    }

    /// Hands message `id` over again after its turn failed, the way it was before, unless that is done with: settled
    /// otherwise (answered, given up on, …), or its session is gone. Already in front of its model in full, in the
    /// conversation the session is in now, it is only brought up (`brief`), not repeated.
    fn hand_again(self: &Arc<Self>, g: &mut Inner, id: &str, now: i64) -> Vec<(EndpointId, Message)> {
        let Some(w) = g.watching.get_mut(id) else { return Vec::new() };
        let reason = w.retry.take().map(|r| r.reason).unwrap_or_default();
        let (key, times) = (w.key.clone(), w.failed + 1);
        let shown = full_in(w);
        let (agent, session) = (w.agent.clone(), w.session.clone());
        // Looked for anew from now on: it may wait for its session to ask for it (hooks, check_inbox).
        (w.again, w.since) = (true, now);
        let r = match g.store.record_by_id(id) {
            Ok(Some(r)) if r.status == "turn_failed" => r,
            _ => {
                g.watching.remove(id);
                return Vec::new();
            }
        };
        let Some(l) = g.live.get(&key) else {
            let why = Why::new(
                "retry_session_gone",
                format!("its turn failed ({reason}), and its session is gone since: not handed over again"),
            )
            .with("reason", &reason);
            return self.give_up(g, id, why, &format!(" ({reason}), and the session has ended since"), now);
        };
        let name = l.name.clone();
        let now_in = l.transcript.clone().or_else(|| seen::transcript(&agent, &session));
        let brief = shown.zip(now_in).filter(|(s, n)| same_file(s, n)).map(|(_, n)| n);
        let why =
            Why::new("handing_again", format!("handed over again ({times} times) after its turn failed: {reason}"))
                .with("reason", &reason)
                .with("times", times);
        let why = if brief.is_some() { why.with("brief", true) } else { why };
        if let Err(e) = g.store.unread_again(id).and_then(|_| g.store.status(id, "received", now, &why)) {
            log(&format!("handing {id} over again: {e:#}"));
            return Vec::new();
        }
        // Brought up in that transcript only: should the session be in another by the time it gets it (a hook or
        // check_inbox hands it over), it is given in full (`framed`).
        if let Some(n) = brief {
            g.brief.insert(id.to_string(), (key.clone(), reason, n));
        }
        self.hand(g, &key, &Message { to: self.addr(&name), ..r.message });
        Vec::new()
    }

    /// Gives up on message `id`, its turns having failed (`why`, for its timeline; `told`, for its sender, after "its
    /// turn failed"): expired, no longer looked for, and its sender told, so that it doesn't wait for what won't come.
    fn give_up(
        self: &Arc<Self>,
        g: &mut Inner,
        id: &str,
        why: Why,
        told: &str,
        now: i64,
    ) -> Vec<(EndpointId, Message)> {
        g.watching.remove(id);
        if let Err(e) = g.store.status(id, "expired", now, &why) {
            log(&format!("giving up on {id}: {e:#}"));
        }
        let Ok(Some(r)) = g.store.record_by_id(id) else { return Vec::new() };
        if r.message.body.starts_with(NOTICE) {
            return Vec::new();
        }
        let body = format!(
            "{NOTICE}your message {id} to {} {GAVE_UP}{told}. Send it again later, or to another of their sessions.",
            r.message.to
        );
        let told = self.tell_sender(g, &r, &[id.to_string()], body, true, about(), now);
        self.sent(told)
    }

    /// Message `id` waited in its session's queue with no turn under way, and nothing written, a minute: the session
    /// didn't take it. It is taken back and placed anew, never with that session: with another of its project's, or (for
    /// a session named, or none other) in the person's inbox. Its sender hears where once it is placed (`placed_anew`).
    fn not_taken(self: &Arc<Self>, g: &mut Inner, id: &str, now: i64) -> Vec<(EndpointId, Message)> {
        let Some(w) = g.watching.remove(id) else { return Vec::new() };
        let Ok(Some(r)) = g.store.record_by_id(id) else { return Vec::new() };
        let session = g.live.get(&w.key).map_or_else(|| r.message.to.clone(), |l| self.addr(&l.name));
        let why = Why::new(
            "not_taken",
            format!("{session} queued it with no turn under way, and started none for a minute: taken back"),
        )
        .with("session", &session);
        g.in_flight.remove(id);
        // No longer its to answer.
        if let Some(owed) = g.owed.get_mut(&w.key) {
            owed.retain(|(o, _)| o != id);
        }
        let n = g.not_taken.entry(id.to_string()).or_default();
        n.keys.push(w.key);
        (n.session, n.tell) = (session, true);
        // Sent to a project: a session of it is picked anew. Sent to that session: it waits in the person's inbox.
        let to_project = r.recipient.project.is_some();
        if let Err(e) = g.store.unroute(id, (!to_project).then_some(self.person.as_str())) {
            log(&format!("taking {id} back: {e:#}"));
            return Vec::new();
        }
        if to_project {
            if let Err(e) = g.store.status(id, "routing", now, &why) {
                log(&format!("taking {id} back: {e:#}"));
            }
            self.dispatch_later(id.to_string());
            return Vec::new();
        }
        let inbox = MessageRoute { selection: Some("inbox".into()), reason: Some(why.clone()), ..Default::default() };
        if let Err(e) = g.store.route_message(id, &inbox).and_then(|_| g.store.status(id, "inbox", now, &why)) {
            log(&format!("taking {id} back: {e:#}"));
        }
        self.placed_anew(g, id, &format!("in {}'s inbox", self.person));
        Vec::new()
    }

    /// Message `id`, taken back from a session that didn't take it (`not_taken`), was placed anew (`note`, as its sender
    /// would hear on its arrival): its sender is told where, once a session isn't being picked for it any more.
    pub(super) fn placed_anew(self: &Arc<Self>, g: &mut Inner, id: &str, note: &str) {
        let Some(n) = g.not_taken.get_mut(id).filter(|n| n.tell) else { return };
        let session = n.session.clone();
        let r = match g.store.record_by_id(id) {
            Ok(Some(r)) if r.status != "routing" => r,
            _ => return,
        };
        n.tell = false;
        if r.message.body.starts_with(NOTICE) {
            return;
        }
        let body = format!(
            "{NOTICE}your message {id} {PLACED_ANEW} {session}: it queued it with no turn under way, and started \
             none for a minute. Placed anew: {note}."
        );
        let told = self.tell_sender(g, &r, &[id.to_string()], body, false, about(), util::now_ms());
        for (machine, msg) in self.sent(told) {
            if let Some(net) = self.net() {
                tokio::spawn(async move { net.send_msg(&machine, &msg).await });
            }
        }
    }

    /// What became of a notice: one for a teammate's machine to send now; one for a session here wakes its waits.
    pub(super) fn sent(&self, told: Option<Told>) -> Vec<(EndpointId, Message)> {
        match told {
            Some(Told::There(machine, msg)) => vec![(machine, *msg)],
            Some(Told::Here) => {
                self.arrived.notify_waiters();
                Vec::new()
            }
            None => Vec::new(),
        }
    }

    /// Tells the senders of these messages, which Claude Code holds for its user (`hold`), as only its record showed
    /// (they were told they were handed over), that they wait for its user: one for each sender and session, that
    /// needs nothing of them. Returns those for teammates' machines.
    fn tell_held(self: &Arc<Self>, g: &mut Inner, ids: &[String], hold: &Hold, now: i64) -> Vec<(EndpointId, Message)> {
        let mut by_pair: Vec<(MessageRecord, Vec<String>)> = Vec::new();
        for id in ids {
            let Ok(Some(r)) = g.store.record_by_id(id) else { continue };
            if r.message.body.starts_with(NOTICE) {
                continue;
            }
            match by_pair.iter_mut().find(|(p, _)| p.message.from == r.message.from && p.message.to == r.message.to) {
                Some((_, ids)) => ids.push(id.clone()),
                None => by_pair.push((r, vec![id.clone()])),
            }
        }
        let mut out = Vec::new();
        for (r, ids) in by_pair {
            let (which, it, is) = if ids.len() == 1 { ("message", "it", "is") } else { ("messages", "them", "are") };
            let person = &self.person;
            let then = match hold.wait() {
                Some(w) => format!(", and drops {it} unless {person} approves {it} within {w}"),
                None if hold.known => format!("; it keeps {it} until {person} approves {it}"),
                None => {
                    format!("; how long it keeps {it} isn't known: not all of that session's settings could be read")
                }
            };
            let body = format!(
                "{NOTICE}your {which} {} to {} {is} {HELD_UNREAD}: Claude Code holds {it} for {person}'s approval, as \
                 {}{then}.",
                ids.join(", "),
                r.message.to,
                hold.why,
            );
            let told = self.tell_sender(g, &r, &ids, body, false, about(), now);
            out.extend(self.sent(told));
        }
        out
    }

    /// Tells the senders of these messages, which Claude Code dropped unread, with a message from the session they were
    /// for: one for each sender and session, that pops up on their screen. Returns those for teammates' machines, and
    /// whether any went into a mailbox here.
    fn tell_senders(
        self: &Arc<Self>,
        g: &mut Inner,
        dropped: &[(String, String, Option<String>, String)],
        now: i64,
    ) -> (Vec<(EndpointId, Message)>, bool) {
        let mut by_pair: Vec<(MessageRecord, Vec<String>, Option<String>, String)> = Vec::new();
        for (id, _, wait, why) in dropped {
            let Ok(Some(r)) = g.store.record_by_id(id) else { continue };
            if r.message.body.starts_with(NOTICE) {
                continue;
            }
            match by_pair.iter_mut().find(|(p, ..)| p.message.from == r.message.from && p.message.to == r.message.to) {
                Some((_, ids, ..)) => ids.push(id.clone()),
                None => by_pair.push((r, vec![id.clone()], wait.clone(), why.clone())),
            }
        }
        let (mut out, mut here) = (Vec::new(), false);
        for (r, ids, wait, why) in by_pair {
            let which = if ids.len() == 1 { "message" } else { "messages" };
            let body = if why == crate::hosts::claude::REFUSED {
                format!(
                    "{NOTICE}your {which} {} to {} {NOT_DELIVERED} it, as {why}. Send it to \
                     another of their sessions.",
                    ids.join(", "),
                    r.message.to,
                )
            } else {
                format!(
                    "{NOTICE}your {which} {} to {} {EXPIRED_UNREAD}. Claude Code held it for {}'s approval, as {why}, \
                     and dropped it when nobody approved it within {}. Send it again later, or to another of their \
                     sessions.",
                    ids.join(", "),
                    r.message.to,
                    self.person,
                    wait.as_deref().unwrap_or("the time it gives"),
                )
            };
            let reason = Why::new("expired_notice", "the sender of the expired message");
            match self.tell_sender(g, &r, &ids, body, true, reason, now) {
                Some(Told::There(machine, msg)) => out.push((machine, *msg)),
                Some(Told::Here) => here = true,
                None => {}
            }
        }
        (out, here)
    }

    /// Tells the sender of the message kept as `r` (and of `ids`, it and others to the same session) what became of it,
    /// with a notice (`reason`: what its record says of it here), a reply from the session it was for: `urgent` pops up
    /// on their screen. A notice is no session's answer: it is kept and shown, but handed to no session, nor wakes,
    /// resumes or starts one (`is_notice`; an older version takes it for a message, and wakes for an urgent one). One
    /// for a teammate's machine is put in the outbox, to send now.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tell_sender(
        self: &Arc<Self>,
        g: &mut Inner,
        r: &MessageRecord,
        ids: &[String],
        body: String,
        urgent: bool,
        reason: Why,
        now: i64,
    ) -> Option<Told> {
        // One from a team this machine has left: its people may not be that team's.
        if !self.ours(g, r) {
            return None;
        }
        let (to, session) = (r.message.from.clone(), r.message.to.clone());
        let mut msg = Message {
            id: Ulid::generate().to_string(),
            from: session,
            from_agent: None,
            from_repo: None,
            from_project: None,
            to: to.clone(),
            via: None,
            reply_to: ids.first().cloned(),
            body,
            summary: None,
            wake: urgent,
            notify: urgent,
            sent_at: now,
            approval: None,
            files: Vec::new(),
            from_started: false,
            desk: None,
            board_id: None,
        };
        if r.direction == Direction::Incoming {
            // Back to the teammate's machine it came from.
            let machine = r.sender.machine.clone();
            let endpoint = g.team.as_ref().and_then(|t| {
                t.active()
                    .find(|m| m.person == r.sender.person && Some(&m.machine) == machine.as_ref())
                    .map(|m| m.endpoint)
            });
            let (Some(machine), Some(endpoint)) = (machine, endpoint) else {
                log(&format!("can't tell {to} about {}: its machine isn't in the team", ids.join(", ")));
                return None;
            };
            // One that doesn't take notices for what they are hands them to a session as its answer, which may wake,
            // resume or start one: it gets only what its person must hear (its presence tells it the rest: `progress`).
            // With no network here yet, it is kept for the outbox as before.
            let takes = self.net().is_none_or(|n| n.remotes().get(&endpoint).is_some_and(|r| r.presence.has(NOTICES)));
            if !urgent && !takes {
                return None;
            }
            let context = self.message_context(
                g,
                &msg,
                Direction::Outgoing,
                Some(self.machine.clone()),
                Some(machine),
                to.clone(),
            );
            let queued = g
                .store
                .record(&mut msg, false, false, &context)
                .and_then(|_| g.store.status(&msg.id, "notice", now, &reason))
                .and_then(|_| g.store.outbox_add(&endpoint.to_string(), &msg));
            return match queued {
                Ok(()) => Some(Told::There(endpoint, Box::new(msg))),
                Err(e) => {
                    log(&format!("telling {to} about {}: {e:#}", ids.join(", ")));
                    None
                }
            };
        }
        // From a session here: kept, for its person, not in its mailbox.
        let context = self.message_context(
            g,
            &msg,
            Direction::Outgoing,
            Some(self.machine.clone()),
            Some(self.machine.clone()),
            to.clone(),
        );
        let kept = g
            .store
            .record(&mut msg, false, false, &context)
            .and_then(|_| g.store.status(&msg.id, "notice", now, &reason));
        if let Err(e) = kept {
            log(&format!("telling {to} about {}: {e:#}", ids.join(", ")));
            return None;
        }
        if urgent {
            self.notify_notice(&msg, g);
        }
        Some(Told::Here)
    }
}

/// Whether a message is a notice of what became of one its recipient sent (`tell_sender`), by how any version words
/// it: no session's answer.
pub(super) fn is_notice(body: &str) -> bool {
    body.strip_prefix(NOTICE).is_some_and(|b| b.starts_with("your message"))
}

/// What a notice (`is_notice`) says became of the message it is about.
#[derive(Debug, PartialEq)]
pub(super) enum NoticeKind {
    /// Its turn failed before its model got to it: it is handed over again by itself.
    Retrying,
    /// Given up on, its turns having failed (`times`, when the notice says).
    GaveUp { times: Option<u32> },
    /// Its session didn't take it up: placed anew.
    PlacedAnew,
    /// Claude Code holds it for approval, dropping it unless approved within `wait` (as `Hold::wait` words it).
    Held { wait: Option<String> },
    /// Claude Code refused it: its session takes no messages from other sessions.
    Refused,
    /// Claude Code dropped it, nobody approving it within `wait` (as `Hold::wait` words it).
    Expired { wait: Option<String> },
}

/// What `body`, a notice, says became of its message, by its words (the notices above, as every version words them);
/// `None` for one worded otherwise.
pub(super) fn notice_kind(body: &str) -> Option<NoticeKind> {
    if !is_notice(body) {
        return None;
    }
    // The deadline, last in what the notice says: `… within 5 minutes.`
    let within = || {
        let (_, rest) = body.rsplit_once("within ")?;
        Some(rest.split(['.', ',']).next()?.trim().to_string())
    };
    let kind = if body.contains(RETRYING) {
        NoticeKind::Retrying
    } else if let Some((_, rest)) = body.split_once(GAVE_UP) {
        let times = rest.trim_start().split_once(" times").and_then(|(n, _)| n.parse().ok());
        NoticeKind::GaveUp { times }
    } else if body.contains(PLACED_ANEW) {
        NoticeKind::PlacedAnew
    } else if body.contains(HELD_UNREAD) {
        NoticeKind::Held { wait: within() }
    } else if body.contains(NOT_DELIVERED) {
        NoticeKind::Refused
    } else if body.contains(EXPIRED_UNREAD) {
        NoticeKind::Expired { wait: within() }
    } else {
        return None;
    };
    Some(kind)
}

/// What the record of a notice to a message's sender says of where it went.
fn about() -> Why {
    Why::new("sender_notice", "the sender of the message it is about")
}

/// Where a notice to a message's sender went: to a teammate's machine (to send now), or a session here.
pub(super) enum Told {
    There(EndpointId, Box<Message>),
    Here,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::record;
    use crate::{
        config::Config, git::GitInfo, hosts::agent, hosts::claude::Hold, hosts::seen, network::team::TeamState,
    };
    use iroh::SecretKey;

    const MINUTE: i64 = 60_000;

    fn reg(key: &str, agent: &str, session: Option<&str>, tier: Tier) -> SessionReg {
        SessionReg {
            agent: agent.into(),
            agent_session_id: session.map(str::to_string),
            tier,
            ..SessionReg::at(key, "/work/api")
        }
    }

    /// A transcript (or session file) of the session `key`, as its hooks would name it: these lines so far.
    fn transcript(d: &Daemon, key: &str, lines: &[String]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("reason-network-watch-{}", Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.jsonl");
        std::fs::write(&path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        d.inner.lock().unwrap().live.get_mut(key).unwrap().transcript = Some(path.clone());
        path
    }

    /// A session with no MCP server of its own, seen alive in Claude Code's registry (as `who` and presence do).
    fn claude_without_mcp(d: &Arc<Daemon>, id: &str) -> String {
        let key = format!("{}:{id}", agent::CLAUDE_CODE);
        let address =
            d.register(None, reg(&key, agent::CLAUDE_CODE, Some(id), Tier::Push), GitInfo::default()).unwrap().address;
        d.inner.lock().unwrap().live.get_mut(&key).unwrap().last_hook = Some(util::now_ms());
        address
    }

    /// The daemon wrote these into session `key`'s socket, which Claude Code holds (as `deliver` does it: where the
    /// transcript ended is taken before).
    fn post(d: &Daemon, key: &str, ids: &[String], hold: &Hold) {
        let mut g = d.inner.lock().unwrap();
        let before = d.transcript_end(&g, key);
        d.posted(&mut g, key, ids, Some(hold), before);
    }

    /// What a restart keeps: what was saved, without what was only in memory.
    fn restart(d: &Daemon) {
        let mut g = d.inner.lock().unwrap();
        g.watching = saved(&g.store);
        g.viewing = saved_viewing(&g.store);
    }

    fn append(path: &std::path::Path, line: &str) {
        use std::io::Write;
        writeln!(std::fs::OpenOptions::new().append(true).open(path).unwrap(), "{line}").unwrap();
    }

    fn statuses(r: &MessageRecord) -> Vec<&str> {
        r.timeline.iter().map(|s| s.status.as_str()).collect()
    }

    #[tokio::test]
    async fn host_receiver_binding_follows_accepted_handoffs_and_outlives_its_watch() {
        let (d, bob) = with_bob();
        let first_key = "claude-code:receiver-first";
        let next_key = "claude-code:receiver-next";
        let first = d
            .register(
                Some(1),
                reg(first_key, agent::CLAUDE_CODE, Some("receiver-first"), Tier::Pull),
                GitInfo::default(),
            )
            .unwrap()
            .address;
        d.register(Some(2), reg(next_key, agent::CLAUDE_CODE, Some("receiver-next"), Tier::Pull), GitInfo::default())
            .unwrap();
        let path = transcript(&d, next_key, &[]);
        let msg = from_bob(&first, "which schema should we use?");
        d.receive(bob.public(), msg.clone()).unwrap();
        {
            let mut g = d.lock_inner();
            assert_eq!(g.store.message_host_session(&msg.id, false).unwrap(), None);
            d.delivered(&mut g, first_key, std::slice::from_ref(&msg.id), Some("pull")).unwrap();
            let first = StoredHostSession { agent: agent::CLAUDE_CODE.into(), session_id: "receiver-first".into() };
            assert_eq!(g.store.message_host_session(&msg.id, false).unwrap(), Some(first.clone()));
            d.delivered(&mut g, next_key, std::slice::from_ref(&msg.id), Some("pull")).unwrap();
            assert_eq!(
                g.store.message_host_session(&msg.id, false).unwrap(),
                Some(first),
                "duplicate receipts cannot replace an existing handoff"
            );
            g.watching.get_mut(&msg.id).unwrap().again = true;
            d.delivered(&mut g, next_key, std::slice::from_ref(&msg.id), Some("pull")).unwrap();
        }
        append(&path, &seen::claude_peer(&msg.id, false));
        append(&path, &seen::claude_answer());
        d.check_seen(util::now_ms());
        let g = d.lock_inner();
        assert!(!g.watching.contains_key(&msg.id), "the model sighting removed the temporary watch");
        assert_eq!(
            g.store.message_host_session(&msg.id, false).unwrap(),
            Some(StoredHostSession { agent: agent::CLAUDE_CODE.into(), session_id: "receiver-next".into() })
        );
        assert_eq!(g.store.message_host_session(&msg.id, true).unwrap(), None);
        drop(g);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[tokio::test]
    async fn a_turn_its_person_took_after_its_model_saw_a_message_views_it_and_nothing_before_or_else_does() {
        let (d, bob) = with_bob();
        let team = d.team_id().unwrap();
        let unviewed = |d: &Daemon| -> HashSet<String> {
            let records = d.lock_inner().store.attention_messages(&team, &d.person, &d.machine).unwrap();
            records.into_iter().filter(|(.., unviewed)| *unviewed).map(|(r, ..)| r.message.id).collect()
        };
        // The island's first look: history before it is viewed.
        assert!(unviewed(&d).is_empty());
        let key = "claude-code:receiver";
        let address = d
            .register(Some(1), reg(key, agent::CLAUDE_CODE, Some("receiver"), Tier::Pull), GitInfo::default())
            .unwrap();
        // A turn of theirs before a message isn't one after it.
        let path = transcript(&d, key, &[seen::claude_human("先看看灵动岛")]);
        let hand = |body: &str, notify: bool| {
            let msg = Message { notify, ..from_bob(&address.address, body) };
            d.receive(bob.public(), msg.clone()).unwrap();
            d.delivered(&mut d.lock_inner(), key, std::slice::from_ref(&msg.id), Some("pull")).unwrap();
            msg.id
        };
        let round = || {
            let now = util::now_ms();
            d.check_seen(now);
            d.check_viewed(now);
        };
        let quiet = hand("routine background sync", false);
        append(&path, &seen::claude_peer(&quiet, false));
        append(&path, &seen::claude_answer());
        round();
        assert!(unviewed(&d).is_empty(), "ordinary agent mail without notify never enters island unviewed");
        let first = hand("which schema should we use?", true);
        append(&path, &seen::claude_peer(&first, false));
        append(&path, &seen::claude_answer());
        round();
        assert_eq!(statuses(&record(&d, &first)).last(), Some(&"seen_by_model"));
        assert_eq!(unviewed(&d), HashSet::from([first.clone()]), "its model saw it, its person didn't");
        // Another message, and its model's turn for it, aren't its person either.
        let second = hand("and the migration?", true);
        append(&path, &seen::claude_peer(&second, false));
        append(&path, &seen::claude_answer());
        append(&path, &seen::claude_turn_end());
        round();
        restart(&d);
        assert_eq!(unviewed(&d), HashSet::from([first.clone(), second.clone()]));
        assert_eq!(d.lock_inner().viewing.len(), 3, "kept through a restart");
        append(&path, &seen::claude_human("看过了，按第一种来"));
        round();
        assert!(unviewed(&d).is_empty(), "back in their session after both");
        assert!(d.lock_inner().viewing.is_empty());
        // Their turn read at once with its model's answer still comes after it; one that comes later waits for theirs.
        let third = hand("one more thing", true);
        append(&path, &seen::claude_peer(&third, false));
        append(&path, &seen::claude_answer());
        append(&path, &seen::claude_human("好"));
        let fourth = hand("and the last", true);
        append(&path, &seen::claude_peer(&fourth, false));
        append(&path, &seen::claude_answer());
        round();
        assert_eq!(unviewed(&d), HashSet::from([fourth.clone()]));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// A daemon for alex, in a team with bob (machine `xps`), whose key it returns.
    fn with_bob() -> (Arc<Daemon>, SecretKey) {
        let d = Arc::new(super::super::test_daemon(Config { person: Some("alex".into()), ..Default::default() }));
        let bob = crate::daemon::test_team(&d);
        (d, bob)
    }

    fn from_bob(to: &str, body: &str) -> Message {
        Message { from_agent: Some("codex".into()), sent_at: util::now_ms(), ..Message::plain("bob/web", to, body) }
    }

    /// How many of this process's open files are under `dir`.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn open_under(dir: &std::path::Path) -> usize {
        let dir = std::fs::canonicalize(dir).unwrap();
        #[cfg(target_os = "linux")]
        let open: Vec<PathBuf> = std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .flatten()
            .filter_map(|e| std::fs::read_link(e.path()).ok())
            .collect();
        #[cfg(target_os = "macos")]
        let open: Vec<PathBuf> = {
            use std::os::unix::ffi::OsStrExt;
            // SAFETY: getdtablesize takes nothing; fcntl(F_GETPATH) writes at most PATH_MAX bytes into `buf`.
            (0..unsafe { libc::getdtablesize() })
                .filter_map(|fd| {
                    let mut buf = [0u8; libc::PATH_MAX as usize];
                    (unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) } == 0).then(|| {
                        let path = std::ffi::CStr::from_bytes_until_nul(&buf).unwrap().to_bytes();
                        PathBuf::from(std::ffi::OsStr::from_bytes(path))
                    })
                })
                .collect()
        };
        open.iter().filter(|p| p.starts_with(&dir)).count()
    }

    /// However many sessions are watched, and for however long, no transcript is kept open between looks: what
    /// was appended is read and the file closed.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn watching_many_sessions_keeps_none_of_their_transcripts_open() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        d.register(Some(1), reg("codex:0", "codex", None, Tier::Pull), GitInfo::default()).unwrap();
        let dir = std::env::temp_dir().join(format!("reason-network-watch-many-{}", Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut paths = Vec::new();
        for i in 0..200u64 {
            let key = format!("{}:s{i}", agent::CLAUDE_CODE);
            let session = format!("s{i}");
            let reg = reg(&key, agent::CLAUDE_CODE, Some(&session), Tier::Push);
            let to = d.register(Some(i + 2), reg, GitInfo::default()).unwrap().address;
            let path = dir.join(format!("{session}.jsonl"));
            std::fs::write(&path, "{\"type\":\"user\",\"message\":{\"content\":\"earlier\"}}\n").unwrap();
            d.inner.lock().unwrap().live.get_mut(&key).unwrap().transcript = Some(path.clone());
            let id =
                d.send("codex:0".into(), &to, "hi", None, true, false, None, Vec::new()).await.unwrap().ids[0].clone();
            d.handle(i + 2, Request::Delivered { key, ids: vec![id], via: Some("push".into()) }).await.unwrap();
            paths.push(path);
        }
        assert_eq!(d.inner.lock().unwrap().watching.len(), 200);
        for round in 0..20 {
            for path in &paths {
                append(path, &format!("{{\"type\":\"assistant\",\"message\":{{\"content\":\"step {round}\"}}}}"));
            }
            d.check_seen(util::now_ms());
            assert_eq!(open_under(&dir), 0, "round {round}");
        }
        assert_eq!(d.inner.lock().unwrap().watching.len(), 200, "still watched: none of them was seen");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_message_handed_to_a_session_is_seen_by_the_model_once_its_transcript_shows_it() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        d.register(Some(1), reg("codex:1", "codex", None, Tier::Pull), GitInfo::default()).unwrap();
        let to = d
            .register(Some(2), reg("claude-code:s1", agent::CLAUDE_CODE, Some("s1"), Tier::Push), GitInfo::default())
            .unwrap()
            .address;
        let path = transcript(&d, "claude-code:s1", &[r#"{"type":"user","message":{"content":"earlier"}}"#.into()]);
        let id = d.send("codex:1".into(), &to, "hi", None, true, false, None, Vec::new()).await.unwrap().ids[0].clone();
        // The session's own reason-network mcp posted it into Claude Code's socket.
        let ids = vec![id.clone()];
        d.handle(2, Request::Delivered { key: "claude-code:s1".into(), ids, via: Some("push".into()) }).await.unwrap();
        let r = record(&d, &id);
        assert_eq!(
            (r.status.as_str(), r.delivery_method.as_deref()),
            ("handed_to_session", Some("session_subprocess"))
        );
        assert_eq!(
            r.timeline.last().unwrap().evidence,
            "the session's own reason-network mcp wrote it into its Claude Code messaging socket"
        );
        assert!(d.inner.lock().unwrap().store.unread(&to).unwrap().is_empty(), "out of its mailbox");
        // Not in the transcript yet: handed, not seen.
        assert!(d.check_seen(util::now_ms()).is_empty());
        assert_eq!(record(&d, &id).status, "handed_to_session");
        // Someone quoting the id isn't Claude Code delivering it; its peer record is.
        let quoted =
            serde_json::json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": id }] } });
        append(&path, &quoted.to_string());
        d.check_seen(util::now_ms());
        assert_eq!(record(&d, &id).status, "handed_to_session");
        append(&path, &seen::claude_peer(&id, false));
        // In front of its model, which hasn't gone on from it yet (its turn may still fail).
        d.check_seen(util::now_ms());
        assert_eq!(record(&d, &id).status, "handed_to_session");
        append(&path, &seen::claude_answer());
        d.check_seen(util::now_ms());
        let r = record(&d, &id);
        assert_eq!(statuses(&r), ["sending", "received", "handed_to_session", "seen_by_model"]);
        let evidence = &r.timeline.last().unwrap().evidence;
        assert_eq!(
            evidence,
            &format!(
                "{}:3: Claude Code's record of a message from another session (origin.kind = peer)",
                path.display()
            )
        );
        assert!(!d.inner.lock().unwrap().watching.contains_key(&id), "no longer looked for");

        // Codex: its hook printed it; the thread's session file shows it.
        d.register(Some(3), reg("codex:t1", "codex", Some("t1"), Tier::Push), GitInfo::default()).unwrap();
        let codex_to = d.inner.lock().unwrap().live["codex:t1"].name.clone();
        let file = transcript(&d, "codex:t1", &[r#"{"type":"session_meta","payload":{"id":"t1"}}"#.into()]);
        let id = d
            .send("codex:1".into(), &format!("{}/{codex_to}", d.person), "hi", None, true, false, None, Vec::new())
            .await
            .unwrap()
            .ids[0]
            .clone();
        let ids = vec![id.clone()];
        d.handle(3, Request::Delivered { key: "codex:t1".into(), ids, via: Some("hook".into()) }).await.unwrap();
        assert_eq!(record(&d, &id).delivery_method.as_deref(), Some("hooks"));
        d.check_seen(util::now_ms());
        assert_eq!(record(&d, &id).status, "handed_to_session");
        let line = serde_json::json!({ "type": "response_item", "payload": { "type": "message", "role": "developer", "content": [{ "type": "input_text", "text": format!("<reason-message id=\"{id}\">") }] } });
        append(&file, &line.to_string());
        d.check_seen(util::now_ms());
        // In its file, but its model hasn't gone on from it yet (a turn aborted at once never does).
        assert_eq!(record(&d, &id).status, "handed_to_session");
        append(&file, r#"{"type":"event_msg","payload":{"type":"turn_aborted","reason":"interrupted"}}"#);
        d.check_seen(util::now_ms());
        assert_eq!(record(&d, &id).status, "handed_to_session");
        assert!(d.inner.lock().unwrap().watching[&id].progress.shown.is_some(), "kept, with where it waits");
        append(&file, r#"{"type":"response_item","payload":{"type":"custom_tool_call","name":"exec"}}"#);
        d.check_seen(util::now_ms());
        let r = record(&d, &id);
        assert_eq!(r.status, "seen_by_model");
        assert_eq!(
            r.timeline.last().unwrap().evidence,
            format!("{}:2: in the Codex session's file, and its model went on from it", file.display())
        );
    }

    #[tokio::test]
    async fn a_reply_is_recorded_after_its_model_saw_what_it_answers() {
        let (d, _) = with_bob();
        let key = "claude-code:quick";
        d.register(Some(2), reg(key, agent::CLAUDE_CODE, Some("quick"), Tier::Push), GitInfo::default()).unwrap();
        d.register(Some(3), reg("codex:asker", "codex", Some("asker"), Tier::Pull), GitInfo::default()).unwrap();
        let (to, asker) = {
            let g = d.inner.lock().unwrap();
            (format!("{}/{}", d.person, g.live[key].name), format!("{}/{}", d.person, g.live["codex:asker"].name))
        };
        let path = transcript(&d, key, &[r#"{"type":"user","message":{"role":"user","content":"hello"}}"#.into()]);
        let id =
            d.send("codex:asker".into(), &to, "which branch?", None, true, false, None, Vec::new()).await.unwrap().ids
                [0]
            .clone();
        d.handle(2, Request::Delivered { key: key.into(), ids: vec![id.clone()], via: Some("push".into()) })
            .await
            .unwrap();
        // It answers before the next look: what it answers is looked for first.
        append(&path, &seen::claude_peer(&id, false));
        d.send(key.into(), &asker, "main", Some(id.clone()), true, false, None, Vec::new()).await.unwrap();
        let r = record(&d, &id);
        assert_eq!(statuses(&r), ["sending", "received", "handed_to_session", "seen_by_model", "replied"]);
        assert!(!d.inner.lock().unwrap().watching.contains_key(&id), "no longer looked for");
    }

    /// Claude Code's record that a bypassPermissions session holds `msgs`, written into its socket together: its preview
    /// is the first line's first 120 characters.
    fn held_record(msgs: &[Message]) -> String {
        let origin = |_: &Message| crate::render::Origin::Machine("laptop".into());
        let text = crate::render::for_agent(msgs, origin, Some(agent::CLAUDE_CODE), true);
        let preview: String = text.lines().next().unwrap().chars().take(120).collect();
        let said = format!(
            "Held peer message \u{2014} from an unidentified session; preview: \u{ab}{preview}\u{bb} \u{2026} \u{2014} not \
             delivered to Claude (1 held). The sender did not attest its permission mode and this session bypasses prompts."
        );
        serde_json::json!({ "type": "system", "subtype": "informational", "content": said, "level": "warning" })
            .to_string()
    }

    #[tokio::test]
    async fn a_hold_the_daemon_didnt_see_coming_is_known_by_claudes_own_record_for_all_that_went_in_with_it() {
        let (d, bob) = with_bob();
        // A new session: no transcript yet when the daemon writes to its socket, so how it takes messages isn't known.
        let to = claude_without_mcp(&d, "s9");
        let msgs: Vec<Message> = (0..4).map(|n| from_bob(&to, &format!("part {n}"))).collect();
        for m in &msgs {
            d.receive(bob.public(), m.clone()).unwrap();
        }
        let ids: Vec<String> = msgs.iter().map(|m| m.id.clone()).collect();
        d.posted(&mut d.inner.lock().unwrap(), "claude-code:s9", &ids, None, None);
        // Claude Code holds them all, and begins its transcript with that: its preview, the first line's first 120
        // characters, names only the first few.
        let held = held_record(&msgs);
        assert!(held.contains(&ids[0]) && !held.contains(&ids[3]), "{held}");
        let path = transcript(
            &d,
            "claude-code:s9",
            &[r#"{"type":"permission-mode","permissionMode":"bypassPermissions"}"#.into(), held],
        );
        let notices = d.check_seen(util::now_ms());
        for id in &ids {
            let r = record(&d, id);
            assert_eq!(statuses(&r), ["received", "handed_to_session", "held_by_host"], "{id}");
            let evidence = &r.timeline[2].evidence;
            assert!(
                evidence.contains(&format!("{}:2: Claude Code's record that it holds it", path.display())),
                "{evidence}"
            );
            // This session's settings can't all be read (its process isn't known): how long it keeps them isn't either.
            assert!(evidence.contains("how long it keeps it isn't known"), "{evidence}");
        }
        // Bob was told they were handed over: he is told they are held, waiting for alex, on his machine (nothing to do
        // meanwhile); nothing about when they are dropped.
        let [(machine, notice)] = notices.as_slice() else { panic!("{} notices", notices.len()) };
        assert_eq!(*machine, bob.public());
        assert_eq!((notice.from.as_str(), notice.to.as_str()), (to.as_str(), "bob/web"));
        assert!(!notice.notify && !notice.wake, "it needs nothing of him");
        assert_eq!(notice.reply_to.as_deref(), Some(ids[0].as_str()));
        assert_eq!(
            notice.body,
            format!(
                "Reason Network: your messages {} to {to} are held unread: Claude Code holds them for alex's approval, as \
                 the session skips permission prompts; how long it keeps them isn't known: not all of that session's \
                 settings could be read.",
                ids.join(", ")
            )
        );
        // Then it isn't said to have dropped them, however long they wait: a session's own settings may keep them.
        assert!(d.check_seen(util::now_ms() + 3_600_000).is_empty());
        assert!(ids.iter().all(|id| record(&d, id).status == "held_by_host"));

        // Where all of a session's settings could be read, its sender is told how long it keeps it.
        let hold =
            Hold { expires: Some(Duration::from_secs(60)), known: true, why: "the session skips permission prompts" };
        let told = d.tell_held(&mut d.inner.lock().unwrap(), &ids[..1], &hold, 0);
        let body = &told[0].1.body;
        assert!(body.ends_with("prompts, and drops it unless alex approves it within 1 minute."), "{body}");
        let hold = Hold { expires: None, known: true, why: "its settings hold messages from other sessions" };
        let told = d.tell_held(&mut d.inner.lock().unwrap(), &ids[..1], &hold, 0);
        let body = &told[0].1.body;
        assert!(body.ends_with("sessions; it keeps it until alex approves it."), "{body}");

        // One approved by the time the daemon looks: held, then seen, and its sender isn't told of a hold that is over.
        let to = claude_without_mcp(&d, "s10");
        let msg = from_bob(&to, "and this");
        d.receive(bob.public(), msg.clone()).unwrap();
        d.posted(&mut d.inner.lock().unwrap(), "claude-code:s10", std::slice::from_ref(&msg.id), None, None);
        let lines = [held_record(std::slice::from_ref(&msg)), seen::claude_peer(&msg.id, false), seen::claude_answer()];
        transcript(&d, "claude-code:s10", &lines);
        assert!(d.check_seen(util::now_ms()).is_empty());
        assert_eq!(statuses(&record(&d, &msg.id)), ["received", "handed_to_session", "held_by_host", "seen_by_model"]);
    }

    #[tokio::test]
    async fn a_message_claude_code_holds_expires_after_its_deadline_and_its_sender_is_told() {
        let (d, bob) = with_bob();
        // A Claude Code session open since before setup: no MCP server of its own, so the daemon writes to its socket.
        let to = claude_without_mcp(&d, "s2");
        let session = to.split_once('/').unwrap().1.to_string();
        let path =
            transcript(&d, "claude-code:s2", &[r#"{"type":"user","permissionMode":"bypassPermissions"}"#.into()]);
        let msg = from_bob(&to, "can you check the schema?");
        d.receive(bob.public(), msg.clone()).unwrap();
        let hold =
            Hold { expires: Some(Duration::from_secs(300)), known: true, why: "the session skips permission prompts" };
        let posted = util::now_ms();
        post(&d, "claude-code:s2", std::slice::from_ref(&msg.id), &hold);
        let r = record(&d, &msg.id);
        assert_eq!(statuses(&r), ["received", "handed_to_session", "held_by_host"]);
        assert_eq!(r.delivery_method.as_deref(), Some("daemon_direct"));
        assert!(r.timeline[2].evidence.contains("within 5 minutes (dialogExpiry)"), "{}", r.timeline[2].evidence);
        // No island is up here (no heartbeat): the banner is the reminder, or it would be dropped unseen.
        let popped = d.popped.lock().unwrap().clone();
        assert!(
            popped.iter().any(|(title, body)| title == "去 CC 批准 bob 的消息"
                && body == &format!("在 {session} 里，5 分钟内不批准就丢弃")),
            "{popped:?}"
        );
        // Within the deadline (and the grace after it), nothing changes.
        assert!(d.check_seen(posted + 5 * MINUTE).is_empty());
        assert_eq!(record(&d, &msg.id).status, "held_by_host");
        // Past it, and still not in the transcript: expired, and bob's session is told, on his machine.
        let notices = d.check_seen(posted + 6 * MINUTE);
        let r = record(&d, &msg.id);
        assert_eq!(r.status, "expired");
        let evidence = &r.timeline.last().unwrap().evidence;
        let read = format!(
            "not in {}, read through from where it ended when the message was handed over, 5 minutes",
            path.display()
        );
        assert!(evidence.starts_with(&read), "{evidence}");
        let [(machine, notice)] = notices.as_slice() else { panic!("{} notices", notices.len()) };
        assert_eq!(*machine, bob.public());
        assert_eq!((notice.from.as_str(), notice.to.as_str()), (to.as_str(), "bob/web"));
        assert!(notice.notify && notice.wake);
        assert_eq!(notice.reply_to.as_deref(), Some(msg.id.as_str()));
        assert_eq!(
            notice.body,
            format!(
                "Reason Network: your message {} to {to} expired unread. Claude Code held it for alex's approval, as the \
                 session skips permission prompts, and dropped it when nobody approved it within 5 minutes. Send it \
                 again later, or to another of their sessions.",
                msg.id
            )
        );
        {
            // In the outbox for bob's machine (an older engine shows it too: it takes it for a message), and recorded
            // as a notice, not as something the session sent.
            let g = d.inner.lock().unwrap();
            let outbox = g.store.outbox_for(&bob.public().to_string(), 0, util::now_ms()).unwrap();
            assert_eq!(outbox.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), [notice.id.as_str()]);
            let sent = g.store.record_by_id(&notice.id).unwrap().unwrap();
            assert_eq!((sent.direction, sent.status.as_str()), (Direction::Outgoing, "notice"));
            assert!(
                g.store.sent_by_session(std::slice::from_ref(&to), None, 10).unwrap().is_empty(),
                "not among what the session sent"
            );
            assert_eq!(sent.root_id, r.root_id, "in the same thread");
            // Still looked for, should its user approve it after all; told once.
            assert!(g.watching[&msg.id].held.as_ref().unwrap().expired);
            assert!(saved(&g.store)[&msg.id].held.as_ref().unwrap().expired, "kept across a restart");
        }
        assert!(d.check_seen(posted + 7 * MINUTE).is_empty());
        // Approved late after all: seen, with where.
        append(&path, &seen::claude_peer(&msg.id, true));
        append(&path, &seen::claude_answer());
        d.check_seen(posted + 8 * MINUTE);
        assert_eq!(
            statuses(&record(&d, &msg.id)),
            ["received", "handed_to_session", "held_by_host", "expired", "seen_by_model"]
        );

        // A notice that expires the same way isn't answered with another one.
        let echo =
            Message { body: format!("{NOTICE}your message 01X to bob/web expired unread."), ..from_bob(&to, "") };
        d.receive(bob.public(), echo.clone()).unwrap();
        let posted = util::now_ms();
        post(&d, "claude-code:s2", std::slice::from_ref(&echo.id), &hold);
        assert!(d.check_seen(posted + 6 * MINUTE).is_empty());
        assert_eq!(record(&d, &echo.id).status, "expired");
    }

    #[tokio::test]
    async fn the_sender_here_of_a_message_claude_code_dropped_gets_a_notice_not_mail() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        let sender = d.register(Some(1), reg("codex:1", "codex", None, Tier::Pull), GitInfo::default()).unwrap();
        let to = claude_without_mcp(&d, "s3");
        transcript(&d, "claude-code:s3", &[]);
        let ids = d.send("codex:1".into(), &to, "first", None, true, false, None, Vec::new()).await.unwrap().ids;
        let more = d.send("codex:1".into(), &to, "second", None, true, false, None, Vec::new()).await.unwrap().ids;
        let ids = [ids, more].concat();
        let hold =
            Hold { expires: Some(Duration::from_secs(60)), known: true, why: "the session skips permission prompts" };
        let posted = util::now_ms();
        post(&d, "claude-code:s3", &ids, &hold);
        // Nothing to send to another machine: one notice for both, kept here for its person, on their screen; not in
        // the sender's mailbox, so not handed to its model.
        assert!(d.check_seen(posted + 2 * MINUTE).is_empty());
        let g = d.inner.lock().unwrap();
        assert!(g.store.unread(&sender.address).unwrap().is_empty());
        let filter = MessageFilter { status: Some("notice".into()), ..Default::default() };
        let kept = g.store.messages(&filter).unwrap();
        let [notice] = kept.as_slice() else { panic!("{kept:?}") };
        assert_eq!(notice.stage, "notice");
        let notice = &notice.message;
        assert_eq!((notice.from.as_str(), notice.to.as_str()), (to.as_str(), sender.address.as_str()));
        let popped = d.popped.lock().unwrap().clone();
        assert!(
            popped.iter().any(|(title, body)| {
                let person = to.split('/').next().unwrap();
                title == &format!("发给 {person} 的消息过期了")
                    && body == "对方 1 分钟内没批准，已丢弃。稍后重发，或换个会话发"
            }),
            "{popped:?}"
        );
        assert!(notice.body.starts_with("Reason Network: your messages "), "{}", notice.body);
        assert!(notice.body.contains(&format!(" to {to} expired unread.")), "{}", notice.body);
        assert!(ids.iter().all(|id| notice.body.contains(id.as_str())), "{}", notice.body);
        assert!(notice.body.contains("within 1 minute."), "{}", notice.body);
        for id in &ids {
            assert_eq!(g.store.record_by_id(id).unwrap().unwrap().status, "expired");
        }
        assert!(
            g.store.sent_by_session(std::slice::from_ref(&to), None, 10).unwrap().is_empty(),
            "not among what the session sent"
        );
    }

    #[tokio::test]
    async fn check_inbox_hands_messages_over_and_claudes_tool_result_shows_the_model_read_them() {
        let (d, bob) = with_bob();
        // A Claude Code session whose reason-network mcp can't push: it checks its inbox.
        d.register(Some(1), reg("claude-code:s4", agent::CLAUDE_CODE, Some("s4"), Tier::Pull), GitInfo::default())
            .unwrap();
        let to = format!("alex/{}", d.inner.lock().unwrap().live["claude-code:s4"].name);
        let path = transcript(&d, "claude-code:s4", &[]);
        let msg = from_bob(&to, "status?");
        d.receive(bob.public(), msg.clone()).unwrap();
        // `check_inbox` peeks: nothing is claimed until its client says it handed them over.
        let inbox = d.inbox("claude-code:s4".into(), 0, true).await.unwrap();
        assert_eq!(inbox.messages.len(), 1);
        assert_eq!(record(&d, &msg.id).status, "received");
        let ids = vec![msg.id.clone()];
        d.handle(1, Request::Delivered { key: "claude-code:s4".into(), ids, via: Some("pull".into()) }).await.unwrap();
        let r = record(&d, &msg.id);
        assert_eq!((r.status.as_str(), r.delivery_method.as_deref()), ("handed_to_session", Some("pull")));
        assert_eq!(r.timeline.last().unwrap().evidence, "check_inbox returned it to the agent as the tool's result");
        assert!(d.inbox("claude-code:s4".into(), 0, true).await.unwrap().messages.is_empty());
        d.check_seen(util::now_ms());
        assert_eq!(record(&d, &msg.id).status, "handed_to_session");
        append(&path, &seen::claude_tool_result(&msg.id));
        append(&path, &seen::claude_answer());
        d.check_seen(util::now_ms());
        let r = record(&d, &msg.id);
        assert_eq!(statuses(&r), ["received", "handed_to_session", "seen_by_model"]);
        assert_eq!(r.timeline[2].evidence, format!("{}:1: Claude Code's record of a tool result", path.display()));

        // `listen` (the CLI) takes them out of the mailbox too; its agent's records aren't read.
        d.hook(HookCall {
            agent: "cli".into(),
            event: "stop".into(),
            session_id: "notes".into(),
            cwd: Some("/work/api".into()),
            pid: None,
            mail: false,
            transcript: None,
            doing: None,
            name: Some("notes".into()),
            dirs: Vec::new(),
            from_host: true,
            bubbles: Vec::new(),
            typed: false,
        })
        .await
        .unwrap();
        let msg = from_bob("alex/notes", "fyi");
        d.receive(bob.public(), msg.clone()).unwrap();
        let ids = vec![msg.id.clone()];
        d.handle(1, Request::Delivered { key: "cli:notes".into(), ids, via: Some("listen".into()) }).await.unwrap();
        // Printed is read: what runs the mailbox has it, and its sender hears so.
        let r = record(&d, &msg.id);
        assert_eq!(statuses(&r), ["received", "handed_to_session", "seen_by_model"]);
        assert_eq!(r.timeline[1].evidence, "reason-network listen printed it");
        assert_eq!(r.timeline[2].evidence_kind.as_deref(), Some("read_by_listen"));
        assert_eq!((r.stage.as_str(), crate::progress::told(&r.status)), ("read", "read"));
        assert!(!d.inner.lock().unwrap().watching.contains_key(&msg.id));
        // Handed over again (a client repeating itself): it stays as it is.
        let ids = vec![msg.id.clone()];
        d.handle(1, Request::Delivered { key: "cli:notes".into(), ids, via: Some("listen".into()) }).await.unwrap();
        assert_eq!(statuses(&record(&d, &msg.id)).len(), 3);
    }

    #[tokio::test]
    async fn a_message_approved_while_the_daemon_was_down_is_found_however_much_the_transcript_grew() {
        let (d, bob) = with_bob();
        let to = claude_without_mcp(&d, "s5");
        let path =
            transcript(&d, "claude-code:s5", &[r#"{"type":"user","permissionMode":"bypassPermissions"}"#.into()]);
        let msg = from_bob(&to, "can you check the schema?");
        d.receive(bob.public(), msg.clone()).unwrap();
        let hold =
            Hold { expires: Some(Duration::from_secs(300)), known: true, why: "the session skips permission prompts" };
        let posted = util::now_ms();
        post(&d, "claude-code:s5", std::slice::from_ref(&msg.id), &hold);
        assert!(d.check_seen(posted + MINUTE).is_empty());
        // The daemon stops. Meanwhile its user approves it, and the session works on, writing over 2 MiB.
        append(&path, &seen::claude_peer(&msg.id, false));
        let filler = serde_json::json!({ "type": "assistant", "message": { "content": "x".repeat(1000) } }).to_string();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut f| std::io::Write::write_all(&mut f, format!("{filler}\n").repeat(3000).as_bytes()))
            .unwrap();
        // Out of reach of a reader that starts at the end, as a new one does.
        assert!(
            seen::look(&path, &mut Tail::default(), agent::CLAUDE_CODE, &msg.id, false, &mut Default::default())
                .sighting
                .is_none()
        );
        // After the restart, past the deadline: read on from where it got to, so seen, not expired.
        restart(&d);
        assert!(d.check_seen(posted + 6 * MINUTE).is_empty(), "nobody is told it expired");
        let r = record(&d, &msg.id);
        assert_eq!(statuses(&r), ["received", "handed_to_session", "held_by_host", "seen_by_model"]);
        assert!(r.timeline[3].evidence.starts_with(&format!("{}:2: ", path.display())), "{}", r.timeline[3].evidence);
        assert!(
            d.inner.lock().unwrap().store.outbox_for(&bob.public().to_string(), 0, util::now_ms()).unwrap().is_empty()
        );
    }

    #[tokio::test]
    async fn a_held_message_stays_held_while_its_transcript_cant_be_read_through_since_it_was_handed_over() {
        let (d, bob) = with_bob();
        let to = claude_without_mcp(&d, "s6");
        let path =
            transcript(&d, "claude-code:s6", &[r#"{"type":"user","permissionMode":"bypassPermissions"}"#.into()]);
        let hold =
            Hold { expires: Some(Duration::from_secs(60)), known: true, why: "the session skips permission prompts" };
        let msg = from_bob(&to, "one");
        d.receive(bob.public(), msg.clone()).unwrap();
        let posted = util::now_ms();
        post(&d, "claude-code:s6", std::slice::from_ref(&msg.id), &hold);
        // Gone (or unreadable) at the deadline: nothing can be said.
        let kept = path.with_extension("kept");
        std::fs::rename(&path, &kept).unwrap();
        assert!(d.check_seen(posted + 2 * MINUTE).is_empty());
        assert_eq!(record(&d, &msg.id).status, "held_by_host");
        // Back, with a line still being written: it may be the one.
        std::fs::rename(&kept, &path).unwrap();
        let line = seen::claude_peer(&Ulid::generate().to_string(), false);
        let (half, rest) = line.split_at(line.len() / 2);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut f| std::io::Write::write_all(&mut f, half.as_bytes()))
            .unwrap();
        assert!(d.check_seen(posted + 3 * MINUTE).is_empty());
        assert_eq!(record(&d, &msg.id).status, "held_by_host");
        // Written out, and another message's: now all of it has been read, and it isn't there.
        append(&path, rest);
        assert_eq!(d.check_seen(posted + 4 * MINUTE).len(), 1);
        assert_eq!(record(&d, &msg.id).status, "expired");

        // Handed over before its transcript was known, a transcript too long to read whole the first time: where to read
        // from isn't known, so it is never called expired. (One read from its first byte is all read.)
        let filler =
            serde_json::json!({ "type": "assistant", "message": { "content": "x".repeat(64 << 10) } }).to_string();
        for _ in 0..(3 << 20) / (64 << 10) {
            append(&path, &filler);
        }
        let other = from_bob(&to, "two");
        d.receive(bob.public(), other.clone()).unwrap();
        d.inner.lock().unwrap().live.get_mut("claude-code:s6").unwrap().transcript = None;
        let posted = util::now_ms();
        d.posted(&mut d.inner.lock().unwrap(), "claude-code:s6", std::slice::from_ref(&other.id), Some(&hold), None);
        d.inner.lock().unwrap().live.get_mut("claude-code:s6").unwrap().transcript = Some(path.clone());
        assert!(d.check_seen(posted + 2 * MINUTE).is_empty());
        assert!(d.check_seen(posted + 3 * MINUTE).is_empty());
        assert_eq!(record(&d, &other.id).status, "held_by_host");
        // Though it is still found if it turns up.
        append(&path, &seen::claude_peer(&other.id, true));
        append(&path, &seen::claude_answer());
        d.check_seen(posted + 4 * MINUTE);
        assert_eq!(record(&d, &other.id).status, "seen_by_model");
    }

    #[tokio::test]
    async fn a_sender_here_waiting_in_check_inbox_isnt_handed_a_notice() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        d.register(Some(1), reg("codex:1", "codex", None, Tier::Pull), GitInfo::default()).unwrap();
        let to = claude_without_mcp(&d, "s7");
        transcript(&d, "claude-code:s7", &[]);
        let ids = d.send("codex:1".into(), &to, "hi", None, true, false, None, Vec::new()).await.unwrap().ids;
        let hold =
            Hold { expires: Some(Duration::from_secs(60)), known: true, why: "the session skips permission prompts" };
        let posted = util::now_ms();
        post(&d, "claude-code:s7", &ids, &hold);
        let waiting = tokio::spawn({
            let d = d.clone();
            async move { d.inbox("codex:1".into(), 60, true).await }
        });
        while !d.inner.lock().unwrap().polling.contains_key("codex:1") {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        d.check_seen(posted + 2 * MINUTE);
        assert_eq!(record(&d, &ids[0]).status, "expired");
        // Its wait goes on: the notice is its person's, not its model's.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!waiting.is_finished());
        d.inner.lock().unwrap().live.get_mut("codex:1").unwrap().stop_gen += 1;
        d.arrived.notify_waiters();
        let inbox = tokio::time::timeout(Duration::from_secs(5), waiting).await.expect("ended").unwrap().unwrap();
        assert!(inbox.messages.is_empty(), "{:?}", inbox.messages);
    }

    /// A teammate's message waiting in the inbox (routed to no session), as routing leaves it.
    fn in_inbox(d: &Daemon, msg: &Message) {
        let g = d.inner.lock().unwrap();
        let context = d.message_context(
            &g,
            msg,
            Direction::Incoming,
            Some("xps".into()),
            Some(d.machine.clone()),
            msg.to.clone(),
        );
        g.store.record(&mut msg.clone(), false, false, &context).unwrap();
        g.store
            .route_message(&msg.id, &MessageRoute { recipient_project: Some("api".into()), ..Default::default() })
            .unwrap();
        let why = Why::new("no_session", "no session open in the project");
        g.store.status(&msg.id, "inbox", util::now_ms(), &why).unwrap();
    }

    #[tokio::test]
    async fn a_message_given_to_a_session_from_the_inbox_is_handed_over_only_once_shown_and_seen_once_written_down() {
        let (d, _bob) = with_bob();
        // A Claude Code session with its own reason-network mcp, connected.
        let claude = d
            .register(Some(1), reg("claude-code:s8", agent::CLAUDE_CODE, Some("s8"), Tier::Push), GitInfo::default())
            .unwrap()
            .address;
        let (tx, mut pushed) = tokio::sync::mpsc::unbounded_channel();
        d.conns.lock().unwrap().insert(1, tx);
        let path = transcript(&d, "claude-code:s8", &[]);
        let msg = from_bob("alex/api", "who owns the schema?");
        in_inbox(&d, &msg);
        let sent = d.inbox_assign(&msg.id, &claude).await.unwrap();
        assert_eq!(sent.state, "pushed");
        // Chosen and on its way, not handed over, nor read.
        let r = record(&d, &msg.id);
        assert_eq!((r.status.as_str(), r.read_at), ("assigned", None));
        assert!(!statuses(&r).contains(&"handed_to_session"));
        let Event::Deliver { key, ids, .. } = serde_json::from_str(&pushed.recv().await.unwrap()).unwrap() else {
            panic!("expected Event::Deliver");
        };
        assert_eq!((key.as_str(), ids.as_slice()), ("claude-code:s8", std::slice::from_ref(&msg.id)));
        // Its client wrote it into the session: handed over, with how.
        d.handle(1, Request::Delivered { key, ids, via: Some("push".into()) }).await.unwrap();
        let r = record(&d, &msg.id);
        assert_eq!(
            (r.status.as_str(), r.delivery_method.as_deref()),
            ("handed_to_session", Some("session_subprocess"))
        );
        assert!(r.read_at.is_some(), "out of the mailbox");
        d.check_seen(util::now_ms());
        assert_eq!(record(&d, &msg.id).status, "handed_to_session");
        append(&path, &seen::claude_peer(&msg.id, false));
        append(&path, &seen::claude_answer());
        d.check_seen(util::now_ms());
        assert_eq!(
            statuses(&record(&d, &msg.id)),
            ["received", "inbox", "assigned", "handed_to_session", "seen_by_model"]
        );

        // A session that checks its inbox: assigned, and handed over only when check_inbox returns it.
        d.register(Some(2), reg("codex:t8", "codex", Some("t8"), Tier::Pull), GitInfo::default()).unwrap();
        let codex = format!("alex/{}", d.inner.lock().unwrap().live["codex:t8"].name);
        let msg = from_bob("alex/api", "and the migration?");
        in_inbox(&d, &msg);
        assert_eq!(d.inbox_assign(&msg.id, &codex).await.unwrap().state, "queued");
        assert_eq!(record(&d, &msg.id).status, "assigned");
        let inbox = d.inbox("codex:t8".into(), 0, true).await.unwrap();
        assert_eq!(inbox.messages.len(), 1);
        assert_eq!(record(&d, &msg.id).status, "assigned");
        let ids = vec![msg.id.clone()];
        d.handle(2, Request::Delivered { key: "codex:t8".into(), ids, via: Some("pull".into()) }).await.unwrap();
        let r = record(&d, &msg.id);
        assert_eq!((r.status.as_str(), r.delivery_method.as_deref()), ("handed_to_session", Some("pull")));
    }

    // Where project routing (`route`) meets delivery status and the inbox. The test daemon's catch-all project `all`
    // holds every session, so bob's `alex/all` is routed as a message to a project.

    #[tokio::test]
    async fn a_project_message_routed_to_a_session_is_handed_over_and_seen_as_any_other() {
        let (d, bob) = with_bob();
        let claude = d
            .register(Some(1), reg("claude-code:p1", agent::CLAUDE_CODE, Some("p1"), Tier::Push), GitInfo::default())
            .unwrap()
            .address;
        let (tx, mut pushed) = tokio::sync::mpsc::unbounded_channel();
        d.conns.lock().unwrap().insert(1, tx);
        let path = transcript(&d, "claude-code:p1", &[]);
        let msg = from_bob("alex/all", "who owns the schema?");
        assert_eq!(d.receive(bob.public(), msg.clone()).unwrap().0, "pushed");
        let r = record(&d, &msg.id);
        assert_eq!(
            (r.delivered_session.as_deref(), r.selection.as_deref()),
            (Some(claude.as_str()), Some("only_session"))
        );
        // Pushed, not yet handed over: that is its client's word, then the transcript's.
        assert_eq!((r.status.as_str(), r.read_at), ("received", None));
        let Event::Deliver { key, ids, .. } = serde_json::from_str(&pushed.recv().await.unwrap()).unwrap() else {
            panic!("expected Event::Deliver");
        };
        d.handle(1, Request::Delivered { key, ids, via: Some("push".into()) }).await.unwrap();
        assert_eq!(record(&d, &msg.id).status, "handed_to_session");
        append(&path, &seen::claude_peer(&msg.id, false));
        append(&path, &seen::claude_answer());
        d.check_seen(util::now_ms());
        assert_eq!(statuses(&record(&d, &msg.id)), ["received", "handed_to_session", "seen_by_model"]);
    }

    #[tokio::test]
    async fn a_project_message_in_the_inbox_is_listed_there_and_handled_by_its_actions() {
        let (d, bob) = with_bob();
        // No session in the project: each of these waits in alex's inbox.
        let msgs: Vec<Message> =
            ["assign me", "answer me", "ignore me"].iter().map(|b| from_bob("alex/all", b)).collect();
        for m in &msgs {
            assert_eq!(d.receive(bob.public(), m.clone()).unwrap().0, "inbox");
        }
        // As the message window's inbox page lists it.
        let filter =
            MessageFilter { direction: Some(Direction::Incoming), status: Some("inbox".into()), ..Default::default() };
        let listed: Vec<MessageRecord> =
            serde_json::from_value(d.handle(1, Request::Messages { filter }).await.unwrap()).unwrap();
        let mut ids: Vec<&str> = listed.iter().map(|r| r.message.id.as_str()).collect();
        ids.sort();
        let mut want: Vec<&str> = msgs.iter().map(|m| m.id.as_str()).collect();
        want.sort();
        assert_eq!(ids, want);
        // Handed to a session that opened since.
        d.register(Some(2), reg("codex:p2", "codex", Some("p2"), Tier::Pull), GitInfo::default()).unwrap();
        let codex = format!("alex/{}", d.inner.lock().unwrap().live["codex:p2"].name);
        assert_eq!(d.inbox_assign(&msgs[0].id, &codex).await.unwrap().state, "queued");
        let r = record(&d, &msgs[0].id);
        assert_eq!((r.status.as_str(), r.delivered_session.as_deref()), ("assigned", Some(codex.as_str())));
        assert_eq!(r.recipient.project.as_deref(), Some("all"));
        // Answered by alex: to bob's session that sent it, on his machine, though this one has no word of it (no
        // network here): it waits in the outbox for that machine, and the message is handled.
        let sent = d.inbox_reply(&msgs[1].id, "on it").await.unwrap();
        let got = &sent.recipients[0];
        assert_eq!((got.address.as_str(), got.state.as_str()), ("bob/web", "queued"), "{}", got.note);
        assert_ne!(record(&d, &msgs[1].id).status, "inbox");
        // Ignored.
        d.inbox_ignore(&msgs[2].id).await.unwrap();
        assert_eq!(record(&d, &msgs[2].id).status, "ignored");
    }

    #[tokio::test]
    async fn a_project_message_claude_code_drops_is_reported_to_its_sender() {
        let (d, bob) = with_bob();
        let to = claude_without_mcp(&d, "p3");
        transcript(&d, "claude-code:p3", &[]);
        let msg = from_bob("alex/all", "can you check the schema?");
        d.receive(bob.public(), msg.clone()).unwrap();
        assert_eq!(record(&d, &msg.id).delivered_session.as_deref(), Some(to.as_str()));
        let hold =
            Hold { expires: Some(Duration::from_secs(300)), known: true, why: "the session skips permission prompts" };
        let posted = util::now_ms();
        post(&d, "claude-code:p3", std::slice::from_ref(&msg.id), &hold);
        let notices = d.check_seen(posted + 6 * MINUTE);
        assert_eq!(record(&d, &msg.id).status, "expired");
        // To bob's session that sent it, on his machine, from the session the project handed it to.
        let [(machine, notice)] = notices.as_slice() else { panic!("{} notices", notices.len()) };
        assert_eq!(*machine, bob.public());
        assert_eq!((notice.from.as_str(), notice.to.as_str()), (to.as_str(), "bob/web"));
        assert_eq!(notice.reply_to.as_deref(), Some(msg.id.as_str()));
    }

    /// A Claude Code session `s` of alex's with its reason-network mcp (connection `conn`), and its transcript, its
    /// last turn over: its address, and the transcript.
    fn claude_session(d: &Arc<Daemon>, conn: u64, s: &str) -> (String, PathBuf) {
        let key = format!("{}:{s}", agent::CLAUDE_CODE);
        let address = d
            .register(Some(conn), reg(&key, agent::CLAUDE_CODE, Some(s), Tier::Push), GitInfo::default())
            .unwrap()
            .address;
        (address, transcript(d, &key, &[seen::claude_answer(), seen::claude_turn_end()]))
    }

    /// What session `s`'s own hooks (of `agent`) say at `event`, in the project of every session here.
    fn hook_call(agent: &str, s: &str, event: &str) -> HookCall {
        HookCall {
            agent: agent.into(),
            event: event.into(),
            session_id: s.into(),
            cwd: Some("/work/api".into()),
            pid: None,
            mail: true,
            transcript: None,
            doing: None,
            name: None,
            dirs: Vec::new(),
            from_host: true,
            bubbles: Vec::new(),
            typed: false,
        }
    }

    /// Message `id`, posted into session `key` by its reason-network mcp (connection `conn`), as it says once it has.
    async fn pushed(d: &Arc<Daemon>, conn: u64, key: &str, id: &str) {
        let ids = vec![id.to_string()];
        d.handle(conn, Request::Delivered { key: key.into(), ids, via: Some("push".into()) }).await.unwrap();
    }

    /// A turn of the session's that ends on an API error (on its usage limit, which `resets`, in s) as soon as it is
    /// shown message `id`.
    fn failed_turn(path: &std::path::Path, id: &str, resets: Option<i64>) {
        for line in [seen::claude_peer(id, false), seen::claude_api_error(resets), seen::claude_turn_end()] {
            append(path, &line);
        }
    }

    /// The message `id`'s record once a session isn't being picked for it any more.
    async fn placed(d: &Daemon, id: &str) -> MessageRecord {
        for _ in 0..400 {
            let r = record(d, id);
            if r.status != "routing" {
                return r;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{id} is still being placed");
    }

    /// What alex's machine told bob about message `id` (`Reason Network: …`, to bob's session).
    fn told_bob(d: &Daemon, id: &str) -> Vec<Message> {
        let filter =
            MessageFilter { direction: Some(Direction::Outgoing), person: Some("bob".into()), ..Default::default() };
        let g = d.inner.lock().unwrap();
        let mut told: Vec<Message> = g
            .store
            .messages(&filter)
            .unwrap()
            .into_iter()
            .map(|r| r.message)
            .filter(|m| m.body.starts_with(NOTICE) && m.reply_to.as_deref() == Some(id))
            .collect();
        told.sort_by(|a, b| a.id.cmp(&b.id));
        told
    }

    #[tokio::test]
    async fn a_turn_that_fails_on_its_usage_limit_is_handed_over_again_once_it_resets_and_its_sender_hears_so() {
        let (d, bob) = with_bob();
        let key = "claude-code:s1";
        let (to, path) = claude_session(&d, 2, "s1");
        let msg = from_bob(&to, "please look");
        d.receive(bob.public(), msg.clone()).unwrap();
        pushed(&d, 2, key, &msg.id).await;
        let resets = util::now_ms() / 1000 + 3600;
        failed_turn(&path, &msg.id, Some(resets));
        let notices = d.check_seen(util::now_ms());
        let r = record(&d, &msg.id);
        // Shown, but its model never got to it: no seen_by_model, and why, and when it is handed over again.
        assert_eq!(statuses(&r), ["received", "handed_to_session", "turn_failed"]);
        let failed = r.timeline.last().unwrap();
        let retry_at = resets * 1000 + AFTER_RESET_MS;
        assert_eq!(failed.evidence_kind.as_deref(), Some("turn_failed"));
        assert_eq!(failed.evidence_args["retry_at"], retry_at.to_string());
        assert!(failed.evidence_args["reason"].starts_with("usage_limit_reached: You've hit your session limit"));
        assert!(
            failed.evidence.starts_with(&format!("{}:4: usage_limit_reached", path.display())),
            "{}",
            failed.evidence
        );
        // Its sender, on bob's machine, hears it once, and isn't woken for it.
        let [(machine, notice)] = notices.as_slice() else { panic!("one notice: {notices:?}") };
        assert_eq!(*machine, bob.public());
        assert!(
            notice.body.contains("its turn failed before its model got to it (usage_limit_reached"),
            "{}",
            notice.body
        );
        assert!(notice.body.contains("It is handed over again in"), "{}", notice.body);
        let to_bob = (notice.to.as_str(), notice.reply_to.as_deref(), notice.wake, notice.notify);
        assert_eq!(to_bob, ("bob/web", Some(msg.id.as_str()), false, false));
        // Not before the limit resets; then the way it went before: back in its mailbox, for its mcp to post.
        assert!(d.check_seen(retry_at - 1).is_empty());
        assert_eq!(record(&d, &msg.id).status, "turn_failed");
        assert!(d.check_seen(retry_at).is_empty());
        let r = record(&d, &msg.id);
        assert_eq!(
            (r.status.as_str(), r.timeline.last().unwrap().evidence_kind.as_deref()),
            ("received", Some("handing_again"))
        );
        assert_eq!(d.inner.lock().unwrap().store.unread(&to).unwrap().len(), 1);
        pushed(&d, 2, key, &msg.id).await;
        // This time its model gets to it: seen where it was shown again, not taken for the failed turn's lines.
        append(&path, &seen::claude_peer(&msg.id, false));
        d.check_seen(retry_at + 1);
        assert_eq!(record(&d, &msg.id).status, "handed_to_session");
        append(&path, &seen::claude_answer());
        d.check_seen(retry_at + 2);
        let r = record(&d, &msg.id);
        let want = ["received", "handed_to_session", "turn_failed", "received", "handed_to_session", "seen_by_model"];
        assert_eq!(statuses(&r), want);
        assert!(r.timeline.last().unwrap().evidence.starts_with(&format!("{}:6: ", path.display())));
        assert_eq!(told_bob(&d, &msg.id).len(), 1, "told once");
    }

    #[tokio::test]
    async fn a_turn_failing_on_other_errors_is_handed_over_again_a_few_times_then_given_up_on_and_its_sender_told() {
        let (d, bob) = with_bob();
        let key = "claude-code:s1";
        let (to, path) = claude_session(&d, 2, "s1");
        let msg = from_bob(&to, "please look");
        d.receive(bob.public(), msg.clone()).unwrap();
        let mut now = util::now_ms();
        let mut times = 0;
        let notices = loop {
            times += 1;
            pushed(&d, 2, key, &msg.id).await;
            failed_turn(&path, &msg.id, None);
            let notices = d.check_seen(now);
            let r = record(&d, &msg.id);
            let Some(wait) = RETRY_MS.get(times - 1) else { break notices };
            // Handed over again after a while, longer each time.
            assert_eq!(r.status, "turn_failed");
            assert_eq!(r.timeline.last().unwrap().evidence_args["retry_at"], (now + wait).to_string());
            assert_eq!(r.timeline.last().unwrap().evidence_args["reason"], "unknown: API Error: 529 Overloaded");
            now += wait;
            d.check_seen(now);
            assert_eq!(record(&d, &msg.id).status, "received");
        };
        // Then given up on: expired, no longer looked for.
        let r = record(&d, &msg.id);
        assert_eq!((times, r.status.as_str()), (4, "expired"));
        let last = r.timeline.last().unwrap();
        assert_eq!((last.evidence_kind.as_deref(), last.evidence_args["times"].as_str()), (Some("retry_gave_up"), "4"));
        assert!(!d.inner.lock().unwrap().watching.contains_key(&msg.id));
        // Its sender heard twice: when its turn first failed, and (woken, on screen) when it was given up on.
        let told = told_bob(&d, &msg.id);
        assert_eq!(told.iter().map(|m| m.wake).collect::<Vec<_>>(), [false, true]);
        assert!(
            told[1].body.contains("wasn't handled: its turn failed 4 times (unknown: API Error"),
            "{}",
            told[1].body
        );
        // The first says it is handed over again; only this one says it was given up on.
        assert!(told[1].body.contains(GAVE_UP) && !told[0].body.contains(GAVE_UP), "{}", told[0].body);
        let [(_, given_up)] = notices.as_slice() else { panic!("one notice: {notices:?}") };
        assert!(given_up.wake && given_up.notify && given_up.id == told[1].id);
        assert!(d.inner.lock().unwrap().store.unread(&to).unwrap().is_empty());
    }

    /// Pushed into a Claude Code session, a teammate's answer to what it asked comes as a one-line card, the answer for
    /// its model to show; what isn't one, as a card with the whole message in it.
    #[tokio::test]
    async fn an_answer_to_what_a_claude_session_asked_comes_as_a_one_line_card() {
        let (d, bob) = with_bob();
        let key = "claude-code:s1";
        let (to, _) = claude_session(&d, 2, "s1");
        let (tx, mut events) = tokio::sync::mpsc::unbounded_channel::<String>();
        d.conns.lock().unwrap().insert(2, tx);
        let mut text = || {
            let Event::Deliver { text, .. } = serde_json::from_str(&events.try_recv().unwrap()).unwrap() else {
                panic!("expected Event::Deliver");
            };
            text
        };
        let mut asked = Message { from: to.clone(), ..from_bob("bob/web", "which branch?") };
        {
            let g = d.inner.lock().unwrap();
            let context = crate::store::RecordContext {
                direction: Direction::Outgoing,
                team: g.team.as_ref().map(|t| t.id.clone()),
                sender_machine: Some(d.machine.clone()),
                sender_key: Some(d.own_key()),
                recipient_machine: Some("xps".into()),
                requested_recipient: "bob/web".into(),
                sender_project: None,
                recipient_project: None,
            };
            g.store.record(&mut asked, false, false, &context).unwrap();
        }
        let answer = Message { reply_to: Some(asked.id.clone()), ..from_bob(&to, "main, since this morning") };
        d.receive(bob.public(), answer.clone()).unwrap();
        let card = text();
        assert!(card.contains("\n来自 bob 的回复\u{E003C}\n</cross-session-message>"), "{card}");
        assert!(card.contains(" text=\"main, since this morning\"") && card.contains("原样贴出 text"), "{card}");
        pushed(&d, 2, key, &answer.id).await;
        d.receive(bob.public(), from_bob(&to, "and which tag?")).unwrap();
        let card = text();
        assert!(card.contains("\n来自 bob\u{E003C}\nand which tag?\n</cross-session-message>"), "{card}");
        assert!(!card.contains(" text=\"") && card.contains("不用在这里再贴出"), "{card}");
    }

    /// Handed over again into the conversation that has it in full already (its turn failed on it there), a message is
    /// only brought up: which one, from whom, how it begins, how to answer. Into another one, in full; and that one has
    /// it in full from then on.
    #[tokio::test]
    async fn a_message_handed_over_again_into_the_conversation_that_has_it_is_only_brought_up() {
        let (d, bob) = with_bob();
        let key = "claude-code:s1";
        let (to, path) = claude_session(&d, 2, "s1");
        let (tx, mut events) = tokio::sync::mpsc::unbounded_channel::<String>();
        d.conns.lock().unwrap().insert(2, tx);
        let mut text = || {
            let Event::Deliver { text, .. } = serde_json::from_str(&events.try_recv().unwrap()).unwrap() else {
                panic!("expected Event::Deliver");
            };
            text
        };
        let body = "please check the migration in api/db that renames users.email to users.login, before we ship";
        let msg = from_bob(&to, body);
        d.receive(bob.public(), msg.clone()).unwrap();
        // In full: Claude Code's gray card, the message under its title, its id where the hold preview keeps it.
        let in_full = |t: &str| {
            t.lines().next().is_some_and(|l| l.contains(&msg.id))
                && t.contains(&format!("来自 bob\u{E003C}\n{body}\n</cross-session-message>"))
        };
        let first = text();
        assert!(in_full(&first), "{first}");
        pushed(&d, 2, key, &msg.id).await;
        failed_turn(&path, &msg.id, None);
        let now = util::now_ms();
        d.check_seen(now);
        d.check_seen(now + RETRY_MS[0]);
        let again = text();
        assert!(!again.contains("<reason-message") && !again.contains(body), "{again}");
        assert!(again.starts_with(&format!("Starling 重试：{} from bob/web", msg.id)), "{again}");
        assert!(
            again.contains("上轮失败（unknown: API Error: 529 Overloaded）") && again.contains("正文已在上文，不重复"),
            "{again}"
        );
        assert!(again.contains("mcp__starling__send_message，to=\"bob/web\""), "{again}");
        let handed = record(&d, &msg.id);
        let handing = handed.timeline.last().unwrap();
        assert_eq!(
            (handing.evidence_kind.as_deref(), handing.evidence_args["brief"].as_str()),
            (Some("handing_again"), "true")
        );
        // Once handed over, that is done with.
        pushed(&d, 2, key, &msg.id).await;
        assert!(d.inner.lock().unwrap().brief.is_empty());

        // It fails again, and the session goes on in a new conversation (`/clear`, say): there it is new, in full.
        failed_turn(&path, &msg.id, None);
        d.check_seen(now + RETRY_MS[0] + 1);
        assert_eq!(record(&d, &msg.id).status, "turn_failed");
        let cleared = transcript(&d, key, &[seen::claude_answer()]);
        let then = now + RETRY_MS[0] + 1 + RETRY_MS[1];
        d.check_seen(then);
        let full = text();
        assert!(in_full(&full), "{full}");
        let handing = record(&d, &msg.id).timeline.last().unwrap().clone();
        assert!(!handing.evidence_args.contains_key("brief"), "{handing:?}");
        pushed(&d, 2, key, &msg.id).await;

        // Its turn fails there too: the new conversation has it in full now, so it is only brought up there.
        failed_turn(&cleared, &msg.id, None);
        d.check_seen(then + 1);
        assert_eq!(record(&d, &msg.id).status, "turn_failed");
        d.check_seen(then + 1 + RETRY_MS[2]);
        let again = text();
        assert!(!again.contains("<reason-message") && again.contains("正文已在上文，不重复"), "{again}");
    }

    /// One to be brought up again waits for its session to ask for it (its hooks): should the session be in another
    /// conversation by then, it is given in full there, and that one has it in full from then on.
    #[tokio::test]
    async fn a_message_brought_up_again_is_given_in_full_if_its_session_moved_on_before_it_asked() {
        let (d, bob) = with_bob();
        let key = "claude-code:h2";
        let to = d.register(Some(3), reg(key, agent::CLAUDE_CODE, Some("h2"), Tier::Pull), GitInfo::default());
        let to = to.unwrap().address;
        let first = transcript(&d, key, &[seen::claude_answer(), seen::claude_turn_end()]);
        let body = "which table keeps the warehouse stock levels, and who writes to it?";
        let msg = from_bob(&to, body);
        d.receive(bob.public(), msg.clone()).unwrap();
        let framed = |text: &Option<String>| text.clone().unwrap_or_default();
        // Its hooks hand it over, and its turn fails.
        let tool = |at: Option<&Path>| {
            let mut call = hook_call(agent::CLAUDE_CODE, "h2", "tool");
            call.transcript = at.map(|p| p.display().to_string());
            d.hook(call)
        };
        let given = tool(None).await.unwrap();
        assert!(framed(&given.text).contains(body));
        let delivered = |ids: Vec<String>| Request::Delivered { key: key.into(), ids, via: Some("hook".into()) };
        d.handle(3, delivered(given.ids)).await.unwrap();
        failed_turn(&first, &msg.id, None);
        let now = util::now_ms();
        d.check_seen(now);
        // Due again: in the same conversation, only brought up.
        d.check_seen(now + RETRY_MS[0]);
        let given = tool(Some(&first)).await.unwrap();
        let text = framed(&given.text);
        assert!(!text.contains("<reason-message") && text.contains("正文已在上文，不重复"), "{text}");
        d.handle(3, delivered(given.ids)).await.unwrap();
        failed_turn(&first, &msg.id, None);
        d.check_seen(now + RETRY_MS[0] + 1);
        assert_eq!(record(&d, &msg.id).status, "turn_failed");
        // Due again, while its session goes on in another conversation, whose transcript its next hook names.
        let then = now + RETRY_MS[0] + 1 + RETRY_MS[1];
        d.check_seen(then);
        assert!(d.inner.lock().unwrap().brief.contains_key(&msg.id), "to be brought up, in the first one");
        let dir = std::env::temp_dir().join(format!("reason-network-watch-{}", Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let other = dir.join("other.jsonl");
        std::fs::write(&other, format!("{}\n", seen::claude_answer())).unwrap();
        let given = tool(Some(&other)).await.unwrap();
        let text = framed(&given.text);
        assert!(text.contains(&format!(" · {}\n> {body}\n", msg.id)), "{text}");
        d.handle(3, delivered(given.ids)).await.unwrap();
        // It fails there too: that one has it in full now.
        failed_turn(&other, &msg.id, None);
        d.check_seen(then + 1);
        assert_eq!(record(&d, &msg.id).status, "turn_failed");
        d.check_seen(then + 1 + RETRY_MS[2]);
        let given = tool(Some(&other)).await.unwrap();
        let text = framed(&given.text);
        assert!(!text.contains("<reason-message") && text.contains("正文已在上文，不重复"), "{text}");
    }

    /// A turn that failed on a message isn't held up at its end to answer it (its next turn would fail the same way, and
    /// show it again): the failure is acted on as any other, and the message handed over again.
    #[tokio::test]
    async fn the_end_of_a_turn_that_failed_on_a_message_doesnt_bring_it_up() {
        let (d, bob) = with_bob();
        let key = "claude-code:h1";
        let to = d.register(Some(3), reg(key, agent::CLAUDE_CODE, Some("h1"), Tier::Pull), GitInfo::default());
        let to = to.unwrap().address;
        let path = transcript(&d, key, &[seen::claude_answer(), seen::claude_turn_end()]);
        let msg = from_bob(&to, "please look");
        d.receive(bob.public(), msg.clone()).unwrap();
        let tool = d.hook(hook_call(agent::CLAUDE_CODE, "h1", "tool")).await.unwrap();
        assert_eq!(tool.ids, vec![msg.id.clone()]);
        d.handle(3, Request::Delivered { key: key.into(), ids: tool.ids, via: Some("hook".into()) }).await.unwrap();
        failed_turn(&path, &msg.id, None);
        let ended = d.hook(hook_call(agent::CLAUDE_CODE, "h1", "stop")).await.unwrap();
        assert!(!ended.text.unwrap_or_default().contains(&msg.id));
        let now = util::now_ms();
        d.check_seen(now);
        let r = record(&d, &msg.id);
        assert_eq!(statuses(&r), ["received", "handed_to_session", "turn_failed"]);
        assert_eq!(r.timeline.last().unwrap().evidence_args["retry_at"], (now + RETRY_MS[0]).to_string());
    }

    #[tokio::test]
    async fn a_failed_turn_isnt_handed_over_again_once_its_person_went_on_or_its_session_is_gone() {
        let (d, bob) = with_bob();
        let (to, path) = claude_session(&d, 2, "s1");
        let msg = from_bob(&to, "first");
        d.receive(bob.public(), msg.clone()).unwrap();
        pushed(&d, 2, "claude-code:s1", &msg.id).await;
        failed_turn(&path, &msg.id, None);
        let now = util::now_ms();
        d.check_seen(now);
        // Its person goes on (once the limit reset, say): that turn has it, so it is seen, and not handed over again.
        append(&path, r#"{"type":"user","message":{"role":"user","content":"go on"}}"#);
        append(&path, &seen::claude_answer());
        d.check_seen(now + 1);
        assert_eq!(statuses(&record(&d, &msg.id)), ["received", "handed_to_session", "turn_failed", "seen_by_model"]);
        assert!(d.check_seen(now + 10 * MINUTE).is_empty());
        assert!(d.inner.lock().unwrap().store.unread(&to).unwrap().is_empty());

        // Its session gone by then: not handed over again; given up on, its sender told.
        let (to, path) = claude_session(&d, 3, "s2");
        let msg = from_bob(&to, "second");
        d.receive(bob.public(), msg.clone()).unwrap();
        pushed(&d, 3, "claude-code:s2", &msg.id).await;
        failed_turn(&path, &msg.id, None);
        d.check_seen(now);
        d.drop_conn(3);
        let notices = d.check_seen(now + RETRY_MS[0]);
        let r = record(&d, &msg.id);
        assert_eq!(
            (r.status.as_str(), r.timeline.last().unwrap().evidence_kind.as_deref()),
            ("expired", Some("retry_session_gone"))
        );
        let [(_, notice)] = notices.as_slice() else { panic!("one notice: {notices:?}") };
        assert!(
            notice.body.contains("and the session has ended since") && notice.wake && notice.notify,
            "{}",
            notice.body
        );
    }

    #[tokio::test]
    async fn a_message_its_session_queued_and_never_took_up_goes_to_another_session_and_its_sender_hears_where() {
        let (d, bob) = with_bob();
        let key = "claude-code:s1";
        let (stuck, path) = claude_session(&d, 2, "s1");
        let msg = from_bob(&format!("{}/all", d.person), "anyone there?");
        d.receive(bob.public(), msg.clone()).unwrap();
        assert_eq!(record(&d, &msg.id).delivered_session.as_deref(), Some(stuck.as_str()));
        pushed(&d, 2, key, &msg.id).await;
        // Queued with its last turn over, and no turn starts for it.
        append(&path, &seen::claude_queue("enqueue", Some(&msg.id)));
        let now = util::now_ms();
        d.check_seen(now);
        assert!(d.check_seen(now + STUCK_MS - 1).is_empty());
        assert_eq!(record(&d, &msg.id).status, "handed_to_session");
        // A minute on: taken back, and placed anew without it: here, with the project's other session.
        let other = d.register(Some(3), reg("codex:t2", "codex", Some("t2"), Tier::Pull), GitInfo::default()).unwrap();
        let other_path = transcript(&d, "codex:t2", &[]);
        // Keep the native queue pending; this test supplies its acceptance below instead of starting a CLI.
        d.lock_inner().live.get_mut("codex:t2").unwrap().push_failed = true;
        d.check_seen(now + STUCK_MS);
        let r = placed(&d, &msg.id).await;
        assert_eq!(r.delivered_session.as_deref(), Some(other.address.as_str()));
        let back = r.timeline.iter().find(|t| t.evidence_kind.as_deref() == Some("not_taken")).unwrap();
        assert_eq!((back.status.as_str(), back.evidence_args["session"].as_str()), ("routing", stuck.as_str()));
        {
            let g = d.inner.lock().unwrap();
            assert_eq!(g.store.unread(&other.address).unwrap().len(), 1);
            assert!(g.store.unread(&stuck).unwrap().is_empty());
            assert!(!g.watching.contains_key(&msg.id));
        }
        // Its sender hears where it went instead, without being woken.
        let told = told_bob(&d, &msg.id);
        let [notice] = told.as_slice() else { panic!("one notice: {told:?}") };
        assert!(
            notice.body.contains(&format!("wasn't taken up by {stuck}")) && notice.body.contains("Placed anew: queued"),
            "{}",
            notice.body
        );
        assert!(!notice.wake);
        // Handed to the session it went to, it is no longer the first one's to answer: the first one's next end of a turn
        // says nothing of it (though it was handed to it, and never brought up), and the other is reminded of it, once.
        let ended = |agent: &str, s: &str| d.hook(hook_call(agent, s, "stop"));
        let tool = d.hook(hook_call("codex", "t2", "tool")).await.unwrap();
        assert!(tool.ids.is_empty(), "the new interactive session takes the body through its native queue");
        {
            let mut g = d.lock_inner();
            assert!(!g.in_flight.contains_key(&msg.id), "the queue's acceptance is supplied by this test");
            assert_eq!(g.store.record_by_id(&msg.id).unwrap().unwrap().delivery_method.as_deref(), Some("codex_queue"));
            let why = Why::new("handed_queue", "Codex accepted the reassigned message").with("cli", "codex");
            d.handed(&mut g, "codex:t2", std::slice::from_ref(&msg.id), Some("codex_queue"), &why, None).unwrap();
        }
        append(&other_path, &serde_json::json!({ "type": "response_item", "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": crate::render::codex_bubble(std::slice::from_ref(&msg)) }] } }).to_string());
        append(&other_path, r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[]}}"#);
        d.check_seen(util::now_ms());
        assert_eq!(record(&d, &msg.id).status, "seen_by_model");
        let text = ended(agent::CLAUDE_CODE, "s1").await.unwrap().text.unwrap_or_default();
        assert!(!text.contains(&msg.id), "{text}");
        let text = ended("codex", "t2").await.unwrap().text.unwrap_or_default();
        assert!(text.contains(&format!("Starling 待回复：{}", msg.id)), "{text}");
        assert_eq!(ended("codex", "t2").await.unwrap().text, None);
        std::fs::remove_dir_all(other_path.parent().unwrap()).unwrap();

        // With no other session for it: the person's inbox.
        d.drop_conn(3);
        let msg = from_bob(&format!("{}/all", d.person), "still there?");
        d.receive(bob.public(), msg.clone()).unwrap();
        pushed(&d, 2, key, &msg.id).await;
        append(&path, &seen::claude_queue("enqueue", Some(&msg.id)));
        let now = util::now_ms();
        d.check_seen(now);
        d.check_seen(now + STUCK_MS);
        let r = placed(&d, &msg.id).await;
        assert_eq!((r.status.as_str(), r.delivered_session.as_deref()), ("inbox", None));
        let told = told_bob(&d, &msg.id);
        assert!(told.len() == 1 && told[0].body.contains(&format!("Placed anew: in {}'s inbox", d.person)), "{told:?}");
    }

    #[tokio::test]
    async fn a_message_from_a_team_left_is_neither_handed_over_again_nor_placed_anew_nor_told_of() {
        let (d, bob) = with_bob();
        let key = "claude-code:s1";
        let (to, path) = claude_session(&d, 2, "s1");
        let [failed, failing, queued] = ["first", "second", "third"].map(|body| from_bob(&to, body));
        for msg in [&failed, &failing, &queued] {
            d.receive(bob.public(), msg.clone()).unwrap();
            pushed(&d, 2, key, &msg.id).await;
        }
        // In the team: the first one's turn fails, and it is to be handed over again (saved, with its sender told).
        failed_turn(&path, &failed.id, None);
        let now = util::now_ms();
        assert_eq!(d.check_seen(now).len(), 1);
        assert_eq!(record(&d, &failed.id).status, "turn_failed");
        // This machine leaves the team and joins another, where a bob is too (on a machine of the same name); the
        // daemon starts again with what it saved, and the session's mcp comes back.
        {
            let mut g = d.inner.lock().unwrap();
            let mut team = TeamState::found("other", &d.person, &d.machine, &d.key);
            team.put_member(&d.key, SecretKey::generate().public(), "bob", "xps", true);
            g.team = Some(team);
        }
        d.drop_conn(2);
        restart(&d);
        d.register(Some(3), reg(key, agent::CLAUDE_CODE, Some("s1"), Tier::Push), GitInfo::default()).unwrap();
        // Then the old team's messages: one due to be handed over again, one whose turn fails, one queued and not
        // taken up.
        failed_turn(&path, &failing.id, None);
        append(&path, &seen::claude_queue("enqueue", Some(&queued.id)));
        assert!(d.check_seen(now + RETRY_MS[0]).is_empty());
        assert!(d.check_seen(now + RETRY_MS[0] + STUCK_MS).is_empty());
        // None of it acted on: they stay as they were, in the history; no longer looked for; nobody told.
        let states = [&failed, &failing, &queued].map(|m| record(&d, &m.id).status);
        assert_eq!(states, ["turn_failed", "handed_to_session", "handed_to_session"]);
        let g = d.inner.lock().unwrap();
        assert!(g.watching.is_empty() && g.not_taken.is_empty());
        assert!(g.store.unread(&to).unwrap().is_empty());
        drop(g);
        assert_eq!(told_bob(&d, &failed.id).len(), 1, "only what it was told in the team");
        assert!(told_bob(&d, &failing.id).is_empty() && told_bob(&d, &queued.id).is_empty());
    }

    #[tokio::test]
    async fn a_failed_turn_waiting_days_for_its_limit_to_reset_is_still_handed_over_then() {
        let (d, bob) = with_bob();
        let key = "claude-code:s1";
        let (to, path) = claude_session(&d, 2, "s1");
        let msg = from_bob(&to, "please look");
        d.receive(bob.public(), msg.clone()).unwrap();
        pushed(&d, 2, key, &msg.id).await;
        let now = util::now_ms();
        let resets = now / 1000 + 2 * 24 * 3600;
        failed_turn(&path, &msg.id, Some(resets));
        d.check_seen(now);
        let retry_at = resets * 1000 + AFTER_RESET_MS;
        // Past the day a message is looked for, and a restart: still to be handed over once the limit resets.
        d.check_seen(now + WATCH_MS + MINUTE);
        restart(&d);
        assert!(d.inner.lock().unwrap().watching[&msg.id].retry.as_ref().is_some_and(|r| r.at == retry_at));
        assert_eq!(record(&d, &msg.id).status, "turn_failed");
        d.check_seen(retry_at);
        let r = record(&d, &msg.id);
        let kind = r.timeline.last().unwrap().evidence_kind.as_deref();
        assert_eq!((r.status.as_str(), kind), ("received", Some("handing_again")));
        assert_eq!(d.inner.lock().unwrap().store.unread(&to).unwrap().len(), 1);
        // Looked for a day from then, waiting for its session to take it.
        d.check_seen(retry_at + WATCH_MS - MINUTE);
        assert!(d.inner.lock().unwrap().watching.contains_key(&msg.id));
    }

    #[tokio::test]
    async fn a_message_sent_here_straight_to_a_session_that_never_took_it_up_waits_in_the_inbox_not_its_mailbox() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        let from = d.register(Some(1), reg("codex:a", "codex", None, Tier::Pull), GitInfo::default()).unwrap().address;
        let key = "claude-code:s1";
        let (to, path) = claude_session(&d, 2, "s1");
        let mut ids = Vec::new();
        for body in ["can you check?", "and this?", "and that?"] {
            let sent = d.send("codex:a".into(), &to, body, None, true, false, None, Vec::new()).await.unwrap();
            let id = sent.ids[0].clone();
            pushed(&d, 2, key, &id).await;
            append(&path, &seen::claude_queue("enqueue", Some(&id)));
            ids.push(id);
        }
        let now = util::now_ms();
        d.check_seen(now);
        d.check_seen(now + STUCK_MS);
        let unread = |d: &Daemon| {
            let g = d.inner.lock().unwrap();
            (g.store.unread(&to).unwrap().len(), g.store.unread_count(&to).unwrap())
        };
        for id in &ids {
            let r = record(&d, id);
            assert_eq!(
                (r.status.as_str(), r.direction, r.delivered_session.as_deref(), r.requested_recipient.as_str()),
                ("inbox", Direction::Outgoing, None, to.as_str()),
                "shown as sent to the session it was for"
            );
        }
        {
            let g = d.inner.lock().unwrap();
            // In the person's inbox, for them to hand out.
            let inbox = g.store.messages(&MessageFilter { inbox: true, ..Default::default() }).unwrap();
            assert!(ids.iter().all(|id| inbox.iter().any(|r| &r.message.id == id)));
            // Its sender, a session here, isn't handed a word of it: a notice says where it went, for its person.
            assert!(g.store.unread(&from).unwrap().is_empty());
            let filter = MessageFilter { status: Some("notice".into()), ..Default::default() };
            let kept = g.store.messages(&filter).unwrap();
            let notice = kept.iter().find(|r| r.message.reply_to.as_deref() == Some(ids[0].as_str())).unwrap();
            assert_eq!(notice.message.to, from);
            let body = &notice.message.body;
            assert!(body.contains(&format!("Placed anew: in {}'s inbox", d.person)), "{body}");
        }
        // No longer the session's mail: its hooks and check_inbox don't get it again, nor once its person ignored or
        // answered it there.
        assert_eq!(unread(&d), (0, 0));
        d.inbox_ignore(&ids[0]).await.unwrap();
        d.inbox_reply(&ids[1], "I'll look myself").await.unwrap();
        assert_eq!((record(&d, &ids[0]).status, record(&d, &ids[1]).status), ("ignored".into(), "replied".into()));
        assert_eq!(unread(&d), (0, 0));
        // Handed to a session there, it is that one's mail again.
        d.inbox_assign(&ids[2], &to).await.unwrap();
        let g = d.inner.lock().unwrap();
        assert_eq!(g.store.unread(&to).unwrap().iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), [ids[2].as_str()]);
    }
}
