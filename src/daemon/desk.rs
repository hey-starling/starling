//! The front desk: a teammate's machine messages this one itself (`<person>/-lead`), not one of its projects, and the
//! desk takes the conversation from there. A message that answers one of the conversation's messages goes on it: to the
//! session that took it (resumed when it has ended), or, answering the desk's own question, back to the desk. A new one
//! gets its project chosen: the only one there is, or the one it is clearly about (the Lead decides: `lead`), else the
//! desk asks its sender which they mean. Then a session of its own takes it (a reception: `reception`), never one the
//! person has open.
//!
//! The desk keeps all it knows in the store (`store::conversations`), and asks a model only when it must decide. Each
//! message is in one place at a time: with the desk (`routing`, `clarifying`), with the session that took it, or in the
//! person's inbox; what can't be done at all (no project takes it, its sender never said which) is told to its sender,
//! and the person isn't bothered with it. The Lead unable to decide, the person decides, from their inbox.
//!
//! Its address is a name no project or session can have (each is a slug, which never begins with `-`), and that an
//! engine from before the desk refuses as unknown, rather than handing it to a session.
//!
//! One sender machine's messages are decided one at a time, in the order they came: a second message sees the
//! conversation the first one began. Every change is compared and swapped on the conversation's `rev`: what the Lead
//! decided on a conversation that has changed since is decided again.

use super::{Daemon, Inner, log, route::Route};
use crate::{
    config::Project,
    proto::{DESK_KINDS, DeskTag, Direction, HistoryScope, Message, MessageRecord, ScopedProject},
    store::{
        ConvChange, ConvState, Conversation, MessageRoute, NewConversation, NewStep, ProjectOption, ProjectRef,
        Reception, ReceptionKind, StepKind, Why,
    },
    util,
};
use anyhow::{Result, bail};
use iroh::EndpointId;
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

/// The name of a machine's desk in its person's addresses: `<person>/-lead`.
pub(crate) const LEAD: &str = "-lead";
/// What a machine's presence says when its desk takes messages (`net::Presence::features`).
pub(crate) const FEATURE: &str = "lead";
/// The deepest a peer's request may say it came (`DeskTag::depth`): more is taken as this.
const MOST_DEPTH: u8 = 9;
/// How long after a start the conversations left undecided are taken up again: sessions here register again meanwhile.
const RESUME_AFTER: Duration = Duration::from_secs(20);
/// How often conversations whose sender never said which project they meant are looked for, to expire.
const EXPIRY_EVERY: Duration = Duration::from_secs(600);
/// How many decisions the Lead makes at once: each runs a CLI.
const LEAD_AT_ONCE: usize = 2;
/// How many times a decision is made again because its conversation changed meanwhile, before it waits for the next.
const DECIDE_TRIES: usize = 3;

/// Whether the address `to` is a machine's desk (`person/-lead`).
pub(crate) fn is_desk(to: &str) -> bool {
    to.split_once('/').is_some_and(|(_, name)| name == LEAD)
}

/// A teammate's machine's desk tag, as far as it is one: its depth no deeper than any goes, a conversation only if it is
/// a message id as written, a kind only if there is one. None when nothing of it is left.
pub(super) fn tidy(d: DeskTag) -> Option<DeskTag> {
    let d = DeskTag {
        depth: d.depth.min(MOST_DEPTH),
        conversation: d.conversation.filter(|c| ulid::Ulid::from_string(c).is_ok_and(|u| u.to_string() == *c)),
        kind: d.kind.filter(|k| DESK_KINDS.contains(&k.as_str())),
    };
    (d != DeskTag::default()).then_some(d)
}

/// A project the desk may choose for a conversation, as the Lead is shown it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ProjectChoice {
    /// What the Lead names it by in its answer (`p1`, `p2`, …): only one of these is taken.
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    /// Its folder, as it really is (`store::ProjectRef::path`). Not shown to the sender.
    pub path: String,
}

/// What the Lead decides on.
#[derive(Debug, Clone)]
pub(super) struct LeadAsk {
    pub conversation: Conversation,
    /// The conversation's messages so far, in and out, oldest first.
    pub thread: Vec<MessageRecord>,
    /// The message to decide on.
    pub message: Message,
    /// The projects it may go to: registered here, and taking messages from its sender.
    pub candidates: Vec<ProjectChoice>,
    /// The sender machine's other conversations still going, which a message without a reply id may follow.
    pub open: Vec<Conversation>,
    /// The projects the desk offered in its last question, numbered as shown.
    pub offered: Option<Vec<ProjectOption>>,
    /// How many times its sender was asked which project they mean.
    pub round: u32,
}

/// What the Lead decided. The desk checks it against what it was asked (`LeadAsk`) before doing it: a project not among
/// the candidates, or a conversation not among the open ones, is as good as no answer.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum LeadVerdict {
    /// The conversation is about this candidate (`ProjectChoice::id`).
    Project { id: String, why: Why },
    /// Ask its sender which they mean: `text` in their language, then these candidates, numbered.
    Clarify { text: String, ids: Vec<String>, why: Why },
    /// The message goes on this open conversation of its sender's.
    FollowUp { conversation: String, why: Why },
    /// Only an acknowledgement or thanks: nothing to do.
    NoAction { why: Why },
    /// The Lead couldn't decide (its model failed, took too long, or there is none to run): the person decides.
    Unavailable { why: Why },
}

/// Something the desk says in a conversation: as which step it is kept (`kind`), what it is (`what`, in its id), its
/// words, the message it answers, and its kind on the wire (`DeskTag::kind`).
struct Said<'a> {
    kind: StepKind,
    what: &'static str,
    body: &'a str,
    reply_to: &'a str,
    desk: &'static str,
}

/// What the desk does with a conversation: as the Lead (or, needing none, the desk itself) decided, or give it up.
/// Projects by their folder (`ProjectChoice::path`), never by the Lead's `p1`, `p2`: those number the projects as they
/// were when it was asked, and the config may have changed while it decided.
#[derive(Debug, Clone, PartialEq)]
enum Step {
    /// The conversation is about the project in this folder.
    Project {
        path: String,
        why: Why,
    },
    /// Ask its sender which they mean: `text`, then the projects in these folders, numbered.
    Clarify {
        text: String,
        paths: Vec<String>,
        why: Why,
    },
    FollowUp {
        conversation: String,
        why: Why,
    },
    NoAction {
        why: Why,
    },
    /// The person decides.
    Unavailable {
        why: Why,
    },
    /// No project can take it: its sender is told why.
    Fail(Why),
}

/// What the desk holds while it runs: one lock per sender machine, so its messages are decided in the order they came,
/// and room for so many decisions at once.
pub(super) struct Desk {
    peers: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    lead: tokio::sync::Semaphore,
}

impl Default for Desk {
    fn default() -> Self {
        Desk { peers: Mutex::default(), lead: tokio::sync::Semaphore::new(LEAD_AT_ONCE) }
    }
}

impl Desk {
    fn peer(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.peers.lock().unwrap().entry(key.to_string()).or_default().clone()
    }
}

impl Daemon {
    /// Whether this machine's desk takes messages (and teammates are told so).
    pub(super) fn desk_on(&self) -> bool {
        self.cfg().lead.enabled
    }

    /// Takes `msg`, kept already, to this machine's desk from the teammate's machine `peer_key`: on the conversation
    /// it answers, or as one of its own, decided now when no model is needed, else in the background. Returns the state
    /// and a note for its sender.
    pub(super) fn desk_place(
        self: &Arc<Self>,
        g: &mut Inner,
        msg: &Message,
        peer_key: &str,
    ) -> Result<(String, String)> {
        let Some(team) = g.team.as_ref().map(|t| t.id.clone()) else { bail!("not in a team") };
        let member = peer_key.parse::<EndpointId>().ok().and_then(|p| g.team.as_ref()?.member(&p).cloned());
        let Some(member) = member else { bail!("not a team member") };
        let now = util::now_ms();
        let joined = match msg.reply_to.as_deref() {
            Some(r) => self.desk_joins(g, r, &team, peer_key)?,
            None => None,
        };
        let after = match joined {
            Some((conv, asked)) if !conv.state.is_over() => {
                g.store.attach_message(&msg.id, &conv.id, now)?;
                let kind = if asked && conv.state == ConvState::Clarifying {
                    StepKind::ClarifyAnswer
                } else {
                    StepKind::FollowUp
                };
                let step = NewStep {
                    conversation: &conv.id,
                    kind,
                    message_id: Some(&msg.id),
                    options: &[],
                    decision: None,
                    at: now,
                };
                g.store.conversation_step(&step)?;
                let conv = g.store.conversation(&conv.id)?.expect("a conversation is kept");
                return self.desk_continue(g, &conv, msg);
            }
            // Answering one that is over: a conversation of its own, which may read that one.
            Some((conv, _)) => Some(json!({ "after": conv.id })),
            None => None,
        };
        let depth = msg.desk.as_ref().map_or(u8::from(msg.from_started), |d| d.depth);
        let opened = NewConversation {
            id: &msg.id,
            team: &team,
            peer_key,
            peer_person: &member.person,
            peer_machine: Some(&member.machine),
            peer_session: &msg.from,
            depth,
            at: now,
        };
        g.store.conversation_open(&opened)?;
        g.store.attach_message(&msg.id, &msg.id, now)?;
        let step = NewStep {
            conversation: &msg.id,
            kind: StepKind::Request,
            message_id: Some(&msg.id),
            options: &[],
            decision: after.as_ref(),
            at: now,
        };
        g.store.conversation_step(&step)?;
        self.desk_hold(g, &msg.id, routing())?;
        let conv = g.store.conversation(&msg.id)?.expect("a conversation is kept");
        match self.desk_plain(g, &conv, msg)? {
            Some(step) => Ok(self.desk_apply(g, &conv, msg, step, true)?.unwrap_or_else(|| self.desk_said())),
            None => {
                self.desk_later(conv.id);
                Ok(self.desk_said())
            }
        }
    }

    /// Whether `msg`, from the teammate's machine `peer_key` to the desk, goes on one of that machine's conversations
    /// still going here: what the desk takes though it takes no new ones (`[lead] enabled` off).
    pub(super) fn desk_continues(&self, g: &Inner, msg: &Message, peer_key: &str) -> Result<bool> {
        let (Some(team), Some(r)) = (g.team.as_ref().map(|t| t.id.clone()), msg.reply_to.as_deref()) else {
            return Ok(false);
        };
        Ok(self.desk_joins(g, r, &team, peer_key)?.is_some_and(|(c, _)| !c.state.is_over()))
    }

    /// What its sender hears of a message the desk has, deciding.
    fn desk_said(&self) -> (String, String) {
        ("received".into(), format!("accepted by {}: its desk is working out which project it is about", self.machine))
    }

    /// The conversation here of the machine `peer_key`, in `team`, that the message `id` is in, as it goes on now (one
    /// that went on another, that one), and whether `id` is one the desk sent (its question, or what it said).
    fn desk_joins(&self, g: &Inner, id: &str, team: &str, peer_key: &str) -> Result<Option<(Conversation, bool)>> {
        let Some(mut at) = g.store.conversation_of(id)? else { return Ok(None) };
        let asked = g
            .store
            .record_by_id(id)?
            .is_some_and(|r| r.direction == Direction::Outgoing && r.sender.session.as_deref() == Some(LEAD));
        for _ in 0..4 {
            let Some(c) = g.store.conversation(&at)? else { return Ok(None) };
            // Another machine's: not to be joined by guessing its ids.
            if c.team != team || c.peer_key != peer_key {
                return Ok(None);
            }
            match (&c.state, &c.merged_into) {
                (ConvState::Merged, Some(next)) => at = next.clone(),
                _ => return Ok(Some((c, asked))),
            }
        }
        Ok(None)
    }

    /// Takes `msg`, put in `conv` already, on as `conv` is: to the desk, which decides again with it; to the session
    /// that took it; or beside its other messages in the inbox.
    fn desk_continue(self: &Arc<Self>, g: &mut Inner, conv: &Conversation, msg: &Message) -> Result<(String, String)> {
        match conv.state {
            ConvState::Clarifying | ConvState::Routing => {
                if conv.state == ConvState::Clarifying {
                    // Moved back to the desk; if something else moved it meanwhile, the desk decides on what it is now.
                    g.store.conversation_move(&conv.id, conv.rev, ConvState::Routing, &ConvChange::default())?;
                }
                self.desk_hold(g, &msg.id, routing())?;
                self.desk_later(conv.id.clone());
                Ok(self.desk_said())
            }
            ConvState::Starting | ConvState::Bound => {
                let route = self.reception_follow(g, conv, msg);
                self.desk_route(g, conv, msg, route)
            }
            ConvState::Inbox => {
                let why =
                    Why::new("inbox_thread", format!("more in the conversation {}, which waits in the inbox", conv.id))
                        .with("id", &conv.id);
                self.desk_inbox(g, conv, msg, why)
            }
            // Over: the caller begins a conversation of its own for it instead.
            _ => Ok(self.desk_said()),
        }
    }

    /// Takes every message of `conv` still waiting to be placed (`desk_waiting`) on as `conv` is (`desk_continue`), not
    /// only `msg`: when messages came into it from another conversation, say. Back with the desk, it decides on all of
    /// them at once. Returns the state and a note for `msg`'s sender.
    pub(super) fn desk_continue_all(
        self: &Arc<Self>,
        g: &mut Inner,
        conv: &Conversation,
        msg: &Message,
    ) -> Result<(String, String)> {
        if conv.state.with_desk() {
            return self.desk_continue(g, conv, msg);
        }
        let mut said = None;
        for m in self.desk_waiting(g, &conv.id)? {
            let now = g.store.conversation(&conv.id)?.expect("a conversation is kept");
            let r = self.desk_continue(g, &now, &m)?;
            if m.id == msg.id {
                said = Some(r);
            }
        }
        Ok(said.unwrap_or_else(|| self.desk_said()))
    }

    /// Does `route` with `msg` of `conv`, whose project is chosen; the conversation in the inbox if that is where it
    /// sends it.
    pub(super) fn desk_route(
        self: &Arc<Self>,
        g: &mut Inner,
        conv: &Conversation,
        msg: &Message,
        route: Route,
    ) -> Result<(String, String)> {
        if let Route::Inbox { reason } = &route
            && conv.state != ConvState::Inbox
        {
            let change = ConvChange { why: Some(reason), ..Default::default() };
            g.store.conversation_move(&conv.id, conv.rev, ConvState::Inbox, &change)?;
        }
        self.leave_routing(g, &msg.id, &route)?;
        let project = self.desk_project_name(conv);
        match project {
            Some(name) => self.place(g, msg, &name, route),
            None => match route {
                Route::Inbox { reason } => self.desk_inbox(g, conv, msg, reason),
                // Taken by a session without a project chosen: never so.
                _ => self.desk_inbox(g, conv, msg, Why::new("lead_unavailable", "no project chosen for it")),
            },
        }
    }

    /// Moves a message held in `routing` out to `received` before placing it with a session (live or away), as
    /// `placed_late` does, or it would never be handed over.
    fn leave_routing(&self, g: &Inner, id: &str, route: &Route) -> Result<()> {
        if let Route::Session { address, reason, .. } | Route::Away { address, reason } = route
            && g.store.record_by_id(id)?.is_some_and(|r| r.status == "routing")
        {
            let why =
                Why { text: format!("for {address}: {}", reason.text), ..reason.clone() }.with("session", address);
            g.store.status(id, "received", util::now_ms(), &why)?;
        }
        Ok(())
    }

    /// The name of `conv`'s project as it is registered now (it may have been renamed), else as it was chosen.
    fn desk_project_name(&self, conv: &Conversation) -> Option<String> {
        let p = conv.project.as_ref()?;
        Some(self.desk_project(p).map(|p| p.name()).unwrap_or_else(|| p.name.clone()))
    }

    /// The name of the project `p` names as it is registered now, else as it was chosen.
    pub(super) fn desk_project_name_of(&self, p: &ProjectRef) -> String {
        self.desk_project(p).map(|q| q.name()).unwrap_or_else(|| p.name.clone())
    }

    /// The registered project `p` names, by its folder, or this machine's built-in projectless workspace.
    fn desk_project(&self, p: &ProjectRef) -> Option<Project> {
        let cfg = self.cfg();
        let odd = cfg.odd_projects();
        cfg.projects.iter().filter(|q| !odd.contains(q)).find(|q| real_path(&q.path) == p.path).cloned().or_else(|| {
            (!self.headless && (p.name == crate::config::NO_PROJECT_NAME || self.is_no_project_path(&p.path)))
                .then(|| self.no_project())
        })
    }

    /// Leaves `msg` of `conv` in the person's inbox, for `reason`: with its project when one was chosen.
    fn desk_inbox(
        self: &Arc<Self>,
        g: &mut Inner,
        conv: &Conversation,
        msg: &Message,
        reason: Why,
    ) -> Result<(String, String)> {
        if let Some(name) = self.desk_project_name(conv) {
            return self.place(g, msg, &name, Route::Inbox { reason });
        }
        let route =
            MessageRoute { selection: Some("inbox".into()), reason: Some(reason.clone()), ..Default::default() };
        g.store.route_message(&msg.id, &route)?;
        self.to_inbox(g, msg, None, &reason)
    }

    /// Keeps `id` with the desk, for `why`.
    fn desk_hold(&self, g: &Inner, id: &str, why: Why) -> Result<()> {
        let route = MessageRoute { selection: Some("lead".into()), reason: Some(why.clone()), ..Default::default() };
        g.store.route_message(id, &route)?;
        g.store.status(id, "routing", util::now_ms(), &why)?;
        Ok(())
    }

    /// The projects here a message from `sender` (a person) may go to: registered, and taking messages from them;
    /// or, when this machine has no registered project at all, its built-in projectless workspace. Also what the
    /// person may start a session of for it from the inbox (`inbox_start`).
    pub(super) fn desk_candidates(&self, sender: &str) -> Vec<(ProjectChoice, Project)> {
        if !self.headless && !self.has_registered_projects() {
            let p = self.no_project();
            let choice = ProjectChoice { id: "p1".into(), name: p.name(), description: None, path: p.path.clone() };
            return vec![(choice, p)];
        }
        let cfg = self.cfg();
        let odd = cfg.odd_projects();
        cfg.projects
            .iter()
            .filter(|p| !odd.contains(p))
            .filter(|p| sender == self.person || p.senders.as_ref().is_none_or(|s| s.iter().any(|x| x == sender)))
            .enumerate()
            .map(|(i, p)| {
                let choice = ProjectChoice {
                    id: format!("p{}", i + 1),
                    name: p.name(),
                    description: p.description.clone(),
                    path: real_path(&p.path),
                };
                (choice, p.clone())
            })
            .collect()
    }

    /// The sender machine's other conversations here still going, lately enough for a message to follow them.
    fn desk_open(&self, g: &Inner, conv: &Conversation) -> Result<Vec<Conversation>> {
        let since = util::now_ms() - i64::from(self.cfg().lead.follow_up_hours) * 3_600_000;
        let open = g.store.open_conversations(&conv.team, &conv.peer_key, since)?;
        Ok(open.into_iter().filter(|c| c.id != conv.id).collect())
    }

    /// What the desk decides on `conv` without a model, about `msg`: no project to take it; its sender's answer naming
    /// one it offered; the only project, for one that follows nothing. None when the Lead must decide.
    fn desk_plain(&self, g: &Inner, conv: &Conversation, msg: &Message) -> Result<Option<Step>> {
        let candidates = self.desk_candidates(&conv.peer_person);
        if candidates.is_empty() {
            let why = Why::new("lead_no_project", format!("no project on {} takes it", self.machine));
            return Ok(Some(Step::Fail(why)));
        }
        if conv.rounds > 0
            && let Some(offered) = g.store.last_offer(&conv.id)?
            && let Some(o) = answer_option(&msg.body, &offered)
            && let Some((c, _)) = candidates.iter().find(|(c, _)| c.path == o.path)
        {
            let why = Why::new("lead_answered_option", format!("its sender said it is about {}", c.name))
                .with("project", &c.name);
            return Ok(Some(Step::Project { path: c.path.clone(), why }));
        }
        if conv.rounds == 0 && candidates.len() == 1 && self.desk_open(g, conv)?.is_empty() {
            return Ok(Some(only(&candidates[0].0)));
        }
        Ok(None)
    }

    /// What the Lead is asked about `conv`, for `msg`.
    fn lead_ask(&self, g: &Inner, conv: &Conversation, msg: &Message) -> Result<LeadAsk> {
        Ok(LeadAsk {
            conversation: conv.clone(),
            thread: g.store.conversation_records(&conv.id)?,
            message: msg.clone(),
            candidates: self.desk_candidates(&conv.peer_person).into_iter().map(|(c, _)| c).collect(),
            open: self.desk_open(g, conv)?,
            offered: g.store.last_offer(&conv.id)?,
            round: conv.rounds,
        })
    }

    /// `verdict`, as far as the Lead may give it for `ask`: anything else is as good as none, and the person decides.
    /// Its projects are taken by their folders as they were in `ask`.
    fn desk_check(ask: &LeadAsk, verdict: LeadVerdict) -> Step {
        let path = |id: &str| ask.candidates.iter().find(|c| c.id == id).map(|c| c.path.clone());
        match verdict {
            LeadVerdict::Project { id, why } if let Some(path) = path(&id) => Step::Project { path, why },
            LeadVerdict::Clarify { text, ids, why }
                if !text.trim().is_empty() && !ids.is_empty() && ids.iter().all(|i| path(i).is_some()) =>
            {
                Step::Clarify { text, paths: ids.iter().filter_map(|i| path(i)).collect(), why }
            }
            LeadVerdict::FollowUp { conversation, why } if ask.open.iter().any(|c| c.id == conversation) => {
                Step::FollowUp { conversation, why }
            }
            LeadVerdict::NoAction { why } if !ask.open.is_empty() => Step::NoAction { why },
            LeadVerdict::Unavailable { why } => Step::Unavailable { why },
            _ => Step::Unavailable {
                why: Why::new("lead_unavailable", "the Lead's answer wasn't one it may give")
                    .with("reason", "Lead 的回答不在可选范围内"),
            },
        }
    }

    /// Does `step` with `conv` (as it was read), about `msg`; `now`: while its sender waits for the answer to sending it,
    /// which can say at once that no project takes it. Returns the state and a note for its sender, or None if `conv`
    /// changed since it was read (and nothing was done).
    fn desk_apply(
        self: &Arc<Self>,
        g: &mut Inner,
        conv: &Conversation,
        msg: &Message,
        step: Step,
        now: bool,
    ) -> Result<Option<(String, String)>> {
        let at = util::now_ms();
        let unavailable = |why: Why| Step::Unavailable { why };
        match step {
            Step::Fail(why) => {
                let change = ConvChange { why: Some(&why), ..Default::default() };
                if now {
                    // Said in the answer to sending it, as a project refusing it is.
                    if !g.store.conversation_move(&conv.id, conv.rev, ConvState::Failed, &change)? {
                        return Ok(None);
                    }
                    self.desk_settle(g, &conv.id, "rejected", &why)?;
                    return Ok(Some(("refused".into(), format!("refused: {}", why.text))));
                }
                let body = self.declined_body(conv, &why);
                let said =
                    Said { kind: StepKind::Notice, what: "declined", body: &body, reply_to: &msg.id, desk: "declined" };
                if !self.lead_say(g, conv, ConvState::Failed, &change, &said, &[])? {
                    return Ok(None);
                }
                self.desk_settle(g, &conv.id, "rejected", &why)?;
                Ok(Some(("received".into(), format!("not taken: {}", why.text))))
            }
            Step::Project { path, why } => {
                let found = self.desk_candidates(&conv.peer_person).into_iter().find(|(c, _)| c.path == path);
                let Some((choice, project)) = found else {
                    let why = Why::new("lead_unavailable", "the project chosen isn't registered here any more");
                    return self.desk_apply(g, conv, msg, unavailable(why), now);
                };
                let chosen = ProjectRef { path: choice.path.clone(), name: choice.name.clone() };
                let change = ConvChange { project: Some(&chosen), why: Some(&why), ..Default::default() };
                if !g.store.conversation_move(&conv.id, conv.rev, ConvState::Starting, &change)? {
                    return Ok(None);
                }
                let conv = g.store.conversation(&conv.id)?.expect("a conversation is kept");
                let waiting = self.desk_waiting(g, &conv.id)?;
                let mut said = None;
                let name = project.name();
                let lead = self.cfg().lead.clone();
                // What this machine lets start a reception at all, before one is asked for.
                let route = if !lead.answers(&name) {
                    let why =
                        Why::new("reception_answer_off", format!("{name} doesn't let receptions answer by themselves"))
                            .with("project", &name);
                    Route::Inbox { reason: why }
                } else if conv.depth > lead.max_depth {
                    let why = Why::new(
                        "reception_depth",
                        format!("it came through {} sessions nobody watches, past {}", conv.depth, lead.max_depth),
                    )
                    .with("depth", conv.depth)
                    .with("project", &name);
                    Route::Inbox { reason: why }
                } else {
                    self.reception_route(g, &conv, &project, &waiting)
                };
                match route {
                    Route::Inbox { reason } => {
                        let change = ConvChange { why: Some(&reason), ..Default::default() };
                        g.store.conversation_move(&conv.id, conv.rev, ConvState::Inbox, &change)?;
                        for m in &waiting {
                            let r = self.place(g, m, &name, Route::Inbox { reason: reason.clone() })?;
                            if m.id == msg.id {
                                said = Some(r);
                            }
                        }
                    }
                    // Start takes the rest of the conversation with it (`reception_waiting` / `took`); any other route
                    // (`Session`, `Away`, `Wait`, `Unpicked`) applies to every waiting message, as `reception_place`
                    // does.
                    first => {
                        if let Some((head, rest)) = waiting.split_first() {
                            let more: Vec<Route> =
                                rest.iter().filter_map(|_| super::reception::again(&first)).collect();
                            for (m, route) in std::iter::once((head, first)).chain(rest.iter().zip(more)) {
                                self.leave_routing(g, &m.id, &route)?;
                                let r = self.place(g, m, &name, route)?;
                                if m.id == msg.id {
                                    said = Some(r);
                                }
                            }
                        }
                    }
                }
                Ok(Some(said.unwrap_or_else(|| {
                    if project.is_no_project() {
                        ("received".into(), format!("accepted by {}: a projectless session takes it", self.machine))
                    } else {
                        ("received".into(), format!("accepted by {}: a session of {name} takes it", self.machine))
                    }
                })))
            }
            Step::Clarify { text, paths, why } => {
                let max = self.cfg().lead.max_rounds;
                if conv.rounds >= max {
                    let why = Why::new("lead_rounds_out", format!("its sender was asked {max} times which project"))
                        .with("max", max);
                    return self.desk_apply(g, conv, msg, Step::Fail(why), now);
                }
                let candidates = self.desk_candidates(&conv.peer_person);
                // Each as it is described here, nothing more: the sender sees names and descriptions only.
                let options: Vec<ProjectOption> = paths
                    .iter()
                    .filter_map(|p| candidates.iter().find(|(c, _)| &c.path == p))
                    .enumerate()
                    .map(|(n, (c, _))| ProjectOption {
                        n: n as u32 + 1,
                        path: c.path.clone(),
                        name: c.name.clone(),
                        line: c.description.as_deref().map(|d| util::one_line(d, 200)).unwrap_or_default(),
                    })
                    .collect();
                if options.is_empty() {
                    let why =
                        Why::new("lead_unavailable", "none of the projects it would offer is registered here any more");
                    return self.desk_apply(g, conv, msg, unavailable(why), now);
                }
                let round = conv.rounds + 1;
                let why = why.with("round", round);
                let change = ConvChange { rounds: Some(round), why: Some(&why), ..Default::default() };
                let body = clarify_body(&text, &options);
                let said =
                    Said { kind: StepKind::Clarify, what: "clarify", body: &body, reply_to: &msg.id, desk: "clarify" };
                if !self.lead_say(g, conv, ConvState::Clarifying, &change, &said, &options)? {
                    return Ok(None);
                }
                let asking =
                    Why::new("lead_clarifying", format!("asked {} which project it is about", conv.peer_session))
                        .with("round", round);
                for m in self.desk_waiting(g, &conv.id)? {
                    g.store.status(&m.id, "routing", at, &asking)?;
                }
                Ok(Some((
                    "received".into(),
                    format!("accepted by {}: its desk asked which project it is about", self.machine),
                )))
            }
            Step::FollowUp { conversation, why } => {
                let to = g.store.conversation(&conversation)?.filter(|c| {
                    c.team == conv.team && c.peer_key == conv.peer_key && c.state.is_open() && c.id != conv.id
                });
                let Some(to) = to else {
                    let why = Why::new("lead_unavailable", "the conversation it follows isn't going on any more");
                    return self.desk_apply(g, conv, msg, unavailable(why), now);
                };
                let why = why.with("conversation", &to.id);
                let change = ConvChange { merged_into: Some(&to.id), why: Some(&why), ..Default::default() };
                if !g.store.conversation_move(&conv.id, conv.rev, ConvState::Merged, &change)? {
                    return Ok(None);
                }
                for r in g.store.conversation_records(&conv.id)? {
                    g.store.move_message(&r.message.id, &conv.id, &to.id, at)?;
                }
                let step = NewStep {
                    conversation: &to.id,
                    kind: StepKind::FollowUp,
                    message_id: Some(&msg.id),
                    options: &[],
                    decision: None,
                    at,
                };
                g.store.conversation_step(&step)?;
                let to = g.store.conversation(&to.id)?.expect("a conversation is kept");
                self.desk_continue_all(g, &to, msg).map(Some)
            }
            Step::NoAction { why } => {
                let change = ConvChange { why: Some(&why), ..Default::default() };
                if !g.store.conversation_move(&conv.id, conv.rev, ConvState::Closed, &change)? {
                    return Ok(None);
                }
                self.desk_settle(g, &conv.id, "ignored", &why)?;
                Ok(Some(("received".into(), format!("accepted by {}: nothing to do", self.machine))))
            }
            Step::Unavailable { why } => {
                // With no registered project at all, there is no project for the person to pick: take it in the
                // built-in projectless workspace instead of dropping an unpickable message in the inbox.
                if !self.headless && !self.has_registered_projects() {
                    let p = self.no_project();
                    let why =
                        Why::new("lead_projectless", "no project is registered here; using a projectless session");
                    return self.desk_apply(g, conv, msg, Step::Project { path: p.path, why }, now);
                }
                let change = ConvChange { why: Some(&why), ..Default::default() };
                if !g.store.conversation_move(&conv.id, conv.rev, ConvState::Inbox, &change)? {
                    return Ok(None);
                }
                let conv = g.store.conversation(&conv.id)?.expect("a conversation is kept");
                let mut said = None;
                for m in self.desk_waiting(g, &conv.id)? {
                    let r = self.desk_inbox(g, &conv, &m, why.clone())?;
                    if m.id == msg.id {
                        said = Some(r);
                    }
                }
                Ok(Some(said.unwrap_or_else(|| ("inbox".into(), format!("in {}'s inbox: {}", self.person, why.text)))))
            }
        }
    }

    /// The messages of conversation `id` the desk has, or that wait for its reception: from its sender, being routed,
    /// and queued for no session (one queued for its reception's start or resume, `started_key`, is that queue's).
    /// Oldest first.
    fn desk_waiting(&self, g: &Inner, id: &str) -> Result<Vec<Message>> {
        Ok(g.store
            .conversation_records(id)?
            .into_iter()
            .filter(|r| {
                r.direction == Direction::Incoming
                    && r.status == "routing"
                    && !r.route_reason_args.contains_key("started_key")
            })
            .map(|r| Message { from_project: r.sender.project.clone(), ..r.message })
            .collect())
    }

    /// Ends the desk's part in the messages of conversation `id` it has: `status`, for `why`, which its record keeps as
    /// where it went.
    fn desk_settle(&self, g: &Inner, id: &str, status: &str, why: &Why) -> Result<()> {
        for m in self.desk_waiting(g, id)? {
            let route =
                MessageRoute { selection: Some("lead".into()), reason: Some(why.clone()), ..Default::default() };
            g.store.route_message(&m.id, &route)?;
            g.store.status(&m.id, status, util::now_ms(), why)?;
        }
        Ok(())
    }

    /// Decides to say `said` in `conv` (as it was read), moving it to `to` with `change`: the decision and what it says,
    /// all of it (its id, time, words, what it answers, to whom), are kept at once, or neither if `conv` changed since.
    /// Then it is sent (`desk_flush`), and a restart sends it again only if it didn't go, as it was kept.
    fn lead_say(
        self: &Arc<Self>,
        g: &mut Inner,
        conv: &Conversation,
        to: ConvState,
        change: &ConvChange,
        said: &Said,
        options: &[ProjectOption],
    ) -> Result<bool> {
        let at = util::now_ms();
        let id = lead_id(&conv.id, said.what, conv.rounds + 1, at);
        let decision = json!({
            "id": id,
            "at": at,
            "body": said.body,
            "reply_to": said.reply_to,
            "to": conv.peer_session,
            "peer": conv.peer_key,
            "kind": said.desk,
        });
        let step = NewStep {
            conversation: &conv.id,
            kind: said.kind,
            message_id: Some(&id),
            options,
            decision: Some(&decision),
            at,
        };
        if !g.store.conversation_decide(&conv.id, conv.rev, to, change, &step)? {
            return Ok(false);
        }
        self.desk_flush(g, &conv.id, &decision)?;
        Ok(true)
    }

    /// Sends what the desk decided to say in conversation `conv` (`said`, as `lead_say` kept it), as far as it hasn't
    /// gone: kept as sent from here, then in the outbox for its machine while nothing has come of it yet. Done again, it
    /// is the same message, and nothing is done twice.
    fn desk_flush(self: &Arc<Self>, g: &mut Inner, conv: &str, said: &serde_json::Value) -> Result<()> {
        let field = |k: &str| said[k].as_str();
        let (Some(id), Some(at), Some(body), Some(reply_to), Some(to), Some(peer), Some(kind)) = (
            field("id"),
            said["at"].as_i64(),
            field("body"),
            field("reply_to"),
            field("to"),
            field("peer"),
            field("kind"),
        ) else {
            return Ok(());
        };
        let Ok(endpoint) = peer.parse::<EndpointId>() else { bail!("{peer} isn't a machine's key") };
        let Some(machine) =
            g.team.as_ref().and_then(|t| t.member(&endpoint)).filter(|m| m.active).map(|m| m.machine.clone())
        else {
            log(&format!("the desk can't answer {to}: its machine isn't in the team"));
            return Ok(());
        };
        let mut msg = Message {
            id: id.to_string(),
            from: self.addr(LEAD),
            from_agent: None,
            from_repo: None,
            from_project: None,
            to: to.to_string(),
            via: None,
            reply_to: Some(reply_to.to_string()),
            body: body.to_string(),
            summary: None,
            wake: true,
            notify: false,
            sent_at: at,
            approval: None,
            files: Vec::new(),
            from_started: false,
            desk: Some(DeskTag { depth: 0, conversation: Some(conv.to_string()), kind: Some(kind.to_string()) }),
            board_id: None,
        };
        if !g.store.has(id)? {
            let context = self.message_context(
                g,
                &msg,
                Direction::Outgoing,
                Some(self.machine.clone()),
                Some(machine),
                to.into(),
            );
            g.store.record(&mut msg, false, false, &context)?;
            g.store.attach_message(id, conv, at)?;
            if let Some(tag) = &msg.desk {
                g.store.keep_desk_tag(id, tag)?;
            }
        }
        // Still on its way (the machine hasn't said what became of it), and not in the outbox: put there, to go now.
        let going = g.store.record_by_id(id)?.is_some_and(|r| r.status == "sending");
        if going && !g.store.outbox_has(id)? {
            g.store.outbox_add(&endpoint.to_string(), &msg)?;
            if let Some(net) = self.net() {
                tokio::spawn(async move { net.send_msg(&endpoint, &msg).await });
            }
        }
        Ok(())
    }

    /// Decides on conversation `id` in the background.
    fn desk_later(self: &Arc<Self>, id: String) {
        // Not on a runtime (a test calling in from outside one): it waits for `desk_dispatch`.
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let this = self.clone();
        rt.spawn(async move {
            if let Err(e) = this.desk_dispatch(&id).await {
                log(&format!("deciding on conversation {id}: {e:#}"));
            }
        });
    }

    /// Decides on conversation `id` while the desk has it (`routing`), its sender machine's other messages waiting: as
    /// it needs no model, else as the Lead says. Decided again, up to a few times, when it changed meanwhile.
    pub(super) async fn desk_dispatch(self: &Arc<Self>, id: &str) -> Result<()> {
        let Some(peer) = self.lock_inner().store.conversation(id)?.map(|c| c.peer_key) else { return Ok(()) };
        let lock = self.desk.peer(&peer);
        let _one = lock.lock().await;
        for _ in 0..DECIDE_TRIES {
            let ask = {
                let mut g = self.lock_inner();
                let Some(conv) = g.store.conversation(id)?.filter(|c| c.state == ConvState::Routing) else {
                    return Ok(());
                };
                let Some(msg) = self.desk_waiting(&g, id)?.pop() else { return Ok(()) };
                if let Some(step) = self.desk_plain(&g, &conv, &msg)? {
                    if self.desk_apply(&mut g, &conv, &msg, step, false)?.is_some() {
                        return Ok(());
                    }
                    continue;
                }
                self.lead_ask(&g, &conv, &msg)?
            };
            let verdict = {
                let _room = self.desk.lead.acquire().await?;
                self.lead_decide(&ask).await
            };
            let step = Self::desk_check(&ask, verdict);
            let mut g = self.lock_inner();
            let Some(conv) = g.store.conversation(id)? else { return Ok(()) };
            if conv.rev != ask.conversation.rev {
                continue;
            }
            let decided = json!({ "verdict": format!("{step:?}"), "message": ask.message.id });
            let kept = NewStep {
                conversation: id,
                kind: StepKind::Decision,
                message_id: Some(&ask.message.id),
                options: &[],
                decision: Some(&decided),
                at: util::now_ms(),
            };
            g.store.conversation_step(&kept)?;
            if self.desk_apply(&mut g, &conv, &ask.message, step, false)?.is_some() {
                return Ok(());
            }
        }
        // Exhausted retries due to concurrent conversation updates: fall back explicitly rather than leaving the
        // conversation stuck in `Routing`, and reschedule if even that races while still `Routing`.
        let reschedule = {
            let mut g = self.lock_inner();
            if let Some(conv) = g.store.conversation(id)?.filter(|c| c.state == ConvState::Routing)
                && let Some(msg) = self.desk_waiting(&g, id)?.pop()
            {
                let why = Why::new(
                    "lead_unavailable",
                    format!("the conversation kept changing while deciding (after {DECIDE_TRIES} tries)"),
                );
                if self.desk_apply(&mut g, &conv, &msg, Step::Unavailable { why }, false)?.is_some() {
                    false
                } else {
                    g.store.conversation(id)?.is_some_and(|c| c.state == ConvState::Routing)
                        && !self.desk_waiting(&g, id)?.is_empty()
                }
            } else {
                false
            }
        };
        if reschedule {
            self.desk_later(id.to_string());
        }
        Ok(())
    }

    /// Takes up, once sessions here had time to come back after a start, the conversations a daemon here left:
    /// decides on those it hadn't decided on, starts the receptions it was starting, sends what it hadn't sent; then
    /// expires, every so often, those whose sender never said which project they meant.
    pub(super) async fn desk_loop(self: Arc<Self>) {
        tokio::time::sleep(RESUME_AFTER).await;
        if let Err(e) = self.desk_resume() {
            log(&format!("taking up the desk's conversations: {e:#}"));
        }
        loop {
            if let Err(e) = self.desk_expire() {
                log(&format!("expiring the desk's questions: {e:#}"));
            }
            tokio::time::sleep(EXPIRY_EVERY).await;
        }
    }

    /// The desk's part after a restart, whether or not it takes new conversations now (`[lead] enabled`): those it
    /// took go on. Each message the desk was to place goes where its conversation is now: back to the desk, to the
    /// reception that took it (its start, its resume), or, the conversation over, where that left it. What the desk was
    /// to say and hadn't sent goes. What a start or resume queue holds (`started_key`) is that queue's.
    fn desk_resume(self: &Arc<Self>) -> Result<()> {
        use ConvState::*;
        let all = self
            .lock_inner()
            .store
            .conversations_in(&[Routing, Clarifying, Starting, Bound, Failed, Expired, Closed], None)?;
        for c in all {
            let mut g = self.lock_inner();
            for s in g.store.conversation_steps(&c.id)? {
                if let (StepKind::Clarify | StepKind::Notice, Some(said)) = (s.kind, &s.decision) {
                    self.desk_flush(&mut g, &c.id, said)?;
                }
            }
            match c.state {
                Routing => {
                    drop(g);
                    self.desk_later(c.id);
                }
                Starting if g.store.reception(&c.id)?.and_then(|r| r.session_key).is_none() => {
                    drop(g);
                    self.reception_resume(c);
                }
                Starting | Bound => {
                    for m in self.desk_waiting(&g, &c.id)? {
                        let route = self.reception_follow(&g, &c, &m);
                        self.desk_route(&mut g, &c, &m, route)?;
                    }
                }
                Failed | Expired | Closed => {
                    let why = c.why.as_ref().map_or_else(|| Why::new("lead_unavailable", "over"), kept_why);
                    let status = match c.state {
                        Failed => "rejected",
                        Expired => "expired",
                        _ => "ignored",
                    };
                    self.desk_settle(&g, &c.id, status, &why)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Expires the conversations whose sender didn't say which project they meant within `[lead] clarify_hours`, and
    /// tells them so. The person isn't told: there is nothing for them to do.
    pub(super) fn desk_expire(self: &Arc<Self>) -> Result<()> {
        let hours = self.cfg().lead.clarify_hours;
        let before = util::now_ms() - i64::from(hours) * 3_600_000;
        let mut g = self.lock_inner();
        for conv in g.store.conversations_in(&[ConvState::Clarifying], Some(before))? {
            let why = Why::new("lead_expired", format!("its sender didn't say which project within {hours} hours"))
                .with("hours", hours);
            let reply_to = self.desk_waiting(&g, &conv.id)?.pop().map_or(conv.id.clone(), |m| m.id);
            let body = format!(
                "这个问题等你确认是哪个项目已超过 {hours} 小时，已过期，不会被处理；需要的话请重新发起（不用回复这条消息）。"
            );
            let said =
                Said { kind: StepKind::Notice, what: "expired", body: &body, reply_to: &reply_to, desk: "expired" };
            let change = ConvChange { why: Some(&why), ..Default::default() };
            if self.lead_say(&mut g, &conv, ConvState::Expired, &change, &said, &[])? {
                self.desk_settle(&g, &conv.id, "expired", &why)?;
            }
        }
        Ok(())
    }

    /// What tells `conv`'s sender no project here takes it (`why`).
    fn declined_body(&self, conv: &Conversation, why: &Why) -> String {
        if why.code == "lead_rounds_out" {
            let to: Vec<String> = self
                .desk_candidates(&conv.peer_person)
                .into_iter()
                .map(|(c, _)| format!("{}/{}", self.person, c.name))
                .collect();
            return format!(
                "问了几次还是不确定你问的是哪个项目，这次先不处理。请直接发给具体项目：{}（不用回复这条消息）。",
                to.join("、")
            );
        }
        format!("这台电脑（{}）上没有能接待这个问题的项目，这条消息不会被处理（不用回复这条消息）。", self.machine)
    }

    /// The desk tag for what the session `sender` here sends to `to`: how deep a request to a machine's desk comes (none
    /// for one a person's session sends), and, from a reception to the one it answers, its conversation.
    pub(super) fn desk_tag(&self, g: &Inner, sender: &str, to: &str) -> Option<DeskTag> {
        let conv = self.reception_of_key(g, sender).and_then(|r| g.store.conversation(&r.conversation).ok().flatten());
        let tag = if is_desk(to) {
            let depth = match &conv {
                Some(c) => c.depth.saturating_add(1).min(MOST_DEPTH),
                None if self.is_started(g, sender) => 1,
                None => 0,
            };
            DeskTag { depth, ..Default::default() }
        } else {
            match &conv {
                Some(c) if to.split_once('/').map(|(p, _)| p) == Some(c.peer_person.as_str()) => {
                    DeskTag { depth: 0, conversation: Some(c.id.clone()), kind: Some("answer".into()) }
                }
                _ => DeskTag::default(),
            }
        };
        (tag != DeskTag::default()).then_some(tag)
    }

    /// Puts what the session `sender` here sent (`id`) in its conversation, when it is a reception.
    pub(super) fn desk_sent(&self, g: &Inner, id: &str, sender: &str) -> Result<()> {
        if let Some(r) = self.reception_of_key(g, sender) {
            g.store.attach_message(id, &r.conversation, util::now_ms())?;
        }
        Ok(())
    }

    /// The reception that the session `key` here is: started for a conversation, by the desk or its person, not one
    /// of theirs they handed it to.
    pub(super) fn reception_of_key(&self, g: &Inner, key: &str) -> Option<Reception> {
        g.store.reception_by_key(key).ok().flatten().filter(|r| r.kind != ReceptionKind::Assigned)
    }

    /// The project whose history the session `key` here may search: the one its conversation chose, when it is a
    /// reception (wherever it runs), else the registered project it works in.
    pub(super) fn history_scope(&self, key: &str) -> HistoryScope {
        let g = self.lock_inner();
        let receptions = |path: &str| -> Vec<String> {
            let all = g.store.receptions_in(path).unwrap_or_default();
            all.into_iter().filter(|r| r.kind != ReceptionKind::Assigned).filter_map(|r| r.native_id).collect()
        };
        if let Some(r) = self.reception_of_key(&g, key) {
            if r.project.name == crate::config::NO_PROJECT_NAME || self.is_no_project_path(&r.project.path) {
                return HistoryScope { project: None, reception: Some(r.conversation), receptions: Vec::new() };
            }
            let name = self.desk_project(&r.project).map_or(r.project.name.clone(), |p| p.name());
            let receptions = receptions(&r.project.path);
            let project = ScopedProject { name, path: r.project.path };
            return HistoryScope { project: Some(project), reception: Some(r.conversation), receptions };
        }
        let at = g
            .live
            .get(key)
            .map(|l| (l.reg.cwd.clone(), l.dirs.clone()))
            .or_else(|| g.store.session_by_key(key).ok().flatten().map(|r| (r.cwd, r.dirs)));
        let project = at.and_then(|(cwd, dirs)| self.cfg().project_of(&cwd, &dirs).cloned());
        let project = project.map(|p| ScopedProject { name: p.name(), path: real_path(&p.path) });
        let receptions = project.as_ref().map(|p| receptions(&p.path)).unwrap_or_default();
        HistoryScope { project, reception: None, receptions }
    }

    /// Whether message `id` came in from the machine conversation `conv` is with (by its key, as it came in).
    fn sent_by_peer_of(&self, g: &Inner, conv: &str, id: &str) -> bool {
        let Ok(Some(c)) = g.store.conversation(conv) else { return false };
        g.store.sender(id).ok().flatten().is_some_and(|s| !s.outgoing && s.key.as_deref() == Some(c.peer_key.as_str()))
    }

    /// What the session `key` here is when it is handed messages: the reception of a conversation (started for it,
    /// by the desk or its person, not one of theirs they handed it to), and working in that conversation's project if
    /// it is on here. One rule for what it is told and whether it may ask its user (`origin_to`, the `ask_user` guard).
    pub(super) fn reception_role(&self, g: &Inner, key: &str) -> Option<Reception> {
        let r = self.reception_of_key(g, key)?;
        if let Some(l) = g.live.get(key) {
            let here = self.project_for_cwd(&l.reg.cwd, &l.dirs).map(|p| real_path(&p.path));
            if here.as_deref() != Some(r.project.path.as_str()) {
                return None;
            }
        }
        Some(r)
    }

    /// Where message `m` came from (`origin`), for the session `key` it is handed to: when that session is the
    /// reception of `m`'s own conversation (`reception_role`), saying so.
    pub(super) fn origin_to(&self, g: &Inner, key: &str, m: &Message) -> crate::render::Origin {
        let origin = self.received_origin(g, self.reception_role(g, key).as_ref(), m);
        let actual = self.project_of_key(g, key);
        self.with_execution_mode(actual.as_ref(), origin)
    }

    /// `origin_to`, for the reception `role` (a session being started for it has no key of its own yet: its
    /// conversation's reception, as reserved, stands for it).
    pub(super) fn received_origin(&self, g: &Inner, role: Option<&Reception>, m: &Message) -> crate::render::Origin {
        let sender = self.origin(g, m);
        let Some(r) = role.filter(|r| r.kind != ReceptionKind::Assigned) else { return sender };
        let of_it = match g.store.conversation_of(&m.id).ok().flatten() {
            Some(conv) => conv == r.conversation,
            // In no conversation (yet): sent to the reception by its name, which only its conversation's sender's
            // machine is answered as (its answer, resumed, is rendered before the message is put in it).
            None => self.sent_by_peer_of(g, &r.conversation, &m.id),
        };
        if !of_it {
            return sender;
        }
        let project = self.desk_project_name_of(&r.project);
        let answering = self.cfg().lead.answers(&project);
        crate::render::Origin::Reception {
            sender: Box::new(sender),
            conversation: r.conversation.clone(),
            project,
            answering,
        }
    }
}

/// Where a reason the desk keeps a message for it says it is.
fn routing() -> Why {
    Why::new("lead_routing", "to this machine: which project it is about is being worked out")
}

/// A reason as a conversation kept it, as one to give again: its code if it is one, else that the desk couldn't say.
fn kept_why(w: &crate::store::KeptWhy) -> Why {
    let code = crate::store::LEAD_WHY_CODES.iter().chain(crate::store::WHY_CODES).find(|c| **c == w.code);
    let mut why = Why::new(code.copied().unwrap_or("lead_unavailable"), w.text.clone());
    for (k, v) in &w.args {
        if let Some(k) =
            ["project", "round", "max", "hours", "depth", "conversation", "reason"].iter().find(|n| *n == k)
        {
            why = why.with(k, v);
        }
    }
    why
}

/// The only project there is for it: chosen.
fn only(c: &ProjectChoice) -> Step {
    let why = if c.name == crate::config::NO_PROJECT_NAME {
        Why::new("lead_projectless", "no project is registered here; using a projectless session")
    } else {
        Why::new("lead_only_project", format!("{} is the only project that takes it", c.name)).with("project", &c.name)
    };
    Step::Project { path: c.path.clone(), why }
}

/// The folder `path` (`~` the home folder), as it really is, links followed; as written when it can't be read.
pub(super) fn real_path(path: &str) -> String {
    let expanded = crate::config::expand_home(path);
    std::fs::canonicalize(&expanded).map(|p| p.to_string_lossy().into_owned()).unwrap_or(expanded)
}

/// The id of what the desk says in conversation `conv` (`what`, the `n`th time), made of them alone: done again after
/// a restart, it is the same message, which is kept and sent once. A ULID, of the time `at`.
fn lead_id(conv: &str, what: &str, n: u32, at: i64) -> String {
    let h = blake3::hash(format!("{conv}/{what}/{n}").as_bytes());
    let mut random = [0u8; 16];
    random.copy_from_slice(&h.as_bytes()[..16]);
    ulid::Ulid::from_parts(at.max(0) as u64, u128::from_be_bytes(random) >> 48).to_string()
}

/// The desk's question: `text`, then the projects it offers, numbered, and how to answer.
fn clarify_body(text: &str, options: &[ProjectOption]) -> String {
    let mut out = format!("{}\n\n可选项目：\n", text.trim());
    for o in options {
        match o.line.trim() {
            "" => out.push_str(&format!("{}. {}\n", o.n, o.name)),
            line => out.push_str(&format!("{}. {}：{}\n", o.n, o.name, util::one_line(line, 200))),
        }
    }
    out.push_str("请回复这条消息，写编号或项目名。");
    out
}

/// The project of `offered` that the answer `body` names: by its number (`2`, `第二个`), or by its name, when it names
/// only one of them.
fn answer_option<'a>(body: &str, offered: &'a [ProjectOption]) -> Option<&'a ProjectOption> {
    let said = body.trim().trim_matches(|c: char| c.is_ascii_punctuation() || "。，！？、 ".contains(c));
    let number = said.parse::<u32>().ok().or_else(|| {
        said.strip_prefix('第').and_then(|r| r.trim_end_matches(['个', '项']).chars().try_fold(0, chinese_digit))
    });
    if let Some(n) = number {
        return offered.iter().find(|o| o.n == n);
    }
    let words = util::slug(said);
    let named: Vec<&ProjectOption> = offered
        .iter()
        .filter(|o| {
            let name = util::slug(&o.name);
            !name.is_empty() && (words == name || format!("-{words}-").contains(&format!("-{name}-")))
        })
        .collect();
    match named.as_slice() {
        [one] => Some(one),
        _ => None,
    }
}

/// `sum` (a number written in Chinese, so far) followed by `c`: 一 to 九, and 十 for numbers up to 99.
fn chinese_digit(sum: u32, c: char) -> Option<u32> {
    let d = "零一二三四五六七八九".chars().position(|x| x == c).map(|d| d as u32).or_else(|| c.to_digit(10));
    match (c, d) {
        ('十', _) => {
            if sum == 0 {
                Some(10)
            } else {
                sum.checked_mul(10)
            }
        }
        (_, Some(d)) if sum >= 10 && sum.is_multiple_of(10) => sum.checked_add(d),
        (_, Some(d)) => sum.checked_mul(10)?.checked_add(d),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
