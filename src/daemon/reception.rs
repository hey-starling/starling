//! Receptions: the session of its own that takes a conversation with the desk once its project is chosen (`desk`). It is
//! started as a session for a message is (`spawn`), in the project's folder and agent, with its person's permissions and
//! nothing more, but never in place of a session the person has open: what comes to the desk is never handed to one of
//! those. Before it starts, the project's history is searched (`first_search`): what was found, or that nothing was, or
//! that it couldn't be read, is its first prompt's, with the way to search more. What more comes in the conversation goes
//! to it: while it starts, queued to go with its first prompt or right after (`join_start`); while it runs, to it; once
//! it has ended, to it resumed (`--resume`, the same session), the project and agent never chosen again.
//!
//! Each conversation has at most one: the first to reserve it starts it (`Store::reception_reserve`), what comes after
//! waits on it. One that has no slot to run in waits for one (`retry_starts`), rather than the inbox. One that may not be
//! started (its project starts none, its request came through too many sessions nobody watches, its sender started too
//! many, there is no agent here) leaves the conversation in the person's inbox, saying why; so does one that couldn't
//! start, or failed before it answered.

use super::{
    Daemon, Inner, log,
    route::Route,
    spawn::{Prompt, held_for},
};
use crate::{
    config::{Config, Project},
    proto::{Direction, Message, MessageRecord},
    render,
    store::{
        BoundMessage, ConvChange, ConvState, Conversation, MessageRoute, NewReception, ProjectRef, ReceptionBind,
        ReceptionChange, ReceptionKind, ReceptionState, SearchStatus, StoredHostSession, Why,
    },
    util,
};
use anyhow::{Result, anyhow, bail};
use serde_json::Value;
use std::{sync::Arc, time::Duration};

/// How long the first search of a project's history may take before the reception starts without it (a test's, less).
const SEARCH_WAIT: Duration = if cfg!(test) { Duration::from_millis(1500) } else { Duration::from_secs(30) };
/// How much of what it found a reception's first prompt holds: the rest is a search away.
const FOUND_CHARS: usize = 10_000;

/// What the first search of a project's history came to.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Searched {
    pub status: SearchStatus,
    /// What it read: worktrees, each agent's sessions, what couldn't be read and why (as the history service says).
    pub coverage: Option<Value>,
    /// What it found: references, excerpts, the overview.
    pub results: Option<Value>,
    /// What it found as the reception reads it (secrets masked by the history service).
    pub shown: String,
    pub error: Option<String>,
}

impl Searched {
    fn failed(error: impl Into<String>) -> Searched {
        Searched {
            status: SearchStatus::Failed,
            coverage: None,
            results: None,
            shown: String::new(),
            error: Some(error.into()),
        }
    }
}

/// Searches the history of `project` (every worktree of it, Codex's and Claude Code's sessions, ended ones too) for
/// `query`: its latest sessions (`receptions`, the ones started here to answer teammates, marked so: they restate the
/// project), and what was said of the question. Blocking.
fn search_history(
    cfg: &Config,
    project: &Project,
    query: &str,
    receptions: &std::collections::HashSet<String>,
) -> Searched {
    #[cfg(test)]
    if let Some(s) = tests::faked(project) {
        return s;
    }
    use crate::history::{History, Scope, Via};
    let roots = history_roots(project);
    #[cfg(test)]
    not_this_machines(&roots);
    let mut h = History::open(cfg, Scope::project(project, &roots), Via::Mcp, &roots);
    h.receptions(receptions);
    let overview = h.overview(Some(OVERVIEW_SESSIONS), None);
    // Nothing to look for in it: the overview alone.
    let search = (!query.trim().is_empty()).then(|| h.search(query, Some(HITS)));
    let coverage = h.coverage();
    let hits = match &search {
        Some(Ok(r)) => r.hits.len(),
        _ => 0,
    };
    let unreadable: Vec<String> = coverage.unreadable.iter().map(|u| format!("{} ({})", u.file, u.error)).collect();
    let mut error = (!unreadable.is_empty()).then(|| format!("couldn't read {}", unreadable.join("; ")));
    if let Some(Err(e)) = &search {
        let e = format!("the search failed: {e:#}");
        error = Some(error.map_or(e.clone(), |u| format!("{u}; {e}")));
    }
    let status = first_status(
        coverage.codex_sessions + coverage.claude_sessions + coverage.agy_sessions,
        &coverage.unreadable.iter().map(|u| u.file.as_str()).collect::<Vec<_>>(),
        hits,
        matches!(search, Some(Err(_))),
    );
    let mut shown = overview.text();
    if let Some(Ok(r)) = &search {
        shown.push_str("\n\n");
        shown.push_str(&r.text());
    }
    let results = serde_json::json!({
        "overview": serde_json::to_value(&overview).ok(),
        "search": search.as_ref().and_then(|r| r.as_ref().ok()).and_then(|r| serde_json::to_value(r).ok()),
    });
    Searched { status, coverage: serde_json::to_value(&coverage).ok(), results: Some(results), shown, error }
}

/// How many sessions (all supported agents') a first search read, as its coverage says.
fn sessions_read(coverage: Option<&Value>) -> usize {
    let n = |k: &str| coverage.and_then(|c| c[k].as_u64()).unwrap_or(0) as usize;
    n("codex_sessions") + n("claude_sessions") + n("agy_sessions")
}

/// Where the histories of `project` are read from: this machine's (`~/.codex`, `~/.claude`, `~/.gemini`). In tests
/// never those: the test's own (`tests::history_at`), else an empty folder, so that no test reads, or keeps anything
/// of, the real ones.
#[cfg(not(test))]
fn history_roots(_project: &Project) -> crate::history::Roots {
    crate::history::Roots::here()
}

/// A test that would read this machine's own history (its ~/.codex, ~/.claude, ~/.gemini/antigravity*) or keep
/// anything under its ~/.reason stops there.
#[cfg(test)]
fn not_this_machines(roots: &crate::history::Roots) {
    let real = this_machines_roots();
    let check = std::iter::once(&roots.codex)
        .chain(std::iter::once(&roots.claude))
        .chain(roots.agy.iter())
        .chain(std::iter::once(&roots.state));
    let real_paths: Vec<&std::path::PathBuf> = std::iter::once(&real.codex)
        .chain(std::iter::once(&real.claude))
        .chain(real.agy.iter())
        .chain(std::iter::once(&real.state))
        .collect();
    for p in check {
        for r in &real_paths {
            assert!(
                !p.starts_with(r) && !r.starts_with(p),
                "a test would read or keep this machine's history: {} (this machine's is {})",
                p.display(),
                r.display()
            );
        }
    }
}

/// This machine's history, where `Roots::here` finds it (which refuses to say so in tests).
#[cfg(test)]
fn this_machines_roots() -> crate::history::Roots {
    crate::history::Roots {
        codex: crate::hosts::codex::home(),
        claude: crate::paths::claude_dir(),
        agy: crate::paths::agy_data_dirs().to_vec(),
        state: crate::paths::home().join("history"),
    }
}

#[cfg(test)]
fn history_roots(project: &Project) -> crate::history::Roots {
    tests::roots_of(project).unwrap_or_else(|| {
        let dir = std::env::temp_dir().join(format!("reason-network-history-{}", ulid::Ulid::generate()));
        crate::history::Roots {
            codex: dir.join("codex"),
            claude: dir.join("claude"),
            agy: vec![dir.join("agy")],
            state: dir.join("state"),
        }
    })
}

/// How many of a project's latest sessions, and of the entries that match the question best, a first search shows.
const OVERVIEW_SESSIONS: usize = 8;
const HITS: usize = 10;

/// How a first search came out, as its history service says (`sessions` read, `unreadable` files or folders, the
/// question's `hits`, whether the search itself failed):
/// - failed: the search failed, or nothing could be read (what couldn't be, and no session);
/// - partial: something couldn't be read, but some was;
/// - found: all was read, and records about the question were found;
/// - empty: all was read, and none is about the question (an answer in itself). The overview of the latest sessions,
///   shown to the reception either way, is no hit. With no words to look for (a message with no text), nothing is
///   searched: empty too.
///
/// Never empty for what couldn't be read.
fn first_status(sessions: usize, unreadable: &[&str], hits: usize, search_failed: bool) -> SearchStatus {
    if search_failed || (sessions == 0 && !unreadable.is_empty()) {
        return SearchStatus::Failed;
    }
    if !unreadable.is_empty() {
        return SearchStatus::Partial;
    }
    if hits == 0 { SearchStatus::Empty } else { SearchStatus::Found }
}

impl Daemon {
    /// Where the first messages of `conv` go, its project (`project`) chosen: to a reception started for it, queued for
    /// one, or the person's inbox when none may be started. Never a session of the project that is open already. One
    /// started or starting for it already takes them as more of it (`reception_follow`).
    pub(super) fn reception_route(&self, g: &Inner, conv: &Conversation, project: &Project, msgs: &[Message]) -> Route {
        let Some(msg) = msgs.first() else {
            return Route::Inbox { reason: Why::new("reception_unavailable", "nothing to start a reception for") };
        };
        let name = project.name();
        let held = held_for(&conv.id);
        let kept = g.store.reception(&conv.id).ok().flatten().filter(|r| r.state != ReceptionState::Failed);
        if kept.as_ref().is_some_and(|r| r.session_key.is_some() || g.starting.contains_key(&r.start_key)) {
            return self.reception_follow(g, conv, msg);
        }
        // Started, but not yet known to be (a daemon stopped between): bound to that session, the one it goes to.
        if kept.is_some()
            && let Some(key) = self.reception_found(g, &conv.id)
        {
            if let Err(e) = self.reception_took(g, &conv.id, &key) {
                log(&format!("binding the conversation {} to {key}: {e:#}", conv.id));
            }
            return self.reception_follow(g, conv, msg);
        }
        // None yet, or one reserved that is waiting for a slot (or was left so by a daemon before this one).
        let route = match self.reception_startable(g, conv, project, msg) {
            Err(why) => {
                if kept.is_some() {
                    let change = ReceptionChange {
                        state: Some(ReceptionState::Failed),
                        error: Some(&why.text),
                        ..Default::default()
                    };
                    self.note_reception(g, &conv.id, &change);
                }
                Route::Inbox { reason: why.with("project", &name) }
            }
            Ok(launch) => {
                let agent = launch.agent;
                let reserved = match kept {
                    Some(_) => {
                        let change = ReceptionChange { agent: Some(agent.kind()), ..Default::default() };
                        self.note_reception(g, &conv.id, &change);
                        true
                    }
                    None => {
                        let at = project_ref(project);
                        let reserve = NewReception {
                            conversation: &conv.id,
                            project: &at,
                            agent: agent.kind(),
                            kind: ReceptionKind::Started,
                            start_key: &held,
                            session_key: None,
                        };
                        g.store.reception_reserve(&reserve).unwrap_or_else(|e| {
                            log(&format!("reserving the reception of {}: {e:#}", conv.id));
                            false
                        })
                    }
                };
                // Another took it just now: this goes with it.
                if !reserved {
                    return self.reception_follow(g, conv, msg);
                }
                match self.slots_full() {
                    Some(n) => Route::Wait {
                        reason: Why::new(
                            "new_session_busy",
                            format!(
                                "{n} sessions started here for messages are running already, the most at once: its \
                                 reception starts once one ends"
                            ),
                        )
                        .with("waiting", "slot")
                        .with("max", n)
                        .with("started_key", &held)
                        .with("reception", &conv.id)
                        .with("project", &name),
                        selection: "new_session",
                    },
                    None => {
                        let text = if project.is_no_project() {
                            format!("a new {} projectless session is started for the conversation", agent.shown())
                        } else {
                            format!(
                                "a new {} session is started for the conversation, as its reception in {name}",
                                agent.shown()
                            )
                        };
                        let reason = Why::new("new_session", text)
                            .with("agent", agent.cli())
                            .with("project", &name)
                            .with("started_key", &held)
                            .with("reception", &conv.id);
                        Route::Start { launch, reason, selection: "new_session" }
                    }
                }
            }
        };
        self.reception_settled(g, &conv.id, &route);
        route
    }

    /// Where a later message of `conv`, which a reception took, goes: to it (resumed when it has ended, queued while it
    /// starts), else the person's inbox. A session the person handed it to from the inbox is theirs: it gets it while it
    /// runs, else when it is back, and is never resumed for it. An FYI wakes no reception: it waits for its next turn.
    pub(super) fn reception_follow(&self, g: &Inner, conv: &Conversation, msg: &Message) -> Route {
        let route = self.reception_follow_for(g, conv, msg);
        self.reception_settled(g, &conv.id, &route);
        route
    }

    fn reception_follow_for(&self, g: &Inner, conv: &Conversation, msg: &Message) -> Route {
        let project = conv.project.as_ref().map(|p| p.name.clone()).unwrap_or_default();
        let Some(r) = g.store.reception(&conv.id).ok().flatten() else {
            let why = Why::new("reception_unavailable", format!("no reception was started for {}", conv.id))
                .with("project", project);
            return Route::Inbox { reason: why };
        };
        let live = |key: &str| {
            g.live
                .get(key)
                .filter(|l| !g.starting.contains_key(key) && l.reg.pid.is_none_or(util::pid_alive))
                .map(|l| l.name.clone())
        };
        match (&r.kind, &r.session_key) {
            (ReceptionKind::Assigned, Some(key)) => {
                let name = live(key).or_else(|| g.store.session_by_key(key).ok().flatten().map(|s| s.name));
                let Some(name) = name else {
                    let why = Why::new("reception_unavailable", "the session the person gave it to is gone")
                        .with("project", project);
                    return Route::Inbox { reason: why };
                };
                let address = self.addr(&name);
                let reason = Why::new("assigned_thread", format!("more in the conversation the person gave {address}"))
                    .with("session", &address);
                match live(key) {
                    Some(_) => Route::Session { key: key.clone(), address, selection: "thread", reason, answers: None },
                    None => Route::Away { address, reason },
                }
            }
            (_, Some(key)) => {
                if !msg.wake
                    && live(key).is_none()
                    && let Some(s) = self.started(g, key)
                {
                    let address = self.addr(&s.name);
                    let reason = Why::new(
                        "thread",
                        format!("an FYI in the conversation {} took: it gets it on its next turn", s.name),
                    )
                    .with("session", &address);
                    return Route::Away { address, reason };
                }
                self.waiting_route(g, msg, key, Some("thread")).unwrap_or_else(|| Route::Inbox {
                    reason: Why::new("reception_unavailable", format!("the reception of {} is gone", conv.id))
                        .with("project", project),
                })
            }
            (_, None) if r.state == ReceptionState::Failed => Route::Inbox {
                reason: Why::new("new_session_failed", "its reception couldn't be started").with("project", project),
            },
            (_, None) => {
                let (waiting, text) = if g.starting.contains_key(&r.start_key) {
                    ("starting", "queued for the reception starting for this conversation")
                } else {
                    ("slot", "queued for the reception of this conversation, waiting for a slot to start in")
                };
                Route::Wait {
                    reason: Why::new("new_session_thread", text)
                        .with("waiting", waiting)
                        .with("started_key", &r.start_key)
                        .with("reception", &conv.id)
                        .with("project", project),
                    selection: "thread",
                }
            }
        }
    }

    /// After a restart: `conv`, left starting its reception, started again (its first search done again), or, its
    /// reception's session known by now, bound to it.
    pub(super) fn reception_resume(self: &Arc<Self>, conv: Conversation) {
        let mut g = self.lock_inner();
        let Ok(Some(conv)) = g.store.conversation(&conv.id) else { return };
        if conv.state != ConvState::Starting {
            return;
        }
        let msgs = self.reception_waiting(&g, &conv.id, None);
        if let Ok(Some(r)) = g.store.reception(&conv.id) {
            // Its session known, or found by what it was handed: bound to it, and only to it.
            let key = r.session_key.clone().or_else(|| self.reception_found(&g, &conv.id));
            if let Some(key) = key
                && let Err(e) = self.reception_took(&g, &conv.id, &key)
            {
                log(&format!("binding the conversation {} to {key}: {e:#}", conv.id));
            }
        }
        let Some(first) = msgs.first() else { return };
        let route = match conv.project.as_ref().and_then(|p| self.project_at(p)) {
            Some(p) => self.reception_route(&g, &conv, &p, &msgs),
            None => {
                let name = conv.project.as_ref().map(|p| p.name.clone()).unwrap_or_default();
                let why =
                    Why::new("project_gone", format!("{name} isn't registered here any more")).with("project", &name);
                self.conversation_to(&g, &conv.id, &[ConvState::Starting], ConvState::Inbox, Some(&why));
                Route::Inbox { reason: why }
            }
        };
        let project = conv.project.as_ref().map(|p| p.name.clone()).unwrap_or_default();
        let project = self.project_at_name(&conv).unwrap_or(project);
        if let Err(e) = self.reception_place(&mut g, &project, &msgs, route) {
            log(&format!("starting the reception of {} again ({}): {e:#}", conv.id, first.id));
        }
    }

    /// Places `msgs`, of one conversation and waiting for its reception, where `route` says: a reception started with
    /// the first (it takes the rest with it, `reception_waiting`), else each where the route says.
    fn reception_place(self: &Arc<Self>, g: &mut Inner, project: &str, msgs: &[Message], route: Route) -> Result<()> {
        let Some((first, rest)) = msgs.split_first() else { return Ok(()) };
        let more: Vec<Route> = rest.iter().filter_map(|_| again(&route)).collect();
        self.placed_late(g, first, project, route)?;
        for (msg, route) in rest.iter().zip(more) {
            self.placed_late(g, msg, project, route)?;
        }
        Ok(())
    }

    /// For `retry_starts`: `r`, waiting for the reception of the conversation `conv` to have a slot to start in. Started
    /// now if one is free (taking what else waits for it), left waiting if not; in the inbox if it may not be any more,
    /// with the rest of its conversation that waits: none of it is left behind.
    pub(super) fn reception_retry(self: &Arc<Self>, g: &mut Inner, conv: &str, r: &MessageRecord) {
        let conversation = g.store.conversation(conv).ok().flatten();
        let project = conversation.as_ref().and_then(|c| self.project_at_name(c)).or(r.recipient.project.clone());
        let project = project.unwrap_or_default();
        let route = match conversation {
            Some(c) if matches!(c.state, ConvState::Starting | ConvState::Bound) => {
                match c.project.as_ref().and_then(|p| self.project_at(p)) {
                    Some(p) => self.reception_route(g, &c, &p, std::slice::from_ref(&r.message)),
                    None => Route::Inbox {
                        reason: Why::new("project_gone", format!("{project} isn't registered here any more"))
                            .with("project", &project),
                    },
                }
            }
            _ => Route::Inbox {
                reason: Why::new("reception_unavailable", format!("no reception waits to be started for {conv}"))
                    .with("project", &project),
            },
        };
        if matches!(route, Route::Wait { .. }) {
            return;
        }
        if let Route::Inbox { reason } = &route {
            let from = [ConvState::Starting, ConvState::Bound];
            self.conversation_to(g, conv, &from, ConvState::Inbox, Some(reason));
        }
        let msgs = self.reception_waiting(g, conv, r.message.clone());
        if let Err(e) = self.reception_place(g, &project, &msgs, route) {
            log(&format!("starting the reception of {conv} for {}: {e:#}", r.message.id));
        }
    }

    /// What of conversation `conv` waits for its reception: what its sender sent that no session has yet, oldest first;
    /// `msg` among it.
    pub(super) fn reception_waiting(&self, g: &Inner, conv: &str, msg: impl Into<Option<Message>>) -> Vec<Message> {
        let records = g.store.conversation_records(conv).unwrap_or_default();
        let mut msgs: Vec<Message> = records
            .into_iter()
            .filter(|r| {
                r.direction == Direction::Incoming
                    && r.status == "routing"
                    && r.delivered_session.is_none()
                    && self.ours(g, r)
            })
            .map(|r| r.message)
            .collect();
        if let Some(msg) = msg.into()
            && !msgs.iter().any(|m| m.id == msg.id)
        {
            msgs.push(msg);
        }
        msgs
    }

    /// The first search of the history of conversation `conv`'s project, for what its sender asked (and answered when
    /// asked which project they meant): kept as it came out, attempt by attempt; a failed one never as finding nothing.
    pub(super) async fn first_search(self: &Arc<Self>, conv: &str) -> Result<Searched> {
        let (project, query, attempt, receptions) = {
            let g = self.lock_inner();
            let c = g.store.conversation(conv)?.ok_or_else(|| anyhow!("no conversation {conv}"))?;
            let at = c.project.clone().ok_or_else(|| anyhow!("no project was chosen for {conv}"))?;
            let p = self.project_at(&at).ok_or_else(|| anyhow!("{} isn't registered here any more", at.name))?;
            if p.is_no_project() {
                return Ok(Searched {
                    status: SearchStatus::Empty,
                    coverage: None,
                    results: None,
                    shown: String::new(),
                    error: None,
                });
            }
            let records = g.store.conversation_records(conv)?;
            let asked: Vec<&str> = records
                .iter()
                .filter(|r| r.direction == Direction::Incoming)
                .map(|r| r.message.body.trim())
                .filter(|b| !b.is_empty())
                .collect();
            let query = asked.join("\n");
            let change = ReceptionChange { state: Some(ReceptionState::Searching), ..Default::default() };
            g.store.reception_update(conv, &change)?;
            let attempt = g.store.first_search_begin(conv, &at.path, &query)?;
            // The sessions started here to answer teammates in this project: what they say restates it.
            let receptions: std::collections::HashSet<String> = g
                .store
                .receptions_in(&at.path)?
                .into_iter()
                .filter(|r| r.kind != ReceptionKind::Assigned)
                .filter_map(|r| r.native_id)
                .collect();
            (p, query, attempt, receptions)
        };
        let cfg = self.cfg();
        let wait = SEARCH_WAIT;
        let search = tokio::task::spawn_blocking(move || search_history(&cfg, &project, &query, &receptions));
        let searched = match tokio::time::timeout(wait, search).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => Searched::failed(format!("the search stopped: {e}")),
            Err(_) => Searched::failed(format!("it took longer than {}s", wait.as_secs_f32())),
        };
        let g = self.lock_inner();
        let ended = g.store.first_search_end(
            conv,
            attempt,
            searched.status,
            searched.coverage.as_ref(),
            searched.results.as_ref(),
            searched.error.as_deref(),
        )?;
        if !ended {
            log(&format!("the first search of {conv} was begun again meanwhile (attempt {attempt} done)"));
        }
        Ok(searched)
    }

    /// What the reception of `conv` starts with. Its model is told, as its host's own instructions, why it was started,
    /// for whom, and what it may say; what the search of the project's history found and how to search more; where the
    /// conversation's messages for it (`msgs`) came from and how to answer them. Its person reads, as the turn's input,
    /// only those messages, who wrote them and that this is a reception. Its initial title names the sender.
    pub(super) fn reception_prompt(
        &self,
        g: &Inner,
        conv: &str,
        msgs: &[Message],
        agent: &str,
        searched: &Searched,
    ) -> Prompt {
        let c = g.store.conversation(conv).ok().flatten();
        let project = c.as_ref().and_then(|c| c.project.clone());
        let (name, folder) = project.map(|p| (p.name, p.path)).unwrap_or_default();
        let name = c.as_ref().and_then(|c| self.project_at_name(c)).unwrap_or(name);
        let actual = self.resolve_project(&name);
        let folder = match actual.as_ref() {
            Some(p) if p.is_no_project() => String::new(),
            Some(p) => p.folder_paths().map(util::tilde).collect::<Vec<_>>().join(", "),
            None => util::tilde(&folder),
        };
        let sender = match c.as_ref() {
            Some(c) => match &c.peer_machine {
                Some(m) => format!("{} (on their computer {m})", c.peer_person),
                None => c.peer_person.clone(),
            },
            None => msgs.first().map(|m| m.from.clone()).unwrap_or_default(),
        };
        let from = c
            .as_ref()
            .map_or_else(|| msgs.first().map(|m| m.from.clone()).unwrap_or_default(), |c| c.peer_session.clone());
        // What was said on the way, the desk's questions among it: the messages themselves follow in full.
        let said: Vec<render::Said> = g
            .store
            .conversation_records(conv)
            .unwrap_or_default()
            .into_iter()
            .map(|r| render::Said { desk: r.direction == Direction::Outgoing, id: r.message.id, text: r.message.body })
            .collect();
        let start = render::ReceptionStart {
            person: &self.person,
            project: &name,
            folder: &folder,
            sender: &sender,
            from: &from,
            conversation: conv,
            said: &said,
            search: searched.status.as_str(),
            found: &searched.shown,
            found_chars: FOUND_CHARS,
            error: searched.error.as_deref(),
            sessions: sessions_read(searched.coverage.as_ref()),
        };
        // Not on here by a key of its own yet: its conversation's reception, as reserved, is what it is.
        let role = g.store.reception(conv).ok().flatten();
        let origin = |m: &Message| self.with_execution_mode(actual.as_ref(), self.received_origin(g, role.as_ref(), m));
        let note = render::reception_mail_note(msgs, origin, |_| false, agent, &self.person);
        let shown = |m: &Message| self.teammate_shown(g, &m.from);
        Prompt {
            shown: render::reception_letter(msgs, shown, true, "", agent == "codex"),
            told: Some(render::reception_start(&start, &note)),
            title: msgs.first().map(|m| render::mail_title(&self.teammate_written(g, &m.from))),
        }
    }

    /// How the person who sent from `from` (an address, `person/…`) is shown here: their name as written, where a
    /// machine of theirs says it, beside the one they go by (`陈汉斌（chenhanbin1101）`); else that name alone.
    pub(super) fn teammate_shown(&self, g: &Inner, from: &str) -> String {
        let person = from.split_once('/').map_or(from, |(p, _)| p);
        util::person_shown(person, self.written_name(g, person).as_deref())
    }

    /// Their name as written alone, where known; else the name they go by.
    pub(super) fn teammate_written(&self, g: &Inner, from: &str) -> String {
        let person = from.split_once('/').map_or(from, |(p, _)| p);
        self.written_name(g, person).unwrap_or_else(|| person.to_string())
    }

    /// `person`'s name as written, as their machines' presence says it (and only where it reads as theirs,
    /// `util::person_name`).
    fn written_name(&self, g: &Inner, person: &str) -> Option<String> {
        let team = g.team.as_ref()?;
        let remotes = self.net()?.remotes();
        remotes.iter().filter(|(id, _)| team.member(id).is_some_and(|m| m.person == person)).find_map(|(_, r)| {
            r.presence.sessions.iter().find_map(|s| s.person_name.as_deref().and_then(|n| util::person_name(n, person)))
        })
    }

    /// The session started for conversation `conv` that has some of it already, though its reception doesn't say so
    /// (a daemon stopped after it started, before that was kept): its key.
    fn reception_found(&self, g: &Inner, conv: &str) -> Option<String> {
        let records = g.store.conversation_records(conv).ok()?;
        records.iter().filter(|r| r.delivered_session.is_some()).find_map(|r| {
            self.started_with(g, &r.message.id).filter(|s| s.conversation.as_deref() == Some(conv)).map(|s| s.key)
        })
    }

    /// The reception of `conv` is starting its agent: when (`first`: its first start, the one its first search came before).
    pub(super) fn reception_spawning(&self, conv: &str, first: bool) {
        let g = self.lock_inner();
        let change = ReceptionChange {
            state: Some(ReceptionState::Spawning),
            started_at: first.then(util::now_ms),
            ..Default::default()
        };
        self.note_reception(&g, conv, &change);
    }

    /// The session `key` (called `name`) that started for conversation `conv` took `ids`, all it was started with, for
    /// `project`: why, and how it was chosen (`selection`). Bound to it all at once (`Store::reception_bind`): its
    /// reception, the conversation, and each message's place, status and session in its host. Whether it was: if the
    /// conversation changed meanwhile (it was let go, reserved anew, a message of it ignored), it took none of it, and
    /// what of it still waits goes back to the inbox, saying why.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn reception_bound(
        self: &Arc<Self>,
        g: &mut Inner,
        conv: &str,
        key: &str,
        name: &str,
        ids: &[String],
        reason: &Why,
        selection: &str,
        project: &str,
    ) -> Result<bool> {
        let address = self.addr(name);
        let (agent, native) = key.split_once(':').unwrap_or(("", key));
        let host = StoredHostSession { agent: agent.to_string(), session_id: native.to_string() };
        let start_key = g.store.reception(conv)?.map_or_else(|| held_for(conv), |r| r.start_key);
        let route = MessageRoute {
            recipient_project: Some(project.to_string()),
            delivered_session: Some(address.clone()),
            selection: Some(selection.to_string()),
            reason: Some(reason.clone().with("session", name)),
        };
        let why = Why { text: format!("for {address}: {}", reason.text), ..reason.clone() }.with("session", &address);
        let messages: Vec<BoundMessage> = ids.iter().map(|id| BoundMessage { id, route: &route, why: &why }).collect();
        let bound = g.store.reception_bind(&ReceptionBind {
            conversation: conv,
            expect: &[ConvState::Starting, ConvState::Bound],
            start_key: &start_key,
            session_key: key,
            native_id: native,
            agent,
            host: &host,
            messages: &messages,
        });
        let bound = bound.unwrap_or_else(|e| {
            log(&format!("binding the conversation {conv} to {address}: {e:#}"));
            false
        });
        if !bound {
            log(&format!("{address} started for the conversation {conv}, which changed meanwhile: it took none of it"));
            // Back to the inbox only what this start still holds: its reservation still this one's and unbound, the
            // conversation still starting. What another took, bound or let go (ignored, handed on) stays as it is.
            let held = g.store.reception(conv)?.is_some_and(|r| r.start_key == start_key && r.session_key.is_none());
            let why = Why::new("new_session_failed", format!("its conversation changed while {address} started"))
                .with("project", project);
            if held && self.conversation_to(g, conv, &[ConvState::Starting], ConvState::Inbox, Some(&why)) {
                for id in ids {
                    let Ok(Some(r)) = g.store.record_by_id(id) else { continue };
                    if r.status != "routing" || r.delivered_session.is_some() || !self.ours(g, &r) {
                        continue;
                    }
                    if let Err(e) = self.place(g, &r.message, project, Route::Inbox { reason: why.clone() }) {
                        log(&format!("leaving {id} in the inbox: {e:#}"));
                    }
                    self.placed_anew(g, id, &why.text);
                }
            }
        }
        Ok(bound)
    }

    /// What of conversation `conv`, now bound to its reception, still waits routing for no start (`started_key`): what
    /// came for it while the reception started, other than what was queued on that start (`join_start` takes that). To
    /// it, as more of the conversation (`reception_follow`, which takes the conversation to the inbox with any it sends
    /// there), rather than left until a restart. Placed as what waited is (`placed_late`): out of `routing` once a
    /// session has it.
    pub(super) fn reception_leftovers(self: &Arc<Self>, g: &mut Inner, conv: &str) {
        let Ok(Some(c)) = g.store.conversation(conv) else { return };
        if c.state != ConvState::Bound {
            return;
        }
        let project = self.project_at_name(&c).or_else(|| c.project.as_ref().map(|p| p.name.clone()));
        let Some(project) = project else { return };
        let records = g.store.conversation_records(conv).unwrap_or_default();
        for r in records {
            if r.direction != Direction::Incoming
                || r.status != "routing"
                || r.delivered_session.is_some()
                || r.route_reason_args.contains_key("started_key")
                || !self.ours(g, &r)
            {
                continue;
            }
            let now = g.store.conversation(conv).ok().flatten().unwrap_or_else(|| c.clone());
            let route = self.reception_follow(g, &now, &r.message);
            if let Err(e) = self.placed_late(g, &r.message, &project, route) {
                log(&format!("handing {} to the reception of {conv}: {e:#}", r.message.id));
            }
        }
    }

    /// The reception of `conv` was resumed as the session `key` for `ids`, its mail already (what came while it ran):
    /// running again, each of them shown under it (`bind_host`).
    pub(super) fn reception_resumed(&self, g: &Inner, conv: &str, key: &str, ids: &[String]) {
        let change = ReceptionChange { state: Some(ReceptionState::Running), ..Default::default() };
        self.note_reception(g, conv, &change);
        for id in ids {
            self.bind_host(g, id, key);
        }
    }

    /// Message `id`, handed to the session `key` here: kept as in that session in its host (`codex:<thread>`,
    /// `claude-code:<id>`), so that the desktop shows it there at once, its card one with the session's.
    pub(super) fn bind_host(&self, g: &Inner, id: &str, key: &str) {
        let Some((agent, native)) = key.split_once(':') else { return };
        let host = StoredHostSession { agent: agent.to_string(), session_id: native.to_string() };
        if let Err(e) = g.store.bind_message_session(id, false, &host) {
            log(&format!("keeping {id} as in {key}: {e:#}"));
        }
    }

    /// The reception of `conv` found to be the session `key` (it started before a daemon stopped, before that was kept):
    /// its conversation is bound to it from now on.
    pub(super) fn reception_took(&self, g: &Inner, conv: &str, key: &str) -> Result<()> {
        let native = key.split_once(':').map_or(key, |(_, id)| id);
        let agent = key.split_once(':').map_or("", |(a, _)| a);
        let change = ReceptionChange {
            state: Some(ReceptionState::Running),
            agent: Some(agent),
            session_key: Some(key),
            native_id: Some(native),
            ..Default::default()
        };
        g.store.reception_update(conv, &change)?;
        let address = self.started(g, key).map(|s| self.addr(&s.name)).unwrap_or_default();
        let why = Why::new("new_session", format!("its reception is {address}")).with("session", &address);
        self.conversation_to(g, conv, &[ConvState::Starting, ConvState::Inbox], ConvState::Bound, Some(&why));
        Ok(())
    }

    /// The reception of `conv` ended its turn; `failed`, how, and how many of the messages it was started with it left
    /// in the inbox unanswered (its conversation goes there with them).
    pub(super) fn reception_ended(&self, conv: &str, failed: Option<(&str, usize)>) {
        let g = self.lock_inner();
        let change = ReceptionChange {
            state: Some(ReceptionState::Idle),
            error: failed.map(|(err, _)| err),
            ..Default::default()
        };
        self.note_reception(&g, conv, &change);
        if let Some((err, left)) = failed
            && left > 0
        {
            let why = Why::new("new_session_failed", format!("its reception failed: {err}"));
            self.conversation_to(&g, conv, &[ConvState::Bound], ConvState::Inbox, Some(&why));
        }
    }

    /// The reception of `conv` couldn't be started (`new`), or resumed: what it was to take (`msgs`), and the
    /// conversation, to the inbox, saying why.
    pub(super) fn reception_unstarted(
        self: &Arc<Self>,
        conv: &str,
        msgs: &[Message],
        project: &str,
        why: Why,
        new: bool,
    ) {
        let mut g = self.lock_inner();
        let state = if new { ReceptionState::Failed } else { ReceptionState::Idle };
        let change = ReceptionChange { state: Some(state), error: Some(&why.text), ..Default::default() };
        self.note_reception(&g, conv, &change);
        self.conversation_to(&g, conv, &[ConvState::Starting, ConvState::Bound], ConvState::Inbox, Some(&why));
        for msg in msgs {
            let Ok(Some(r)) = g.store.record_by_id(&msg.id) else { continue };
            if r.status != "routing" || !self.ours(&g, &r) {
                continue;
            }
            if let Err(e) = self.place(&mut g, &r.message, project, Route::Inbox { reason: why.clone() }) {
                log(&format!("leaving {} in the inbox: {e:#}", msg.id));
            }
            self.placed_anew(&mut g, &msg.id, &why.text);
        }
    }

    /// Puts message `id`, handed to or sent by the reception of `conv` (`sent`), in that conversation: one from the
    /// machine that began it, or one the reception sent. Another machine's, sent to the reception by its name, isn't.
    pub(super) fn reception_attach(&self, g: &Inner, id: &str, conv: &str, sent: bool) {
        let Ok(Some(c)) = g.store.conversation(conv) else { return };
        let theirs =
            || g.store.sender(id).ok().flatten().is_some_and(|s| !s.outgoing && s.key.as_deref() == Some(&c.peer_key));
        if (sent || theirs())
            && let Err(e) = g.store.attach_message(id, conv, util::now_ms())
        {
            log(&format!("putting {id} in the conversation {conv}: {e:#}"));
        }
    }

    /// Where `route` leaves the conversation `conv`: in the inbox, with what goes there.
    pub(super) fn reception_settled(&self, g: &Inner, conv: &str, route: &Route) {
        if let Route::Inbox { reason } = route {
            let from = [ConvState::Starting, ConvState::Bound];
            self.conversation_to(g, conv, &from, ConvState::Inbox, Some(reason));
        }
    }

    /// The conversation message `id` is of, waiting in the inbox with its project chosen: what the person's 新开 and
    /// 继续 take up as a conversation (`reception_by_person`). None for any other.
    pub(super) fn inbox_conversation(&self, g: &Inner, id: &str) -> Option<Conversation> {
        let conv = g.store.conversation_of(id).ok().flatten()?;
        g.store.conversation(&conv).ok().flatten().filter(|c| c.state == ConvState::Inbox && c.project.is_some())
    }

    /// The conversation message `id` is of, waiting in the inbox, its project chosen or not.
    pub(super) fn inbox_conversation_any(&self, g: &Inner, id: &str) -> Option<Conversation> {
        let conv = g.store.conversation_of(id).ok().flatten()?;
        g.store.conversation(&conv).ok().flatten().filter(|c| c.state == ConvState::Inbox)
    }

    /// Conversation `conv`, waiting in the inbox, in the project its person picked for it (`project`), or as it is:
    /// a project picked for one whose project isn't chosen is chosen for it, if its sender may have it go there
    /// (`desk_candidates`); picking grants nothing more. Nor is one chosen whose session can't be started at all (no
    /// agent of its here): picking it changes nothing, and the card goes on offering the projects to pick. One whose
    /// session only has to wait for a slot is chosen, to be started there once one is free. One without a project,
    /// none picked: they are to pick one.
    pub(super) fn in_picked_project(
        &self,
        g: &Inner,
        conv: Conversation,
        project: Option<&str>,
        only: Option<super::spawn::Agent>,
    ) -> Result<Conversation> {
        let now = |at: &ProjectRef| self.project_at(at).map_or_else(|| at.name.clone(), |p| p.name());
        match (project, &conv.project) {
            (None, Some(_)) => Ok(conv),
            (None, None) => bail!("请先选项目"),
            (Some(name), Some(at)) if now(at) == name => Ok(conv),
            (Some(_), Some(at)) => bail!("这个对话已经选定了项目 {}", now(at)),
            (Some(name), None) => {
                let candidates = self.desk_candidates(&conv.peer_person);
                let (choice, p) = candidates
                    .into_iter()
                    .find(|(c, _)| c.name == name)
                    .ok_or_else(|| anyhow!("{name} 不是这位发送者可以交给的项目"))?;
                if let Err(why) = self.launch_in(g, &p, None, only)
                    && why.as_ref().is_none_or(|w| w.code != "new_session_busy")
                {
                    bail!(
                        "{name} 没法新开会话：本机没有它能用的 Agent（要装好并接入 {} 的 Codex 或 Claude Code）",
                        crate::BRAND
                    );
                }
                let at = ProjectRef { path: choice.path, name: choice.name };
                let why = Why::new("manual", format!("the person picked {name} for it from their inbox"))
                    .with("project", name);
                let change = ConvChange { project: Some(&at), why: Some(&why), ..Default::default() };
                if !g.store.conversation_move(&conv.id, conv.rev, ConvState::Inbox, &change)? {
                    bail!("这个对话刚刚有了变化，请刷新后重试");
                }
                g.store.conversation(&conv.id)?.ok_or_else(|| anyhow!("找不到这个对话"))
            }
        }
    }

    /// Whether conversation `conv`'s session may still be started as it was chosen to be, as it starts (after its
    /// search, before its agent): its project still registered here, still one its sender may have it go to, and its
    /// receptions still answering by themselves for a reception (`assigned` false), or not for a session of the
    /// person's own (`assigned`). Else why not.
    pub(super) fn still_startable(&self, conv: &str, assigned: bool) -> Result<()> {
        let g = self.lock_inner();
        let c = g.store.conversation(conv)?.ok_or_else(|| anyhow!("no conversation {conv}"))?;
        let at = c.project.ok_or_else(|| anyhow!("no project was chosen for {conv}"))?;
        let p = self.project_at(&at).ok_or_else(|| anyhow!("{} isn't registered here any more", at.name))?;
        let name = p.name();
        if !p.is_no_project() {
            anyhow::ensure!(
                self.desk_candidates(&c.peer_person).iter().any(|(choice, _)| choice.path == at.path),
                "{name} no longer takes messages from {}",
                c.peer_person
            );
        }
        let answering = self.cfg().lead.answers(&name);
        anyhow::ensure!(
            answering != assigned,
            "{name}'s receptions {} answer by themselves now",
            if answering { "do" } else { "don't" }
        );
        Ok(())
    }

    /// Whether conversation `conv` is starting a session its person started from their inbox (its reception theirs:
    /// `person`, or a session of their own: `assigned`), not one the desk started: what the desktop shows as being
    /// created (`正在创建…`) until it has it.
    pub(super) fn started_by_person(&self, g: &Inner, conv: &str) -> bool {
        let starting = g.store.conversation(conv).ok().flatten().is_some_and(|c| c.state == ConvState::Starting);
        starting
            && g.store.reception(conv).ok().flatten().is_some_and(|r| {
                matches!(r.kind, ReceptionKind::Person | ReceptionKind::Assigned) && r.session_key.is_none()
            })
    }

    /// The session started for conversation `conv`, its reception (not one the person handed it to), once it has one:
    /// what 继续 resumes.
    pub(super) fn reception_session(&self, g: &Inner, conv: &str) -> Option<super::spawn::Started> {
        let r = g.store.reception(conv).ok().flatten().filter(|r| r.kind != ReceptionKind::Assigned)?;
        self.started(g, r.session_key.as_deref()?)
    }

    /// The person pressed 新开 or 继续 on conversation `conv`'s card in their inbox (`inbox_start`), for `msgs`, all of
    /// it waiting there (oldest first; `because`: why the first waits there). Its reception, resumed, once it has one
    /// (继续); else a reception of its own started for it, its project's history searched first (新开); or, its
    /// project's receptions not answering by themselves, a session of the person's own, the conversation theirs
    /// (`assigned`). As their choice, it waits for no slot and asks nothing of its project's other gates, but for one
    /// to run in: with as many running as may, it says so, and nothing moves. Started, it is bound to the conversation
    /// all at once (`reception_bound`); if it can't be, what waited goes back to the inbox, saying why.
    pub(super) fn reception_by_person(
        self: &Arc<Self>,
        g: &mut Inner,
        conv: &Conversation,
        msgs: Vec<Message>,
        because: &str,
        only: Option<super::spawn::Agent>,
    ) -> Result<()> {
        let at = conv.project.clone().ok_or_else(|| anyhow!("这个对话还没有选定项目，没法新开会话"))?;
        let p = self.project_at(&at).ok_or_else(|| anyhow!("{} 已不是本机注册的项目，没法新开会话", at.name))?;
        let name = p.name();
        if !p.is_no_project()
            && !self.desk_candidates(&conv.peer_person).iter().any(|(choice, _)| choice.path == at.path)
        {
            bail!("{name} 已不再接收 {} 的消息，没法在这里新开", conv.peer_person);
        }
        anyhow::ensure!(!msgs.is_empty(), "这个对话没有等在收件箱里的消息");
        // One start of a conversation's session at a time: one still under way (its search, its agent) is let finish.
        if g.starting.contains_key(&held_for(&conv.id)) {
            bail!("这个对话的会话还在创建中，等它结束后再试");
        }
        let start =
            self.person_start_as(g, &msgs[0], &name, only).ok_or_else(|| anyhow!("本机没有能新开会话的 Agent"))?;
        if let Some(why) = start.blocked {
            bail!("{why}");
        }
        let resume = start.resume;
        if let Some(s) = &resume
            && (g.starting.contains_key(&s.key) || g.live.contains_key(&s.key))
        {
            bail!("这个对话的接待会话 {} 还在运行，等它这一轮结束后再试", s.name);
        }
        let answering = self.cfg().lead.answers(&name);
        let reason = match &resume {
            Some(s) => Why::new(
                "manual_resumed",
                format!("the person resumed {}, its conversation's reception, from their inbox", s.name),
            )
            .with("session", &s.name),
            None if answering => Why::new(
                "manual_new_session",
                format!("the person started a {} reception for it from their inbox", start.agent.shown()),
            ),
            None => Why::new(
                "manual_new_session",
                format!("the person started a new {} session for it from their inbox", start.agent.shown()),
            ),
        }
        .with("because", because)
        .with("agent", start.agent.cli())
        .with("project", &name);
        // A queue- or sidecar-resumable session is resumed as any offline one is (`resume_by_person`): its conversation back with it.
        if let Some(s) = resume.as_ref().filter(|s| self.resumes_via_offline(g, &s.key)) {
            if !self.conversation_to(g, &conv.id, &[ConvState::Inbox], ConvState::Bound, Some(&reason)) {
                bail!("这个对话刚刚有了变化，请刷新后重试");
            }
            if let Err(e) = self.resume_by_person(g, &msgs, &name, s, reason) {
                let rollback = Why::new("manual", "resuming the conversation's session couldn't be done");
                self.conversation_to(g, &conv.id, &[ConvState::Bound], ConvState::Inbox, Some(&rollback));
                return Err(e);
            }
            return Ok(());
        }
        let mut launch = match self.launch_in(g, &p, resume.as_ref(), Some(start.agent)) {
            Ok(launch) => launch,
            Err(Some(why)) if why.code == "new_session_busy" => {
                bail!("已有 {} 个为消息新开的会话在运行，等其中一个结束后再试", why.args.get("max").map_or("3", |m| m))
            }
            Err(_) => bail!("本机没有能新开会话的 Agent：要装好并接入 {} 的 Codex 或 Claude Code", crate::BRAND),
        };
        // Claim the conversation transition before touching `receptions`, so a failed CAS never destroys an existing
        // reception record.
        if !self.conversation_to(g, &conv.id, &[ConvState::Inbox], ConvState::Starting, Some(&reason)) {
            bail!("这个对话刚刚有了变化，请刷新后重试");
        }
        if resume.is_none() {
            let kind = if answering { ReceptionKind::Person } else { ReceptionKind::Assigned };
            match kind {
                ReceptionKind::Person => launch.conversation = Some(conv.id.clone()),
                _ => launch.assign = Some(conv.id.clone()),
            }
            let before = g.store.reception(&conv.id)?;
            let rollback = |restore_before: bool| {
                if restore_before && let Some(b) = &before {
                    let change = ReceptionChange { state: Some(b.state), ..Default::default() };
                    self.note_reception(g, &conv.id, &change);
                }
                let back = Why::new("manual", "starting a session for the conversation couldn't be reserved");
                self.conversation_to(g, &conv.id, &[ConvState::Starting], ConvState::Inbox, Some(&back));
            };
            // A reservation left from before, that never took it: this one takes its place.
            if before.as_ref().is_some_and(|r| r.state != ReceptionState::Failed) {
                let change = ReceptionChange { state: Some(ReceptionState::Failed), ..Default::default() };
                if let Err(e) = g.store.reception_update(&conv.id, &change) {
                    rollback(false);
                    return Err(e);
                }
            }
            let held = held_for(&conv.id);
            let reserve = NewReception {
                conversation: &conv.id,
                project: &at,
                agent: launch.agent.kind(),
                kind,
                start_key: &held,
                session_key: None,
            };
            match g.store.reception_reserve(&reserve) {
                Ok(true) => {}
                Ok(false) => {
                    rollback(true);
                    bail!("这个对话刚刚有了变化，请刷新后重试");
                }
                Err(e) => {
                    rollback(true);
                    return Err(e);
                }
            }
        }
        let route = MessageRoute {
            recipient_project: Some(name.clone()),
            delivered_session: None,
            selection: Some("manual".into()),
            reason: Some(reason.clone()),
        };
        for msg in &msgs {
            g.store.route_message(&msg.id, &route)?;
            g.store.status(&msg.id, "routing", util::now_ms(), &reason)?;
        }
        self.run_by_person(g, msgs, &name, launch, reason);
        Ok(())
    }

    /// What of conversation `conv` waits in the inbox, oldest first: what the person's 新开 or 继续 takes up.
    pub(super) fn conversation_inbox(&self, g: &Inner, conv: &str) -> Vec<Message> {
        let records = g.store.conversation_records(conv).unwrap_or_default();
        records
            .into_iter()
            .filter(|r| {
                r.direction == Direction::Incoming
                    && r.status == "inbox"
                    && r.delivered_session.is_none()
                    && self.ours(g, r)
            })
            .map(|r| r.message)
            .collect()
    }

    /// The person is handing message `id` from their inbox to their session `key` (`inbox_assign`): its conversation,
    /// if it is one waiting there, is bound to that session first (`ReceptionKind::Assigned`), or not at all (it
    /// changed meanwhile, or the binding couldn't be kept), and then nothing is handed either: they may try again. That session is the person's still: it is only where the conversation goes. None when
    /// `id` is no such conversation's; else what else of it waits in the inbox, to hand that session with it.
    pub(super) fn reception_assign(&self, g: &Inner, id: &str, key: &str) -> Result<Option<Assigned>> {
        let Some(conv) = g.store.conversation_of(id)? else { return Ok(None) };
        let Some(c) = g.store.conversation(&conv)? else { return Ok(None) };
        if c.state != ConvState::Inbox {
            return Ok(None);
        }
        // A session of the person's may be handed several conversations; a reception's own stays its own (a conversation
        // handed to it is only routed there).
        let cfg = self.cfg();
        let (cwd, dirs) = g.live.get(key).map(|l| (l.reg.cwd.clone(), l.dirs.clone())).unwrap_or_default();
        let at = c
            .project
            .clone()
            .or_else(|| cfg.project_of(&cwd, &dirs).map(project_ref))
            .unwrap_or_else(|| ProjectRef { path: cwd.clone(), name: String::new() });
        let why = Why::new("manual", "the person gave its conversation to a session of theirs from the inbox");
        // Claim the conversation transition before modifying `receptions`, so a failed CAS never overwrites an existing
        // reception record.
        if !self.conversation_to(g, &conv, &[ConvState::Inbox], ConvState::Bound, Some(&why)) {
            bail!("这个对话刚刚有了变化，请刷新后重试");
        }
        let before = g.store.reception(&conv)?;
        let rollback = |restore_before: bool| {
            if restore_before && let Some(b) = &before {
                let change = ReceptionChange { state: Some(b.state), ..Default::default() };
                self.note_reception(g, &conv, &change);
            }
            let back = Why::new("manual", "giving it to the session couldn't be done");
            self.conversation_to(g, &conv, &[ConvState::Bound], ConvState::Inbox, Some(&back));
        };
        // The session it had is no longer its: this one is, by the person's choice.
        if before.as_ref().is_some_and(|r| r.state != ReceptionState::Failed) {
            let change = ReceptionChange { state: Some(ReceptionState::Failed), ..Default::default() };
            if let Err(e) = g.store.reception_update(&conv, &change) {
                rollback(false);
                return Err(e);
            }
        }
        let agent = g.live.get(key).map(|l| l.reg.agent.clone()).unwrap_or_default();
        let reserve = NewReception {
            conversation: &conv,
            project: &at,
            agent: &agent,
            kind: ReceptionKind::Assigned,
            start_key: &held_for(&conv),
            session_key: Some(key),
        };
        match g.store.reception_reserve(&reserve) {
            Ok(true) => {}
            Ok(false) => {
                rollback(true);
                bail!("这个对话刚刚有了变化，请刷新后重试");
            }
            Err(e) => {
                rollback(true);
                return Err(e.context(format!("binding the conversation {conv} to {key}")));
            }
        }
        let native = key.split_once(':').map(|(_, n)| n);
        let change = ReceptionChange { state: Some(ReceptionState::Running), native_id: native, ..Default::default() };
        if let Err(e) = g.store.reception_update(&conv, &change) {
            let fail = ReceptionChange { state: Some(ReceptionState::Failed), ..Default::default() };
            self.note_reception(g, &conv, &fail);
            rollback(false);
            return Err(e);
        }
        // What else of it waits in the inbox goes with it, oldest first.
        let records = g.store.conversation_records(&conv)?;
        let more = records
            .into_iter()
            .filter(|r| {
                r.message.id != id
                    && r.direction == Direction::Incoming
                    && r.status == "inbox"
                    && r.delivered_session.is_none()
                    && self.ours(g, r)
            })
            .map(|r| r.message)
            .collect();
        Ok(Some(Assigned { conv, more }))
    }

    /// Undoes `reception_assign` when what came after it couldn't be done: the conversation back in the inbox, bound
    /// to no session.
    pub(super) fn reception_unassign(&self, g: &Inner, a: &Assigned) {
        let change = ReceptionChange { state: Some(ReceptionState::Failed), ..Default::default() };
        self.note_reception(g, &a.conv, &change);
        let why = Why::new("manual", "giving it to the session couldn't be done");
        self.conversation_to(g, &a.conv, &[ConvState::Bound], ConvState::Inbox, Some(&why));
    }

    /// The person ignored message `id` in their inbox (`inbox_ignore`): its conversation, if it is one, is ignored once
    /// nothing else of it waits there.
    pub(super) fn reception_ignored(&self, g: &Inner, id: &str) {
        let Some(conv) = g.store.conversation_of(id).ok().flatten() else { return };
        let records = g.store.conversation_records(&conv).unwrap_or_default();
        if records.iter().any(|r| r.status == "inbox" && r.delivered_session.is_none() && r.message.id != id) {
            return;
        }
        let why = Why::new("ignored_by_person", "the person ignored it in their inbox");
        self.conversation_to(g, &conv, &[ConvState::Inbox], ConvState::Ignored, Some(&why));
    }

    /// Whether the session `key` is a conversation's reception, by that session itself (`reception_role`): never one
    /// the person handed a conversation to.
    pub(super) fn is_reception(&self, g: &Inner, key: &str) -> bool {
        self.reception_role(g, key).is_some()
    }

    /// Moves conversation `id` to `to` from any of `from`, as it is now. Whether it moved.
    pub(super) fn conversation_to(
        &self,
        g: &Inner,
        id: &str,
        from: &[ConvState],
        to: ConvState,
        why: Option<&Why>,
    ) -> bool {
        // A change between reading and moving it (a message put in it) is read again.
        for _ in 0..3 {
            let Ok(Some(c)) = g.store.conversation(id) else { return false };
            if c.state == to {
                return true;
            }
            if !from.contains(&c.state) {
                return false;
            }
            let change = ConvChange { why, ..Default::default() };
            match g.store.conversation_move(id, c.rev, to, &change) {
                Ok(true) => return true,
                Ok(false) => continue,
                Err(e) => {
                    log(&format!("moving the conversation {id} to {}: {e:#}", to.as_str()));
                    return false;
                }
            }
        }
        false
    }

    fn note_reception(&self, g: &Inner, conv: &str, change: &ReceptionChange) {
        if let Err(e) = g.store.reception_update(conv, change) {
            log(&format!("noting the reception of {conv}: {e:#}"));
        }
    }

    /// The registered project kept as `at`: by its folder, whatever it is called now; or this machine's built-in
    /// projectless workspace.
    pub(super) fn project_at(&self, at: &ProjectRef) -> Option<Project> {
        let cfg = self.cfg();
        let odd = cfg.odd_projects();
        cfg.projects.iter().filter(|p| !odd.contains(p)).find(|p| project_ref(p).path == at.path).cloned().or_else(
            || {
                (!self.headless && (at.name == crate::config::NO_PROJECT_NAME || self.is_no_project_path(&at.path)))
                    .then(|| self.no_project())
            },
        )
    }

    /// What the project kept as `at` is called now: as registered, else as it was chosen.
    pub(super) fn project_name_now(&self, at: &ProjectRef) -> String {
        self.project_at(at).map_or_else(|| at.name.clone(), |p| p.name())
    }

    /// What the project of `conv` is called now.
    fn project_at_name(&self, conv: &Conversation) -> Option<String> {
        conv.project.as_ref().and_then(|p| self.project_at(p)).map(|p| p.name())
    }
}

/// A conversation bound to the session the person handed it to from their inbox (`reception_assign`).
pub(super) struct Assigned {
    pub conv: String,
    /// What else of it waited in the inbox, oldest first: to that session too.
    pub more: Vec<Message>,
}

/// `p` as a conversation keeps it: its folder as it really is (links followed), and its name now.
pub(super) fn project_ref(p: &Project) -> ProjectRef {
    let path = crate::config::expand_home(&p.path);
    let real = std::fs::canonicalize(&path).map(|p| p.display().to_string()).unwrap_or(path);
    ProjectRef { path: real, name: p.name() }
}

/// `route` again, for another message of the same conversation: None for a start, which takes them all.
pub(super) fn again(route: &Route) -> Option<Route> {
    Some(match route {
        Route::Session { key, address, selection, reason, answers } => Route::Session {
            key: key.clone(),
            address: address.clone(),
            selection,
            reason: reason.clone(),
            answers: answers.clone(),
        },
        Route::Away { address, reason } => Route::Away { address: address.clone(), reason: reason.clone() },
        Route::Inbox { reason } => Route::Inbox { reason: reason.clone() },
        Route::Unpicked { n, reason } => Route::Unpicked { n: *n, reason: reason.clone() },
        Route::Wait { reason, selection } => Route::Wait { reason: reason.clone(), selection },
        Route::Choose { .. } | Route::Start { .. } => return None,
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::{collections::HashMap, sync::Mutex};

    /// What the first search of each test's project finds, by its folder, and how long it takes.
    static FAKES: Mutex<Option<HashMap<String, (Searched, Duration)>>> = Mutex::new(None);

    #[cfg(unix)] // The tests that start fake agents are.
    pub(super) fn fake(project: &Project, searched: Searched, takes: Duration) {
        FAKES.lock().unwrap().get_or_insert_with(HashMap::new).insert(project_ref(project).path, (searched, takes));
    }

    /// The histories a test's project is read from (its own folders: never this machine's).
    static ROOTS: Mutex<Option<HashMap<String, crate::history::Roots>>> = Mutex::new(None);

    #[cfg(unix)] // The tests that start fake agents are.
    pub(super) fn history_at(project: &Project, roots: crate::history::Roots) {
        ROOTS.lock().unwrap().get_or_insert_with(HashMap::new).insert(project_ref(project).path, roots);
    }

    pub(super) fn roots_of(project: &Project) -> Option<crate::history::Roots> {
        ROOTS.lock().unwrap().as_ref()?.get(&project_ref(project).path).cloned()
    }

    pub(super) fn faked(project: &Project) -> Option<Searched> {
        let (s, takes) = FAKES.lock().unwrap().as_ref()?.get(&project_ref(project).path).cloned()?;
        std::thread::sleep(takes);
        Some(s)
    }
}

/// The desk's part is played here as it will be (`desk`): a teammate's message to `alex/-lead` kept, in a conversation
/// of its own, its project chosen; then whatever reception says of it is done (`place`), as the desk does.
#[cfg(all(test, unix))]
mod scenarios {
    use super::*;
    use crate::{
        config::{Config, NewSession},
        git::GitInfo,
        proto::{SessionReg, Tier},
        store::{NewConversation, RecordContext},
    };
    use iroh::SecretKey;
    use std::path::Path;
    use ulid::Ulid;

    use super::super::spawn::tests::{
        ANNOUNCE, QUEUES, claude_key, code, codex, daemon, ended, from_bob, given, lab, queued_with, ran_with, read,
        runs_with,
    };
    use crate::daemon::{once, placed, record};

    fn claude(bin: &Path) -> NewSession {
        super::super::spawn::tests::claude(bin)
    }

    /// bob's message to alex's machine itself (its desk).
    fn to_desk(body: &str, reply_to: Option<&str>) -> Message {
        Message { to: "alex/-lead".into(), ..from_bob(&format!("{body} {}", Ulid::generate()), reply_to) }
    }

    /// `msg`, from bob's machine, kept as the desk keeps one: routing, in the conversation `conv` (a new one of its
    /// own, coming through `depth` sessions nobody watches, when None).
    fn arrive(d: &Daemon, bob: &SecretKey, msg: &Message, conv: Option<&str>, depth: u8) -> Conversation {
        let g = d.inner.lock().unwrap();
        let mut msg = msg.clone();
        let context = RecordContext {
            sender_key: Some(bob.public().to_string()),
            ..d.message_context(
                &g,
                &msg,
                Direction::Incoming,
                Some("xps".into()),
                Some(d.machine.clone()),
                msg.to.clone(),
            )
        };
        g.store.record(&mut msg, false, false, &context).unwrap();
        g.store.status(&msg.id, "routing", util::now_ms(), &Why::new("lead_routing", "the desk has it")).unwrap();
        let id = conv.unwrap_or(&msg.id).to_string();
        let team = g.team.as_ref().unwrap().id.clone();
        let key = bob.public().to_string();
        let new = NewConversation {
            id: &id,
            team: &team,
            peer_key: &key,
            peer_person: "bob",
            peer_machine: Some("xps"),
            peer_session: &msg.from,
            depth,
            at: util::now_ms(),
        };
        g.store.conversation_open(&new).unwrap();
        g.store.attach_message(&msg.id, &id, util::now_ms()).unwrap();
        g.store.conversation(&id).unwrap().unwrap()
    }

    /// The desk chose the project at `folder` for `conv`: its reception is starting.
    fn chosen(d: &Daemon, conv: &str, folder: &Path) -> Conversation {
        let g = d.inner.lock().unwrap();
        let p = project_at_folder(d, folder);
        let c = g.store.conversation(conv).unwrap().unwrap();
        let change = ConvChange { project: Some(&project_ref(&p)), ..Default::default() };
        assert!(g.store.conversation_move(conv, c.rev, ConvState::Starting, &change).unwrap());
        g.store.conversation(conv).unwrap().unwrap()
    }

    fn project_at_folder(d: &Daemon, folder: &Path) -> Project {
        let cfg = d.cfg();
        cfg.projects.iter().find(|p| Path::new(&p.path) == folder).cloned().expect("a project there")
    }

    /// A new request, as the desk places it once its project is chosen: what became of it (state, note).
    fn request(d: &Arc<Daemon>, bob: &SecretKey, msg: &Message, folder: &Path, depth: u8) -> (String, String) {
        let conv = arrive(d, bob, msg, None, depth);
        let conv = chosen(d, &conv.id, folder);
        place_first(d, &conv, msg)
    }

    fn place_first(d: &Arc<Daemon>, conv: &Conversation, msg: &Message) -> (String, String) {
        let mut g = d.inner.lock().unwrap();
        let p = d.project_at(conv.project.as_ref().unwrap()).unwrap();
        let route = d.reception_route(&g, conv, &p, std::slice::from_ref(msg));
        d.place(&mut g, msg, &p.name(), route).unwrap()
    }

    /// More in `conv` from its sender, with a reply id (the desk asks no Lead about it): as the desk places it.
    fn more(d: &Arc<Daemon>, bob: &SecretKey, conv: &str, msg: &Message) -> (String, String) {
        arrive(d, bob, msg, Some(conv), 0);
        let mut g = d.inner.lock().unwrap();
        let c = g.store.conversation(conv).unwrap().unwrap();
        let route = d.reception_follow(&g, &c, msg);
        d.desk_route(&mut g, &c, msg, route).unwrap()
    }

    /// As if the sessions bob's messages started here were started long ago: he may start more.
    fn forget_starts(d: &Daemon) {
        let g = d.inner.lock().unwrap();
        for (k, _) in g.store.prefixed("started:").unwrap() {
            g.store.set(&k, "{}").unwrap();
        }
    }

    fn conversation(d: &Daemon, id: &str) -> Conversation {
        d.inner.lock().unwrap().store.conversation(id).unwrap().unwrap()
    }

    fn reception(d: &Daemon, conv: &str) -> crate::store::Reception {
        d.inner.lock().unwrap().store.reception(conv).unwrap().expect("its reception")
    }

    fn searched(status: SearchStatus, shown: &str, error: Option<&str>) -> Searched {
        Searched {
            status,
            coverage: Some(serde_json::json!({ "codex_sessions": 3, "claude_sessions": 1, "unreadable": [] })),
            results: Some(serde_json::json!({ "hits": [] })),
            shown: shown.into(),
            error: error.map(Into::into),
        }
    }

    /// Until its conversation is where `state` says.
    async fn until(d: &Daemon, conv: &str, state: ConvState) -> Conversation {
        for _ in 0..2000 {
            let c = conversation(d, conv);
            if c.state == state {
                return c;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{conv} is {:?}, not {state:?}", conversation(d, conv).state);
    }

    fn reg(key: &str, cwd: &Path, name: &str) -> SessionReg {
        SessionReg {
            key: key.into(),
            agent: "codex".into(),
            cwd: cwd.display().to_string(),
            agent_session_id: None,
            pid: None,
            tier: Tier::Pull,
            name: Some(name.into()),
        }
    }

    /// alex's daemon with only the project at `project`, its desk on, starting sessions as `new_session` says; in a team
    /// with bob.
    fn desk_daemon(project: &Path, new_session: NewSession) -> (Arc<Daemon>, SecretKey) {
        let p = Project {
            path: project.display().to_string(),
            folders: Vec::new(),
            name: None,
            description: None,
            repository: None,
            senders: None,
            wake: true,
            pick: true,
            execution_mode: None,
            workflows: Vec::new(),
        };
        let mut cfg = Config { person: Some("alex".into()), projects: vec![p], new_session, ..Config::default() };
        cfg.lead.enabled = true;
        let d = Arc::new(super::super::test_daemon(cfg));
        let bob = crate::daemon::test_team(&d);
        (d, bob)
    }

    #[tokio::test]
    async fn associated_folders_start_receptions_in_the_first_current_folder() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = desk_daemon(&project, claude(&bin));
        let notes = project.with_file_name("notes");
        std::fs::create_dir_all(&notes).unwrap();
        let notes = std::fs::canonicalize(notes).unwrap();
        let mut cfg = (*d.cfg()).clone();
        cfg.projects[0].folders = vec![notes.display().to_string()];
        d.set_config(cfg);
        std::fs::remove_dir_all(&project).unwrap();
        let msg = to_desk("how is the project going?", None);
        d.receive(bob.public(), msg.clone()).unwrap();
        let placed = placed(&d, &msg.id).await;
        assert!(placed.delivered_session.is_some(), "{:?}", placed.timeline);
        ran_with(&runs, 0).await;
        assert_eq!(std::fs::read_to_string(runs.join("cwd0")).unwrap().trim(), notes.display().to_string());
        assert_eq!(reception(&d, &msg.id).project.path, project.display().to_string());
        ended(&d).await;
        std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
    }

    #[tokio::test]
    async fn associated_folders_never_move_a_claude_reception_when_resuming_it() {
        let (project, runs, bin) = lab("exit 0");
        let original = std::fs::canonicalize(&project).unwrap();
        let (d, bob) = desk_daemon(&project, claude(&bin));
        let first = to_desk("how is the project going?", None);
        d.receive(bob.public(), first.clone()).unwrap();
        placed(&d, &first.id).await;
        ran_with(&runs, 0).await;
        ended(&d).await;
        let notes = project.with_file_name("notes");
        std::fs::create_dir_all(&notes).unwrap();
        let notes = std::fs::canonicalize(notes).unwrap();
        let mut cfg = (*d.cfg()).clone();
        cfg.projects[0].folders = vec![notes.display().to_string(), original.display().to_string()];
        d.set_config(cfg);
        let follow = to_desk("and the rollout?", Some(&first.id));
        d.receive(bob.public(), follow.clone()).unwrap();
        placed(&d, &follow.id).await;
        ran_with(&runs, 1).await;
        assert_eq!(std::fs::read_to_string(runs.join("cwd1")).unwrap().trim(), original.display().to_string());
        ended(&d).await;
        let mut cfg = (*d.cfg()).clone();
        cfg.projects[0].folders = vec![notes.display().to_string()];
        d.set_config(cfg);
        let removed = to_desk("can you continue?", Some(&follow.id));
        d.receive(bob.public(), removed.clone()).unwrap();
        let r = placed(&d, &removed.id).await;
        assert_eq!(r.status, "inbox", "a removed working folder must not resume through the new default");
        assert!(r.delivered_session.is_none());
        assert_eq!(runs_with(&runs).len(), 2);
        std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
    }

    /// The whole way, as it comes: bob's agent messages alex's machine; the desk, with one project, chooses it; a
    /// reception takes it, never the person's open sessions (busy or not), its first prompt saying what it may answer
    /// once. bob's answer to it, once it has ended, resumes the same one. A daemon starting again meanwhile (placing
    /// what it left) hands none of it to an open session either.
    #[tokio::test]
    async fn through_the_desk_a_request_gets_its_reception_and_never_an_open_session() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = desk_daemon(&project, claude(&bin));
        let busy = d.register(Some(1), reg("codex:busy", &project, "api-busy"), GitInfo::default()).unwrap().address;
        let idle = d.register(Some(2), reg("codex:idle", &project, "api-idle"), GitInfo::default()).unwrap().address;
        d.inner.lock().unwrap().live.get_mut("codex:busy").unwrap().status = Some(("busy".into(), util::now_ms()));
        let first = to_desk("how far is the token work?", None);
        let (state, note) = d.receive(bob.public(), first.clone()).unwrap();
        assert_eq!(state, "received", "{note}");
        let r = placed(&d, &first.id).await;
        let session = r.delivered_session.clone().unwrap();
        assert!(session != busy && session != idle, "{session}");
        assert_eq!(until(&d, &first.id, ConvState::Bound).await.project.unwrap().name, "api");
        ran_with(&runs, 0).await;
        let prompt = given(&runs, 0);
        let note = render::reception_note("api", true);
        assert_eq!(prompt.matches(&note).count(), 1, "{prompt}");
        assert!(!prompt.contains("先征得本对话用户同意") && !prompt.contains("用户未在场可用 ask_user"), "{prompt}");
        ended(&d).await;

        let next = to_desk("and the expiry?", Some(&first.id));
        d.receive(bob.public(), next.clone()).unwrap();
        let r = placed(&d, &next.id).await;
        assert_eq!(r.delivered_session.as_deref(), Some(session.as_str()), "{:?}", r.timeline);
        assert_eq!(r.delivery_method.as_deref(), Some("resumed_session"));
        assert_eq!(ran_with(&runs, 1).await[1], "--resume");
        ended(&d).await;

        // Full house: a new one waits for a slot; a daemon starting again places what it left, and no open session
        // gets it.
        for n in 0..3 {
            d.spawned.lock().unwrap().insert(format!("running-{n}"), 1);
        }
        // From carol: bob, with a conversation going, would have the Lead decide whether it follows it.
        let carol = SecretKey::generate();
        d.inner.lock().unwrap().team.as_mut().unwrap().put_member(&d.key, carol.public(), "carol", "air", true);
        let other = Message { from: "carol/site-codex".into(), ..to_desk("a new question", None) };
        let (state, note) = d.receive(carol.public(), other.clone()).unwrap();
        assert_eq!(state, "queued", "{note}");
        d.dispatch(&other.id).await.unwrap();
        let r = record(&d, &other.id);
        assert_eq!((r.status.as_str(), r.delivered_session.as_deref()), ("routing", None), "{:?}", r.timeline);
        {
            let mut g = d.inner.lock().unwrap();
            for address in [&busy, &idle] {
                assert!(g.pending(address).unwrap().is_empty(), "{address} got it");
            }
        }
        d.spawned.lock().unwrap().clear();
        d.retry_starts();
        let r = placed(&d, &other.id).await;
        let new = r.delivered_session.unwrap();
        assert!(new != busy && new != idle && new != session, "{new}");
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// The person works in the project, one session busy, one waiting for them: what comes to the desk goes to neither,
    /// though either would take a message to the project. A reception of its own takes it, in the project's folder,
    /// with the project's history searched first; the conversation is bound to it, and its messages are in it.
    #[tokio::test]
    async fn the_persons_open_sessions_never_get_what_comes_to_the_desk() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let busy = d.register(Some(1), reg("codex:busy", &project, "api-busy"), GitInfo::default()).unwrap().address;
        let idle = d.register(Some(2), reg("codex:idle", &project, "api-idle"), GitInfo::default()).unwrap().address;
        d.inner.lock().unwrap().live.get_mut("codex:busy").unwrap().status = Some(("busy".into(), util::now_ms()));
        let cite = "codex:019a7c2e-4b1d-7f30-9c55-2e8d6a1b3f04#37";
        tests::fake(
            &project_at_folder(&d, &project),
            searched(SearchStatus::Found, &format!("{cite} · main · fixed the token expiry"), None),
            Duration::ZERO,
        );
        let msg = to_desk("how far is the token work?", None);
        let (state, note) = request(&d, &bob, &msg, &project, 0);
        assert_eq!(state, "received", "{note}");
        let r = placed(&d, &msg.id).await;
        let key = claude_key(&runs, 0).await;
        let session = r.delivered_session.clone().unwrap();
        assert!(session != busy && session != idle, "{session}");
        assert_eq!((r.selection.as_deref(), code(&r)), (Some("new_session"), "new_session"), "{:?}", r.timeline);
        assert_eq!(read(&runs, "cwd0").trim(), std::fs::canonicalize(&project).unwrap().display().to_string());
        {
            let mut g = d.inner.lock().unwrap();
            for address in [&busy, &idle] {
                assert!(g.pending(address).unwrap().is_empty(), "{address} got it");
            }
        }
        let prompt = given(&runs, 0);
        assert!(prompt.starts_with("Starling started this session in the project api"), "{prompt}");
        assert!(prompt.contains("fixed the token expiry") && prompt.contains(&msg.body), "{prompt}");
        // Its refs whole, and it is told to keep them so in its answer.
        assert!(prompt.contains(cite) && prompt.contains("copy it whole, never shortened"), "{prompt}");
        assert!(prompt.contains("history_search") && prompt.contains(&msg.id), "{prompt}");
        // Only what can be checked: nothing of whether its person watches, or approved anything.
        assert!(
            !prompt.contains("isn't watching") && !prompt.contains("不在场") && !prompt.contains("已授权"),
            "{prompt}"
        );
        let c = until(&d, &msg.id, ConvState::Bound).await;
        assert_eq!(c.project.unwrap().name, "api");
        let rec = reception(&d, &msg.id);
        assert_eq!((rec.kind, rec.agent.as_str()), (ReceptionKind::Started, "claude-code"));
        assert_eq!(rec.session_key.as_deref(), Some(key.as_str()));
        assert_eq!(rec.native_id.as_deref(), key.split_once(':').map(|(_, id)| id));
        assert_eq!(d.inner.lock().unwrap().store.conversation_of(&msg.id).unwrap().as_deref(), Some(msg.id.as_str()));
        // Nothing pops up: the person isn't to take it up.
        assert!(d.popped.lock().unwrap().is_empty(), "{:?}", d.popped.lock().unwrap());
        ended(&d).await;
        assert_eq!(reception(&d, &msg.id).state, ReceptionState::Idle);
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// Reserved, searched, started, answered: in that order, as the times kept say. Its answer is in the conversation.
    #[tokio::test]
    async fn it_is_reserved_then_searched_then_started_then_answers() {
        let (project, runs, bin) = lab("sleep 1");
        let (d, bob) = daemon(&project, claude(&bin));
        let p = project_at_folder(&d, &project);
        tests::fake(&p, searched(SearchStatus::Found, "something", None), Duration::from_millis(200));
        let msg = to_desk("what changed in api?", None);
        request(&d, &bob, &msg, &project, 0);
        let r = placed(&d, &msg.id).await;
        let key = claude_key(&runs, 0).await;
        let answer = d
            .send(
                key.clone(),
                &msg.from,
                "the expiry is 15 minutes now",
                Some(msg.id.clone()),
                true,
                false,
                None,
                vec![],
            )
            .await
            .unwrap();
        let answered = record(&d, &answer.ids[0]);
        let (rec, search) = {
            let g = d.inner.lock().unwrap();
            (g.store.reception(&msg.id).unwrap().unwrap(), g.store.first_search(&msg.id).unwrap().unwrap())
        };
        let finished = search.finished_at.unwrap();
        let started = rec.started_at.unwrap();
        assert!(rec.reserved_at <= search.started_at && search.started_at + 150 <= finished, "{rec:?} {search:?}");
        assert!(finished <= started && started < answered.message.sent_at, "{rec:?} {search:?} {answered:?}");
        assert_eq!((search.status, search.attempt), (SearchStatus::Found, 1));
        assert_eq!(search.query, msg.body);
        assert_eq!(r.delivered_session.as_deref(), Some(answered.message.from.as_str()));
        let of = d.inner.lock().unwrap().store.conversation_of(&answer.ids[0]).unwrap();
        assert_eq!(of.as_deref(), Some(msg.id.as_str()));
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// What the search found is cut, past what a first prompt holds, only between lines: no ref is cut short.
    #[test]
    fn what_was_found_is_cut_between_lines_never_inside_a_ref() {
        let line = |n: usize| format!("claude:7d1f0b4e-2c9a-4e57-8a63-0f5b9d2e1c{n:02}#12 · fixed it");
        let found: String = (0..40).map(|n| line(n) + "\n").collect();
        let start = render::ReceptionStart {
            person: "alex",
            project: "api",
            folder: "~/work/api",
            sender: "bob",
            from: "bob/web-codex",
            conversation: "01K",
            said: &[],
            search: "found",
            found: &found,
            found_chars: 1000,
            error: None,
            sessions: 40,
        };
        let prompt = render::reception_start(&start, "");
        assert!(prompt.contains("(cut here"), "{prompt}");
        let kept: Vec<&str> = prompt.lines().filter(|l| l.starts_with("claude:")).collect();
        assert!(!kept.is_empty() && kept.len() < 40);
        assert!(kept.iter().enumerate().all(|(n, l)| *l == line(n)), "{kept:?}");
    }

    /// A Codex thread `id` in `cwd`, in the history at `roots`: what was asked, then answered, as Codex writes it.
    fn codex_session(roots: &crate::history::Roots, id: &str, cwd: &Path, asked: &str, answered: &str) {
        use serde_json::json;
        let cwd = cwd.display().to_string();
        let ts = |m: u32| format!("2026-10-20T09:{m:02}:00.000Z");
        let lines = [
            json!({"timestamp": ts(0), "type": "session_meta", "payload": {"id": id, "timestamp": ts(0), "cwd": cwd,
                "originator": "codex_exec", "cli_version": "0.164.0", "source": "exec",
                "git": {"branch": "main", "commit_hash": "abc"}}}),
            json!({"timestamp": ts(1), "type": "response_item", "payload": {"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": asked}]}}),
            json!({"timestamp": ts(2), "type": "response_item", "payload": {"type": "message", "role": "assistant",
                "content": [{"type": "output_text", "text": answered}]}}),
        ];
        let path = roots.codex.join("sessions/2026/10/20").join(format!("rollout-2026-10-20T09-00-00-{id}.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    }

    /// A Claude Code session `id` in `cwd`, in the history at `roots`, as Claude Code writes it.
    fn claude_session(roots: &crate::history::Roots, id: &str, cwd: &Path, asked: &str, answered: &str) {
        use serde_json::json;
        let at = cwd.display().to_string();
        let line = |m: u32, role: &str, content: serde_json::Value| {
            json!({"type": role, "cwd": at, "sessionId": id, "gitBranch": "main", "isSidechain": false,
                "userType": "external", "timestamp": format!("2026-10-20T10:{m:02}:00.000Z"), "uuid": format!("u{m}"),
                "version": "2.1.312", "message": {"role": role, "content": content}})
        };
        let lines = [
            json!({"type": "ai-title", "aiTitle": "Token refresh", "sessionId": id}),
            line(1, "user", json!(asked)),
            line(2, "assistant", json!([{"type": "text", "text": answered}])),
        ];
        let folder: String = at.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        let path = roots.claude.join("projects").join(folder).join(format!("{id}.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    }

    /// The first search reads the project's real history (synthetic, in the test's own folders): what a Codex session
    /// and a Claude Code session each said comes to the reception before it starts, with each record's ref whole, and
    /// the search is kept as found, covering both. A project with no history is kept as empty, and said so.
    #[tokio::test]
    async fn the_first_search_brings_both_agents_history_with_whole_refs() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let p = project_at_folder(&d, &project);
        let dir = project.parent().unwrap().join("history");
        let roots = crate::history::Roots {
            codex: dir.join("codex"),
            claude: dir.join("claude"),
            agy: vec![dir.join("agy")],
            state: dir.join("state"),
        };
        let real = std::fs::canonicalize(&project).unwrap();
        let (codex_id, claude_id) = ("019a7c2e-4b1d-7f30-9c55-2e8d6a1b3f04", "7d1f0b4e-2c9a-4e57-8a63-0f5b9d2e1c00");
        codex_session(
            &roots,
            codex_id,
            &real,
            "how is the token expiry?",
            "The token expiry is 15 minutes now. Evidence X-417.",
        );
        claude_session(
            &roots,
            claude_id,
            &real,
            "and the token refresh?",
            "The token refresh moved to /v2/refresh. Evidence Y-628.",
        );
        tests::history_at(&p, roots);
        let msg = to_desk("where are the token expiry and refresh?", None);
        request(&d, &bob, &msg, &project, 0);
        placed(&d, &msg.id).await;
        ran_with(&runs, 0).await;
        let prompt = given(&runs, 0);
        assert!(prompt.contains("X-417") && prompt.contains("Y-628"), "both agents' facts: {prompt}");
        assert!(
            prompt.contains(&format!("codex:{codex_id}")) && prompt.contains(&format!("claude:{claude_id}")),
            "{prompt}"
        );
        assert!(
            prompt.contains(&format!("codex:{codex_id}#")) || prompt.contains(&format!("claude:{claude_id}#")),
            "a cite: {prompt}"
        );
        assert!(!prompt.contains("历史读取失败"), "{prompt}");
        let search = d.inner.lock().unwrap().store.first_search(&msg.id).unwrap().unwrap();
        assert_eq!(search.status, SearchStatus::Found, "{search:?}");
        let coverage = search.coverage.unwrap();
        assert_eq!((coverage["codex_sessions"].as_u64(), coverage["claude_sessions"].as_u64()), (Some(1), Some(1)));
        ended(&d).await;

        // The same history, a question none of it is about: empty, its latest sessions shown all the same.
        let unrelated = to_desk("zebra quantum notes", None);
        request(&d, &bob, &unrelated, &project, 0);
        placed(&d, &unrelated.id).await;
        ran_with(&runs, 1).await;
        let search = d.inner.lock().unwrap().store.first_search(&unrelated.id).unwrap().unwrap();
        assert_eq!(search.status, SearchStatus::Empty, "{search:?}");
        let prompt = given(&runs, 1);
        assert!(prompt.contains("No record matches the question's words directly"), "{prompt}");
        assert!(!prompt.contains("found nothing") && !prompt.contains("no earlier session"), "{prompt}");
        assert!(prompt.contains(&format!("claude:{claude_id}")) && !prompt.contains("What it found:"), "{prompt}");
        ended(&d).await;

        // A question about how it is going, in words no record has: empty, and its latest sessions are what answers it.
        let going = to_desk("最近在忙什么？开发进度怎么样？", None);
        request(&d, &bob, &going, &project, 0);
        placed(&d, &going.id).await;
        ran_with(&runs, 2).await;
        let search = d.inner.lock().unwrap().store.first_search(&going.id).unwrap().unwrap();
        assert_eq!(search.status, SearchStatus::Empty, "{search:?}");
        let prompt = given(&runs, 2);
        assert!(!prompt.contains("found nothing") && !prompt.contains("no history"), "{prompt}");
        assert!(prompt.contains("the latest sessions below are what to answer from"), "{prompt}");
        assert!(prompt.contains("What the project's latest sessions did:") && prompt.contains("X-417"), "{prompt}");
        ended(&d).await;

        // Another project here with no history at all: read, and empty, never failed.
        let web = project.with_file_name("web");
        let w = project_at_folder(&d, &web);
        let none = project.parent().unwrap().join("none");
        tests::history_at(
            &w,
            crate::history::Roots {
                codex: none.join("codex"),
                claude: none.join("claude"),
                agy: vec![none.join("agy")],
                state: none.join("state"),
            },
        );
        std::fs::create_dir_all(none.join("codex/sessions")).unwrap();
        std::fs::create_dir_all(none.join("claude/projects")).unwrap();
        let other = to_desk("anything on web?", None);
        request(&d, &bob, &other, &web, 0);
        placed(&d, &other.id).await;
        ran_with(&runs, 3).await;
        let search = d.inner.lock().unwrap().store.first_search(&other.id).unwrap().unwrap();
        assert_eq!(search.status, SearchStatus::Empty, "{search:?}");
        assert!(given(&runs, 3).contains("this project has no history yet"));
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// No test reads this machine's history: roots that are (or hold, or are in) its own stop the test.
    #[test]
    fn a_test_never_reads_this_machines_history() {
        let real = this_machines_roots();
        for roots in [
            crate::history::Roots {
                codex: real.codex.clone(),
                claude: "/t/c".into(),
                agy: vec!["/t/a".into()],
                state: "/t/s".into(),
            },
            crate::history::Roots {
                codex: "/t/x".into(),
                claude: real.claude.join("projects"),
                agy: vec!["/t/a".into()],
                state: "/t/s".into(),
            },
            crate::history::Roots {
                codex: "/t/x".into(),
                claude: "/t/c".into(),
                agy: vec![real.agy[0].join("brain")],
                state: "/t/s".into(),
            },
            crate::history::Roots {
                codex: "/t/x".into(),
                claude: "/t/c".into(),
                agy: vec!["/t/a".into()],
                state: real.state.parent().unwrap().into(),
            },
        ] {
            let caught = std::panic::catch_unwind(|| not_this_machines(&roots));
            assert!(caught.is_err(), "{roots:?}");
        }
        let dir = std::env::temp_dir().join("reason-network-history-check");
        not_this_machines(&crate::history::Roots {
            codex: dir.join("codex"),
            claude: dir.join("claude"),
            agy: vec![dir.join("agy")],
            state: dir.join("state"),
        });
    }

    /// A first search is failed when nothing could be read, partial when only some could, empty only when all was read
    /// and nothing is there.
    #[test]
    fn a_first_search_is_found_empty_partial_or_failed_as_the_history_says() {
        let codex = "/home/a/.codex/sessions";
        let file = "/home/a/.codex/sessions/2026/10/rollout-1.jsonl";
        assert_eq!(first_status(0, &[], 0, false), SearchStatus::Empty);
        // Sessions there, none about the question: empty (their overview is no hit).
        assert_eq!(first_status(3, &[], 0, false), SearchStatus::Empty);
        assert_eq!(first_status(3, &[], 2, false), SearchStatus::Found);
        assert_eq!(first_status(3, &[file], 1, false), SearchStatus::Partial);
        assert_eq!(first_status(2, &[codex], 0, false), SearchStatus::Partial);
        assert_eq!(first_status(0, &[codex], 0, false), SearchStatus::Failed);
        assert_eq!(first_status(0, &[file], 0, false), SearchStatus::Failed);
        assert_eq!(first_status(4, &[], 0, true), SearchStatus::Failed);
    }

    /// One line longer than a first prompt holds, the search's first record: cut between words, its ref whole, and
    /// said to be cut; a first word longer than that, kept whole.
    #[test]
    fn one_long_line_found_is_cut_between_words_its_ref_whole() {
        let cite = "codex:019a7c2e-4b1d-7f30-9c55-2e8d6a1b3f04#37";
        let found = format!("{cite} · main · {}", "the expiry was moved to fifteen minutes ".repeat(400));
        let start = |found: &str| {
            let start = render::ReceptionStart {
                person: "alex",
                project: "api",
                folder: "~/work/api",
                sender: "bob",
                from: "bob/web-codex",
                conversation: "01K",
                said: &[],
                search: "found",
                found,
                found_chars: 1000,
                error: None,
                sessions: 2,
            };
            render::reception_start(&start, "")
        };
        let prompt = start(&found);
        assert!(prompt.contains(&format!("What it found:\n{cite} · main · the expiry")), "{prompt}");
        assert!(prompt.contains("(cut here"), "{prompt}");
        let kept = prompt.lines().find(|l| l.starts_with(cite)).unwrap();
        // A prefix of it, ending between words.
        assert!(kept.len() < found.len() && found.starts_with(kept), "{kept}");
        assert!(found[kept.len()..].starts_with(' '), "{kept}");
        let one_word = format!("{cite}{}", "x".repeat(3000));
        let prompt = start(&one_word);
        assert!(prompt.contains(&one_word), "kept whole");
    }

    /// What its first prompt says of the history: what was found; that nothing matched the question's words (the
    /// latest sessions answering how it is going), or that there is no history at all; that it found only part; that it
    /// couldn't read it (or took too long), never that there is none. Each kept as it came out.
    #[tokio::test]
    async fn its_first_prompt_tells_found_empty_partial_and_failed_apart() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let p = project_at_folder(&d, &project);
        let cases = [
            (searched(SearchStatus::Found, "found: the expiry work", None), Duration::ZERO, SearchStatus::Found),
            (searched(SearchStatus::Empty, "", None), Duration::ZERO, SearchStatus::Empty),
            (
                searched(SearchStatus::Partial, "found: half of it", Some("2 Claude Code files couldn't be read")),
                Duration::ZERO,
                SearchStatus::Partial,
            ),
            (searched(SearchStatus::Failed, "", Some("permission denied")), Duration::ZERO, SearchStatus::Failed),
            (searched(SearchStatus::Found, "too late", None), Duration::from_secs(3), SearchStatus::Failed),
            (
                Searched { coverage: Some(serde_json::json!({})), ..searched(SearchStatus::Empty, "", None) },
                Duration::ZERO,
                SearchStatus::Empty,
            ),
        ];
        let mut said = Vec::new();
        for (n, (s, takes, status)) in cases.into_iter().enumerate() {
            forget_starts(&d);
            tests::fake(&p, s, takes);
            let msg = to_desk("any news?", None);
            request(&d, &bob, &msg, &project, 0);
            placed(&d, &msg.id).await;
            ran_with(&runs, n).await;
            let search = d.inner.lock().unwrap().store.first_search(&msg.id).unwrap().unwrap();
            assert_eq!(search.status, status, "case {n}: {search:?}");
            said.push((given(&runs, n), search));
            ended(&d).await;
        }
        let prompt = |n: usize| said[n].0.as_str();
        assert!(prompt(0).contains("found: the expiry work") && !prompt(0).contains("历史读取失败"), "{}", prompt(0));
        // Empty with sessions: none matches the words, and the sessions answer how it is going; none: no history.
        assert!(prompt(1).contains("No record matches the question's words directly"), "{}", prompt(1));
        assert!(!prompt(1).contains("found nothing") && !prompt(1).contains("no history"), "{}", prompt(1));
        assert!(prompt(5).contains("this project has no history yet"), "{}", prompt(5));
        assert!(!prompt(5).contains("No record matches"), "{}", prompt(5));
        // No command it may not run in its place: what it can't look further with, it says so.
        for n in 0..6 {
            assert!(!prompt(n).contains("reason-network history"), "{}", prompt(n));
            assert!(prompt(n).contains("say in your answer that you couldn't look further"), "{}", prompt(n));
        }
        assert!(prompt(2).contains("only part") && prompt(2).contains("2 Claude Code files couldn't be read"));
        assert!(prompt(3).contains("历史读取失败：permission denied") && prompt(3).contains("don't answer that"));
        assert!(!prompt(3).contains("found nothing"), "{}", prompt(3));
        assert!(prompt(4).contains("历史读取失败：it took longer than") && !prompt(4).contains("too late"));
        assert!(said[4].1.error.as_deref().unwrap().contains("took longer"), "{:?}", said[4].1);

        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// One reception per conversation: placed again (a restart, say), and with more coming while it starts (Codex not
    /// having said which thread it is yet), there is still one, and all of it goes there, in order.
    #[tokio::test]
    async fn one_reception_per_conversation_and_what_comes_while_it_starts_joins_it() {
        let gate = "while [ ! -e $(dirname $0)/runs/go ]; do sleep 0.05; done";
        let (project, runs, bin) = lab(&format!("{QUEUES}\n{gate}\n{ANNOUNCE}\nsleep 0.3"));
        let (d, bob) = daemon(&project, codex(&bin));
        let first = to_desk("look at the token format", None);
        request(&d, &bob, &first, &project, 0);
        ran_with(&runs, 0).await;
        let c = conversation(&d, &first.id);
        assert_eq!(c.state, ConvState::Starting);
        // The desk placing it again does nothing more.
        let (state, _) = place_first(&d, &c, &first);
        assert_eq!(state, "queued");
        let next = to_desk("and the expiry", Some(&first.id));
        let (state, note) = more(&d, &bob, &first.id, &next);
        assert_eq!(state, "queued", "{note}");
        let r = record(&d, &next.id);
        assert_eq!(
            (code(&r), r.route_reason_args.get("waiting").map(String::as_str)),
            ("new_session_thread", Some("starting"))
        );
        std::fs::write(runs.join("go"), "").unwrap();
        let a = placed(&d, &first.id).await;
        let b = placed(&d, &next.id).await;
        assert_eq!(a.delivered_session, b.delivered_session, "{:?}", b.timeline);
        assert_eq!(until(&d, &first.id, ConvState::Bound).await.state, ConvState::Bound);
        let rec = reception(&d, &first.id);
        assert_eq!(rec.session_key.as_deref(), Some("codex:00000000-0000-4000-8000-000000000000"));
        ended(&d).await;
        once(&d, &next.id, |r| r.status == "handed_to_session" && r.delivery_method.as_deref() == Some("codex_queue"))
            .await;
        assert_eq!(
            runs_with(&runs).iter().filter(|args| args[0] != "queue").count(),
            1,
            "a second session was started"
        );
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// Once its turn has ended, more in the conversation resumes the same session (`--resume` its id, in its agent),
    /// without its project or agent chosen again or its history searched again: told it may search for what is new.
    /// Codex and Claude Code alike.
    #[tokio::test]
    async fn more_once_it_has_ended_resumes_the_same_session_codex_and_claude() {
        for claude_code in [true, false] {
            let (project, runs, bin) = lab(&format!("{QUEUES}\n{ANNOUNCE}"));
            let ns = if claude_code { claude(&bin) } else { codex(&bin) };
            let (d, bob) = daemon(&project, ns);
            let first = to_desk("what does api do?", None);
            request(&d, &bob, &first, &project, 0);
            let session = placed(&d, &first.id).await.delivered_session;
            let a = ran_with(&runs, 0).await;
            // Its person reads the message, who sent it and that this is a reception; its model alone is told the
            // rest, as its host's own instructions; its placeholder title names the sender.
            let told_by = if claude_code { "--append-system-prompt-file" } else { "--instructions" };
            assert!(a.iter().any(|x| x == told_by), "{a:?}");
            assert!(a.windows(2).any(|w| w[0] == "--name" && w[1] == "bob的来信"), "{a:?}");
            let (shown, told) = (read(&runs, "prompt0"), read(&runs, "told0"));
            // Its id out of sight: where Codex's Markdown shows nothing, not at all in Claude Code's terminal.
            let ids: Vec<String> = if claude_code { Vec::new() } else { vec![first.id.clone()] };
            assert_eq!(render::bubble_ids(&shown), ids, "{shown}");
            let letter = render::past_hidden_ids(&shown);
            assert!(letter.starts_with(&format!("{}bob\n", render::BUBBLE_HEAD)), "{shown}");
            assert!(!letter.contains(&first.id), "{shown}");
            assert!(shown.contains(&first.body) && shown.contains(render::RECEPTION_TAG), "{shown}");
            assert!(!shown.contains("Starling started") && !shown.contains("history_search"), "{shown}");
            assert!(told.starts_with("Starling started this session in the project api"), "{told}");
            assert!(
                told.contains(&first.id) && told.contains("reply_to") && !told.contains(render::BUBBLE_HEAD),
                "{told}"
            );
            ended(&d).await;
            let key = reception(&d, &first.id).session_key.unwrap();
            let id = key.split_once(':').unwrap().1.to_string();
            // Its project's agent changing meanwhile changes nothing for it.
            let next = to_desk("and its tests?", Some(&first.id));
            more(&d, &bob, &first.id, &next);
            if claude_code {
                let r = placed(&d, &next.id).await;
                assert_eq!(r.delivered_session, session, "{:?}", r.timeline);
                assert_eq!(r.delivery_method.as_deref(), Some("resumed_session"));
                let b = ran_with(&runs, 1).await;
                assert_eq!(
                    (a[1].as_str(), b[..3].to_vec()),
                    ("--session-id", vec!["-p".into(), "--resume".into(), id])
                );
                let told = read(&runs, "told1");
                assert!(told.starts_with("Starling resumed this session") && told.contains("history_search"));
                assert!(!given(&runs, 1).contains("isn't watching"), "{told}");
                // What it may answer, as when it started: told its model alone, and, Claude Code keeping what it was
                // told when it started, under the message too.
                let note = render::reception_note("api", true);
                let shown = read(&runs, "prompt1");
                assert_eq!((given(&runs, 0).matches(&note).count(), told.matches(&note).count()), (1, 1));
                assert_eq!(shown.matches(&note).count(), 1, "{shown}");
                // Its person reads the message first, as its sender wrote it.
                let letter = render::past_hidden_ids(&shown);
                assert!(letter.starts_with(&format!("{}bob\n", render::BUBBLE_HEAD)), "{shown}");
                assert!(render::bubble_ids(&shown).is_empty(), "{shown}");
                assert!(shown.contains(&next.body) && !shown.contains("Starling resumed"), "{shown}");
            } else {
                // A Codex thread is resumed as any offline one is: what comes is queued into it, its history (what it
                // was told as it started among it) kept, and told with it what it may answer.
                let r = once(&d, &next.id, |r| r.status == "handed_to_session").await;
                let how = (r.delivered_session.as_ref(), r.delivery_method.as_deref());
                assert_eq!(how, (session.as_ref(), Some("codex_queue")), "{:?}", r.timeline);
                let b = queued_with(&runs).expect("codex queue ran");
                assert_eq!(b[..4], ["queue", "--thread", id.as_str(), "--resume"]);
                let queued = b[5..].join("\n");
                assert!(queued.contains(&next.body), "{queued}");
                assert!(queued.contains(&render::reception_note("api", true)), "{queued}");
            }
            {
                let g = d.inner.lock().unwrap();
                assert_eq!(g.store.first_search(&first.id).unwrap().unwrap().attempt, 1);
                assert_eq!(g.store.conversation(&first.id).unwrap().unwrap().state, ConvState::Bound);
                assert_eq!(g.store.conversation_of(&next.id).unwrap().as_deref(), Some(first.id.as_str()));
            }
            ended(&d).await;
            let _ = std::fs::remove_dir_all(project.parent().unwrap());
        }
    }

    /// A request that came through one session nobody watches is received; through two, it waits for the person,
    /// saying why. So does one for a project that starts no session of itself, and an FYI.
    #[tokio::test]
    async fn depth_one_is_received_and_depth_two_waits_for_the_person() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let one = to_desk("from bob's reception", None);
        assert_eq!(request(&d, &bob, &one, &project, 1).0, "received");
        ran_with(&runs, 0).await;
        let two = to_desk("from a reception of a reception", None);
        let (state, note) = request(&d, &bob, &two, &project, 2);
        assert_eq!(state, "inbox", "{note}");
        let r = record(&d, &two.id);
        assert_eq!((code(&r), r.delivered_session.as_deref()), ("reception_depth", None));
        assert_eq!(conversation(&d, &two.id).state, ConvState::Inbox);
        assert!(d.inner.lock().unwrap().store.reception(&two.id).unwrap().is_none());
        let fyi = Message { wake: false, ..to_desk("just so you know", None) };
        assert_eq!(request(&d, &bob, &fyi, &project, 0).0, "inbox");
        assert_eq!(code(&record(&d, &fyi.id)), "reception_unavailable");
        ended(&d).await;

        let (d, bob) = daemon(&project, NewSession { off: vec!["api".into()], ..claude(&bin) });
        let off = to_desk("anyone?", None);
        assert_eq!(request(&d, &bob, &off, &project, 0).0, "inbox");
        assert!(record(&d, &off.id).selection_reason.unwrap().contains("[new_session] off"));
        assert_eq!(conversation(&d, &off.id).state, ConvState::Inbox);
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// With as many started sessions running as may, a new reception waits for a slot, not in the inbox; and starts once
    /// one is free, with what came for it meanwhile.
    #[tokio::test]
    async fn a_new_reception_waits_for_a_slot_rather_than_the_inbox() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        for n in 0..3 {
            d.spawned.lock().unwrap().insert(format!("running-{n}"), 1);
        }
        let first = to_desk("when you can", None);
        let (state, note) = request(&d, &bob, &first, &project, 0);
        assert_eq!(state, "queued", "{note}");
        let r = record(&d, &first.id);
        assert_eq!((r.status.as_str(), code(&r)), ("routing", "new_session_busy"));
        let next = to_desk("one more thing", Some(&first.id));
        more(&d, &bob, &first.id, &next);
        assert_eq!(record(&d, &next.id).route_reason_args.get("waiting").map(String::as_str), Some("slot"));
        d.retry_starts();
        assert_eq!(record(&d, &first.id).status, "routing", "no slot yet");
        d.spawned.lock().unwrap().clear();
        d.retry_starts();
        let (a, b) = (placed(&d, &first.id).await, placed(&d, &next.id).await);
        assert_eq!(a.delivered_session, b.delivered_session);
        ran_with(&runs, 0).await;
        let prompt = given(&runs, 0);
        assert!(prompt.find(&first.body) < prompt.find(&next.body), "both, oldest first: {prompt}");
        assert!(!runs.join("args1").exists());
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// A reception waiting for a slot that may not be started any more by then (its project's receptions no longer
    /// answer by themselves) leaves all of its conversation in the inbox: what waited with it too, none left routing.
    #[tokio::test]
    async fn a_waiting_reception_that_may_no_longer_start_takes_its_whole_conversation_to_the_inbox() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        for n in 0..3 {
            d.spawned.lock().unwrap().insert(format!("running-{n}"), 1);
        }
        let first = to_desk("when you can", None);
        let (state, _) = request(&d, &bob, &first, &project, 0);
        assert_eq!(state, "queued");
        // As the desk leaves the rest of a conversation: routing, in it, for the reception to take.
        let also = to_desk("and this, said before it was placed", Some(&first.id));
        arrive(&d, &bob, &also, Some(&first.id), 0);
        let mut cfg = (*d.cfg()).clone();
        cfg.lead.answer_off = vec!["api".into()];
        *d.cfg.write().unwrap() = Arc::new(cfg);
        d.spawned.lock().unwrap().clear();
        d.retry_starts();
        for id in [&first.id, &also.id] {
            let r = record(&d, id);
            assert_eq!((r.status.as_str(), r.delivered_session.as_deref()), ("inbox", None), "{id}: {:?}", r.timeline);
            assert_eq!(code(&r), "reception_answer_off");
        }
        assert_eq!(conversation(&d, &first.id).state, ConvState::Inbox);
        assert_eq!(reception(&d, &first.id).state, ReceptionState::Failed);
        assert!(!runs.join("args0").exists());
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// A session of the person's may be handed several conversations from the inbox, one after another: each goes there
    /// from then on, and what follows in either reaches it. It stays theirs (no reception's note, its own ask_user).
    #[tokio::test]
    async fn a_session_handed_two_conversations_gets_what_follows_in_both() {
        let (project, _runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, NewSession { off: vec!["api".into()], ..claude(&bin) });
        let one = to_desk("first question", None);
        let two = to_desk("second question", None);
        assert_eq!(request(&d, &bob, &one, &project, 0).0, "inbox");
        assert_eq!(request(&d, &bob, &two, &project, 0).0, "inbox");
        let mine = d.register(Some(9), reg("codex:mine", &project, "api-mine"), GitInfo::default()).unwrap().address;
        d.inbox_assign(&one.id, &mine).await.unwrap();
        d.inbox_assign(&two.id, &mine).await.unwrap();
        for (first, word) in [(&one, "about the first"), (&two, "about the second")] {
            assert_eq!(conversation(&d, &first.id).state, ConvState::Bound);
            let rec = reception(&d, &first.id);
            assert_eq!((rec.kind, rec.session_key.as_deref()), (ReceptionKind::Assigned, Some("codex:mine")));
            let next = to_desk(word, Some(&first.id));
            more(&d, &bob, &first.id, &next);
            let r = record(&d, &next.id);
            assert_eq!((r.delivered_session.as_deref(), code(&r)), (Some(mine.as_str()), "assigned_thread"));
        }
        assert!(!d.is_reception(&d.inner.lock().unwrap(), "codex:mine"));

        // One handed to it and then let go (what came after couldn't be done): the session takes the next as well.
        let three = to_desk("third question", None);
        let four = to_desk("fourth question", None);
        assert_eq!(request(&d, &bob, &three, &project, 0).0, "inbox");
        assert_eq!(request(&d, &bob, &four, &project, 0).0, "inbox");
        {
            let g = d.inner.lock().unwrap();
            let a = d.reception_assign(&g, &three.id, "codex:mine").unwrap().expect("a conversation");
            d.reception_unassign(&g, &a);
        }
        assert_eq!(conversation(&d, &three.id).state, ConvState::Inbox);
        assert_eq!(reception(&d, &three.id).state, ReceptionState::Failed);
        d.inbox_assign(&four.id, &mine).await.unwrap();
        assert_eq!(conversation(&d, &four.id).state, ConvState::Bound);
        // And the one let go, handed to it again.
        d.inbox_assign(&three.id, &mine).await.unwrap();
        let rec = reception(&d, &three.id);
        assert_eq!(
            (rec.kind, rec.state, rec.session_key.as_deref()),
            (ReceptionKind::Assigned, ReceptionState::Running, Some("codex:mine"))
        );
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// One sender's conversations start at most `[lead] per_sender_hour` receptions an hour (10): past that, the next waits
    /// in the inbox, saying why. Not the limit of sessions started for messages to a project (3): nine started already,
    /// the tenth is still received.
    #[tokio::test]
    async fn a_sender_starts_at_most_ten_receptions_an_hour_then_the_inbox() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        assert_eq!(d.cfg().lead.per_sender_hour, 10);
        {
            let g = d.inner.lock().unwrap();
            for n in 0..9 {
                let s = super::super::spawn::Started {
                    key: format!("claude-code:earlier-{n}"),
                    name: format!("api-claude-earlier{n}"),
                    agent: "claude-code".into(),
                    project: "api".into(),
                    from: "bob".into(),
                    message: format!("m{n}"),
                    at: util::now_ms(),
                    conversation: Some(format!("c{n}")),
                    cwd: None,
                };
                g.store.set(&format!("started:{}", s.key), &serde_json::to_string(&s).unwrap()).unwrap();
            }
        }
        let tenth = to_desk("the tenth question", None);
        assert_eq!(request(&d, &bob, &tenth, &project, 0).0, "received");
        placed(&d, &tenth.id).await;
        ran_with(&runs, 0).await;
        ended(&d).await;
        let eleventh = to_desk("the eleventh question", None);
        let (state, note) = request(&d, &bob, &eleventh, &project, 0);
        assert_eq!(state, "inbox", "{note}");
        let r = record(&d, &eleventh.id);
        assert_eq!((code(&r), r.route_reason_args.get("max").map(String::as_str)), ("new_session_limit", Some("10")));
        assert!(note.contains("bob's messages started 10 sessions here in the last hour"), "{note}");
        assert_eq!(conversation(&d, &eleventh.id).state, ConvState::Inbox);
        assert!(d.inner.lock().unwrap().store.reception(&eleventh.id).unwrap().is_none());
        assert!(!runs.join("args1").exists());
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// The session in its host message `id` is kept in, as the desktop shows it.
    fn host_of(d: &Daemon, id: &str) -> Option<(String, String)> {
        let h = d.inner.lock().unwrap().store.message_host_session(id, false).unwrap()?;
        Some((h.agent, h.session_id))
    }

    /// Each message a reception takes is kept as in that session in its host the moment it takes it: started with it,
    /// handed to it while it runs, resumed for it. The desktop shows them as one card, that session's, not as a thread.
    #[tokio::test]
    async fn what_a_reception_takes_is_shown_as_in_its_session_at_once() {
        let gate = "while [ ! -e $(dirname $0)/runs/go$n ]; do sleep 0.05; done";
        let (project, runs, bin) = lab(&format!("{QUEUES}\n{ANNOUNCE}\n{gate}"));
        let (d, bob) = daemon(&project, codex(&bin));
        assert!(d.attention().unwrap().items.is_empty());
        let first = to_desk("how is the parser?", None);
        request(&d, &bob, &first, &project, 0);
        placed(&d, &first.id).await;
        ran_with(&runs, 0).await;
        let thread = "00000000-0000-4000-8000-000000000000";
        let host = Some(("codex".to_string(), thread.to_string()));
        assert_eq!(host_of(&d, &first.id), host, "as it started");
        assert!(
            d.attention().unwrap().items.is_empty(),
            "an automatic reception without notify stays out of the island"
        );
        // While it runs: handed to it, and kept so at once; an explicit notify surfaces on that session's card.
        let mut next = to_desk("and its tests?", Some(&first.id));
        next.notify = true;
        more(&d, &bob, &first.id, &next);
        assert_eq!(record(&d, &next.id).route_reason_code.as_deref(), Some("thread"));
        assert_eq!(host_of(&d, &next.id), host, "handed while it runs");
        let cards = d.attention().unwrap().items;
        let card = format!("session:codex:{thread}");
        assert!(cards.iter().any(|c| c.id == card), "{:?}", cards.iter().map(|c| &c.id).collect::<Vec<_>>());
        assert!(
            cards.iter().all(|c| !c.id.starts_with("thread:")),
            "{:?}",
            cards.iter().map(|c| &c.id).collect::<Vec<_>>()
        );
        std::fs::write(runs.join("go0"), "").unwrap();
        ended(&d).await;
        // Resumed for more, once it has ended (queued into, as any offline Codex thread): the same session.
        let last = to_desk("and the docs?", Some(&first.id));
        more(&d, &bob, &first.id, &last);
        once(&d, &last.id, |r| r.status == "handed_to_session").await;
        assert_eq!(host_of(&d, &last.id), host, "resumed for it");
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// A conversation let go while its reception started (its reservation failed meanwhile) isn't bound to it: the
    /// session took none of it, and all of it is back in the inbox, saying why; the conversation with it.
    #[tokio::test]
    async fn a_conversation_let_go_while_its_reception_starts_is_bound_to_none() {
        let gate = "while [ ! -e $(dirname $0)/runs/go ]; do sleep 0.05; done";
        let worked = "sleep 0.5; touch $(dirname $0)/runs/worked; exit 1";
        let (project, runs, bin) = lab(&format!("{gate}\n{ANNOUNCE}\n{worked}"));
        let (d, bob) = daemon(&project, codex(&bin));
        let first = to_desk("look at the parser", None);
        request(&d, &bob, &first, &project, 0);
        ran_with(&runs, 0).await;
        let change = ReceptionChange { state: Some(ReceptionState::Failed), ..Default::default() };
        d.inner.lock().unwrap().store.reception_update(&first.id, &change).unwrap();
        std::fs::write(runs.join("go"), "").unwrap();
        let r = placed(&d, &first.id).await;
        assert_eq!((r.status.as_str(), r.delivered_session.as_deref()), ("inbox", None), "{:?}", r.timeline);
        assert!(r.selection_reason.unwrap().contains("its conversation changed while"));
        assert_eq!(host_of(&d, &first.id), None);
        assert_eq!(conversation(&d, &first.id).state, ConvState::Inbox);
        assert_eq!(reception(&d, &first.id).session_key, None);
        ended(&d).await;
        // Stopped before it could answer it; its failing (it would have) puts nothing back a second time.
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert!(!runs.join("worked").exists(), "the agent went on");
        let after = record(&d, &first.id);
        assert_eq!((after.status.as_str(), code(&after)), ("inbox", "new_session_failed"), "{:?}", after.timeline);
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// Once its reception has ended, its sender answering it directly, by its address (as an answer goes to what sent
    /// it), resumes that same session, the answer in the conversation and shown as in that session.
    #[tokio::test]
    async fn an_answer_sent_to_an_ended_reception_by_its_address_resumes_it() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let first = to_desk("how is the parser?", None);
        request(&d, &bob, &first, &project, 0);
        let address = placed(&d, &first.id).await.delivered_session.unwrap();
        let key = claude_key(&runs, 0).await;
        ended(&d).await;
        let answer = Message {
            to: address.clone(),
            ..from_bob(&format!("thanks, and the lexer? {}", Ulid::generate()), Some(&first.id))
        };
        let (state, note) = d.receive(bob.public(), answer.clone()).unwrap();
        assert_eq!(state, "received", "{note}");
        let r = placed(&d, &answer.id).await;
        assert_eq!(
            (r.delivered_session.as_deref(), r.delivery_method.as_deref()),
            (Some(address.as_str()), Some("resumed_session")),
            "{:?}",
            r.timeline
        );
        let native = key.split_once(':').unwrap().1.to_string();
        assert_eq!(ran_with(&runs, 1).await[..3], ["-p".to_string(), "--resume".into(), native.clone()]);
        assert!(given(&runs, 1).contains(&answer.body));
        {
            let g = d.inner.lock().unwrap();
            assert_eq!(g.store.conversation_of(&answer.id).unwrap().as_deref(), Some(first.id.as_str()));
            assert_eq!(g.store.conversation(&first.id).unwrap().unwrap().state, ConvState::Bound);
        }
        assert_eq!(host_of(&d, &answer.id), Some(("claude-code".into(), native)));
        ended(&d).await;
        // Another machine's, to the same address: delivered as to any session, but never put in the conversation.
        let carol = SecretKey::generate();
        d.inner.lock().unwrap().team.as_mut().unwrap().put_member(&d.key, carol.public(), "carol", "air", true);
        let theirs = Message {
            from: "carol/site-codex".into(),
            to: address.clone(),
            ..from_bob(&format!("unrelated {}", Ulid::generate()), None)
        };
        d.receive(carol.public(), theirs.clone()).unwrap();
        let r = placed(&d, &theirs.id).await;
        assert_eq!(r.delivered_session.as_deref(), Some(address.as_str()), "{:?}", r.timeline);
        assert_eq!(d.inner.lock().unwrap().store.conversation_of(&theirs.id).unwrap(), None);
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// What of the conversation came while its reception started, queued on no start (held by the desk), goes to it
    /// once it has started, not left routing until a restart.
    #[tokio::test]
    async fn what_came_meanwhile_for_no_start_goes_to_the_reception_once_it_has_started() {
        let gate = "while [ ! -e $(dirname $0)/runs/go ]; do sleep 0.05; done";
        let (project, runs, bin) = lab(&format!("{QUEUES}\n{gate}\n{ANNOUNCE}\nsleep 1"));
        let (d, bob) = daemon(&project, codex(&bin));
        let first = to_desk("look at the parser", None);
        request(&d, &bob, &first, &project, 0);
        ran_with(&runs, 0).await;
        // As the desk holds one of the conversation's while it decides: routing, queued on no start.
        let meanwhile = to_desk("and the lexer", Some(&first.id));
        arrive(&d, &bob, &meanwhile, Some(&first.id), 0);
        assert!(!record(&d, &meanwhile.id).route_reason_args.contains_key("started_key"));
        std::fs::write(runs.join("go"), "").unwrap();
        let (a, b) = (placed(&d, &first.id).await, placed(&d, &meanwhile.id).await);
        assert_eq!(b.delivered_session, a.delivered_session, "{:?}", b.timeline);
        assert_ne!(b.status, "routing");
        assert_eq!(host_of(&d, &meanwhile.id), host_of(&d, &first.id));
        ended(&d).await;
        once(&d, &meanwhile.id, |r| {
            r.status == "handed_to_session" && r.delivery_method.as_deref() == Some("codex_queue")
        })
        .await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// A start whose conversation was taken up otherwise meanwhile (the person ignored it, it was let go) binds none of
    /// it, and puts nothing back: what another did stays done.
    #[tokio::test]
    async fn a_stale_start_binds_nothing_and_undoes_nothing() {
        let gate = "while [ ! -e $(dirname $0)/runs/go ]; do sleep 0.05; done";
        let worked = "sleep 0.5; touch $(dirname $0)/runs/worked";
        let (project, runs, bin) = lab(&format!("{gate}\n{ANNOUNCE}\n{worked}"));
        let (d, bob) = daemon(&project, codex(&bin));
        let first = to_desk("look at the parser", None);
        request(&d, &bob, &first, &project, 0);
        ran_with(&runs, 0).await;
        {
            let g = d.inner.lock().unwrap();
            let change = ReceptionChange { state: Some(ReceptionState::Failed), ..Default::default() };
            g.store.reception_update(&first.id, &change).unwrap();
            let why = Why::new("ignored_by_person", "the person ignored it");
            assert!(d.conversation_to(&g, &first.id, &[ConvState::Starting], ConvState::Ignored, Some(&why)));
            g.store.status(&first.id, "ignored", util::now_ms(), &why).unwrap();
        }
        std::fs::write(runs.join("go"), "").unwrap();
        ended(&d).await;
        // Stopped before it could work on any of it, and nothing of its is on here.
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert!(!runs.join("worked").exists(), "the agent went on");
        assert!(!d.inner.lock().unwrap().live.keys().any(|k| k.starts_with("codex:")));
        let r = record(&d, &first.id);
        assert_eq!((r.status.as_str(), r.delivered_session.as_deref()), ("ignored", None), "{:?}", r.timeline);
        assert_eq!(host_of(&d, &first.id), None);
        assert_eq!(conversation(&d, &first.id).state, ConvState::Ignored);
        assert_eq!(reception(&d, &first.id).session_key, None);
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// Polled while 新开 takes a conversation from the inbox to its session: never its inbox card and its session's
    /// card at once; the one, then (bound) the other.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn polled_meanwhile_the_inbox_card_and_the_session_card_are_never_both_there() {
        let (project, _runs, bin) = lab("sleep 1");
        let (d, bob) = daemon(&project, NewSession { off: vec!["api".into()], ..claude(&bin) });
        assert!(d.attention().unwrap().items.is_empty());
        let first = to_desk("look at the parser", None);
        assert_eq!(request(&d, &bob, &first, &project, 0).0, "inbox");
        let also = to_desk("and the lexer", Some(&first.id));
        more(&d, &bob, &first.id, &also);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let poll = {
            let (d, stop) = (d.clone(), stop.clone());
            std::thread::spawn(move || {
                let (mut both, mut inbox_seen, mut creating_seen, mut session_seen) = (0, false, false, false);
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let items = d.attention().unwrap().items;
                    let inbox = items.iter().any(|c| c.status == "inbox");
                    // Its two messages, one card each way: never one being created beside one its session has.
                    let creating = items.iter().any(|c| c.status == "starting");
                    let session = items.iter().any(|c| c.id.starts_with("session:"));
                    both += usize::from(u8::from(inbox) + u8::from(creating) + u8::from(session) > 1);
                    inbox_seen |= inbox;
                    creating_seen |= creating;
                    session_seen |= session;
                    std::thread::sleep(Duration::from_millis(1));
                }
                (both, inbox_seen, creating_seen, session_seen)
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        d.inbox_start(&first.id).await.unwrap();
        placed(&d, &first.id).await;
        placed(&d, &also.id).await;
        until(&d, &first.id, ConvState::Bound).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let (both, inbox_seen, creating_seen, session_seen) = poll.join().unwrap();
        assert_eq!(both, 0, "its inbox card, its card being created or its session's card: two at once");
        assert!(
            inbox_seen && creating_seen && session_seen,
            "one, then the next: {inbox_seen} {creating_seen} {session_seen}"
        );
        let items = d.attention().unwrap().items;
        assert_eq!(items.iter().filter(|c| c.id.starts_with("session:")).count(), 1, "one card for its session");
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// 新开 on a conversation's card in the inbox: a reception of its own, its history searched first, taking all of
    /// the conversation that waited there, bound to it at once (`person`). 继续, once it has ended and more waits there:
    /// that reception, resumed, searched no more. What the card offers is what it does.
    #[tokio::test]
    async fn new_and_go_on_from_the_inbox_start_and_resume_the_conversations_reception() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, NewSession { off: vec!["api".into()], ..claude(&bin) });
        let first = to_desk("look at the parser", None);
        assert_eq!(request(&d, &bob, &first, &project, 0).0, "inbox");
        let also = to_desk("and the lexer", Some(&first.id));
        more(&d, &bob, &first.id, &also);
        assert_eq!(record(&d, &also.id).status, "inbox");
        let start = d.person_start(&d.inner.lock().unwrap(), &first, "api").expect("one to start");
        assert_eq!((start.agent, start.resume.is_some()), (super::super::spawn::Agent::Claude, false));
        d.inbox_start(&also.id).await.unwrap();
        assert_eq!(conversation(&d, &first.id).state, ConvState::Starting);
        let (a, b) = (placed(&d, &first.id).await, placed(&d, &also.id).await);
        assert_eq!(a.delivered_session, b.delivered_session);
        assert_eq!(
            (a.selection.as_deref(), a.route_reason_code.as_deref()),
            (Some("manual"), Some("manual_new_session"))
        );
        let key = claude_key(&runs, 0).await;
        let prompt = given(&runs, 0);
        assert!(
            prompt.starts_with("Starling started this session") && prompt.find(&first.body) < prompt.find(&also.body)
        );
        let rec = reception(&d, &first.id);
        assert_eq!((rec.kind, rec.session_key.as_deref()), (ReceptionKind::Person, Some(key.as_str())));
        assert_eq!(conversation(&d, &first.id).state, ConvState::Bound);
        let native = key.split_once(':').unwrap().1.to_string();
        for id in [&first.id, &also.id] {
            assert_eq!(host_of(&d, id), Some(("claude-code".into(), native.clone())));
        }
        assert_eq!(d.inner.lock().unwrap().store.first_search(&first.id).unwrap().unwrap().attempt, 1);
        assert!(d.is_reception(&d.inner.lock().unwrap(), &key));
        ended(&d).await;

        // Resumed as often as it may be in an hour: what comes next waits in the inbox, the conversation with it.
        let times: Vec<i64> = (0..6).map(|_| util::now_ms()).collect();
        d.inner
            .lock()
            .unwrap()
            .store
            .set(&format!("started-resumed:{key}"), &serde_json::to_string(&times).unwrap())
            .unwrap();
        let later = to_desk("one more", Some(&first.id));
        more(&d, &bob, &first.id, &later);
        assert_eq!(
            (record(&d, &later.id).status.as_str(), conversation(&d, &first.id).state),
            ("inbox", ConvState::Inbox)
        );
        d.inner.lock().unwrap().store.set(&format!("started-resumed:{key}"), "[]").unwrap();
        let start = d.person_start(&d.inner.lock().unwrap(), &later, "api").expect("one to resume");
        assert_eq!(start.resume.map(|s| s.key), Some(key.clone()));
        d.inbox_start(&later.id).await.unwrap();
        let r = placed(&d, &later.id).await;
        assert_eq!((r.delivered_session, r.delivery_method.as_deref()), (a.delivered_session, Some("resumed_session")));
        assert_eq!(ran_with(&runs, 1).await[..3], ["-p".to_string(), "--resume".into(), native.clone()]);
        assert_eq!(host_of(&d, &later.id), Some(("claude-code".into(), native)));
        assert_eq!(conversation(&d, &first.id).state, ConvState::Bound);
        assert_eq!(d.inner.lock().unwrap().store.first_search(&first.id).unwrap().unwrap().attempt, 1);
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// 新开 for a project whose receptions don't answer by themselves: a session of the person's own (no reception, no
    /// search), the conversation bound to it as theirs; what follows goes there.
    #[tokio::test]
    async fn new_from_the_inbox_where_receptions_dont_answer_is_the_persons_own_session() {
        let (project, runs, bin) = lab("sleep 1");
        let (d, bob) = daemon(&project, claude(&bin));
        let mut cfg = (*d.cfg()).clone();
        cfg.lead.answer_off = vec!["api".into()];
        *d.cfg.write().unwrap() = Arc::new(cfg);
        let first = to_desk("may I see it?", None);
        assert_eq!(request(&d, &bob, &first, &project, 0).0, "inbox");
        d.inbox_start(&first.id).await.unwrap();
        placed(&d, &first.id).await;
        let key = claude_key(&runs, 0).await;
        let prompt = given(&runs, 0);
        assert!(
            prompt.contains("alex started this session in the project api") && !prompt.contains("as its reception")
        );
        assert!(d.inner.lock().unwrap().store.first_search(&first.id).unwrap().is_none(), "no search");
        let rec = reception(&d, &first.id);
        assert_eq!((rec.kind, rec.session_key.as_deref()), (ReceptionKind::Assigned, Some(key.as_str())));
        assert_eq!(conversation(&d, &first.id).state, ConvState::Bound);
        assert!(!d.is_reception(&d.inner.lock().unwrap(), &key));
        let next = to_desk("and this?", Some(&first.id));
        more(&d, &bob, &first.id, &next);
        assert_eq!(code(&record(&d, &next.id)), "assigned_thread");
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// 新开 that can't start (the agent fails before it starts) leaves the conversation in the inbox, saying why; with
    /// as many running as may, it says so, and nothing moves.
    #[tokio::test]
    async fn new_from_the_inbox_that_cant_start_or_has_no_slot_leaves_it_there() {
        let (project, _runs, bin) = lab("echo 'not signed in' >&2; exit 1");
        let (d, bob) = daemon(&project, NewSession { off: vec!["api".into()], ..codex(&bin) });
        let first = to_desk("anyone?", None);
        assert_eq!(request(&d, &bob, &first, &project, 0).0, "inbox");
        for n in 0..3 {
            d.spawned.lock().unwrap().insert(format!("running-{n}"), 1);
        }
        let busy = d.inbox_start(&first.id).await.unwrap_err().to_string();
        assert!(busy.contains("等其中一个结束后再试"), "{busy}");
        assert_eq!(
            (record(&d, &first.id).status.as_str(), conversation(&d, &first.id).state),
            ("inbox", ConvState::Inbox)
        );
        assert!(d.inner.lock().unwrap().store.reception(&first.id).unwrap().is_none());
        d.spawned.lock().unwrap().clear();

        d.inbox_start(&first.id).await.unwrap();
        let c = until(&d, &first.id, ConvState::Inbox).await;
        assert_eq!(c.why.unwrap().code, "new_session_failed");
        let mut r = record(&d, &first.id);
        for _ in 0..200 {
            if r.status == "inbox" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            r = record(&d, &first.id);
        }
        assert_eq!((r.status.as_str(), code(&r)), ("inbox", "new_session_failed"), "{:?}", r.timeline);
        assert!(r.selection_reason.unwrap().contains("not signed in"));
        assert_eq!(reception(&d, &first.id).state, ReceptionState::Failed);
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// bob's message to the desk, in the inbox with no project chosen (the Lead couldn't decide which).
    fn unpicked(d: &Daemon, bob: &SecretKey, msg: &Message) -> Conversation {
        let c = arrive(d, bob, msg, None, 0);
        let g = d.inner.lock().unwrap();
        let why = Why::new("lead_unavailable", "the Lead couldn't decide which project");
        let change = ConvChange { why: Some(&why), ..Default::default() };
        assert!(g.store.conversation_move(&c.id, c.rev, ConvState::Inbox, &change).unwrap());
        g.store.status(&msg.id, "inbox", util::now_ms(), &why).unwrap();
        g.store.conversation(&c.id).unwrap().unwrap()
    }

    fn inbox_card(d: &Daemon) -> Option<crate::proto::AttentionItem> {
        d.attention()
            .unwrap()
            .items
            .into_iter()
            .find(|c| matches!(c.action, crate::proto::AttentionAction::Inbox { .. }))
    }

    /// A conversation in the inbox with no project chosen has its own card all the same: the projects its sender may
    /// have it go to, to pick one of (none: it says so, and can't be started; it can be ignored). A project picked
    /// that it may go to is chosen for it and its reception started there; none picked, or one it may not go to,
    /// starts nothing and changes nothing. An island from before asks as it did.
    #[tokio::test]
    async fn one_with_no_project_offers_its_projects_and_starts_in_the_one_picked() {
        use crate::proto::{AttentionAction, ProjectPick, Request};
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        assert!(d.attention().unwrap().items.is_empty());
        let msg = to_desk("which one is it?", None);
        let conv = unpicked(&d, &bob, &msg);
        let card = inbox_card(&d).expect("its card");
        let claude = |name: &str| ProjectPick { name: name.into(), agent: "claude".into() };
        assert_eq!(
            card.action,
            AttentionAction::Inbox {
                message_id: msg.id.clone(),
                agent: String::new(),
                resume: false,
                projects: vec![claude("api"), claude("web")],
                blocked: None,
            }
        );
        assert!(card.pending);
        for (picked, said) in [(None, "请先选项目"), (Some("nope"), "不是这位发送者可以交给的项目")]
        {
            let err = d.inbox_start_in(&msg.id, picked).await.unwrap_err().to_string();
            assert!(err.contains(said), "{err}");
            assert_eq!(conversation(&d, &conv.id).project, None);
            assert_eq!(record(&d, &msg.id).status, "inbox");
        }
        d.inbox_start_in(&msg.id, Some("web")).await.unwrap();
        let r = placed(&d, &msg.id).await;
        assert_eq!(r.recipient.project.as_deref(), Some("web"), "{:?}", r.timeline);
        ran_with(&runs, 0).await;
        let web = std::fs::canonicalize(project.with_file_name("web")).unwrap();
        assert_eq!(read(&runs, "cwd0").trim(), web.display().to_string());
        let c = until(&d, &conv.id, ConvState::Bound).await;
        assert_eq!(c.project.unwrap().name, "web");
        assert_eq!(reception(&d, &conv.id).kind, ReceptionKind::Person);
        ended(&d).await;

        // None it may go to: its card says so, nothing to start, its ignoring left as it is.
        let mut cfg = (*d.cfg()).clone();
        for p in &mut cfg.projects {
            p.senders = Some(vec!["carol".into()]);
        }
        *d.cfg.write().unwrap() = Arc::new(cfg);
        let other = to_desk("and this one?", None);
        unpicked(&d, &bob, &other);
        let card = inbox_card(&d).expect("its card");
        assert!(
            matches!(&card.action, AttentionAction::Inbox { projects, blocked: Some(b), agent, .. }
            if projects.is_empty() && b == "暂时没有可用的项目" && agent.is_empty()),
            "{:?}",
            card.action
        );
        assert_eq!(card.note.as_deref(), Some("暂时没有可用的项目"));

        // As an island from before writes and reads them.
        let old: Request = serde_json::from_str(r#"{"op":"inbox_start","message_id":"m"}"#).unwrap();
        assert!(matches!(old, Request::InboxStart { project: None, .. }));
        let action: AttentionAction =
            serde_json::from_str(r#"{"kind":"inbox","message_id":"m","agent":"codex","resume":true}"#).unwrap();
        assert!(matches!(action, AttentionAction::Inbox { ref projects, blocked: None, .. } if projects.is_empty()));
        let shown = serde_json::to_value(&action).unwrap();
        assert!(shown.get("projects").is_none() && shown.get("blocked").is_none(), "{shown}");
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    #[tokio::test]
    async fn message_click_project_choice_preserves_codex_and_hands_the_conversation_over() {
        use super::super::spawn::tests::ANNOUNCE;
        use crate::proto::MessageOpening;
        for picked in [false, true] {
            let (project, runs, bin) = lab(ANNOUNCE);
            let cfg = NewSession { codex: Some(bin.display().to_string()), off: vec!["api".into()], ..claude(&bin) };
            let (d, bob) = daemon(&project, cfg);
            let msg = to_desk("the original conversation to handle", None);
            let conv = if picked {
                assert_eq!(request(&d, &bob, &msg, &project, 0).0, "inbox");
                conversation(&d, &msg.id)
            } else {
                unpicked(&d, &bob, &msg)
            };
            if !picked {
                let MessageOpening::Projects { projects } = d.message_open(&msg.id, None, true).await.unwrap() else {
                    panic!("a real project choice is required")
                };
                assert_eq!(
                    projects.iter().map(|p| (p.name.as_str(), p.agent.as_str())).collect::<Vec<_>>(),
                    vec![("api", "codex"), ("web", "codex")]
                );
                assert!(d.message_open(&msg.id, Some("not-registered"), true).await.is_err());
                assert_eq!(conversation(&d, &msg.id).project, None);
                assert!(!runs.join("args0").exists());
            }
            d.message_open(&msg.id, if picked { None } else { Some("web") }, true).await.unwrap();
            let r = placed(&d, &msg.id).await;
            ran_with(&runs, 0).await;
            let prompt = read(&runs, "prompt0");
            assert!(prompt.contains(&msg.id) && prompt.contains(&msg.body));
            assert_eq!(r.route_reason_args.get("agent").map(String::as_str), Some("codex"));
            let expected = if picked { "api" } else { "web" };
            assert_eq!(r.recipient.project.as_deref(), Some(expected));
            assert_eq!(until(&d, &conv.id, ConvState::Bound).await.project.unwrap().name, expected);
            assert_eq!(reception(&d, &msg.id).agent, "codex");
            ended(&d).await;
            std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
        }
    }

    /// What is being created for its person of a team this machine has left shows nothing in the one it is in now.
    #[tokio::test]
    async fn being_created_in_a_team_left_shows_nothing_in_the_next() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, NewSession { off: vec!["api".into()], ..claude(&bin) });
        let p = project_at_folder(&d, &project);
        tests::fake(&p, searched(SearchStatus::Found, "something", None), Duration::from_millis(600));
        assert!(d.attention().unwrap().items.is_empty());
        let msg = to_desk("look at the parser", None);
        assert_eq!(request(&d, &bob, &msg, &project, 0).0, "inbox");
        d.inbox_start(&msg.id).await.unwrap();
        assert!(d.attention().unwrap().items.iter().any(|c| c.status == "starting"));
        // The machine joins another team, as its same person.
        let next = crate::network::team::TeamState::found("other", &d.person, &d.machine, &d.key);
        d.inner.lock().unwrap().team = Some(next);
        assert!(d.attention().unwrap().items.is_empty(), "{:?}", d.attention().unwrap().items);
        // No longer this machine's to start, in the team it is in: left as it is.
        ended(&d).await;
        assert!(!runs.join("args0").exists());
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// A project picked when no slot was free to start its session in stays picked: the card offers to start it there
    /// (not that there is no agent), and starts it there, without being picked again, once a slot is free.
    #[tokio::test]
    async fn a_project_picked_with_no_slot_free_is_started_there_once_one_is() {
        use crate::proto::AttentionAction;
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        assert!(d.attention().unwrap().items.is_empty());
        let msg = to_desk("which one is it?", None);
        let conv = unpicked(&d, &bob, &msg);
        for n in 0..3 {
            d.spawned.lock().unwrap().insert(format!("running-{n}"), 1);
        }
        let busy = d.inbox_start_in(&msg.id, Some("web")).await.unwrap_err().to_string();
        assert!(busy.contains("等其中一个结束后再试"), "{busy}");
        let c = conversation(&d, &conv.id);
        assert_eq!((c.state, c.project.map(|p| p.name)), (ConvState::Inbox, Some("web".to_string())));
        assert_eq!(record(&d, &msg.id).status, "inbox");
        let card = inbox_card(&d).expect("its card");
        assert_eq!(
            card.action,
            AttentionAction::Inbox {
                message_id: msg.id.clone(),
                agent: "claude".into(),
                resume: false,
                projects: Vec::new(),
                blocked: None,
            }
        );
        d.spawned.lock().unwrap().clear();
        // Its card's 新开, as an island sends it for a card with no projects to pick: none named.
        d.inbox_start_in(&msg.id, None).await.unwrap();
        let r = placed(&d, &msg.id).await;
        assert_eq!(r.recipient.project.as_deref(), Some("web"), "{:?}", r.timeline);
        ran_with(&runs, 0).await;
        let web = std::fs::canonicalize(project.with_file_name("web")).unwrap();
        assert_eq!(read(&runs, "cwd0").trim(), web.display().to_string());
        until(&d, &conv.id, ConvState::Bound).await;
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// A project picked whose session can't be started at all (no agent of its here) isn't chosen: the conversation
    /// keeps no project, and its card goes on offering those to pick, not saying there is no agent. Not even with every
    /// slot taken meanwhile: that it can't start at all is what it is told. One that can, picked with no slot free,
    /// stays picked, and starts there once a slot is.
    #[tokio::test]
    async fn a_project_none_can_be_started_in_isnt_picked() {
        use crate::proto::{AttentionAction, ProjectPick};
        let (project, runs, bin) = lab("exit 0");
        // web's sessions run Codex, which isn't here (tests find no CLI by name).
        let agents = [("web".to_string(), "codex".to_string())].into();
        let (d, bob) = daemon(&project, NewSession { agents, ..claude(&bin) });
        assert!(d.attention().unwrap().items.is_empty());
        let msg = to_desk("which one is it?", None);
        let conv = unpicked(&d, &bob, &msg);
        let offered = AttentionAction::Inbox {
            message_id: msg.id.clone(),
            agent: String::new(),
            resume: false,
            projects: vec![ProjectPick { name: "api".into(), agent: "claude".into() }],
            blocked: None,
        };
        let card = inbox_card(&d).expect("its card");
        assert_eq!(card.action, offered);
        for busy in [false, true] {
            for n in 0..if busy { 3 } else { 0 } {
                d.spawned.lock().unwrap().insert(format!("running-{n}"), 1);
            }
            let err = d.inbox_start_in(&msg.id, Some("web")).await.unwrap_err().to_string();
            assert!(err.contains("web 没法新开会话"), "busy {busy}: {err}");
            let c = conversation(&d, &conv.id);
            assert_eq!((c.state, c.project), (ConvState::Inbox, None), "busy {busy}");
            assert_eq!(record(&d, &msg.id).status, "inbox");
            let card = inbox_card(&d).expect("its card");
            assert_eq!((card.action, card.note.as_deref()), (offered.clone(), Some("选定项目后新开")), "busy {busy}");
        }
        // api can be started in, once a slot is free: picked now, it stays picked.
        let err = d.inbox_start_in(&msg.id, Some("api")).await.unwrap_err().to_string();
        assert!(err.contains("等其中一个结束后再试"), "{err}");
        assert_eq!(conversation(&d, &conv.id).project.map(|p| p.name).as_deref(), Some("api"));
        d.spawned.lock().unwrap().clear();
        d.inbox_start_in(&msg.id, None).await.unwrap();
        let r = placed(&d, &msg.id).await;
        assert_eq!(r.recipient.project.as_deref(), Some("api"), "{:?}", r.timeline);
        ran_with(&runs, 0).await;
        until(&d, &conv.id, ConvState::Bound).await;
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// What was picked is checked again as its session starts (after its search, before its agent): a project that no
    /// longer takes its sender's messages, or whose receptions changed whether they answer by themselves, starts
    /// nothing, and the conversation is back in the inbox, saying why.
    #[tokio::test]
    async fn a_pick_is_checked_again_as_its_session_starts() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let p = project_at_folder(&d, &project);
        tests::fake(&p, searched(SearchStatus::Found, "something", None), Duration::from_millis(400));
        for change in ["senders", "answer_off"] {
            let mut cfg = (*d.cfg()).clone();
            cfg.lead.answer_off.clear();
            for p in &mut cfg.projects {
                p.senders = None;
            }
            *d.cfg.write().unwrap() = Arc::new(cfg);
            let msg = to_desk(&format!("about api ({change})"), None);
            let conv = unpicked(&d, &bob, &msg);
            d.inbox_start_in(&msg.id, Some("api")).await.unwrap();
            assert_eq!(conversation(&d, &conv.id).state, ConvState::Starting);
            // Meanwhile (its search under way), what it may do changes.
            let mut cfg = (*d.cfg()).clone();
            match change {
                "senders" => cfg.projects.iter_mut().for_each(|p| p.senders = Some(vec!["carol".into()])),
                _ => cfg.lead.answer_off = vec!["api".into()],
            }
            *d.cfg.write().unwrap() = Arc::new(cfg);
            let c = until(&d, &conv.id, ConvState::Inbox).await;
            assert_eq!(c.why.unwrap().code, "new_session_failed", "{change}");
            let mut r = record(&d, &msg.id);
            for _ in 0..200 {
                if r.status == "inbox" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
                r = record(&d, &msg.id);
            }
            assert_eq!(
                (r.status.as_str(), r.delivered_session.as_deref()),
                ("inbox", None),
                "{change}: {:?}",
                r.timeline
            );
            let why = r.selection_reason.unwrap();
            assert!(
                why.contains(if change == "senders" {
                    "no longer takes messages from bob"
                } else {
                    "answer by themselves now"
                }),
                "{why}"
            );
        }
        assert!(!runs.join("args0").exists(), "no agent was started");
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// While the session its person started from the inbox is created, its card says so where its inbox card was:
    /// nothing to do, nothing waiting or new, nothing popping up; once it has its session, that session's card alone.
    /// One the desk started has no such card.
    #[tokio::test]
    async fn what_its_person_started_shows_as_being_created_until_its_session_has_it() {
        use crate::proto::AttentionAction;
        let (project, runs, bin) = lab("sleep 1");
        let (d, bob) = daemon(&project, NewSession { off: vec!["api".into()], ..claude(&bin) });
        let p = project_at_folder(&d, &project);
        tests::fake(&p, searched(SearchStatus::Found, "something", None), Duration::from_millis(600));
        assert!(d.attention().unwrap().items.is_empty());
        let msg = to_desk("look at the parser", None);
        assert_eq!(request(&d, &bob, &msg, &project, 0).0, "inbox");
        let inbox = inbox_card(&d).expect("its inbox card");
        d.inbox_start(&msg.id).await.unwrap();
        let items = d.attention().unwrap().items;
        assert_eq!(items.len(), 1, "{items:?}");
        let card = &items[0];
        assert_eq!((card.id.as_str(), card.status.as_str()), (inbox.id.as_str(), "starting"));
        assert_eq!(card.note.as_deref(), Some("正在创建…"));
        assert_eq!(card.action, AttentionAction::Info);
        assert!(!card.pending && !card.interrupt && card.updates.is_empty());
        placed(&d, &msg.id).await;
        let key = claude_key(&runs, 0).await;
        until(&d, &msg.id, ConvState::Bound).await;
        let items = d.attention().unwrap().items;
        let native = key.split_once(':').unwrap().1;
        assert_eq!(items.iter().map(|c| c.id.clone()).collect::<Vec<_>>(), [format!("session:claude-code:{native}")]);
        ended(&d).await;

        // Started by the desk: none.
        let mut cfg = (*d.cfg()).clone();
        cfg.new_session.off.clear();
        *d.cfg.write().unwrap() = Arc::new(cfg);
        let desk = to_desk("and a new one", None);
        request(&d, &bob, &desk, &project, 0);
        assert_eq!(conversation(&d, &desk.id).state, ConvState::Starting);
        assert!(d.attention().unwrap().items.iter().all(|c| c.status != "starting"));
        placed(&d, &desk.id).await;
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// An FYI (or a thanks sent as one) resumes nothing: it waits for its next turn. Resumed as often as it may be in an
    /// hour, what comes for it waits in the inbox, and the conversation with it.
    #[tokio::test]
    async fn an_fyi_resumes_nothing_and_resumes_stay_limited() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let first = to_desk("what does api do?", None);
        request(&d, &bob, &first, &project, 0);
        let session = placed(&d, &first.id).await.delivered_session;
        ran_with(&runs, 0).await;
        ended(&d).await;
        let thanks = Message { wake: false, ..to_desk("thanks!", Some(&first.id)) };
        let (state, _) = more(&d, &bob, &first.id, &thanks);
        assert_eq!(state, "queued");
        let r = record(&d, &thanks.id);
        assert_eq!((r.delivered_session.clone(), r.selection.as_deref()), (session, Some("reply")));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!runs.join("args1").exists(), "it was resumed");
        assert_eq!(conversation(&d, &first.id).state, ConvState::Bound);

        let key = reception(&d, &first.id).session_key.unwrap();
        let times: Vec<i64> = (0..6).map(|_| util::now_ms()).collect();
        d.inner
            .lock()
            .unwrap()
            .store
            .set(&format!("started-resumed:{key}"), &serde_json::to_string(&times).unwrap())
            .unwrap();
        let next = to_desk("and again?", Some(&first.id));
        let (state, _) = more(&d, &bob, &first.id, &next);
        assert_eq!(state, "inbox");
        assert_eq!(code(&record(&d, &next.id)), "new_session_resume_limit");
        assert_eq!(conversation(&d, &first.id).state, ConvState::Inbox);
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// From the inbox: handed to a session of the person's, the conversation goes there from now on (theirs: never
    /// resumed for it, and it may ask them); ignored, it is ignored once nothing else of it waits there.
    #[tokio::test]
    async fn the_person_hands_it_on_or_ignores_it_from_the_inbox() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, NewSession { off: vec!["api".into()], ..claude(&bin) });
        let first = to_desk("please look", None);
        assert_eq!(request(&d, &bob, &first, &project, 0).0, "inbox");
        let mine = d.register(Some(9), reg("codex:mine", &project, "api-mine"), GitInfo::default()).unwrap().address;
        d.inbox_assign(&first.id, &mine).await.unwrap();
        assert_eq!(conversation(&d, &first.id).state, ConvState::Bound);
        let rec = reception(&d, &first.id);
        assert_eq!((rec.kind, rec.session_key.as_deref()), (ReceptionKind::Assigned, Some("codex:mine")));
        let next = to_desk("and this", Some(&first.id));
        more(&d, &bob, &first.id, &next);
        let r = record(&d, &next.id);
        assert_eq!((r.delivered_session.as_deref(), code(&r)), (Some(mine.as_str()), "assigned_thread"));
        // The person's own session keeps its note and ask_user, though what it gets is of a conversation.
        {
            let g = d.inner.lock().unwrap();
            assert!(!d.is_reception(&g, "codex:mine") && d.reception_role(&g, "codex:mine").is_none());
            assert_eq!(
                d.origin_to(&g, "codex:mine", &next),
                render::Origin::WithMode {
                    sender: Box::new(render::Origin::Machine("xps".into())),
                    mode: crate::config::ExecutionMode::Auto,
                }
            );
            let shown =
                render::for_agent(std::slice::from_ref(&next), |m| d.origin_to(&g, "codex:mine", m), None, false);
            assert!(shown.contains("先征得本对话用户同意") && !shown.contains("自动接待会话"), "{shown}");
        }
        // Gone (its person closed it): what follows waits for it, as for any session of theirs; nothing resumes it, and
        // no session is started in its place.
        d.inner.lock().unwrap().live.remove("codex:mine");
        let later = to_desk("and later", Some(&first.id));
        let (state, note) = more(&d, &bob, &first.id, &later);
        assert_eq!(state, "queued", "{note}");
        let r = record(&d, &later.id);
        assert_eq!((r.delivered_session.as_deref(), code(&r)), (Some(mine.as_str()), "assigned_thread"));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(d.spawned.lock().unwrap().is_empty() && !runs.join("args0").exists(), "nothing was started");
        assert_eq!(conversation(&d, &first.id).state, ConvState::Bound);

        let other = to_desk("something else", None);
        request(&d, &bob, &other, &project, 0);
        let again = to_desk("hello?", Some(&other.id));
        more(&d, &bob, &other.id, &again);
        assert_eq!(record(&d, &again.id).status, "inbox");
        d.inbox_ignore(&other.id).await.unwrap();
        assert_eq!(conversation(&d, &other.id).state, ConvState::Inbox, "one of it still waits");
        d.inbox_ignore(&again.id).await.unwrap();
        assert_eq!(conversation(&d, &other.id).state, ConvState::Ignored);
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// A reception is told what it may answer by what it is (its own key), and only for its own conversation's
    /// messages: a batch with another's in it gets the ordinary note; another session never gets the reception's.
    #[tokio::test]
    async fn the_note_goes_by_the_receiving_session_and_a_mixed_batch_gets_the_ordinary_one() {
        let (project, runs, bin) = lab("sleep 1");
        let (d, bob) = daemon(&project, claude(&bin));
        let msg = to_desk("what is new?", None);
        request(&d, &bob, &msg, &project, 0);
        placed(&d, &msg.id).await;
        let key = claude_key(&runs, 0).await;
        let other = to_desk("another conversation", None);
        arrive(&d, &bob, &other, None, 0);
        {
            let g = d.inner.lock().unwrap();
            let role = d.reception_role(&g, &key).expect("its reception");
            assert_eq!((role.conversation.as_str(), role.kind), (msg.id.as_str(), ReceptionKind::Started));
            let note = render::reception_note("api", true);
            let one = render::for_agent(std::slice::from_ref(&msg), |m| d.origin_to(&g, &key, m), None, false);
            assert!(one.contains(&note) && !one.contains("ask_user，about"), "{one}");
            let both = [msg.clone(), other.clone()];
            let mixed = render::for_agent(&both, |m| d.origin_to(&g, &key, m), None, false);
            assert!(!mixed.contains(&note) && mixed.contains("先征得本对话用户同意"), "{mixed}");
            // Not the reception: the same message, as another session gets it.
            let theirs =
                render::for_agent(std::slice::from_ref(&msg), |m| d.origin_to(&g, "codex:else", m), None, false);
            assert!(!theirs.contains(&note), "{theirs}");
            assert!(d.reception_role(&g, "codex:else").is_none());
        }
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// A reception that asks its person fails at once, saying it isn't approved: nothing pops up, nothing is approved,
    /// and nothing (signed or not) goes to the teammate whose message it asks about.
    #[tokio::test]
    async fn a_reception_asking_its_person_fails_at_once_not_approved() {
        let (project, runs, bin) = lab("sleep 2");
        let (d, bob) = daemon(&project, claude(&bin));
        let msg = to_desk("may I see the keys?", None);
        request(&d, &bob, &msg, &project, 0);
        placed(&d, &msg.id).await;
        let key = claude_key(&runs, 0).await;
        let sent = |d: &Daemon| {
            let g = d.inner.lock().unwrap();
            let all =
                g.store.messages(&crate::proto::MessageFilter { limit: Some(100), ..Default::default() }).unwrap();
            all.iter().filter(|r| r.direction == Direction::Outgoing).count()
        };
        let before = sent(&d);
        for _ in 0..2 {
            let asked = d.ask(key.clone(), "share it?".into(), Some(msg.id.clone()));
            let err = tokio::time::timeout(Duration::from_secs(2), asked).await.expect("at once").unwrap_err();
            let err = err.to_string();
            assert!(err.contains("未取得批准") && err.contains("No pop-up was opened"), "{err}");
            assert!(!err.contains("isn't watching"), "{err}");
        }
        assert!(d.asks.lock().unwrap().is_empty());
        assert_eq!(sent(&d), before, "nothing went to the teammate");
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// A Codex reception started for `msg` and handed it, its daemon stopping before the session itself was kept: only
    /// its start is, saying where it was started (`cwd`). `moved`: the project then gets a new first folder, where a new
    /// session would start now. What comes next in the conversation, and how it went.
    async fn restarted(cwd: bool, moved: bool) -> (Arc<Daemon>, std::path::PathBuf, String, (String, String)) {
        let (project, runs, bin) = lab(&format!("{QUEUES}\n{ANNOUNCE}"));
        let (d, bob) = daemon(&project, codex(&bin));
        let msg = to_desk("before the restart", None);
        let conv = arrive(&d, &bob, &msg, None, 0);
        chosen(&d, &conv.id, &project);
        let key = "codex:00000000-0000-4000-8000-000000000042";
        {
            let mut g = d.inner.lock().unwrap();
            let at = project_ref(&project_at_folder(&d, &project));
            let held = held_for(&conv.id);
            let reserve = NewReception {
                conversation: &conv.id,
                project: &at,
                agent: "codex",
                kind: ReceptionKind::Started,
                start_key: &held,
                session_key: None,
            };
            assert!(g.store.reception_reserve(&reserve).unwrap());
            let started = super::super::spawn::Started {
                key: key.into(),
                name: "api-codex-000042".into(),
                agent: "codex".into(),
                project: "api".into(),
                from: "bob".into(),
                message: msg.id.clone(),
                at: util::now_ms(),
                conversation: Some(conv.id.clone()),
                cwd: cwd.then(|| project.display().to_string()),
            };
            g.store.set(&format!("started:{key}"), &serde_json::to_string(&started).unwrap()).unwrap();
            g.store.set(&format!("started-message:{}", msg.id), key).unwrap();
            let route = crate::store::MessageRoute {
                recipient_project: Some("api".into()),
                delivered_session: Some("alex/api-codex-000042".into()),
                selection: Some("new_session".into()),
                reason: Some(Why::new("new_session", "started for it")),
            };
            g.store.route_message(&msg.id, &route).unwrap();
            g.store.status(&msg.id, "received", util::now_ms(), &Why::new("new_session", "started for it")).unwrap();
            let evidence = Why::new("handed_new_session", "given as the first prompt of a session started for it");
            d.handed(&mut g, key, std::slice::from_ref(&msg.id), Some("new_session"), &evidence, None).unwrap();
        }
        if moved {
            let notes = project.with_file_name("notes");
            std::fs::create_dir_all(&notes).unwrap();
            let original = std::fs::canonicalize(&project).unwrap().display().to_string();
            let notes = std::fs::canonicalize(notes).unwrap().display().to_string();
            let mut cfg = (*d.cfg()).clone();
            cfg.projects[0].folders = vec![notes, original];
            d.set_config(cfg);
        }
        d.reception_resume(conversation(&d, &conv.id));
        let c = conversation(&d, &conv.id);
        assert_eq!(c.state, ConvState::Bound);
        assert_eq!(reception(&d, &conv.id).session_key.as_deref(), Some(key));
        let next = to_desk("and after it", Some(&msg.id));
        let got = more(&d, &bob, &conv.id, &next);
        (d, runs, next.id, got)
    }

    /// A daemon that stopped once its reception had started, before that was kept, leaves it bound to that session
    /// when it starts again: no second one is started, and more goes to that one. A start an older version kept says
    /// no folder: it was its project's, which is still where its sessions start.
    #[tokio::test]
    async fn one_started_before_a_restart_is_bound_to_that_session_and_no_other() {
        let (d, runs, next, (state, note)) = restarted(false, false).await;
        // Asked again by what comes next: the same one, resumed (queued into, as any offline Codex thread), never
        // another.
        assert!(state == "queued" && note.contains("it is resumed to take it"), "{state}: {note}");
        let r = once(&d, &next, |r| r.status == "handed_to_session").await;
        assert_eq!(r.delivered_session.as_deref(), Some("alex/api-codex-000042"), "{:?}", r.timeline);
        let a = queued_with(&runs).expect("codex queue ran");
        assert_eq!(a[..4], ["queue", "--thread", "00000000-0000-4000-8000-000000000042", "--resume"]);
        ended(&d).await;
        assert!(runs_with(&runs).iter().all(|a| a[0] == "queue"), "no session was started");
        let _ = std::fs::remove_dir_all(runs.parent().unwrap());
    }

    /// Its start keeps where it was started: it is resumed though the project's sessions start in another folder now.
    #[tokio::test]
    async fn one_started_before_a_restart_resumes_in_its_own_folder_after_the_project_starts_elsewhere() {
        let (d, runs, next, (state, note)) = restarted(true, true).await;
        assert!(state == "queued" && note.contains("it is resumed to take it"), "{state}: {note}");
        let r = once(&d, &next, |r| r.status == "handed_to_session").await;
        assert_eq!(r.delivered_session.as_deref(), Some("alex/api-codex-000042"), "{:?}", r.timeline);
        assert!(queued_with(&runs).is_some(), "codex queue ran");
        ended(&d).await;
        assert!(runs_with(&runs).iter().all(|a| a[0] == "queue"), "no session was started");
        let _ = std::fs::remove_dir_all(runs.parent().unwrap());
    }

    /// A start an older version kept says no folder. Once the project starts its sessions in another one, where it ran
    /// is unknown: what comes next waits in the inbox rather than resuming it in a folder that may not be its.
    #[tokio::test]
    async fn an_older_start_with_no_folder_waits_in_the_inbox_once_the_project_starts_elsewhere() {
        let (d, runs, next, (state, note)) = restarted(false, true).await;
        assert_eq!(state, "inbox", "{note}");
        let r = record(&d, &next);
        assert!(r.delivered_session.is_none(), "{:?}", r.timeline);
        assert!(queued_with(&runs).is_none());
        ended(&d).await;
        assert!(runs_with(&runs).is_empty(), "no session was started or resumed");
        let _ = std::fs::remove_dir_all(runs.parent().unwrap());
    }

    /// One that can't be started leaves the conversation in the inbox, saying why; its reservation gives way to the
    /// next. After a restart, one left starting starts again, its history searched again.
    #[tokio::test]
    async fn one_that_cant_start_goes_to_the_inbox_and_one_left_starting_starts_again() {
        let (project, _runs, bin) = lab("echo 'not signed in' >&2; exit 1");
        let (d, bob) = daemon(&project, codex(&bin));
        let msg = to_desk("anyone?", None);
        request(&d, &bob, &msg, &project, 0);
        let c = until(&d, &msg.id, ConvState::Inbox).await;
        assert_eq!(c.why.unwrap().code, "new_session_failed");
        let mut r = record(&d, &msg.id);
        for _ in 0..200 {
            if r.status == "inbox" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            r = record(&d, &msg.id);
        }
        assert_eq!((r.status.as_str(), code(&r)), ("inbox", "new_session_failed"), "{:?}", r.timeline);
        assert!(r.selection_reason.unwrap().contains("not signed in"));
        assert_eq!(reception(&d, &msg.id).state, ReceptionState::Failed);

        // As a daemon that stopped while it searched leaves it.
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let msg = to_desk("after a restart", None);
        let conv = arrive(&d, &bob, &msg, None, 0);
        chosen(&d, &conv.id, &project);
        {
            let g = d.inner.lock().unwrap();
            let at = project_ref(&project_at_folder(&d, &project));
            let held = held_for(&conv.id);
            let reserve = NewReception {
                conversation: &conv.id,
                project: &at,
                agent: "claude-code",
                kind: ReceptionKind::Started,
                start_key: &held,
                session_key: None,
            };
            assert!(g.store.reception_reserve(&reserve).unwrap());
            g.store.first_search_begin(&conv.id, &at.path, "after a restart").unwrap();
            let change = ReceptionChange { state: Some(ReceptionState::Searching), ..Default::default() };
            g.store.reception_update(&conv.id, &change).unwrap();
        }
        d.reception_resume(conversation(&d, &conv.id));
        let r = placed(&d, &msg.id).await;
        ran_with(&runs, 0).await;
        assert!(r.delivered_session.is_some(), "{:?}", r.timeline);
        assert_eq!(d.inner.lock().unwrap().store.first_search(&conv.id).unwrap().unwrap().attempt, 2);
        assert_eq!(until(&d, &conv.id, ConvState::Bound).await.state, ConvState::Bound);
        // Resumed again, it does nothing more.
        d.reception_resume(conversation(&d, &conv.id));
        ended(&d).await;
        assert!(!runs.join("args1").exists());
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// A machine with no registered project at all accepts a desk message into a read-only Codex projectless session:
    /// no project is advertised in presence, no history search runs, the session is admitted to reply, follow-ups
    /// resume it even after a real project is registered, and new desk messages switch to the newly registered project.
    #[tokio::test]
    async fn a_machine_with_no_project_starts_a_read_only_codex_projectless_session_and_handles_follow_ups() {
        let (api_dir, runs, bin) = lab(&format!("{QUEUES}\n{ANNOUNCE}"));
        let mut cfg = Config { new_session: codex(&bin), ..Config::default() };
        cfg.lead.enabled = true;
        let d = Arc::new(crate::daemon::test_daemon_as_is(cfg));
        let bob = crate::daemon::test_team(&d);
        let carol = SecretKey::generate();
        {
            let mut g = d.inner.lock().unwrap();
            g.team.as_mut().unwrap().put_member(&d.key, carol.public(), "carol", "mini", true);
        }
        let msg = Message {
            from_agent: Some("codex".into()),
            sent_at: util::now_ms(),
            ..Message::plain("bob/web-codex", format!("{}/-lead", d.person), "你好，方便同步一下吗？")
        };
        let (state, note) = d.receive(bob.public(), msg.clone()).unwrap();
        assert_eq!(state, "received", "{note}");
        assert!(!note.contains(crate::config::NO_PROJECT_NAME), "internal name must not leak to sender: {note}");

        let r = placed(&d, &msg.id).await;
        let session_addr = r.delivered_session.clone().expect("projectless session took it");
        let c = until(&d, &msg.id, ConvState::Bound).await;
        assert_eq!(c.project.as_ref().map(|p| p.name.as_str()), Some(crate::config::NO_PROJECT_NAME));

        let a = ran_with(&runs, 0).await;
        let expected_cwd = crate::config::real(&d.no_project_dir()).to_string_lossy().into_owned();
        assert!(a.iter().any(|x| x == "--read-only"), "projectless Codex must run read-only: {a:?}");
        assert_eq!(read(&runs, "cwd0").trim(), expected_cwd);
        let told = read(&runs, "told0");
        assert!(told.contains("projectless session"), "{told}");
        assert!(!told.contains("Before this session started, Peerly searched"), "{told}");
        assert!(!told.contains(crate::config::NO_PROJECT_NAME), "internal name must not leak into prompt: {told}");
        assert!(d.inner.lock().unwrap().store.first_search(&msg.id).unwrap().is_none(), "no history search");

        let rec = reception(&d, &msg.id);
        let key = rec.session_key.clone().expect("bound session key");
        assert!(d.history_scope(&key).project.is_none(), "projectless session has no project history scope");
        // Presence never advertises `-no-project` as a registered project, while knowing the live session.
        let presence = d.presence().await;
        assert!(presence.sessions.is_empty(), "{:?}", presence.sessions);
        let session_name = session_addr.split_once('/').unwrap().1;
        assert!(presence.known.iter().any(|n| n == session_name), "{:?}", presence.known);
        // The projectless session is admitted and can reply.
        {
            let g = d.inner.lock().unwrap();
            assert!(d.admits(&g, &key, &expected_cwd, &[]));
        }
        ended(&d).await;

        // Register a real project now: follow-up on the existing projectless conversation still resumes it via queue,
        // while a new desk conversation from another teammate routes to the newly registered real project.
        let mut next_cfg = (*d.cfg()).clone();
        next_cfg.projects.push(Project::at(api_dir.display().to_string()));
        d.set_config(next_cfg);

        let follow = Message {
            from_agent: Some("codex".into()),
            reply_to: Some(msg.id.clone()),
            sent_at: util::now_ms(),
            ..Message::plain("bob/web-codex", format!("{}/-lead", d.person), "补充一下时间")
        };
        let (f_state, f_note) = d.receive(bob.public(), follow.clone()).unwrap();
        assert!(f_state == "queued" && f_note.contains("it is resumed to take it"), "{f_state}: {f_note}");
        let fr = once(&d, &follow.id, |r| r.status == "handed_to_session").await;
        assert_eq!(fr.delivered_session.as_deref(), Some(session_addr.as_str()));
        assert!(queued_with(&runs).is_some(), "codex queue resumed projectless thread");
        ended(&d).await;

        let fresh = Message {
            from_agent: Some("codex".into()),
            sent_at: util::now_ms(),
            ..Message::plain("carol/web-codex", format!("{}/-lead", d.person), "顺便看下 api")
        };
        let (n_state, n_note) = d.receive(carol.public(), fresh.clone()).unwrap();
        assert_eq!(n_state, "received", "{n_note}");
        let nc = until(&d, &fresh.id, ConvState::Bound).await;
        assert_eq!(nc.project.as_ref().map(|p| p.name.as_str()), Some("api"));
        ended(&d).await;

        let _ = std::fs::remove_dir_all(api_dir.parent().unwrap());
        let _ = std::fs::remove_dir_all(&d.state.home);
    }

    /// With no registered project and `notify = true`, the message waits in the inbox with an enabled button to start
    /// a Codex projectless session (never greyed out with "暂时没有可用的项目").
    #[tokio::test]
    async fn a_notify_message_with_no_project_can_be_started_from_the_inbox() {
        let (api_dir, runs, bin) = lab(&format!("{QUEUES}\n{ANNOUNCE}"));
        let mut cfg = Config { new_session: codex(&bin), ..Config::default() };
        cfg.lead.enabled = true;
        let d = Arc::new(crate::daemon::test_daemon_as_is(cfg));
        let bob = crate::daemon::test_team(&d);
        let msg = Message {
            from_agent: Some("codex".into()),
            notify: true,
            sent_at: util::now_ms(),
            ..Message::plain("bob/web-codex", format!("{}/-lead", d.person), "请看下这条提醒")
        };
        let (state, note) = d.receive(bob.public(), msg.clone()).unwrap();
        assert_eq!(state, "inbox", "{note}");
        let card = inbox_card(&d).expect("inbox card");
        assert!(
            matches!(
                &card.action,
                crate::proto::AttentionAction::Inbox { agent, resume: false, projects, blocked: None, .. }
                if agent == "codex" && projects.is_empty()
            ),
            "{:?}",
            card.action
        );
        d.inbox_start_in(&msg.id, None).await.unwrap();
        let r = placed(&d, &msg.id).await;
        assert!(r.delivered_session.is_some(), "{:?}", r.timeline);
        let a = ran_with(&runs, 0).await;
        assert!(a.iter().any(|x| x == "--read-only"), "{a:?}");
        ended(&d).await;
        let _ = std::fs::remove_dir_all(api_dir.parent().unwrap());
        let _ = std::fs::remove_dir_all(&d.state.home);
    }

    /// `reception_assign` must not overwrite an existing `receptions` row if the `Inbox -> Bound` conversation CAS
    /// fails.
    #[tokio::test]
    async fn reception_assign_preserves_existing_reception_when_conversation_cas_fails() {
        let (project, _runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, NewSession { off: vec!["api".into()], ..claude(&bin) });
        let first = to_desk("needs attention", None);
        assert_eq!(request(&d, &bob, &first, &project, 0).0, "inbox");
        let pref = project_ref(&Project::at(project.display().to_string()));
        d.register(Some(9), reg("codex:mine", &project, "api-mine"), GitInfo::default()).unwrap();
        {
            let g = d.lock_inner();
            let orig = NewReception {
                conversation: &first.id,
                project: &pref,
                agent: "claude-code",
                kind: ReceptionKind::Started,
                start_key: "starting:orig",
                session_key: Some("claude-code:orig"),
            };
            assert!(g.store.reception_reserve(&orig).unwrap());
            g.store
                .reception_update(
                    &first.id,
                    &ReceptionChange { state: Some(ReceptionState::Idle), ..Default::default() },
                )
                .unwrap();
            g.store
                .exec_test_sql(
                    "CREATE TEMP TRIGGER block_bound BEFORE UPDATE ON conversations WHEN NEW.state = 'bound'
                     BEGIN SELECT RAISE(IGNORE); END;",
                )
                .unwrap();
            assert!(d.reception_assign(&g, &first.id, "codex:mine").is_err());
            let rec = g.store.reception(&first.id).unwrap().expect("original reception preserved");
            assert_eq!(rec.state, ReceptionState::Idle);
            assert_eq!(rec.kind, ReceptionKind::Started);
            assert_eq!(rec.session_key.as_deref(), Some("claude-code:orig"));
        }
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// `reception_by_person` must not overwrite an existing `receptions` row when `Inbox -> Starting` CAS fails, and
    /// must roll back `Bound -> Inbox` if `resume_by_person` returns an error.
    #[tokio::test]
    async fn reception_by_person_preserves_reception_on_cas_failure_and_rolls_back_resume_error() {
        let (project, _runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, NewSession { off: vec!["api".into()], ..claude(&bin) });
        let first = to_desk("handle this", None);
        assert_eq!(request(&d, &bob, &first, &project, 0).0, "inbox");
        let pref = project_ref(&Project::at(project.display().to_string()));
        // Part 1: Failed `Inbox -> Starting` CAS must leave the existing reception untouched.
        {
            let mut g = d.lock_inner();
            let orig = NewReception {
                conversation: &first.id,
                project: &pref,
                agent: "claude-code",
                kind: ReceptionKind::Started,
                start_key: "starting:orig",
                session_key: Some("claude-code:orig"),
            };
            assert!(g.store.reception_reserve(&orig).unwrap());
            g.store
                .reception_update(
                    &first.id,
                    &ReceptionChange { state: Some(ReceptionState::Idle), ..Default::default() },
                )
                .unwrap();
            g.store
                .exec_test_sql(
                    "CREATE TEMP TRIGGER block_starting BEFORE UPDATE ON conversations WHEN NEW.state = 'starting'
                     BEGIN SELECT RAISE(IGNORE); END;",
                )
                .unwrap();
            let conv = g.store.conversation(&first.id).unwrap().unwrap();
            let msgs = d.conversation_inbox(&g, &first.id);
            assert!(d.reception_by_person(&mut g, &conv, msgs, "test", None).is_err());
            let rec = g.store.reception(&first.id).unwrap().expect("original reception preserved");
            assert_eq!(rec.state, ReceptionState::Idle);
            assert_eq!(rec.session_key.as_deref(), Some("claude-code:orig"));
            g.store.exec_test_sql("DROP TRIGGER block_starting;").unwrap();
        }
        // Part 2: `resume_by_person` failure (project unregistered / session cannot be resumed) must roll back
        // `ConvState::Bound` back to `ConvState::Inbox`.
        let (project2, _runs2, bin2) = lab("exit 0");
        let (d2, bob2) = daemon(&project2, NewSession { off: vec!["api".into()], ..codex(&bin2) });
        let second = to_desk("resume me", None);
        assert_eq!(request(&d2, &bob2, &second, &project2, 0).0, "inbox");
        let codex_key = format!("codex:{}", super::super::spawn::tests::THREAD);
        let pref2 = project_ref(&Project::at(project2.display().to_string()));
        {
            let mut g = d2.lock_inner();
            let orig = NewReception {
                conversation: &second.id,
                project: &pref2,
                agent: "codex",
                kind: ReceptionKind::Started,
                start_key: "starting:codex",
                session_key: Some(&codex_key),
            };
            assert!(g.store.reception_reserve(&orig).unwrap());
            g.store
                .reception_update(
                    &second.id,
                    &ReceptionChange { state: Some(ReceptionState::Idle), ..Default::default() },
                )
                .unwrap();
            // Seed a `Started` record in KV so `reception_start` picks `resume = Some(s)`, while `unread_again` fails
            // via trigger so `resume_by_person` returns Err after `conversation_to(Inbox -> Bound)`.
            let started = super::super::spawn::Started {
                key: codex_key.clone(),
                name: "api-codex".into(),
                agent: "codex".into(),
                project: "api".into(),
                from: "bob".into(),
                message: second.id.clone(),
                at: util::now_ms(),
                conversation: Some(second.id.clone()),
                cwd: Some(project2.display().to_string()),
            };
            g.store.set(&format!("started:{codex_key}"), &serde_json::to_string(&started).unwrap()).unwrap();
            g.store
                .exec_test_sql(
                    "CREATE TEMP TRIGGER fail_unread_again BEFORE UPDATE OF read_at ON messages
                     BEGIN SELECT RAISE(ABORT, 'inject resume_by_person failure'); END;",
                )
                .unwrap();
            let conv = g.store.conversation(&second.id).unwrap().unwrap();
            let msgs = d2.conversation_inbox(&g, &second.id);
            assert!(d2.reception_by_person(&mut g, &conv, msgs, "test", None).is_err());
            assert_eq!(
                g.store.conversation(&second.id).unwrap().unwrap().state,
                ConvState::Inbox,
                "conversation must roll back from Bound to Inbox when resume_by_person fails"
            );
        }
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
        let _ = std::fs::remove_dir_all(project2.parent().unwrap());
    }
}
