//! Where a message to one of this machine's projects goes: a reply to the session that sent what it answers, while that
//! session is still in the project; else the project's only session online; else, with several, one picked for it
//! (`choose`) or the person's inbox; with none, the inbox. Busy sessions get it too, between their steps. Senders name a
//! project, never a session they can't see; this side picks, and only `route` decides.
//!
//! A message is kept before it is placed. One whose session is being picked waits as `routing` while `choose` runs in the
//! background, its sender told it was accepted; one a daemon here kept and hadn't placed when it stopped is placed once
//! the next one has started (`resume_routing`).

use super::{
    Daemon, Inner,
    choose::{Candidate, Choice, Choosing},
    log,
    projects::is_terminal,
    spawn::Launch,
};
use crate::{
    config::Project,
    proto::{Message, MessageRecord},
    store::{MessageRoute, Why},
    util,
};
use anyhow::Result;
use std::{sync::Arc, time::Duration};

/// How long after a start the messages left unplaced wait to be placed: sessions here register again in the meantime.
const RESUME_AFTER: Duration = Duration::from_secs(20);

/// The session here that sent a message, as it is now (`Daemon::sent_from`).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Asker {
    pub key: String,
    pub name: String,
    /// Running (on the network now); else remembered, away.
    pub live: bool,
}

/// Where `route` sends a message.
pub(super) enum Route {
    /// To this session: its key and address, why it, and the message it answers if that is why.
    Session { key: String, address: String, selection: &'static str, reason: Why, answers: Option<String> },
    /// To this session, which is away (remembered, not running), as what is sent to it by name goes (`to_offline`):
    /// its address, and why.
    Away { address: String, reason: Why },
    /// To the person's inbox, and why.
    Inbox { reason: Why },
    /// To one of these sessions (keys), which `choose` picks.
    Choose { candidates: Vec<String> },
    /// To the person's inbox, as `n` sessions could take it and none is picked (why, in `reason`).
    Unpicked { n: usize, reason: Why },
    /// To a session started for it (`spawn`): a new one, or one started before, resumed; why, in `reason`, and how
    /// that session was chosen (`selection`).
    Start { launch: Launch, reason: Why, selection: &'static str },
    /// A start in progress, or a started session waiting for a running slot to resume.
    Wait { reason: Why, selection: &'static str },
}

impl Route {
    pub(super) fn reply_inbox() -> Self {
        Self::Inbox {
            reason: Why::new(
                "reply_inbox",
                "the original session is no longer available; the reply waits in the inbox",
            ),
        }
    }

    /// What the person hears of one of their projects (on `machine`, if not the one they sent from) their group
    /// message skipped, as no one session there took it.
    pub(super) fn skipped(&self, project: &str, machine: Option<&str>) -> String {
        let why = match self {
            Route::Inbox { reason } => reason.text.clone(),
            Route::Choose { candidates } => format!("{} sessions of {project} are online", candidates.len()),
            // A group message isn't picked for anyway: why none would be is beside the point.
            Route::Unpicked { n, .. } => format!("{n} sessions of {project} are online"),
            Route::Session { reason, .. }
            | Route::Away { reason, .. }
            | Route::Start { reason, .. }
            | Route::Wait { reason, .. } => reason.text.clone(),
        };
        let on = machine.map(|m| format!(" on {m}")).unwrap_or_default();
        format!(
            "skipped: no one session of {project}{on} to take it ({why}); your group messages don't wait in your inbox"
        )
    }

    /// What the message's record says of it, for `project`.
    pub(super) fn record(&self, project: &str) -> MessageRoute {
        let (delivered, selection, reason) = match self {
            Route::Session { address, selection, reason, .. } => (Some(address.clone()), *selection, reason.clone()),
            Route::Away { address, reason, .. } => (Some(address.clone()), "reply", reason.clone()),
            Route::Inbox { reason } | Route::Unpicked { reason, .. } => (None, "inbox", reason.clone()),
            Route::Choose { candidates } => {
                let n = candidates.len();
                (None, "choosing", Why::new("choosing", format!("{n} sessions could take it")).with("n", n))
            }
            // Which session, once it has started (`spawn`).
            Route::Start { reason, selection, .. } | Route::Wait { reason, selection, .. } => {
                (None, *selection, reason.clone())
            }
        };
        MessageRoute {
            recipient_project: Some(project.to_string()),
            delivered_session: delivered,
            selection: Some(selection.into()),
            reason: Some(reason),
        }
    }
}

impl Daemon {
    /// The registered project called `name` here, if there is one.
    pub(super) fn project_named(&self, name: &str) -> Option<Project> {
        let cfg = self.cfg();
        let odd = cfg.odd_projects();
        cfg.projects.iter().find(|p| p.name() == name && !odd.contains(p)).cloned()
    }

    /// A registered project by `name`, or this machine's built-in projectless workspace when `name` is `NO_PROJECT_NAME`.
    /// Never used for external teammate addressing (`alice/<name>`).
    pub(super) fn resolve_project(&self, name: &str) -> Option<Project> {
        self.project_named(name)
            .or_else(|| (!self.headless && name == crate::config::NO_PROJECT_NAME).then(|| self.no_project()))
    }

    /// The names of the registered projects here, for a sender who named none of them.
    pub(super) fn project_names(&self) -> Vec<String> {
        let cfg = self.cfg();
        let odd = cfg.odd_projects();
        cfg.projects.iter().filter(|p| !odd.contains(p)).map(Project::name).collect()
    }

    /// The live sessions in the project called `project`: their keys and names.
    pub(super) fn sessions_in(&self, g: &Inner, project: &str) -> Vec<(String, String)> {
        let cfg = self.cfg();
        let mut here: Vec<(String, String)> = g
            .live
            .iter()
            .filter(|(k, l)| {
                !is_terminal(k) && cfg.project_of(&l.reg.cwd, &l.dirs).is_some_and(|p| p.name() == project)
            })
            .map(|(k, l)| (k.clone(), l.name.clone()))
            .collect();
        here.sort();
        here
    }

    /// The project the session called `name` here is in, live or remembered.
    pub(super) fn project_of_session(&self, g: &Inner, name: &str) -> Option<Project> {
        let (cwd, dirs) = match g.live.values().find(|l| l.name == name) {
            Some(l) => (l.reg.cwd.clone(), l.dirs.clone()),
            None => {
                let r = g.store.session_by_name(name).ok()??;
                (r.cwd, r.dirs)
            }
        };
        self.project_for_cwd(&cwd, &dirs)
    }

    /// What a message explicitly answers here, and the session that sent it as it is now (`sent_from`).
    pub(super) fn answers(&self, g: &Inner, msg: &Message, machine: Option<&str>) -> Result<Option<(String, Asker)>> {
        self.answered(g, &msg.from, msg.from_project.as_deref(), machine, msg.reply_to.as_deref())
    }

    /// What `from` (of the project `from_project`, on `machine`) explicitly answers here. No id means no reply.
    pub(super) fn answered(
        &self,
        g: &Inner,
        from: &str,
        from_project: Option<&str>,
        machine: Option<&str>,
        id: Option<&str>,
    ) -> Result<Option<(String, Asker)>> {
        Ok(self
            .answer_to(g, from, from_project, machine, id)?
            .and_then(|(id, sender)| Some((id.clone(), self.sent_from(g, &id, &sender)?))))
    }

    /// What `from` explicitly answers, before checking whether its sender's session is still on the network.
    pub(super) fn answer_to(
        &self,
        g: &Inner,
        from: &str,
        from_project: Option<&str>,
        machine: Option<&str>,
        id: Option<&str>,
    ) -> Result<Option<(String, String)>> {
        let Some(id) = id else { return Ok(None) };
        let person = from.split_once('/').map_or(from, |(p, _)| p);
        let mut to = vec![from.to_string()];
        to.extend(from_project.map(|p| format!("{person}/{p}")));
        let team = g.team.as_ref().map(|t| t.id.clone());
        let mut found = g.store.sent_to(team.as_deref(), &to, machine, id)?;
        // What it says it answers went to that machine's desk (`desk`), which a session of its own took there.
        if found.is_none() {
            let desk = [format!("{person}/{}", super::desk::LEAD)];
            found = g.store.sent_to(team.as_deref(), &desk, machine, id)?;
        }
        Ok(found)
    }

    /// Whether the address `to` names the session `a` here: by its name, or one it had (`Store::renamed_from`).
    pub(super) fn names(&self, g: &Inner, a: &Asker, to: &str) -> bool {
        self.local_name(to)
            .is_some_and(|n| n == a.name || g.store.renamed_from(n).ok().flatten().as_deref() == Some(&a.key))
    }

    /// The name in `to` when it is an address of this machine's person (`name`, `person/name`, with or without this
    /// machine): no group.
    pub(super) fn local_name<'a>(&self, to: &'a str) -> Option<&'a str> {
        let (person, rest) = match to.split_once('/') {
            Some((p, rest)) => (Some(p), rest),
            None => (None, to),
        };
        let (person, machine) = match person.map(|p| p.split_once('@').map_or((p, None), |(p, m)| (p, Some(m)))) {
            Some((p, m)) => (Some(p), m),
            None => (None, None),
        };
        let (name, at) = rest.rsplit_once('@').map_or((rest, None), |(n, m)| (n, Some(m)));
        let ours = person.is_none_or(|p| p == self.person)
            && machine.or(at).is_none_or(|m| m == self.machine)
            && !name.is_empty()
            && name != "*"
            && !name.starts_with("repo:");
        ours.then_some(name)
    }

    /// The session here that sent the message `id` (`sender`, its address then), as it is now: by the session it was
    /// sent from (`Store::sent_from_session`), else by that name, whatever that session goes by now (`renamed`);
    /// running, or remembered (away). None for one this machine has forgotten or keeps off the network, and for the
    /// person's terminal (what answers it is theirs).
    pub(super) fn sent_from(&self, g: &Inner, id: &str, sender: &str) -> Option<Asker> {
        let remembered = |key: &str| g.store.session_by_key(key).ok().flatten().filter(|r| !self.kept_off(g, r));
        let asker = match g.store.sender_session_key(id).ok().flatten() {
            // Known by the session it was sent from: that one, or none (forgotten: another may go by its name since).
            Some(key) => match g.live.get(&key) {
                Some(l) => Asker { name: l.name.clone(), live: true, key },
                None => remembered(&key).map(|r| Asker { name: r.name, live: false, key })?,
            },
            // Sent before sessions were kept with what they sent: by its name.
            None => {
                let name = sender.strip_prefix(&format!("{}/", self.person))?;
                let name = self.renamed(g, name).unwrap_or_else(|| name.to_string());
                match g.live.iter().find(|(_, l)| l.name == name) {
                    Some((key, l)) => Asker { key: key.clone(), name: l.name.clone(), live: true },
                    None => {
                        let r = g.store.session_by_name(&name).ok().flatten().filter(|r| !self.kept_off(g, r))?;
                        Asker { key: r.key, name: r.name, live: false }
                    }
                }
            }
        };
        (!is_terminal(&asker.key)).then_some(asker)
    }

    /// What `msg` follows here, from its sender's side of the exchange: what it answers, what that answers, and so on,
    /// nearest first. It stops at the first message of someone else's exchange: reply ids are the sender's to say, and a
    /// loop of others' messages would otherwise be walked for ever. At most `CHAIN` steps, each message once.
    pub(super) fn before(&self, g: &Inner, msg: &Message) -> Result<Vec<MessageRecord>> {
        let person = msg.from.split_once('/').map_or(msg.from.as_str(), |(p, _)| p);
        let mut chain: Vec<MessageRecord> = Vec::new();
        let mut next = msg.reply_to.clone();
        while let Some(id) = next.take() {
            if chain.len() >= super::spawn::CHAIN || chain.iter().any(|r| r.message.id == id) {
                break;
            }
            let Some(r) = g.store.record_by_id(&id)? else { break };
            if r.sender.person != person && r.recipient.person != person {
                break;
            }
            next = r.message.reply_to.clone();
            chain.push(r);
        }
        Ok(chain)
    }

    /// Whether `msg` follows the message `id` in its sender's exchange.
    pub(super) fn follows(&self, g: &Inner, msg: &Message, id: &str) -> Result<bool> {
        Ok(self.before(g, msg)?.iter().any(|r| r.message.id == id))
    }

    /// The session the person gave a message of this exchange to, from the inbox (or that took more of it so since):
    /// their choice for the rest of it. The nearest such message says.
    fn assigned(chain: &[MessageRecord]) -> Option<&str> {
        chain
            .iter()
            .find(|r| matches!(r.route_reason_code.as_deref(), Some("manual" | "assigned_thread")))
            .and_then(|r| r.delivered_session.as_deref())
    }

    /// A message of this exchange from its sender, waiting in the person's inbox: its id. A teammate's, or (as the
    /// inbox has them) one a session here sent a project here.
    fn waiting_in_inbox(&self, chain: &[MessageRecord], person: &str) -> Option<String> {
        let here = |r: &MessageRecord| {
            r.direction == crate::proto::Direction::Incoming
                || (r.sender.machine.as_deref() == Some(self.machine.as_str())
                    && r.sender.machine == r.recipient.machine)
        };
        chain
            .iter()
            .find(|r| r.status == "inbox" && r.delivered_session.is_none() && here(r) && r.sender.person == person)
            .map(|r| r.message.id.clone())
    }

    /// Whether `project` takes `msg`: from anyone in the team, or the people it names; from its person's own machines;
    /// and, from anyone, an answer to what one of its sessions sent them.
    pub(super) fn may_send(&self, g: &Inner, project: &Project, msg: &Message, machine: Option<&str>) -> Result<bool> {
        let person = msg.from.split_once('/').map_or(msg.from.as_str(), |(p, _)| p);
        if project.senders.as_ref().is_none_or(|s| s.iter().any(|p| p == person)) || person == self.person {
            return Ok(true);
        }
        Ok(self
            .answers(g, msg, machine)?
            .is_some_and(|(_, a)| self.project_of_session(g, &a.name).is_some_and(|p| p.name() == project.name())))
    }

    /// Where `msg`, to the project called `project`, goes. `machine` is the sender's machine (this one for a session
    /// here, as its messages are kept); `sender` is a session here that sent it, which it never goes back to, no more
    /// than to one that didn't take it up before (`not_taken`).
    pub(super) fn route(
        &self,
        g: &Inner,
        project: &str,
        msg: &Message,
        machine: Option<&str>,
        sender: Option<&str>,
    ) -> Result<Route> {
        let mut here = self.sessions_in(g, project);
        let online = here.len();
        let taken_back = g.not_taken.get(&msg.id);
        here.retain(|(k, _)| Some(k.as_str()) != sender && !taken_back.is_some_and(|n| n.keys.contains(k)));
        // An explicit answer to what a session sent the sender (named by its session, or its project): back
        // to that session, whatever it goes by now. Away, it goes as what is sent to it by name does (`to_offline`;
        // one started for a message is resumed for it, below): no other session of the project is picked for it.
        if let Some((id, asker)) = self.answers(g, msg, machine)? {
            let address = self.addr(&asker.name);
            // An explicit reply follows its asking session even if it moved to another project.
            // Never the sender, nor one that didn't take it up before.
            let refused = Some(asker.key.as_str()) == sender || taken_back.is_some_and(|n| n.keys.contains(&asker.key));
            if asker.live && !refused {
                let reason = Why::new("reply", format!("a reply to {id}, which this session sent")).with("id", &id);
                let key = asker.key;
                return Ok(Route::Session { key, address, selection: "reply", reason, answers: Some(id) });
            }
            if !asker.live && self.started(g, &asker.key).is_none() {
                let reason = Why::new(
                    "reply_waiting",
                    format!("a reply to {id}, which {address} sent; it gets it when it is back"),
                )
                .with("id", &id)
                .with("session", &address);
                return Ok(Route::Away { address, reason });
            }
        }
        let chain = if msg.reply_to.is_some() { self.before(g, msg)? } else { Vec::new() };
        // More in an exchange the person handed a session from the inbox: to that session while it is online, whichever
        // project it is in. Their choice holds for the rest of it, rather than whichever session would take a new one.
        if let Some(to) = Self::assigned(&chain)
            && let Some((key, l)) = g.live.iter().find(|(k, l)| {
                self.addr(&l.name) == to
                    && l.reg.tier != crate::proto::Tier::None
                    && Some(k.as_str()) != sender
                    && !taken_back.is_some_and(|n| n.keys.contains(*k))
            })
        {
            let address = self.addr(&l.name);
            let reason = Why::new("assigned_thread", format!("more in the exchange the person gave {address}"))
                .with("session", &address);
            return Ok(Route::Session { key: key.clone(), address, selection: "thread", reason, answers: None });
        }
        // More in an exchange a session was started for: to that session, or (it has ended) it again, resumed.
        // Only in this project: the session's folder is its project's.
        if let Some(s) = self.followed(g, msg)?.filter(|s| s.project == project && Some(s.key.as_str()) != sender) {
            if g.starting.contains_key(&s.key) {
                return Ok(self.resumed(g, msg, &s));
            }
            if let Some((key, name)) = here.iter().find(|(k, _)| *k == s.key) {
                let reason =
                    Why::new("thread", format!("more in the exchange {name} was started for")).with("session", name);
                let address = self.addr(name);
                return Ok(Route::Session { key: key.clone(), address, selection: "thread", reason, answers: None });
            }
            if !g.live.contains_key(&s.key) {
                return Ok(self.resumed(g, msg, &s));
            }
        }
        // More in an exchange whose earlier message waits in the person's inbox: beside it, for them to hand on together.
        // A session given only this one (one started for it, say) wouldn't know how the exchange began.
        let person = msg.from.split_once('/').map_or(msg.from.as_str(), |(p, _)| p);
        if let Some(id) = self.waiting_in_inbox(&chain, person) {
            let reason = Why::new("inbox_thread", format!("more in the exchange of {id}, which waits in the inbox"))
                .with("id", &id)
                .with("project", project);
            return Ok(Route::Inbox { reason });
        }
        Ok(match here.as_slice() {
            [(key, name)] => Route::Session {
                key: key.clone(),
                address: self.addr(name),
                selection: "only_session",
                reason: Why::new("only_session", "the only session of the project online"),
                answers: None,
            },
            [] if online > 0 => Route::Inbox {
                reason: Why::new("no_other_session", format!("no other session of {project} is online"))
                    .with("project", project),
            },
            [] => self.or_start(
                g,
                project,
                msg,
                Why::new("no_session", format!("no session of {project} is online")).with("project", project),
            ),
            many if self.chooses(project) => {
                Route::Choose { candidates: many.iter().map(|(k, _)| k.clone()).collect() }
            }
            many => Route::Unpicked { n: many.len(), reason: self.unchosen(project, many.len()) },
        })
    }

    /// Does what `route` said with `msg`, kept already and to the project called `project`: hands it to that session
    /// (`hand`), leaves it in the person's inbox, or has a session picked for it in the background.
    /// Returns the state and a note for its sender.
    pub(super) fn place(
        self: &Arc<Self>,
        g: &mut Inner,
        msg: &Message,
        project: &str,
        route: Route,
    ) -> Result<(String, String)> {
        self.ensure_active()?;
        g.store.route_message(&msg.id, &route.record(project))?;
        Ok(match route {
            Route::Session { key, address, .. } => self.hand(g, &key, &Message { to: address, ..msg.clone() }),
            Route::Away { address, .. } => {
                let name = address.split_once('/').map_or(address.as_str(), |(_, n)| n);
                let away = self.kept_named(g, name)?;
                self.to_offline(g, &Message { to: address.clone(), ..msg.clone() }, away.as_ref())?
            }
            Route::Inbox { reason } | Route::Unpicked { reason, .. } => {
                self.to_inbox(g, msg, Some(project), &reason)?
            }
            Route::Choose { candidates } => {
                let n = candidates.len();
                g.store.status(&msg.id, "routing", util::now_ms(), &picking(project, n))?;
                self.dispatch_later(msg.id.clone());
                let note = format!(
                    "accepted by {}: one of {project}'s {n} sessions is being picked for it (else it waits in {}'s inbox)",
                    self.machine, self.person
                );
                ("received".into(), note)
            }
            Route::Start { launch, reason, selection } => {
                g.store.status(&msg.id, "routing", util::now_ms(), &reason)?;
                let note = format!("accepted by {}: {}", self.machine, reason.text);
                self.start_later(g, msg.clone(), project.to_string(), launch, reason, selection);
                ("received".into(), note)
            }
            Route::Wait { reason, .. } => {
                g.store.status(&msg.id, "routing", util::now_ms(), &reason)?;
                g.store.set_expect(std::slice::from_ref(&msg.id), "next_activity")?;
                ("queued".into(), format!("accepted by {}: {}", self.machine, reason.text))
            }
        })
    }

    /// Leaves `msg` in the person's inbox, for them to hand out in the message window; tells them on screen (at most once
    /// in a while: a busy inbox doesn't flood it). Returns the state and a note for its sender.
    pub(super) fn to_inbox(
        &self,
        g: &Inner,
        msg: &Message,
        project: Option<&str>,
        reason: &Why,
    ) -> Result<(String, String)> {
        self.ensure_active()?;
        g.store.status(&msg.id, "inbox", util::now_ms(), reason)?;
        g.store.set_expect(std::slice::from_ref(&msg.id), "person")?;
        self.tell_inbox(g, msg, project);
        Ok(("inbox".into(), format!("in {}'s inbox: {}", self.person, reason.text)))
    }

    /// Tells the person on screen of `msg`, now in their inbox for `project` (none: for them, or for no project known),
    /// at most once in a while.
    pub(super) fn tell_inbox(&self, g: &Inner, msg: &Message, project: Option<&str>) {
        // One its sender asked to pop up does so anyway.
        if !msg.notify {
            let person = msg.from.split('/').next().unwrap_or_default();
            let lang = self.lang();
            let title = match project {
                Some(project) => lang.pick(
                    format!("{person} 的消息待分配 · {project} 项目"),
                    format!("Message from {person} needs a session · {project}"),
                ),
                None => lang.pick(format!("{person} 的消息待你分配"), format!("Message from {person} in inbox")),
            };
            let _ = self.remind(g, &msg.id, "inbox", &title, &super::notify::excerpt(&msg.body));
        }
    }

    /// Whether `msg`, kept here for a session of `project` (as the project is now), may wake that session if it is idle:
    /// the one rule for every way a message reaches a session (`hand`, `waking`). Not if its sender sent it as an FYI;
    /// always if the person sent it (from any of their sessions, terminals or machines), or handed it to that session
    /// themselves (from the inbox: its record's selection is `manual`); a teammate's, only if the project lets them wake
    /// its sessions (`wake`), which spends the person's tokens. Otherwise it reaches the session at its next pause,
    /// starting no turn. The record keeps the sender's flag as it came: this is asked each time, never stored.
    pub(super) fn effective_wake(&self, g: &Inner, msg: &Message, project: Option<&Project>) -> bool {
        if !msg.wake {
            return false;
        }
        let person = msg.from.split_once('/').map_or(msg.from.as_str(), |(p, _)| p);
        person == self.person
            || project.is_none_or(|p| p.wake)
            || g.store.selection(&msg.id).ok().flatten().as_deref() == Some("manual")
    }

    /// The project the session `key` here is in, as it is now.
    pub(super) fn project_of_key(&self, g: &Inner, key: &str) -> Option<Project> {
        g.live.get(key).and_then(|l| self.project_for_cwd(&l.reg.cwd, &l.dirs))
    }

    /// Of `msgs`, waiting in the mailbox of the session `key`, those that may wake it now (`effective_wake`): whatever
    /// wakes a session from its mailbox (it coming back, a hook mid-turn, an idle poll, a push again) asks this.
    pub(super) fn waking(&self, g: &Inner, key: &str, msgs: Vec<Message>) -> Vec<Message> {
        let project = self.project_of_key(g, key);
        msgs.into_iter().filter(|m| self.effective_wake(g, m, project.as_ref())).collect()
    }

    /// Hands `msg`, kept already, to the session `key` (or its mailbox, for when it asks), waking it only as
    /// `effective_wake` says: every message for a session here goes this way. Returns the state and a note for its
    /// sender.
    pub(super) fn hand(self: &Arc<Self>, g: &mut Inner, key: &str, msg: &Message) -> (String, String) {
        if let Err(e) = self.ensure_active() {
            return ("retry".into(), e.to_string());
        }
        let project = self.project_of_key(g, key);
        self.note_started(g, &msg.id, key);
        let wake = self.effective_wake(g, msg, project.as_ref());
        self.deliver(g, key, vec![msg.clone()], wake)
    }

    /// Pushes to the session `key` again what waits in its mailbox and may wake it (`waking`): after a push that didn't
    /// take, or a wait for messages it gave up on.
    pub(super) fn push_again(self: &Arc<Self>, g: &mut Inner, key: &str) -> Result<()> {
        self.ensure_active()?;
        let Some(address) = g.live.get(key).map(|l| self.addr(&l.name)) else { return Ok(()) };
        let waiting = g.pending(&address)?;
        let waiting = self.waking(g, key, waiting);
        if !waiting.is_empty() {
            self.deliver(g, key, waiting, true);
        }
        Ok(())
    }

    /// Whether the message kept as `r` is this machine's to place now: to its person here, in the team it is in. One
    /// from a team it has left stays as it is, in the history.
    pub(super) fn ours(&self, g: &Inner, r: &MessageRecord) -> bool {
        r.sender.team == g.team.as_ref().map(|t| t.id.clone())
            && r.recipient.person == self.person
            && r.recipient.machine.as_deref().is_none_or(|m| m == self.machine)
    }

    /// The message kept as `r`, as it is to be placed now: itself, its project (still registered here) and where
    /// `route` sends it. None once it is placed, or never was a project's.
    fn reroute(&self, g: &Inner, r: MessageRecord) -> Result<Option<(Message, String, Route)>> {
        let Some(name) = r.recipient.project.clone().filter(|_| r.delivered_session.is_none()) else { return Ok(None) };
        if let Some(route) = self.reply_inbox_route(g, &r)? {
            return Ok(Some((r.message, name, route)));
        }
        if let Some(key) = r.route_reason_args.get("started_key")
            && let Some(route) = self.waiting_route(g, &r.message, key, r.selection.as_deref())
        {
            return Ok(Some((r.message, name, route)));
        }
        // A conversation with the desk's, queued for no session: the desk and its reception place it (`desk_resume`),
        // never a session of the project.
        if g.store.conversation_of(&r.message.id)?.is_some() {
            return Ok(None);
        }
        let msg = Message { from_project: r.sender.project.clone(), ..r.message };
        // From a session here: never back to it.
        let sender = (r.sender.machine.as_deref() == Some(self.machine.as_str()))
            .then(|| g.live.iter().find(|(_, l)| self.addr(&l.name) == msg.from).map(|(k, _)| k.clone()))
            .flatten();
        let project = self.project_named(&name);
        let route = match &project {
            Some(_) => self.route(g, &name, &msg, r.sender.machine.as_deref(), sender.as_deref())?,
            None => Route::Inbox {
                reason: Why::new("project_gone", format!("{name} isn't registered here any more"))
                    .with("project", &name),
            },
        };
        Ok(Some((msg, name, route)))
    }

    /// Places the message kept as `id` (`routing`) in the background: a session may be picked for it (`choose`), which
    /// can take seconds. If the person handled it meanwhile, nothing is done.
    pub(super) fn dispatch_later(self: &Arc<Self>, id: String) {
        let this = self.clone();
        tokio::spawn(async move {
            if let Err(e) = this.dispatch(&id).await {
                log(&format!("placing {id}: {e:#}"));
            }
        });
    }

    /// Places the message to a project kept as `id`, while it waits to be (`routing`, or `received` with no session):
    /// where `route` sends it now, a picked session included.
    pub(super) async fn dispatch(self: &Arc<Self>, id: &str) -> Result<()> {
        let choosing = {
            let mut g = self.lock_inner();
            self.ensure_active()?;
            let Some(r) = g.store.record_by_id(id)? else { return Ok(()) };
            if !matches!(r.status.as_str(), "routing" | "received") || !self.ours(&g, &r) {
                return Ok(());
            }
            let routing = r.status == "routing";
            let Some((msg, project, route)) = self.reroute(&g, r)? else { return Ok(()) };
            match route {
                Route::Choose { candidates } => {
                    // Taken just before the daemon stopped: picked for now, as on arrival.
                    if !routing {
                        let route = Route::Choose { candidates: candidates.clone() };
                        g.store.route_message(id, &route.record(&project))?;
                        g.store.status(id, "routing", util::now_ms(), &picking(&project, candidates.len()))?;
                    }
                    let thread = g.store.thread(id)?;
                    let candidates = candidates.iter().filter_map(|k| self.candidate(&g, k)).collect();
                    Some(Choosing { message: msg, project, thread, candidates })
                }
                route => {
                    self.placed_late(&mut g, &msg, &project, route)?;
                    None
                }
            }
        };
        if let Some(c) = choosing {
            let choice = self.choose(&c).await;
            let mut g = self.lock_inner();
            self.ensure_active()?;
            // Handled meanwhile (from the inbox, say), or no longer this machine's (it left the team): left as it is.
            let Some(r) = g.store.record_by_id(id)? else { return Ok(()) };
            if r.status != "routing" || !self.ours(&g, &r) {
                return Ok(());
            }
            let here = self.sessions_in(&g, &c.project);
            let route = match choice {
                Choice::Session { key, reason } => {
                    match here.iter().find(|(k, _)| *k == key && c.candidates.iter().any(|c| c.key == key)) {
                        Some((key, name)) => Route::Session {
                            key: key.clone(),
                            address: self.addr(name),
                            selection: "model",
                            reason,
                            answers: None,
                        },
                        None => Route::Inbox {
                            reason: Why::new(
                                "picked_gone",
                                format!("the session picked for it isn't in {} now", c.project),
                            )
                            .with("project", &c.project),
                        },
                    }
                }
                // None of them fits: one of its own. Unsure of them, or unable to tell, it waits for the person: one
                // of those may be the one, and another started would do its work again.
                Choice::Unsure { reason } if reason.code == "model_none_fits" => {
                    self.or_start(&g, &c.project, &c.message, reason)
                }
                Choice::Unsure { reason } => Route::Inbox { reason },
            };
            self.placed_late(&mut g, &c.message, &c.project, route)?;
        }
        self.arrived.notify_waiters();
        Ok(())
    }

    /// `place`, for a message that waited to be: one for a session is received for it from now on.
    pub(super) fn placed_late(
        self: &Arc<Self>,
        g: &mut Inner,
        msg: &Message,
        project: &str,
        route: Route,
    ) -> Result<()> {
        self.ensure_active()?;
        // A session's to take (or, away, to get when it is back): out of `routing`, or it would never be handed over.
        if let Route::Session { address, reason, .. } | Route::Away { address, reason } = &route {
            let why =
                Why { text: format!("for {address}: {}", reason.text), ..reason.clone() }.with("session", address);
            g.store.status(&msg.id, "received", util::now_ms(), &why)?;
        }
        let (state, note) = self.place(g, msg, project, route)?;
        if cfg!(target_os = "macos") && state == "inbox" && msg.notify {
            let _ = self.notify(msg, g);
        }
        self.placed_anew(g, &msg.id, &note);
        Ok(())
    }

    /// The session `key` here, as `choose` sees it.
    fn candidate(&self, g: &Inner, key: &str) -> Option<Candidate> {
        let l = g.live.get(key)?;
        let busy = l.status.as_ref().is_some_and(|(s, _)| s == "busy");
        Some(Candidate {
            key: key.to_string(),
            address: self.addr(&l.name),
            agent: l.reg.agent.clone(),
            cwd: l.reg.cwd.clone(),
            branch: l.git.branch.clone(),
            doing: l.doing.clone(),
            busy,
            active_at: l.status.as_ref().map(|(_, at)| *at).or(l.last_hook),
            conn: l.conn.is_some(),
            pid: l.reg.pid,
            session: l.reg.agent_session_id.clone(),
            transcript: l.transcript.clone(),
        })
    }

    /// Places `left`, what a daemon here kept and hadn't placed when it stopped (taken as this one starts: what comes
    /// after is placed as it comes), once the sessions here had time to come back.
    pub(super) async fn resume_routing(self: Arc<Self>, left: Vec<String>) {
        tokio::time::sleep(RESUME_AFTER).await;
        self.resume(left).await;
    }

    /// Places these messages, one after the other.
    async fn resume(self: &Arc<Self>, ids: Vec<String>) {
        for id in ids {
            if let Err(e) = self.dispatch(&id).await {
                log(&format!("placing {id}: {e:#}"));
            }
        }
    }
}

/// A message to `project` waiting while one of its `n` sessions online is picked for it.
fn picking(project: &str, n: usize) -> Why {
    Why::new("picking", format!("{n} sessions of {project} could take it: picking one")).with("n", n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{placed, record};
    use crate::{config::Config, git::GitInfo, hosts::agent, network::team::TeamState, proto::*, store::RecordContext};
    use iroh::SecretKey;
    use std::{collections::HashSet, sync::Arc};
    use ulid::Ulid;

    #[tokio::test(start_paused = true)]
    async fn retired_node_does_not_resume_routing_after_its_startup_delay() {
        let d = Arc::new(super::super::test_daemon(Config { headless: true, ..Default::default() }));
        let mut message = Message::plain("bob/web", d.addr("all"), "left for the next instance");
        {
            let g = d.lock_inner();
            let context = RecordContext {
                recipient_project: Some("all".into()),
                ..d.message_context(
                    &g,
                    &message,
                    Direction::Incoming,
                    Some("xps".into()),
                    Some(d.machine.clone()),
                    message.to.clone(),
                )
            };
            g.store.record(&mut message, false, true, &context).unwrap();
        }
        let before = serde_json::to_value(record(&d, &message.id)).unwrap();
        let resumed = tokio::spawn(d.clone().resume_routing(vec![message.id.clone()]));
        tokio::task::yield_now().await;
        d.retire();
        tokio::time::sleep(RESUME_AFTER + Duration::from_secs(1)).await;
        resumed.await.unwrap();
        assert_eq!(
            serde_json::to_value(record(&d, &message.id)).unwrap(),
            before,
            "the old startup task must leave routing and its timeline to the replacement instance"
        );
    }
    fn project(path: &str, description: Option<&str>) -> Project {
        Project { description: description.map(Into::into), ..Project::at(path) }
    }

    fn reg(key: &str, cwd: &str) -> SessionReg {
        SessionReg { agent: "codex".into(), ..SessionReg::at(key, cwd) }
    }

    /// A daemon with the projects api (/work/api) and web (/work/web, described), in a team with bob (on xps).
    fn daemon() -> (Arc<Daemon>, SecretKey) {
        daemon_with(vec![project("/work/api", None), project("/work/web", Some("the web app"))])
    }

    /// A daemon with these projects, in a team with bob (on xps).
    fn daemon_with(projects: Vec<Project>) -> (Arc<Daemon>, SecretKey) {
        let d = Arc::new(super::super::test_daemon(Config { projects, ..Config::default() }));
        let bob = crate::daemon::test_team(&d);
        (d, bob)
    }

    fn from_bob(d: &Daemon, to: &str) -> Message {
        Message {
            from_agent: Some("codex".into()),
            from_project: Some("site".into()),
            ..Message::plain("bob/web-codex", format!("{}/{to}", d.person), "about the token format")
        }
    }

    struct LateReply {
        dir: std::path::PathBuf,
        daemon: Arc<Daemon>,
        bob: SecretKey,
        message: Message,
    }

    impl LateReply {
        fn git(&self, args: &[&str]) {
            let output =
                std::process::Command::new("git").arg("-C").arg(self.dir.join("api")).args(args).output().unwrap();
            assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        }

        fn remove_worktree(&self) {
            self.git(&["worktree", "remove", "--force", self.dir.join("linked").to_str().unwrap()]);
            assert!(!self.dir.join("linked").exists());
        }

        fn assert_inbox(&self) {
            let r = record(&self.daemon, &self.message.id);
            let parent = record(&self.daemon, self.message.reply_to.as_deref().unwrap());
            assert_eq!(r.status, "inbox");
            assert_eq!(r.root_id, parent.root_id);
            assert_eq!(r.requested_recipient, self.message.to);
            assert_eq!(r.message.reply_to, self.message.reply_to);
            assert_eq!(r.recipient.project.as_deref(), Some("api"));
            assert_eq!(r.delivered_session, None);
            assert_eq!(r.expect.as_deref(), Some("person"));
            assert_eq!(r.route_reason_code.as_deref(), Some("reply_inbox"));
            let g = self.daemon.lock_inner();
            assert_eq!(g.store.inbox_agent(&self.message.id).unwrap().as_deref(), Some("codex"));
            assert_eq!(g.live.keys().map(String::as_str).collect::<Vec<_>>(), ["codex:other"]);
            assert!(!g.store.unread(&self.message.to).unwrap().iter().any(|m| m.id == self.message.id));
            let team = &g.team.as_ref().unwrap().id;
            let progress = g.store.progress_of(team, "bob", "xps", &self.bob.public().to_string(), 0, 10).unwrap();
            let step = progress.iter().find(|s| s.id == self.message.id).unwrap();
            assert_eq!((step.stage.as_str(), step.why.as_deref()), ("inbox", Some("reply_inbox")));
        }
    }

    impl Drop for LateReply {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    async fn late_reply() -> LateReply {
        let dir = std::env::temp_dir().join(format!("reason-network-late-reply-{}", Ulid::generate()));
        std::fs::create_dir_all(dir.join("api")).unwrap();
        let (daemon, bob) = daemon_with(vec![project(dir.join("api").to_str().unwrap(), None)]);
        let mut fixture = LateReply { dir, daemon, bob, message: Message::plain("", "", "") };
        fixture.git(&["init", "-q"]);
        fixture.git(&[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ]);
        fixture.git(&["worktree", "add", "-q", "--detach", fixture.dir.join("linked").to_str().unwrap()]);
        let d = &fixture.daemon;
        let session = d
            .register(Some(1), reg("codex:gone", fixture.dir.join("linked").to_str().unwrap()), GitInfo::default())
            .unwrap();
        // An incoming message supplies Bob's authenticated return address even without a running network endpoint.
        let first = from_bob(d, &session.name);
        d.receive(fixture.bob.public(), first.clone()).unwrap();
        let sent = d
            .send("codex:gone".into(), &first.from, "which version?", Some(first.id), true, false, None, Vec::new())
            .await
            .unwrap();
        assert_eq!(sent.recipients[0].state, "queued");
        let parent = record(d, &sent.ids[0]);
        assert_eq!(parent.sender.project.as_deref(), Some("api"));
        fixture.message = Message { reply_to: Some(parent.message.id), ..from_bob(d, &session.name) };
        d.drop_conn(1);
        d.register(Some(2), reg("codex:other", fixture.dir.join("api").to_str().unwrap()), GitInfo::default()).unwrap();
        fixture
    }

    #[tokio::test]
    async fn a_late_reply_to_a_removed_worktree_waits_in_the_inbox_even_after_approval() {
        for held in [false, true] {
            let fixture = late_reply().await;
            fixture.remove_worktree();
            // An answer to a message sent by this project keeps the existing reply exception.
            Arc::make_mut(&mut fixture.daemon.cfg.write().unwrap()).projects[0].senders = Some(Vec::new());
            if held {
                Arc::make_mut(&mut fixture.daemon.cfg.write().unwrap()).inbound.default = crate::config::Policy::Hold;
            }
            let (state, note) = fixture.daemon.receive(fixture.bob.public(), fixture.message.clone()).unwrap();
            assert_eq!(state, if held { "held" } else { "inbox" }, "{note}");
            if held {
                assert_eq!(record(&fixture.daemon, &fixture.message.id).status, "held");
                fixture
                    .daemon
                    .lock_inner()
                    .store
                    .route_message(
                        &fixture.message.id,
                        &MessageRoute { recipient_project: Some("api".into()), ..Default::default() },
                    )
                    .unwrap();
                assert_eq!(fixture.daemon.settle(std::slice::from_ref(&fixture.message.id), true).unwrap(), 1);
            }
            fixture.assert_inbox();
            if !held {
                for route_saved in [true, false] {
                    // Recovery must keep the inbox destination, including a stop before its route was saved.
                    {
                        let g = fixture.daemon.lock_inner();
                        if !route_saved {
                            g.store
                                .route_message(
                                    &fixture.message.id,
                                    &MessageRoute { recipient_project: Some("api".into()), ..Default::default() },
                                )
                                .unwrap();
                        }
                        g.store
                            .status(
                                &fixture.message.id,
                                "received",
                                util::now_ms(),
                                &Why::new("approved", "approved before delivery was interrupted"),
                            )
                            .unwrap();
                    }
                    fixture.daemon.dispatch(&fixture.message.id).await.unwrap();
                    fixture.assert_inbox();
                }
            }
        }
    }

    #[tokio::test]
    async fn a_late_reply_still_enters_the_inbox_after_its_session_is_forgotten() {
        let fixture = late_reply().await;
        {
            let g = fixture.daemon.lock_inner();
            let saved = g.store.session_by_key("codex:gone").unwrap().unwrap();
            let now = util::now_ms();
            g.store.touch_session(&saved.name, now - 25 * 3_600_000).unwrap();
            let live = g.live.values().map(|l| l.name.as_str()).collect();
            let cfg = fixture.daemon.cfg();
            g.store
                .forget_sessions(
                    now - 24 * 3_600_000,
                    &live,
                    &fixture.daemon.person,
                    g.team.as_ref().map(|t| t.id.as_str()),
                    |cwd, _| cfg.project_for(cwd).map(Project::name),
                )
                .unwrap();
            assert!(g.store.session_by_key("codex:gone").unwrap().is_none());
        }
        fixture.remove_worktree();
        let (state, note) = fixture.daemon.receive(fixture.bob.public(), fixture.message.clone()).unwrap();
        assert_eq!(state, "inbox", "{note}");
        fixture.assert_inbox();
    }

    #[tokio::test]
    async fn a_late_reply_to_a_removed_worktree_still_needs_a_matching_exchange() {
        for invalid in ["sender", "machine", "parent", "missing_reply", "session_key", "refuse"] {
            let mut fixture = late_reply().await;
            fixture.remove_worktree();
            let mut peer = fixture.bob.public();
            match invalid {
                "sender" => {
                    fixture.message.from = "bob/another-session".into();
                    fixture.message.from_project = None;
                }
                "machine" => {
                    let other = SecretKey::generate();
                    fixture.daemon.lock_inner().team.as_mut().unwrap().put_member(
                        &fixture.daemon.key,
                        other.public(),
                        "bob",
                        "laptop",
                        true,
                    );
                    peer = other.public();
                }
                "parent" => fixture.message.reply_to = Some(Ulid::generate().to_string()),
                "missing_reply" => fixture.message.reply_to = None,
                "session_key" => fixture
                    .daemon
                    .lock_inner()
                    .store
                    .sent_from_session(fixture.message.reply_to.as_deref().unwrap(), "codex:another-session")
                    .unwrap(),
                "refuse" => {
                    Arc::make_mut(&mut fixture.daemon.cfg.write().unwrap()).inbound.default =
                        crate::config::Policy::Refuse
                }
                _ => unreachable!(),
            }
            let (state, note) = fixture.daemon.receive(peer, fixture.message.clone()).unwrap();
            assert_eq!(state, "refused", "{invalid}: {note}");
            assert_eq!(record(&fixture.daemon, &fixture.message.id).status, "rejected");
        }
    }

    #[tokio::test]
    async fn a_late_reply_does_not_bypass_a_sessions_existing_folder_or_a_removed_project() {
        for unavailable in ["existing_directory", "removed_project", "private_directory"] {
            let fixture = late_reply().await;
            match unavailable {
                "removed_project" => {
                    fixture.remove_worktree();
                    let mut cfg = (*fixture.daemon.cfg()).clone();
                    cfg.projects = vec![project(fixture.dir.join("web").to_str().unwrap(), None)];
                    fixture.daemon.set_config(cfg);
                }
                "existing_directory" | "private_directory" => {
                    if unavailable == "private_directory" {
                        fixture.remove_worktree();
                    }
                    let private = fixture.dir.join("private");
                    std::fs::create_dir_all(&private).unwrap();
                    let g = fixture.daemon.lock_inner();
                    let mut saved = g.store.session_by_key("codex:gone").unwrap().unwrap();
                    if unavailable == "private_directory" {
                        saved.dirs.push(private.display().to_string());
                    } else {
                        saved.cwd = private.display().to_string();
                    }
                    g.store.upsert_session(&saved).unwrap();
                }
                _ => unreachable!(),
            }
            let (state, note) = fixture.daemon.receive(fixture.bob.public(), fixture.message.clone()).unwrap();
            assert_eq!(state, "refused", "{unavailable}: {note}");
            assert_eq!(record(&fixture.daemon, &fixture.message.id).status, "rejected");
        }
    }

    #[tokio::test]
    async fn teammates_see_projects_not_sessions_and_can_still_answer_a_session() {
        let (d, _) = daemon();
        d.register(Some(1), reg("codex:1", "/work/api/src"), GitInfo::default()).unwrap();
        let p = d.presence().await;
        let row = |s: &SessionInfo| {
            format!("{} {} {:?} {} {}", s.name, s.agent, s.sessions, s.tier.as_str(), s.doing.as_deref().unwrap_or(""))
        };
        let rows: Vec<String> = p.sessions.iter().map(row).collect();
        assert_eq!(
            rows,
            ["api project Some(1) pull 1 session online", "web project Some(0) pull the web app · no session online"]
        );
        // Never `none`: an engine from before projects would take it for offline.
        assert!(p.sessions.iter().all(|s| s.tier != Tier::None && s.address.ends_with(&format!("/{}", s.name))));
        assert_eq!(p.known, ["src-codex"]);
    }

    /// A notice this machine sent bob, in a session's name, about what became of his message (`watch::tell_sender`) is
    /// no message of that session's: bob's next message to the project isn't taken for an answer to it (pinned to that
    /// session, which may be the one that keeps failing), and the notice stays a notice.
    #[tokio::test]
    async fn a_notice_in_a_sessions_name_isnt_what_the_senders_next_message_answers() {
        let (d, bob) = daemon();
        let failing = d.register(Some(1), reg("codex:1", "/work/api"), GitInfo::default()).unwrap();
        d.register(Some(2), reg("codex:2", "/work/api/src"), GitInfo::default()).unwrap();
        let mut notice = Message {
            from: failing.address.clone(),
            to: "bob/web-codex".into(),
            reply_to: Some("asked".into()),
            body: "Reason Network: your message asked to alex/api wasn't handled: its turn failed 4 times.".into(),
            ..from_bob(&d, "api")
        };
        {
            let g = d.inner.lock().unwrap();
            let context = d.message_context(
                &g,
                &notice,
                Direction::Outgoing,
                Some(d.machine.clone()),
                Some("xps".into()),
                notice.to.clone(),
            );
            g.store.record(&mut notice, false, false, &context).unwrap();
            let why = Why::new("sender_notice", "the sender of the message it is about");
            g.store.status(&notice.id, "notice", util::now_ms(), &why).unwrap();
        }
        let next = from_bob(&d, "api");
        d.receive(bob.public(), next.clone()).unwrap();
        let g = d.inner.lock().unwrap();
        let r = g.store.record_by_id(&next.id).unwrap().unwrap();
        assert_eq!(r.message.reply_to, None);
        assert_ne!(r.selection.as_deref(), Some("reply"), "{:?}", r.selection_reason);
        assert_eq!(g.store.record_by_id(&notice.id).unwrap().unwrap().status, "notice");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn an_explicit_notification_pops_up_as_it_comes_and_late_routing_does_not_repeat_it() {
        let (d, _) = daemon();
        // Starling is open.
        d.banners(Some(true), &[]).unwrap();
        let mut msg = from_bob(&d, "api");
        msg.notify = true;
        msg.sent_at = util::now_ms();
        let mut g = d.lock_inner();
        let context = d.message_context(
            &g,
            &msg,
            Direction::Incoming,
            Some("xps".into()),
            Some(d.machine.clone()),
            msg.to.clone(),
        );
        g.store.record(&mut msg, false, true, &context).unwrap();
        g.store.status(&msg.id, "routing", util::now_ms(), &Why::new("picking", "choosing a receiver")).unwrap();
        assert!(d.notify(&msg, &g).0, "its sender asked for it: shown while it is still being routed");
        d.placed_late(&mut g, &msg, "api", Route::Inbox { reason: Why::new("model_unsure", "manual choice needed") })
            .unwrap();
        assert_eq!(d.popped.lock().unwrap().len(), 1);
        assert_eq!(g.store.record_by_id(&msg.id).unwrap().unwrap().status, "inbox");
    }

    #[tokio::test]
    async fn a_message_to_a_project_goes_to_its_one_session_else_the_inbox() {
        let (d, bob) = daemon();
        let one = d.register(Some(1), reg("codex:1", "/work/api"), GitInfo::default()).unwrap();
        let m = from_bob(&d, "api");
        let (state, _) = d.receive(bob.public(), m.clone()).unwrap();
        assert_ne!(state, "refused");
        {
            let g = d.inner.lock().unwrap();
            assert_eq!(g.store.unread(&one.address).unwrap().len(), 1);
            let r = g.store.record_by_id(&m.id).unwrap().unwrap();
            assert_eq!(r.recipient.project.as_deref(), Some("api"));
            assert_eq!(
                (r.delivered_session.as_deref(), r.selection.as_deref()),
                (Some(one.address.as_str()), Some("only_session"))
            );
            assert_eq!(r.route_reason_code.as_deref(), Some("only_session"));
            assert_eq!(r.sender.project.as_deref(), Some("site"));
        }
        // No session in web: the person's inbox, and the sender hears so, in English as ever.
        let m = from_bob(&d, "web");
        let (state, note) = d.receive(bob.public(), m.clone()).unwrap();
        assert_eq!(state, "inbox");
        assert_eq!(note, format!("in {}'s inbox: no session of web is online", d.person));
        {
            let g = d.inner.lock().unwrap();
            let r = g.store.record_by_id(&m.id).unwrap().unwrap();
            assert_eq!(
                (r.status.as_str(), r.delivered_session.as_deref(), r.selection.as_deref()),
                ("inbox", None, Some("inbox"))
            );
            // Its sender may expect it to wait for the person.
            assert_eq!((r.stage.as_str(), r.expect.as_deref()), ("inbox", Some("person")));
            // The person's GUI words it from the code; the record keeps the text.
            assert_eq!(r.selection_reason.as_deref(), Some("no session of web is online"));
            assert_eq!(r.route_reason_code.as_deref(), Some("no_session"));
            assert_eq!(r.route_reason_args.get("project").map(String::as_str), Some("web"));
            let steps: Vec<_> = r.timeline.iter().map(|t| (t.evidence_kind.as_deref(), t.evidence.as_str())).collect();
            assert_eq!(
                steps,
                [
                    (Some("recorded"), "received and recorded on this machine"),
                    (Some("no_session"), "no session of web is online")
                ]
            );
            let inbox = MessageFilter { project: Some("web".into()), ..Default::default() };
            assert_eq!(g.store.messages(&inbox).unwrap().len(), 1);
        }
        // Bob's machine hears why it waits there: the code, which it words itself.
        let steps = {
            let g = d.inner.lock().unwrap();
            let team = g.team.as_ref().unwrap().id.clone();
            g.store.progress_of(&team, "bob", "xps", &bob.public().to_string(), 0, 10).unwrap()
        };
        let step = steps.iter().find(|s| s.id == m.id).unwrap();
        assert_eq!((step.stage.as_str(), step.why.as_deref()), ("inbox", Some("no_session")));
        // Two sessions in api: the inbox too, for now.
        d.register(Some(2), reg("codex:2", "/work/api/docs"), GitInfo::default()).unwrap();
        assert_eq!(d.receive(bob.public(), from_bob(&d, "api")).unwrap().0, "inbox");
        // A project that isn't here is refused at once, with the ones that are.
        let (state, note) = d.receive(bob.public(), from_bob(&d, "nope")).unwrap();
        assert_eq!(state, "refused");
        assert!(note.contains("api, web"), "{note}");
    }

    #[tokio::test]
    async fn only_an_explicit_reply_goes_back_to_the_session_that_asked() {
        let (d, bob) = daemon();
        let asked = d.register(Some(1), reg("codex:1", "/work/api"), GitInfo::default()).unwrap();
        d.register(Some(2), reg("codex:2", "/work/api/docs"), GitInfo::default()).unwrap();
        // codex:1 asked bob's project site (bob's machine handed it to its session web-codex).
        let asked_msg = asked_bob(&d, &asked.address);
        // A new message to the same project must not inherit this old exchange.
        for explicit in [false, true] {
            let answer = Message { reply_to: explicit.then(|| asked_msg.id.clone()), ..from_bob(&d, "api") };
            let state = d.receive(bob.public(), answer.clone()).unwrap().0;
            let g = d.inner.lock().unwrap();
            let r = g.store.record_by_id(&answer.id).unwrap().unwrap();
            if !explicit {
                assert_eq!(state, "inbox");
                assert!(r.delivered_session.is_none());
                assert!(r.message.reply_to.is_none());
                assert_eq!(r.root_id, answer.id);
                assert_eq!(g.store.record_by_id(&asked_msg.id).unwrap().unwrap().status, "sending");
                continue;
            }
            assert_ne!(state, "inbox");
            assert_eq!(
                (r.delivered_session.as_deref(), r.selection.as_deref()),
                (Some(asked.address.as_str()), Some("reply"))
            );
            assert_eq!(r.message.reply_to.as_deref(), Some(asked_msg.id.as_str()));
            // One exchange in the history, though the question went to bob's project and a session of it answered.
            let thread: Vec<String> =
                g.store.thread(&asked_msg.id).unwrap().into_iter().map(|r| r.message.id).collect();
            assert!(thread.contains(&asked_msg.id) && thread.contains(&answer.id), "{thread:?}");
        }
        // What it says it answers must be what this project's session sent there.
        let elsewhere = Message { reply_to: Some(Ulid::generate().to_string()), ..from_bob(&d, "api") };
        assert_eq!(d.receive(bob.public(), elsewhere).unwrap().0, "inbox");
    }

    /// A session renamed after it asked (Claude's desktop app titles a conversation once it has begun; `/rename` does
    /// the same) is still the one that asked: an answer to its old name, from a session here or a teammate, or to its
    /// project, goes to it, in the same exchange. Away, it gets it when it is back: the answer waits for it, never in its
    /// project's inbox or for a session started for it. No other session takes its old name.
    #[tokio::test]
    async fn a_renamed_session_still_gets_the_answers_to_what_it_asked() {
        let (d, bob) = daemon();
        let asker = d.register(Some(1), reg("codex:1", "/work/api"), GitInfo::default()).unwrap();
        let web = d.register(Some(2), reg("codex:2", "/work/web"), GitInfo::default()).unwrap();
        d.register(Some(3), reg("codex:3", "/work/api/docs"), GitInfo::default()).unwrap();
        let old = asker.address.clone();
        // It asks web-codex, here, and bob's project site.
        let asked = d.send("codex:1".into(), &web.address, "which format?", None, true, false, None, Vec::new());
        let asked = asked.await.unwrap().ids[0].clone();
        let asked_bob = asked_bob(&d, &old);
        let now = d.set_status("codex:1", None, Some("RN 测试确认".into())).unwrap();
        assert_eq!(now.name, "rn-ce-shi-que-ren");
        // What it sent is its, by its name now.
        assert_eq!(d.inner.lock().unwrap().store.record_by_id(&asked).unwrap().unwrap().message.from, now.address);
        let in_thread = |id: &str, root: &str| {
            let g = d.inner.lock().unwrap();
            g.store.thread(root).unwrap().iter().any(|r| r.message.id == id)
        };
        // web-codex answers its old address.
        let answer = d.send("codex:2".into(), &old, "v2", Some(asked.clone()), true, false, None, Vec::new());
        let answer = answer.await.unwrap();
        assert_eq!(answer.recipients[0].address, now.address, "{:?}", answer.recipients[0]);
        assert_eq!(answer.recipients[0].delivered_session.as_deref(), Some(now.address.as_str()));
        assert!(unread(&d, &now.address).contains(&answer.ids[0]));
        assert!(in_thread(&answer.ids[0], &asked));
        // Bob answers it by its old name, and by its project (which has another session).
        let to_old = Message { to: old.clone(), reply_to: Some(asked_bob.id.clone()), ..from_bob(&d, "x") };
        let to_project = Message { reply_to: Some(asked_bob.id.clone()), ..from_bob(&d, "api") };
        for m in [&to_old, &to_project] {
            let (state, note) = d.receive(bob.public(), m.clone()).unwrap();
            assert_ne!(state, "refused", "{note}");
            let r = d.inner.lock().unwrap().store.record_by_id(&m.id).unwrap().unwrap();
            assert_eq!(r.message.to, now.address);
            assert!(unread(&d, &now.address).contains(&m.id), "{:?}", r.selection_reason);
            assert!(in_thread(&m.id, &asked_bob.id));
        }
        // Teammates can still answer it by that name.
        assert!(d.presence().await.known.contains(&"api-codex".to_string()));
        // No other session takes it, nor is renamed to it.
        let mut wants = reg("codex:4", "/work/api/src");
        wants.name = Some("api-codex".into());
        assert_eq!(d.register(Some(4), wants, GitInfo::default()).unwrap().name, "api-codex-2");
        let e = d.set_status("codex:3", None, Some("api-codex".into())).unwrap_err();
        assert!(e.to_string().contains("another session's name"), "{e}");
        // Away: what answers it by either name waits for it.
        d.drop_conn(1);
        assert!(!d.inner.lock().unwrap().live.contains_key("codex:1"));
        let later = Message { to: old.clone(), reply_to: Some(asked_bob.id.clone()), ..from_bob(&d, "x") };
        assert_eq!(d.receive(bob.public(), later.clone()).unwrap().0, "queued");
        for to in [&old, &now.address] {
            let sent = d.send("codex:2".into(), to, "more", Some(asked.clone()), true, false, None, Vec::new());
            let sent = sent.await.unwrap();
            assert_eq!(
                (sent.recipients[0].address.as_str(), sent.recipients[0].state.as_str()),
                (now.address.as_str(), "queued")
            );
        }
        // Back, by the same name, with all of it.
        let back = d.register(Some(5), reg("codex:1", "/work/api"), GitInfo::default()).unwrap();
        assert_eq!(back.name, now.name);
        assert!(unread(&d, &now.address).contains(&later.id));
        assert_eq!(back.unread, 6);
    }

    /// A session here asking bob's project site: what it sent, kept as bob's machine would have it handed on.
    fn asked_bob(d: &Daemon, from: &str) -> Message {
        let mut m =
            Message { from: from.into(), to: "bob/site".into(), from_project: Some("api".into()), ..from_bob(d, "x") };
        let g = d.inner.lock().unwrap();
        let context = RecordContext {
            direction: Direction::Outgoing,
            team: g.team.as_ref().map(|t| t.id.clone()),
            sender_machine: Some(d.machine.clone()),
            sender_key: None,
            recipient_machine: Some("xps".into()),
            requested_recipient: "bob/site".into(),
            sender_project: Some("api".into()),
            recipient_project: None,
        };
        g.store.record(&mut m, false, false, &context).unwrap();
        m
    }

    /// An answer that says what it answers (`reply_to`) goes to the session that asked, by the session it asked from,
    /// whatever it goes by now and whether it runs or not: to its name, a name nothing here goes by, or its project.
    /// Away (a desktop conversation its app closed, say), it waits for it: never for another session of its project, a
    /// pick, the inbox or a new session; it gets it when it is back. A session that comes after it never takes its name,
    /// nor anything that answers it.
    #[tokio::test]
    async fn an_answer_reaches_the_session_that_asked_however_it_is_called_and_whether_it_runs() {
        let (d, bob) = daemon();
        let a = d.register(Some(1), reg("codex:1", "/work/api"), GitInfo::default()).unwrap();
        let web = d.register(Some(2), reg("codex:2", "/work/web"), GitInfo::default()).unwrap();
        let asked = d.send("codex:1".into(), &web.address, "which format?", None, true, false, None, Vec::new());
        let asked = asked.await.unwrap().ids[0].clone();
        let asked_bob = asked_bob(&d, &a.address);
        // It goes away; another session comes to its project, by the same agent: not by its name.
        d.drop_conn(1);
        let b = d.register(Some(3), reg("codex:3", "/work/api"), GitInfo::default()).unwrap();
        assert_ne!(b.name, a.name);
        let mut ids = Vec::new();
        // web-codex answers it by its name, by a name nothing here goes by, and by its project.
        for to in [a.address.clone(), d.addr("reason-network-claude-2"), d.addr("api")] {
            let sent = d.send("codex:2".into(), &to, "v2", Some(asked.clone()), true, false, None, Vec::new());
            let r = sent.await.unwrap();
            let got = &r.recipients[0];
            assert_eq!(
                (got.address.as_str(), got.state.as_str()),
                (a.address.as_str(), "queued"),
                "{to}: {}",
                got.note
            );
            ids.push(r.ids[0].clone());
        }
        // Bob answers it by its name, by its project, and by a name nothing here goes by.
        for to in [a.address.clone(), d.addr("api"), d.addr("gone-name")] {
            let m = Message { to, reply_to: Some(asked_bob.id.clone()), ..from_bob(&d, "x") };
            let (state, note) = d.receive(bob.public(), m.clone()).unwrap();
            assert_eq!(state, "queued", "{}: {note}", m.to);
            let r = d.inner.lock().unwrap().store.record_by_id(&m.id).unwrap().unwrap();
            assert_eq!(r.message.to, a.address);
            ids.push(m.id);
        }
        // To its project, kept for it as a reply, saying so.
        let r = d.inner.lock().unwrap().store.record_by_id(&ids[2]).unwrap().unwrap();
        assert_eq!((r.selection.as_deref(), r.route_reason_code.as_deref()), (Some("reply"), Some("reply_waiting")));
        // None of it went to the one that came after it.
        assert!(unread(&d, &b.address).is_empty());
        // Back, it has all of it.
        let back = d.register(Some(4), reg("codex:1", "/work/api"), GitInfo::default()).unwrap();
        assert_eq!(back.name, a.name);
        let mut got = unread(&d, &a.address);
        ids.sort();
        got.retain(|id| ids.contains(id));
        assert_eq!(got, ids);
        // Renamed, an answer to what it sent before still reaches it, by any of its names.
        let renamed = d.set_status("codex:1", None, Some("rn-ce-shi".into())).unwrap();
        let sent = d.send("codex:2".into(), &a.address, "again", Some(asked.clone()), true, false, None, Vec::new());
        assert_eq!(sent.await.unwrap().recipients[0].address, renamed.address);
    }

    /// As seen on a real machine (1.0.12): a Claude desktop conversation the app titled twice
    /// (`rn-ce-shi-zhuo-mian-dui-hua`, then `rn-2-zhuo-mian-1-0-12-s5`), idle, gets the answer a Codex session sends to
    /// its first title with what it answers; never "no project called …". So it does once its app has closed it.
    #[tokio::test]
    async fn a_desktop_conversation_titled_twice_gets_the_answer_to_its_first_title() {
        let (d, _) = daemon();
        let mut desk = reg("claude-code:7531890e-cd30-4f86-ad2f-bd669f266a28", "/work/api");
        desk.agent = agent::CLAUDE_CODE.into();
        let first = d.register(Some(1), desk, GitInfo::default()).unwrap();
        let tui = d.register(Some(2), reg("codex:tui", "/work/web"), GitInfo::default()).unwrap();
        let asked = d.send(desk_key(), &tui.address, "测试桌面对话", None, true, false, None, Vec::new());
        let asked = asked.await.unwrap().ids[0].clone();
        let titled = d.set_status(&desk_key(), None, Some("RN 测试桌面对话".into())).unwrap();
        assert_eq!(titled.name, "rn-ce-shi-zhuo-mian-dui-hua");
        let now = d.set_status(&desk_key(), None, Some("RN 2 桌面 1.0.12 s5".into())).unwrap();
        assert_ne!(now.name, titled.name);
        for (to, away) in [(&titled.address, false), (&first.address, false), (&titled.address, true)] {
            if away {
                d.drop_conn(1);
            }
            let sent = d.send("codex:tui".into(), to, "OK", Some(asked.clone()), true, false, None, Vec::new());
            let got = sent.await.unwrap().recipients.remove(0);
            assert_eq!(got.address, now.address, "{to}: {}", got.note);
            assert_eq!(got.note.ends_with("it gets it when it is back"), away, "{to}: {}", got.note);
        }
    }

    fn desk_key() -> String {
        "claude-code:7531890e-cd30-4f86-ad2f-bd669f266a28".into()
    }

    /// An answer handed to the session that asked, which it didn't take up (`watch::not_taken`: taken back and placed
    /// anew, never with it), placed again once it has gone away, waits for it all the same, and is its when it is back:
    /// not left `routing`, nor given to another session of its project.
    #[tokio::test]
    async fn an_answer_it_did_not_take_up_placed_again_once_it_is_away_is_its_when_it_is_back() {
        let (d, bob) = daemon();
        let a = d.register(Some(1), reg("codex:1", "/work/api"), GitInfo::default()).unwrap();
        let other = d.register(Some(2), reg("codex:2", "/work/api/docs"), GitInfo::default()).unwrap();
        let asked = asked_bob(&d, &a.address);
        let answer = Message { reply_to: Some(asked.id.clone()), ..from_bob(&d, "api") };
        d.receive(bob.public(), answer.clone()).unwrap();
        {
            let mut g = d.inner.lock().unwrap();
            let r = g.store.record_by_id(&answer.id).unwrap().unwrap();
            assert_eq!(r.delivered_session.as_deref(), Some(a.address.as_str()));
            // Not taken up: taken back, as `not_taken` does, to be placed anew without it.
            g.not_taken.entry(answer.id.clone()).or_default().keys.push("codex:1".into());
            g.store.unroute(&answer.id, None).unwrap();
            g.store.status(&answer.id, "routing", util::now_ms(), &Why::new("not_taken", "taken back")).unwrap();
        }
        d.drop_conn(1);
        d.dispatch(&answer.id).await.unwrap();
        let r = d.inner.lock().unwrap().store.record_by_id(&answer.id).unwrap().unwrap();
        assert_eq!((r.status.as_str(), r.route_reason_code.as_deref()), ("received", Some("reply_waiting")));
        assert!(unread(&d, &other.address).is_empty());
        d.register(Some(3), reg("codex:1", "/work/api"), GitInfo::default()).unwrap();
        assert!(unread(&d, &a.address).contains(&answer.id));
    }

    /// Who asked is known by the session it asked from: after `/clear`, the conversation that goes on in its place (by
    /// its name) gets the answer; one forgotten since is no one's to get it as its own, though another goes by its name
    /// by then; one that moved to another project still gets it, as one away would.
    #[tokio::test]
    async fn the_session_that_asked_is_known_by_the_session_not_the_name() {
        let (d, bob) = daemon();
        let claude = |key: &str, cwd: &str| SessionReg {
            agent: agent::CLAUDE_CODE.into(),
            pid: Some(std::process::id()),
            agent_session_id: Some(key.into()),
            ..reg(&format!("claude-code:{key}"), cwd)
        };
        let a = d.register(None, claude("k1", "/work/api"), GitInfo::default()).unwrap();
        d.inner.lock().unwrap().live.get_mut("claude-code:k1").unwrap().last_hook = Some(util::now_ms());
        let asked = asked_bob(&d, &a.address);
        d.inner.lock().unwrap().store.sent_from_session(&asked.id, "claude-code:k1").unwrap();
        d.register(Some(9), reg("codex:9", "/work/api/docs"), GitInfo::default()).unwrap();
        // `/clear`: the same process, a new conversation, which goes on by its name.
        let b = d.register(None, claude("k2", "/work/api"), GitInfo::default()).unwrap();
        assert_eq!(b.name, a.name);
        d.inner.lock().unwrap().live.get_mut("claude-code:k2").unwrap().last_hook = Some(util::now_ms());
        let answer = |d: &Arc<Daemon>| {
            let m = Message { reply_to: Some(asked.id.clone()), ..from_bob(d, "api") };
            d.receive(bob.public(), m.clone()).unwrap();
            d.inner.lock().unwrap().store.record_by_id(&m.id).unwrap().unwrap()
        };
        let r = answer(&d);
        assert_eq!((r.delivered_session.as_deref(), r.selection.as_deref()), (Some(b.address.as_str()), Some("reply")));
        // It moves to another project: still its.
        d.inner.lock().unwrap().live.get_mut("claude-code:k2").unwrap().reg.cwd = "/work/web".into();
        let r = answer(&d);
        assert_eq!((r.delivered_session.as_deref(), r.selection.as_deref()), (Some(b.address.as_str()), Some("reply")));
        // Gone a day and forgotten; another takes the name: the answer isn't taken for its.
        {
            let mut g = d.inner.lock().unwrap();
            g.live.remove("claude-code:k2");
            let live: HashSet<&str> = HashSet::from(["api-codex", "docs-codex"]);
            g.store
                .forget_sessions(
                    util::now_ms() + 1,
                    &live,
                    &d.person,
                    g.team.as_ref().map(|t| t.id.as_str()),
                    |_, _| None,
                )
                .unwrap();
        }
        let mut c = reg("codex:3", "/work/api");
        c.name = Some(a.name.clone());
        assert_eq!(d.register(Some(3), c, GitInfo::default()).unwrap().name, a.name);
        let r = answer(&d);
        assert_ne!(r.selection.as_deref(), Some("reply"), "{:?}", r.selection_reason);
    }

    /// Without what it answers, a message to a project is no answer to a session of another project that last wrote
    /// to its sender: it is placed within the project it was sent to.
    #[tokio::test]
    async fn a_guess_at_what_a_message_answers_never_leaves_its_project() {
        let (d, bob) = daemon();
        let web = d.register(Some(1), reg("codex:1", "/work/web"), GitInfo::default()).unwrap();
        let api = d.register(Some(2), reg("codex:2", "/work/api"), GitInfo::default()).unwrap();
        let asked = asked_bob(&d, &web.address);
        let new = from_bob(&d, "api");
        d.receive(bob.public(), new.clone()).unwrap();
        let r = d.inner.lock().unwrap().store.record_by_id(&new.id).unwrap().unwrap();
        assert_eq!(
            (r.delivered_session.as_deref(), r.selection.as_deref()),
            (Some(api.address.as_str()), Some("only_session"))
        );
        assert!(!unread(&d, &web.address).contains(&new.id));
        // Saying what it answers, it goes to the session that asked, in whichever project.
        let answer = Message { reply_to: Some(asked.id.clone()), ..from_bob(&d, "api") };
        d.receive(bob.public(), answer.clone()).unwrap();
        let r = d.inner.lock().unwrap().store.record_by_id(&answer.id).unwrap().unwrap();
        assert_eq!(
            (r.delivered_session.as_deref(), r.selection.as_deref()),
            (Some(web.address.as_str()), Some("reply"))
        );
    }

    /// What a session sent before it was renamed is listed by its name now, by the one it had, and by the session
    /// (`sent`, `message_status`), running or away.
    #[tokio::test]
    async fn what_a_session_sent_is_listed_by_any_of_its_names() {
        let (d, _) = daemon();
        let a = d.register(Some(1), reg("codex:1", "/work/api"), GitInfo::default()).unwrap();
        let web = d.register(Some(2), reg("codex:2", "/work/web"), GitInfo::default()).unwrap();
        let send = |body: &'static str| {
            let (d, to) = (d.clone(), web.address.clone());
            async move {
                d.send("codex:1".into(), &to, body, None, true, false, None, Vec::new()).await.unwrap().ids[0].clone()
            }
        };
        let before = send("before the rename").await;
        let now = d.set_status("codex:1", None, Some("RN 测试".into())).unwrap();
        let after = send("after it").await;
        for away in [false, true] {
            if away {
                d.drop_conn(1);
            }
            let froms = if away {
                vec![now.address.clone(), a.address.clone()]
            } else {
                vec!["codex:1".into(), now.address.clone(), a.address.clone()]
            };
            for from in froms {
                let listed: Vec<String> =
                    d.sent_status(&from, None).unwrap().into_iter().map(|r| r.message.id).collect();
                assert_eq!(listed, [after.clone(), before.clone()], "{from}");
                assert_eq!(d.sent_status(&from, Some(&before)).unwrap().len(), 1, "{from}");
            }
        }
    }

    /// An address nothing here goes by says whether it was a session's (one that sent a message this machine keeps,
    /// closed or renamed since) or nothing's, never that it is a missing project; and how an answer still reaches a
    /// session: with `reply_to`. A teammate sending to it hears the same, from this machine.
    #[tokio::test]
    async fn an_address_that_names_no_one_says_what_it_was_and_how_to_answer() {
        let (d, bob) = daemon();
        d.register(Some(1), reg("codex:1", "/work/api"), GitInfo::default()).unwrap();
        let mut old = reg("codex:9", "/work/web");
        old.name = Some("old-claude".into());
        let old = d.register(Some(9), old, GitInfo::default()).unwrap();
        d.send("codex:9".into(), &d.addr("api"), "hi", None, true, false, None, Vec::new()).await.unwrap();
        d.drop_conn(9);
        {
            let mut g = d.inner.lock().unwrap();
            let live: std::collections::HashSet<&str> = HashSet::new();
            g.store
                .forget_sessions(
                    util::now_ms() + 1,
                    &live,
                    &d.person,
                    g.team.as_ref().map(|t| t.id.as_str()),
                    |_, _| None,
                )
                .unwrap();
            g.live.retain(|_, l| l.name != "old-claude");
        }
        let send = |to: String| {
            let d = d.clone();
            async move {
                d.send("codex:1".into(), &to, "x", None, true, false, None, Vec::new()).await.unwrap_err().to_string()
            }
        };
        let e = send(d.addr("nope")).await;
        assert!(
            e.contains(&format!("{0} has no project or session called 'nope'; {0}'s projects: api, web", d.person)),
            "{e}"
        );
        assert!(e.contains("reply_to") && !e.contains("no project called"), "{e}");
        let e = send(old.address.clone()).await;
        assert!(e.starts_with(&format!("the session {} isn't on Starling now", old.address)), "{e}");
        assert!(e.contains("reply_to"), "{e}");
        let (state, note) = d.receive(bob.public(), from_bob(&d, "old-claude")).unwrap();
        assert_eq!(state, "refused");
        assert!(
            note.starts_with(&format!("the session {} isn't on Starling on {} now", old.address, d.machine)),
            "{note}"
        );
    }

    /// Answering what a teammate's session sent here, by the name it sent from, reaches that session's machine though
    /// this one has no word of the name (its machine is offline, or never listed it): it waits in the outbox for it,
    /// and that machine takes it to the session, whatever it goes by now.
    #[tokio::test]
    async fn an_answer_to_a_teammates_session_goes_to_its_machine_though_the_name_is_unknown_here() {
        let (d, bob) = daemon();
        d.register(Some(1), reg("codex:1", "/work/api"), GitInfo::default()).unwrap();
        let m = from_bob(&d, "api");
        d.receive(bob.public(), m.clone()).unwrap();
        let sent = d.send("codex:1".into(), "bob/web-codex", "v2", Some(m.id.clone()), true, false, None, Vec::new());
        let got = sent.await.unwrap().recipients.remove(0);
        assert_eq!((got.address.as_str(), got.state.as_str()), ("bob/web-codex", "queued"), "{}", got.note);
        // Without what it answers, the name is still unknown here.
        let e = d.send("codex:1".into(), "bob/web-codex", "v2", None, true, false, None, Vec::new()).await.unwrap_err();
        assert!(e.to_string().contains("bob/web-codex"), "{e}");
    }

    #[tokio::test]
    async fn sessions_here_message_a_project_here_and_never_themselves() {
        let (d, _) = daemon();
        let api = d.register(Some(1), reg("codex:1", "/work/api"), GitInfo::default()).unwrap();
        let web = d.register(Some(2), reg("codex:2", "/work/web"), GitInfo::default()).unwrap();
        let to = |p: &str| format!("{}/{p}", d.person);
        let sent = d.send("codex:1".into(), &to("web"), "hi web", None, true, false, None, Vec::new()).await.unwrap();
        assert_eq!(sent.recipients[0].address, web.address);
        assert_eq!(sent.recipients[0].delivered_session.as_deref(), Some(web.address.as_str()));
        assert_eq!(d.inner.lock().unwrap().store.unread(&web.address).unwrap().len(), 1);
        // Its own project's only session is itself: no session to take it, so the person's inbox, as for a teammate's.
        let own =
            d.send("codex:1".into(), &to("api"), "note to self", None, true, false, None, Vec::new()).await.unwrap();
        assert_eq!(own.recipients[0].state, "inbox");
        assert!(own.recipients[0].note.contains(&format!("in {}'s inbox", d.person)), "{}", own.recipients[0].note);
        assert!(d.inner.lock().unwrap().store.unread(&api.address).unwrap().is_empty());
        // `person@machine/project` names the same; an unknown name lists the projects there are.
        let spelled = format!("{}@{}/web", d.person, d.machine);
        let sent = d.send("codex:1".into(), &spelled, "again", None, true, false, None, Vec::new()).await.unwrap();
        assert_eq!(sent.recipients[0].address, web.address);
        assert_eq!(sent.recipients[0].delivered_session.as_deref(), Some(web.address.as_str()));
        let e = d.send("codex:1".into(), &to("nope"), "x", None, true, false, None, Vec::new()).await.unwrap_err();
        let want = format!("no project or session called 'nope'; {}'s projects: api, web", d.person);
        assert!(e.to_string().contains(&want), "{e}");
        let e = d.send("codex:1".into(), &d.person, "x", None, true, false, None, Vec::new()).await.unwrap_err();
        assert!(e.to_string().contains(&format!("{}/api, {}/web", d.person, d.person)), "{e}");
    }

    /// A daemon like `daemon()`, on the database in `dir`: one reopened there finds what it kept, and is the same machine
    /// in the same team.
    fn daemon_at(dir: &std::path::Path) -> (Arc<Daemon>, SecretKey) {
        let key = |name: &str| match std::fs::read(dir.join(name)) {
            Ok(bytes) => SecretKey::from_bytes(&bytes.try_into().unwrap()),
            Err(_) => {
                let key = SecretKey::generate();
                std::fs::write(dir.join(name), key.to_bytes()).unwrap();
                key
            }
        };
        let (me, bob) = (key("machine.key"), key("bob.key"));
        let projects = vec![project("/work/api", None), project("/work/web", Some("the web app"))];
        let store = crate::store::Store::open(&dir.join("network.db"), dir.join("inbox")).unwrap();
        let d = Arc::new(Daemon::with(Config { projects, ..Config::default() }, store, me).unwrap());
        {
            let mut g = d.inner.lock().unwrap();
            if g.team.is_none() {
                let mut team = TeamState::found("acme", &d.person, &d.machine, &d.key);
                team.put_member(&d.key, bob.public(), "bob", "xps", true);
                g.store.set("team", &serde_json::to_string(&team).unwrap()).unwrap();
                g.team = Some(team);
            }
        }
        (d, bob)
    }

    /// What a daemon starting now would place: kept, not placed, in its team.
    fn left(d: &Daemon) -> Vec<String> {
        let g = d.inner.lock().unwrap();
        g.store.unplaced(g.team.as_ref().map(|t| t.id.as_str())).unwrap()
    }

    /// Records `m`, from bob to the project api, as a daemon here does just before it places it.
    fn taken(d: &Daemon, m: &mut Message) {
        let g = d.inner.lock().unwrap();
        let mut context =
            d.message_context(&g, m, Direction::Incoming, Some("xps".into()), Some(d.machine.clone()), m.to.clone());
        context.recipient_project = Some("api".into());
        g.store.record(m, false, false, &context).unwrap();
    }

    fn file(text: &str) -> Attachment {
        Attachment { name: "notes.md".into(), content: text.into(), ..Default::default() }
    }

    #[tokio::test]
    async fn a_message_waiting_in_the_inbox_keeps_its_files() {
        let dir = std::env::temp_dir().join(format!("reason-network-inbox-files-{}", Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let (d, bob) = daemon_at(&dir);
        // From bob, to web (no session online): the inbox, and bob's machine drops its copy once this is acknowledged.
        let to_inbox = Message { files: vec![file("the plan")], ..from_bob(&d, "web") };
        assert_eq!(d.receive(bob.public(), to_inbox.clone()).unwrap().0, "inbox");
        // Held for the person's approval, to a project: kept as well.
        let mut cfg = (*d.cfg()).clone();
        cfg.inbound.people.insert("bob".into(), crate::config::Policy::Hold);
        d.set_config(cfg);
        let held = Message { files: vec![file("held plan")], ..from_bob(&d, "web") };
        assert_eq!(d.receive(bob.public(), held.clone()).unwrap().0, "held");
        drop(d);
        {
            let store = crate::store::Store::open(&dir.join("network.db"), dir.join("inbox")).unwrap();
            let text = |id: &str| {
                let f = &store.record_by_id(id).unwrap().unwrap().message.files[0];
                match &f.path {
                    Some(p) => std::fs::read_to_string(p).unwrap(),
                    None => f.content.clone(),
                }
            };
            assert_eq!(text(&to_inbox.id), "the plan");
            assert_eq!(text(&held.id), "held plan");
        }
        // Best effort: Windows removes no file that something still has open.
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file a teammate's message names by its hash is saved from the bytes fetched for it, now or once the person
    /// approves it; without them the message isn't taken yet. A session here sends its own the same way.
    #[tokio::test]
    async fn a_file_named_by_its_hash_is_saved_from_its_bytes_or_the_message_waits() {
        let dir = std::env::temp_dir().join(format!("reason-network-hashed-files-{}", Ulid::generate()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let (d, bob) = daemon_at(&dir);
        let pdf = b"%PDF-1.7\n\x00\xff not text".to_vec();
        std::fs::write(dir.join("src").join("plan.pdf"), &pdf).unwrap();
        // As fetched from bob's machine: kept by its hash.
        let plan = crate::files::read(&["plan.pdf".into()], &dir.join("src"), &d.blobs()).unwrap();
        let hash = plan[0].hash.clone().unwrap();
        let taken = Message { files: plan.clone(), ..from_bob(&d, "web") };
        assert_eq!(d.receive(bob.public(), taken.clone()).unwrap().0, "inbox");
        let saved = |id: &str| d.inner.lock().unwrap().store.record_by_id(id).unwrap().unwrap().message.files;
        let at = saved(&taken.id)[0].path.clone().expect("saved");
        assert!(at.ends_with("plan.pdf") && !at.contains(&hash), "{at}");
        assert_eq!(std::fs::read(&at).unwrap(), pdf);
        // What was fetched counted against bob's hour as it came, not again with the message.
        {
            let mut g = d.inner.lock().unwrap();
            let hour = crate::files::QUOTA_SENDER_HOUR;
            assert!(g.quota.fits("bob", hour, 0, 0, std::time::Instant::now()).is_ok());
        }
        // Bytes that aren't here (yet): not taken, and bob's machine is to send it again.
        let lost = Attachment { hash: Some("e".repeat(64)), ..plan[0].clone() };
        let e = d.receive(bob.public(), Message { files: vec![lost], ..from_bob(&d, "web") }).unwrap_err();
        assert!(e.chain().any(|c| c.is::<std::io::Error>()), "{e:#}");
        // Held: its bytes stay by their hash, however long nothing else names them, until it is approved.
        let mut cfg = (*d.cfg()).clone();
        cfg.inbound.people.insert("bob".into(), crate::config::Policy::Hold);
        d.set_config(cfg.clone());
        let held = Message { files: plan.clone(), ..from_bob(&d, "web") };
        assert_eq!(d.receive(bob.public(), held.clone()).unwrap().0, "held");
        assert_eq!((saved(&held.id)[0].path.clone(), saved(&held.id)[0].hash.clone()), (None, Some(hash.clone())));
        {
            let g = d.inner.lock().unwrap();
            g.store.sweep_files(util::now_ms() + 2 * crate::files::KEEP_BLOB_MS).unwrap();
            assert!(crate::files::blob(&g.store.blobs(), &hash).exists());
            let (done, unsaved) = g.store.settle_held(std::slice::from_ref(&held.id), true).unwrap();
            assert_eq!((done.len(), unsaved.len()), (1, 0));
        }
        assert_eq!(std::fs::read(saved(&held.id)[0].path.clone().unwrap()).unwrap(), pdf);
        cfg.inbound.people.clear();
        d.set_config(cfg);
        // From a session here to a project here: a copy of its own, as a teammate's is.
        d.register(Some(1), reg("codex:a1", "/work/api"), GitInfo::default()).unwrap();
        let to = format!("{}/web", d.person);
        let sent = d.send("codex:a1".into(), &to, "the plan", None, true, false, None, plan.clone()).await.unwrap();
        assert_eq!(std::fs::read(saved(&sent.ids[0])[0].path.clone().unwrap()).unwrap(), pdf);
        // The copy taken to send is gone before the daemon has it: not sent as if it were there.
        std::fs::remove_file(crate::files::blob(&d.blobs(), &hash)).unwrap();
        let e = d.send("codex:a1".into(), &to, "the plan", None, true, false, None, plan).await.unwrap_err();
        assert_eq!(e.to_string(), "the copy of plan.pdf to send is gone; send it again");
        drop(d);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_answer_between_projects_here_goes_back_to_the_session_that_asked() {
        let (d, _) = daemon();
        let a1 = d.register(Some(1), reg("codex:a1", "/work/api"), GitInfo::default()).unwrap();
        d.register(Some(2), reg("codex:a2", "/work/api/docs"), GitInfo::default()).unwrap();
        d.register(Some(3), reg("codex:w1", "/work/web"), GitInfo::default()).unwrap();
        let to = |p: &str| format!("{}/{p}", d.person);
        let asked =
            d.send("codex:a1".into(), &to("web"), "which port?", None, true, false, None, Vec::new()).await.unwrap();
        // Only an explicit answer goes back to the asking session among api's two sessions.
        for explicit in [false, true] {
            let answer = d
                .send(
                    "codex:w1".into(),
                    &to("api"),
                    "8080",
                    explicit.then(|| asked.ids[0].clone()),
                    true,
                    false,
                    None,
                    Vec::new(),
                )
                .await
                .unwrap();
            let g = d.inner.lock().unwrap();
            let r = g.store.record_by_id(&answer.ids[0]).unwrap().unwrap();
            if !explicit {
                assert_eq!(answer.recipients[0].state, "inbox");
                assert!(r.delivered_session.is_none());
                assert!(r.message.reply_to.is_none());
                assert_eq!(r.root_id, answer.ids[0]);
                continue;
            }
            assert_eq!(answer.recipients[0].address, a1.address);
            assert_eq!(r.selection.as_deref(), Some("reply"));
            let thread: Vec<String> =
                g.store.thread(&asked.ids[0]).unwrap().into_iter().map(|r| r.message.id).collect();
            assert!(thread.contains(&answer.ids[0]), "{thread:?}");
        }
    }

    #[tokio::test]
    async fn a_group_by_repository_takes_in_projects_here() {
        let dir = std::env::temp_dir().join(format!("reason-network-repo-group-{}", Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            assert!(std::process::Command::new("git").arg("-C").arg(&dir).args(args).status().unwrap().success())
        };
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "git@github.com:acme/api.git"]);
        let projects = vec![project(&dir.display().to_string(), None)];
        let d = Arc::new(super::super::test_daemon(Config { projects, ..Config::default() }));
        let terminal = SessionReg { agent: "cli".into(), name: Some("terminal".into()), ..reg("cli:terminal", "/") };
        d.register(Some(9), terminal, GitInfo::default()).unwrap();
        let name = d.project_names()[0].clone();
        for group in ["repo:acme/api", "repo:api"] {
            let sent =
                d.send("cli:terminal".into(), group, "deploying", None, true, false, None, Vec::new()).await.unwrap();
            let to: Vec<&str> = sent.recipients.iter().map(|r| r.address.as_str()).collect();
            assert_eq!(to, [format!("{}/{name}", d.person)], "{group}");
        }
        assert!(d.send("cli:terminal".into(), "repo:other", "x", None, true, false, None, Vec::new()).await.is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_held_project_message_once_approved_goes_where_it_would_have_gone() {
        let (d, bob) = daemon();
        let mut cfg = (*d.cfg()).clone();
        cfg.inbound.people.insert("bob".into(), crate::config::Policy::Hold);
        d.set_config(cfg);
        d.register(Some(1), reg("codex:a1", "/work/api"), GitInfo::default()).unwrap();
        d.register(Some(2), reg("codex:a2", "/work/api/docs"), GitInfo::default()).unwrap();
        let inbox = |d: &Arc<Daemon>| {
            let d = d.clone();
            async move {
                let filter = MessageFilter {
                    direction: Some(Direction::Incoming),
                    status: Some("inbox".into()),
                    ..Default::default()
                };
                let listed: Vec<MessageRecord> =
                    serde_json::from_value(d.handle(1, Request::Messages { filter }).await.unwrap()).unwrap();
                listed.into_iter().map(|r| r.message.id).collect::<Vec<_>>()
            }
        };
        // To web, with no session, and to api, with two: held, then approved, then in the inbox the window lists.
        let none = from_bob(&d, "web");
        let two = from_bob(&d, "api");
        for m in [&none, &two] {
            assert_eq!(d.receive(bob.public(), m.clone()).unwrap().0, "held");
        }
        assert!(inbox(&d).await.is_empty());
        assert_eq!(d.settle(&[none.id.clone(), two.id.clone()], true).unwrap(), 2);
        let listed = inbox(&d).await;
        assert!(listed.contains(&none.id) && listed.contains(&two.id), "{listed:?}");
        // And handed out from there.
        let w = d.register(Some(3), reg("codex:w1", "/work/web"), GitInfo::default()).unwrap();
        assert_ne!(d.inbox_assign(&none.id, &w.address).await.unwrap().state, "refused");
        let a1 = d.inner.lock().unwrap().live["codex:a1"].name.clone();
        assert_ne!(d.inbox_assign(&two.id, &d.addr(&a1)).await.unwrap().state, "refused");
        for (id, to) in [(&none.id, w.address.clone()), (&two.id, d.addr(&a1))] {
            let r = d.inner.lock().unwrap().store.record_by_id(id).unwrap().unwrap();
            assert_eq!((r.status.as_str(), r.delivered_session), ("assigned", Some(to)));
        }
        // A session opened while it was held: approved, it goes to that session at once.
        let late = from_bob(&d, "web");
        d.inner.lock().unwrap().live.remove("codex:w1");
        assert_eq!(d.receive(bob.public(), late.clone()).unwrap().0, "held");
        let w = d.register(Some(3), reg("codex:w1", "/work/web"), GitInfo::default()).unwrap();
        d.settle(std::slice::from_ref(&late.id), true).unwrap();
        let r = d.inner.lock().unwrap().store.record_by_id(&late.id).unwrap().unwrap();
        assert_eq!(
            (r.delivered_session.as_deref(), r.selection.as_deref()),
            (Some(w.address.as_str()), Some("only_session"))
        );
        assert!(d.inner.lock().unwrap().store.unread(&w.address).unwrap().iter().any(|m| m.id == late.id));
    }

    /// The ids the message window lists in the inbox.
    async fn inbox(d: &Arc<Daemon>) -> Vec<String> {
        let filter = MessageFilter { inbox: true, ..Default::default() };
        let listed: Vec<MessageRecord> =
            serde_json::from_value(d.handle(1, Request::Messages { filter }).await.unwrap()).unwrap();
        listed.into_iter().map(|r| r.message.id).collect()
    }

    /// The ids of `address`'s unread messages, sorted (two made in the same millisecond come in either order).
    fn unread(d: &Daemon, address: &str) -> Vec<String> {
        let mut ids: Vec<String> =
            d.inner.lock().unwrap().store.unread(address).unwrap().into_iter().map(|m| m.id).collect();
        ids.sort();
        ids
    }

    fn sorted<const N: usize>(mut ids: [String; N]) -> [String; N] {
        ids.sort();
        ids
    }

    #[tokio::test]
    async fn a_busy_session_still_gets_it_and_an_empty_project_tells_the_person() {
        let (d, bob) = daemon();
        let one = d.register(Some(1), reg("codex:1", "/work/api"), GitInfo::default()).unwrap();
        d.inner.lock().unwrap().live.get_mut("codex:1").unwrap().status = Some(("busy".into(), util::now_ms()));
        let m = from_bob(&d, "api");
        d.receive(bob.public(), m.clone()).unwrap();
        assert_eq!(record(&d, &m.id).selection.as_deref(), Some("only_session"));
        assert_eq!(unread(&d, &one.address), std::slice::from_ref(&m.id));
        // No session in web: the inbox, and its person told (once for a burst of them).
        let first = Message { body: format!("first {}", Ulid::generate()), ..from_bob(&d, "web") };
        let next = Message { body: format!("next {}", Ulid::generate()), ..from_bob(&d, "web") };
        for m in [&first, &next] {
            let (state, note) = d.receive(bob.public(), m.clone()).unwrap();
            assert_eq!(
                (state.as_str(), note.as_str()),
                ("inbox", &*format!("in {}'s inbox: no session of web is online", d.person))
            );
        }
        let popped = d.popped.lock().unwrap().clone();
        assert!(popped.contains(&("bob 的消息待分配 · web 项目".into(), first.body.clone())), "{popped:?}");
        assert!(!popped.iter().any(|(_, body)| body.contains(&next.body)), "{popped:?}");
    }

    /// The person handed a message of bob's from the inbox to a session (here one of another project): more in that
    /// exchange goes to it while it is online, not to whichever session would take a new message.
    #[tokio::test]
    async fn more_in_an_exchange_the_person_handed_a_session_goes_to_that_session() {
        let (d, bob) = daemon();
        let first = from_bob(&d, "api");
        assert_eq!(d.receive(bob.public(), first.clone()).unwrap().0, "inbox");
        let late = d.register(Some(1), reg("codex:late", "/work/api"), GitInfo::default()).unwrap();
        let chosen = d.register(Some(2), reg("codex:chosen", "/work/web"), GitInfo::default()).unwrap();
        d.inbox_assign(&first.id, &chosen.address).await.unwrap();
        let more = Message { reply_to: Some(first.id.clone()), ..from_bob(&d, "api") };
        d.receive(bob.public(), more.clone()).unwrap();
        let r = record(&d, &more.id);
        assert_eq!(r.delivered_session.as_ref(), Some(&chosen.address), "{:?}", r.selection_reason);
        assert_eq!(r.route_reason_code.as_deref(), Some("assigned_thread"));
        // And what follows that, too.
        let then = Message { reply_to: Some(more.id.clone()), ..from_bob(&d, "api") };
        d.receive(bob.public(), then.clone()).unwrap();
        assert_eq!(record(&d, &then.id).delivered_session.as_ref(), Some(&chosen.address));
        // A new message isn't part of it: api's one session.
        let new = from_bob(&d, "api");
        d.receive(bob.public(), new.clone()).unwrap();
        assert_eq!(record(&d, &new.id).delivered_session.as_ref(), Some(&late.address));
        // The chosen session gone, more goes where a message would.
        d.inner.lock().unwrap().live.remove("codex:chosen");
        let after = Message { reply_to: Some(first.id.clone()), ..from_bob(&d, "api") };
        d.receive(bob.public(), after.clone()).unwrap();
        assert_eq!(record(&d, &after.id).delivered_session.as_ref(), Some(&late.address));
    }

    /// bob's first message waits in the inbox; what he sends on in that exchange waits beside it, though a session is
    /// online now, rather than going to one (or a new one) without it. Handed to a session, both go to it.
    #[tokio::test]
    async fn more_in_an_exchange_whose_start_waits_in_the_inbox_waits_beside_it() {
        let (d, bob) = daemon();
        let first = from_bob(&d, "api");
        assert_eq!(d.receive(bob.public(), first.clone()).unwrap().0, "inbox");
        let late = d.register(Some(1), reg("codex:late", "/work/api"), GitInfo::default()).unwrap();
        let more = Message { reply_to: Some(first.id.clone()), ..from_bob(&d, "api") };
        assert_eq!(d.receive(bob.public(), more.clone()).unwrap().0, "inbox");
        let r = record(&d, &more.id);
        assert_eq!(r.route_reason_code.as_deref(), Some("inbox_thread"));
        assert_eq!(r.route_reason_args.get("id"), Some(&first.id));
        assert!(unread(&d, &late.address).is_empty());
        let listed = inbox(&d).await;
        assert!(listed.contains(&first.id) && listed.contains(&more.id), "{listed:?}");
        // The person hands the first on: what followed it goes too.
        d.inbox_assign(&first.id, &late.address).await.unwrap();
        let mut want = vec![first.id.clone(), more.id.clone()];
        want.sort();
        assert_eq!(unread(&d, &late.address), want);
        assert_eq!(record(&d, &more.id).route_reason_code.as_deref(), Some("assigned_thread"));
        assert!(inbox(&d).await.is_empty());
        // One the person ignored holds nothing back.
        let other = from_bob(&d, "web");
        assert_eq!(d.receive(bob.public(), other.clone()).unwrap().0, "inbox");
        d.inbox_ignore(&other.id).await.unwrap();
        let w = d.register(Some(2), reg("codex:w1", "/work/web"), GitInfo::default()).unwrap();
        let on = Message { reply_to: Some(other.id.clone()), ..from_bob(&d, "web") };
        d.receive(bob.public(), on.clone()).unwrap();
        assert_eq!(record(&d, &on.id).delivered_session.as_ref(), Some(&w.address));
    }

    /// bob's message to api, waiting in the inbox, which the person answered from there: what `inbox_reply` keeps once it
    /// has sent their answer, from their terminal. That answer's id.
    async fn answered_from_the_inbox(d: &Arc<Daemon>, bob: &SecretKey) -> String {
        let asked = from_bob(d, "api");
        assert_eq!(d.receive(bob.public(), asked.clone()).unwrap().0, "inbox");
        d.terminal().await;
        let to = asked.from.clone();
        let mut said = Message { from: d.addr("terminal"), to, reply_to: Some(asked.id.clone()), ..from_bob(d, "x") };
        let g = d.inner.lock().unwrap();
        let machine = (Some(d.machine.clone()), Some("xps".to_string()));
        let context = d.message_context(&g, &said, Direction::Outgoing, machine.0, machine.1, said.to.clone());
        g.store.record(&mut said, false, false, &context).unwrap();
        g.store.person_reply(&said.id, &asked.id, &d.person).unwrap();
        assert_eq!(g.store.record_by_id(&asked.id).unwrap().unwrap().status, "replied");
        said.id
    }

    /// The person answers bob from the inbox; bob's answer to that, to their terminal, is back in the inbox (where the
    /// exchange began), not in the mailbox of a terminal only `listen` reads. Other mail to the terminal stays there.
    #[tokio::test]
    async fn an_answer_to_what_the_person_said_from_the_inbox_is_back_in_the_inbox() {
        let (d, bob) = daemon();
        let said = answered_from_the_inbox(&d, &bob).await;
        let terminal = d.addr("terminal");
        let answer = Message { to: terminal.clone(), reply_to: Some(said), ..from_bob(&d, "x") };
        assert_eq!(d.receive(bob.public(), answer.clone()).unwrap().0, "inbox");
        let r = record(&d, &answer.id);
        assert_eq!((r.status.as_str(), r.delivered_session.as_deref()), ("inbox", None));
        assert_eq!(r.route_reason_code.as_deref(), Some("person_thread"));
        assert_eq!(r.recipient.project.as_deref(), Some("api"));
        assert!(inbox(&d).await.contains(&answer.id));
        assert!(unread(&d, &terminal).is_empty());
        // Handled there, as any message in the inbox.
        d.inbox_ignore(&answer.id).await.unwrap();
        assert_eq!(record(&d, &answer.id).status, "ignored");
        // A message to the terminal that answers nothing from the inbox (from a session of bob's the person never
        // wrote to): its mailbox, as before.
        let other = Message { from: "bob/other".into(), to: terminal.clone(), ..from_bob(&d, "x") };
        assert_ne!(d.receive(bob.public(), other.clone()).unwrap().0, "inbox");
        assert_eq!(unread(&d, &terminal), std::slice::from_ref(&other.id));
    }

    /// The same answer, held for the person's approval (they hold bob's messages), goes there once approved: not to the
    /// terminal's mailbox.
    #[tokio::test]
    async fn a_held_answer_to_what_the_person_said_from_the_inbox_is_back_in_the_inbox_once_approved() {
        let (d, bob) = daemon();
        let said = answered_from_the_inbox(&d, &bob).await;
        let mut cfg = (*d.cfg()).clone();
        cfg.inbound.people.insert("bob".into(), crate::config::Policy::Hold);
        d.set_config(cfg);
        let terminal = d.addr("terminal");
        let answer = Message { to: terminal.clone(), reply_to: Some(said), ..from_bob(&d, "x") };
        assert_eq!(d.receive(bob.public(), answer.clone()).unwrap().0, "held");
        assert_eq!(d.settle(std::slice::from_ref(&answer.id), true).unwrap(), 1);
        let r = record(&d, &answer.id);
        assert_eq!((r.status.as_str(), r.delivered_session.as_deref()), ("inbox", None));
        assert_eq!(r.route_reason_code.as_deref(), Some("person_thread"));
        assert_eq!(r.recipient.project.as_deref(), Some("api"));
        assert!(inbox(&d).await.contains(&answer.id));
        assert!(unread(&d, &terminal).is_empty());
    }

    /// Reply ids are the sender's to say: one naming a loop of others' messages is followed no further than the first
    /// of them, and the message is placed as any other.
    #[tokio::test]
    async fn a_reply_into_a_loop_of_others_messages_is_placed_as_any_other() {
        let (d, bob) = daemon();
        let late = d.register(Some(1), reg("codex:late", "/work/api"), GitInfo::default()).unwrap();
        // carol's two messages to dana's api, each naming the other as what it answers.
        let mut others = [Ulid::generate().to_string(), Ulid::generate().to_string()].map(|id| Message {
            id,
            from: "carol/x".into(),
            to: "dana/api".into(),
            ..from_bob(&d, "api")
        });
        others[0].reply_to = Some(others[1].id.clone());
        others[1].reply_to = Some(others[0].id.clone());
        {
            let g = d.inner.lock().unwrap();
            for m in &mut others {
                let context = d.message_context(&g, m, Direction::Incoming, Some("xps".into()), None, m.to.clone());
                g.store.record(m, false, false, &context).unwrap();
            }
        }
        let more = Message { reply_to: Some(others[0].id.clone()), ..from_bob(&d, "api") };
        let (done, placed) = std::sync::mpsc::channel();
        let (d2, m2, key) = (d.clone(), more.clone(), bob.public());
        std::thread::spawn(move || done.send(d2.receive(key, m2).map(|(state, _)| state)).unwrap());
        let state = placed.recv_timeout(Duration::from_secs(10)).expect("placing it never ended").unwrap();
        assert_ne!(state, "refused");
        assert_eq!(record(&d, &more.id).delivered_session.as_ref(), Some(&late.address));
    }

    /// A session here sent api (none of its sessions online) a message, which waits in the inbox; its next one in that
    /// exchange, sent once one is online, waits beside it.
    #[tokio::test]
    async fn more_from_a_session_here_whose_start_waits_in_the_inbox_waits_beside_it() {
        let (d, _) = daemon();
        d.register(Some(1), reg("codex:w1", "/work/web"), GitInfo::default()).unwrap();
        let api = d.addr("api");
        let first = d.send("codex:w1".into(), &api, "which port?", None, true, false, None, Vec::new()).await.unwrap();
        assert_eq!(first.recipients[0].state, "inbox");
        let late = d.register(Some(2), reg("codex:late", "/work/api"), GitInfo::default()).unwrap();
        let parent = Some(first.ids[0].clone());
        let more =
            d.send("codex:w1".into(), &api, "and the host?", parent, true, false, None, Vec::new()).await.unwrap();
        assert_eq!(more.recipients[0].state, "inbox", "{:?}", more.recipients[0].note);
        assert_eq!(record(&d, &more.ids[0]).route_reason_code.as_deref(), Some("inbox_thread"));
        assert!(unread(&d, &late.address).is_empty());
        // Handed on together.
        d.inbox_assign(&first.ids[0], &late.address).await.unwrap();
        let mut want = vec![first.ids[0].clone(), more.ids[0].clone()];
        want.sort();
        assert_eq!(unread(&d, &late.address), want);
    }

    /// An answer from the person's terminal (`send --reply-to`) to what waits in their inbox handles it, as one from the
    /// message window does.
    #[tokio::test]
    async fn an_answer_from_the_terminal_handles_what_waits_in_the_inbox() {
        let (d, _) = daemon();
        let a1 = d.register(Some(1), reg("codex:a1", "/work/api"), GitInfo::default()).unwrap();
        let api = d.addr("api");
        let asked = d.send("codex:a1".into(), &api, "note to self", None, true, false, None, Vec::new()).await.unwrap();
        assert_eq!(asked.recipients[0].state, "inbox");
        let terminal = d.terminal().await;
        let parent = Some(asked.ids[0].clone());
        d.send(terminal, &a1.address, "done", parent, true, false, None, Vec::new()).await.unwrap();
        assert_eq!(record(&d, &asked.ids[0]).status, "replied");
        assert!(inbox(&d).await.is_empty());
        // A session's answer doesn't: only the person's.
        let again = d.send("codex:a1".into(), &api, "and this", None, true, false, None, Vec::new()).await.unwrap();
        let other = d.register(Some(2), reg("codex:a2", "/work/web"), GitInfo::default()).unwrap();
        let reply = Some(again.ids[0].clone());
        d.send("codex:a2".into(), &a1.address, "seen", reply, true, false, None, Vec::new()).await.unwrap();
        assert_eq!(record(&d, &again.ids[0]).status, "inbox", "{}", other.address);
    }

    #[tokio::test]
    async fn a_message_from_a_session_here_that_no_session_takes_waits_in_the_inbox_and_is_handled_there() {
        let (d, _) = daemon();
        let a1 = d.register(Some(1), reg("codex:a1", "/work/api"), GitInfo::default()).unwrap();
        let to = |p: &str| format!("{}/{p}", d.person);
        let send = |to: String, body: &'static str| {
            let d = d.clone();
            async move { d.send("codex:a1".into(), &to, body, None, true, false, None, Vec::new()).await.unwrap() }
        };
        // No session in web; api's only one is the sender: both wait in the inbox, which lists them.
        let to_web = send(to("web"), "which port?").await;
        let to_api = send(to("api"), "note to self").await;
        let to_api_too = send(to("api"), "and another").await;
        for sent in [&to_web, &to_api, &to_api_too] {
            assert_eq!(sent.recipients[0].state, "inbox");
        }
        let listed = inbox(&d).await;
        for sent in [&to_web, &to_api, &to_api_too] {
            assert!(listed.contains(&sent.ids[0]), "{listed:?}");
        }
        // Handed to a session from there.
        let w = d.register(Some(2), reg("codex:w1", "/work/web"), GitInfo::default()).unwrap();
        assert_ne!(d.inbox_assign(&to_web.ids[0], &w.address).await.unwrap().state, "refused");
        assert_eq!(unread(&d, &w.address), [to_web.ids[0].clone()]);
        assert_eq!(record(&d, &to_web.ids[0]).status, "assigned");
        // Answered from there: back to the session that sent it.
        d.inbox_reply(&to_api.ids[0], "noted").await.unwrap();
        let back = d.inner.lock().unwrap().store.unread(&a1.address).unwrap();
        let [reply] = back.as_slice() else { panic!("{back:?}") };
        assert_eq!((reply.body.as_str(), reply.reply_to.as_deref()), ("noted", Some(to_api.ids[0].as_str())));
        assert_eq!(record(&d, &to_api.ids[0]).status, "replied");
        // Or let be.
        d.inbox_ignore(&to_api_too.ids[0]).await.unwrap();
        assert_eq!(record(&d, &to_api_too.ids[0]).status, "ignored");
        assert!(inbox(&d).await.is_empty());
        // A message sent to a teammate's project, which waits in their inbox, isn't in this one.
        let mut theirs = Message { from: a1.address.clone(), to: "bob/site".into(), ..from_bob(&d, "x") };
        {
            let g = d.inner.lock().unwrap();
            let mut context = d.message_context(
                &g,
                &theirs,
                Direction::Outgoing,
                Some(d.machine.clone()),
                Some("xps".into()),
                "bob/site".into(),
            );
            context.recipient_project = Some("site".into());
            g.store.record(&mut theirs, false, false, &context).unwrap();
            let why = Why::new("peer_inbox", "peer acknowledgement (inbox)");
            g.store.status(&theirs.id, "inbox", util::now_ms(), &why).unwrap();
        }
        assert!(inbox(&d).await.is_empty());
        assert!(d.inbox_ignore(&theirs.id).await.is_err());
    }

    #[tokio::test]
    async fn a_project_takes_messages_from_whom_it_says_and_answers_to_what_its_sessions_asked() {
        let only_carol = Project { senders: Some(vec!["carol".into()]), ..project("/work/api", None) };
        let nobody = Project { senders: Some(Vec::new()), ..project("/work/web", None) };
        let (d, bob) = daemon_with(vec![only_carol, nobody]);
        let a1 = d.register(Some(1), reg("codex:a1", "/work/api"), GitInfo::default()).unwrap();
        d.register(Some(2), reg("codex:w1", "/work/web"), GitInfo::default()).unwrap();
        let refused = |to: &str, why: &str| {
            let m = from_bob(&d, to);
            let (state, note) = d.receive(bob.public(), m.clone()).unwrap();
            assert_eq!((state.as_str(), note.as_str()), ("refused", why));
            assert_eq!(record(&d, &m.id).status, "rejected");
        };
        let p = &d.person;
        refused("api", &format!("{p}/api takes messages only from carol"));
        refused("web", &format!("{p}/web takes no messages from teammates"));
        // Naming one of its sessions doesn't get round it.
        refused(a1.address.split_once('/').unwrap().1, &format!("{p}/api takes messages only from carol"));
        assert!(unread(&d, &a1.address).is_empty());
        // An answer to what one of its sessions sent bob is taken, by project or session, and goes back to it.
        let mut asked = Message {
            from: a1.address.clone(),
            to: "bob/site".into(),
            from_project: Some("api".into()),
            ..from_bob(&d, "x")
        };
        {
            let g = d.inner.lock().unwrap();
            let context = d.message_context(
                &g,
                &asked,
                Direction::Outgoing,
                Some(d.machine.clone()),
                Some("xps".into()),
                "bob/site".into(),
            );
            g.store.record(&mut asked, false, false, &context).unwrap();
        }
        // History alone cannot bypass the project's sender policy.
        refused("api", &format!("{p}/api takes messages only from carol"));
        let answer = Message { reply_to: Some(asked.id.clone()), ..from_bob(&d, "api") };
        d.receive(bob.public(), answer.clone()).unwrap();
        let session = a1.address.split_once('/').unwrap().1.to_string();
        let again = Message { reply_to: Some(asked.id.clone()), ..from_bob(&d, &session) };
        d.receive(bob.public(), again.clone()).unwrap();
        assert_eq!(unread(&d, &a1.address), sorted([answer.id.clone(), again.id.clone()]));
        assert_eq!(record(&d, &answer.id).selection.as_deref(), Some("reply"));
        // Its own person's sessions here message it as they please.
        d.register(Some(3), reg("codex:a2", "/work/api/docs"), GitInfo::default()).unwrap();
        let sent =
            d.send("codex:a2".into(), &format!("{p}/web"), "hi", None, true, false, None, Vec::new()).await.unwrap();
        assert_ne!(sent.recipients[0].state, "refused");
    }

    #[tokio::test]
    async fn the_persons_group_message_goes_only_to_their_projects_with_a_session_to_take_it() {
        let projects = vec![project("/work/api", None), project("/work/web", None), project("/work/docs", None)];
        let (d, _) = daemon_with(projects);
        let a1 = d.register(Some(1), reg("codex:a1", "/work/api"), GitInfo::default()).unwrap();
        d.register(Some(2), reg("codex:d1", "/work/docs"), GitInfo::default()).unwrap();
        d.register(Some(3), reg("codex:d2", "/work/docs/site"), GitInfo::default()).unwrap();
        let terminal = SessionReg { agent: "cli".into(), name: Some("terminal".into()), ..reg("cli:terminal", "/") };
        d.register(Some(9), terminal, GitInfo::default()).unwrap();
        let everyone = format!("{}/*", d.person);
        // Also with sessions picked for messages several could take: a group message isn't one of them.
        for (group, picks) in [("*", false), (everyone.as_str(), false), ("*", true)] {
            if picks {
                *d.picker.lock().unwrap() = super::super::choose::Picker {
                    choice: Some(Choice::Session { key: "codex:d1".into(), reason: Why::new("model_picked", "x") }),
                    ..Default::default()
                };
            }
            let body = format!("deploying {}", Ulid::generate());
            let sent = d.send("cli:terminal".into(), group, &body, None, true, false, None, Vec::new()).await.unwrap();
            let to = |address: &str| sent.recipients.iter().find(|r| r.address == address).unwrap();
            // api's one session gets it; web (no session) and docs (two) are skipped, and the person told so.
            assert_ne!(to(&a1.address).state, "skipped");
            let (web, docs) = (to(&d.addr("web")), to(&d.addr("docs")));
            assert_eq!((web.state.as_str(), docs.state.as_str()), ("skipped", "skipped"), "{group}");
            assert!(web.note.starts_with("skipped: no one session of web to take it (no session of web is online)"));
            assert!(docs.note.contains("(2 sessions of docs are online)"), "{}", docs.note);
            assert!(docs.note.ends_with("your group messages don't wait in your inbox"), "{}", docs.note);
            // Nothing kept for those, nothing in the inbox, nothing on screen.
            assert_eq!(sent.ids.len(), 1, "{group}");
            assert!(unread(&d, &a1.address).contains(&sent.ids[0]));
            assert!(inbox(&d).await.is_empty());
            let popped = d.popped.lock().unwrap().clone();
            assert!(!popped.iter().any(|(_, b)| b.contains(&body)), "{popped:?}");
            assert!(d.picker.lock().unwrap().asked.is_empty());
        }
    }

    #[tokio::test]
    async fn with_several_sessions_one_is_picked_in_the_background_else_it_waits_in_the_inbox() {
        let (d, bob) = daemon();
        let a1 = d.register(Some(1), reg("codex:a1", "/work/api"), GitInfo::default()).unwrap();
        let a2 = d.register(Some(2), reg("codex:a2", "/work/api/docs"), GitInfo::default()).unwrap();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let pick = |choice: Choice| {
            *d.picker.lock().unwrap() =
                super::super::choose::Picker { choice: Some(choice), gate: Some(gate.clone()), asked: Vec::new() };
        };
        pick(Choice::Session { key: "codex:a2".into(), reason: Why::new("model_picked", "it works on the docs") });
        // Taken, and the sender told so, before a session is picked; nobody has it meanwhile.
        let m = from_bob(&d, "api");
        let (state, note) = d.receive(bob.public(), m.clone()).unwrap();
        assert_eq!(state, "received");
        assert!(note.contains("one of api's 2 sessions is being picked for it"), "{note}");
        assert!(note.contains(&format!("else it waits in {}'s inbox", d.person)), "{note}");
        let r = record(&d, &m.id);
        assert_eq!(
            (r.status.as_str(), r.selection.as_deref(), r.delivered_session),
            ("routing", Some("choosing"), None)
        );
        assert!(unread(&d, &a1.address).is_empty() && unread(&d, &a2.address).is_empty());
        assert!(!inbox(&d).await.contains(&m.id));
        gate.add_permits(1);
        let r = placed(&d, &m.id).await;
        assert_eq!(
            (r.delivered_session.as_deref(), r.selection.as_deref(), r.selection_reason.as_deref()),
            (Some(a2.address.as_str()), Some("model"), Some("it works on the docs"))
        );
        assert_eq!(unread(&d, &a2.address), std::slice::from_ref(&m.id));
        // What it was asked: the message, its project, its exchange, and the sessions there.
        {
            let p = d.picker.lock().unwrap();
            let [c] = p.asked.as_slice() else { panic!("{} asked", p.asked.len()) };
            assert_eq!((c.message.id.as_str(), c.project.as_str()), (m.id.as_str(), "api"));
            assert_eq!(c.message.from_project.as_deref(), Some("site"));
            assert!(c.thread.iter().any(|r| r.message.id == m.id));
            let keys: Vec<&str> = c.candidates.iter().map(|c| c.key.as_str()).collect();
            assert_eq!(keys, ["codex:a1", "codex:a2"]);
            assert_eq!(c.candidates[1].address, a2.address);
            assert_eq!(c.candidates[1].cwd, "/work/api/docs");
        }
        // None picked: the inbox, with why.
        pick(Choice::Unsure { reason: Why::new("model_unsure", "both could") });
        let unsure = from_bob(&d, "api");
        d.receive(bob.public(), unsure.clone()).unwrap();
        gate.add_permits(1);
        let r = placed(&d, &unsure.id).await;
        assert_eq!((r.status.as_str(), r.selection_reason.as_deref()), ("inbox", Some("both could")));
        assert!(inbox(&d).await.contains(&unsure.id));
        // The session picked closed while it was being picked: the inbox too. (Closed before, the message would have
        // gone to the one left.)
        pick(Choice::Session { key: "codex:a2".into(), reason: Why::new("model_picked", "docs") });
        let gone = from_bob(&d, "api");
        d.receive(bob.public(), gone.clone()).unwrap();
        while d.picker.lock().unwrap().asked.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        d.inner.lock().unwrap().live.remove("codex:a2");
        gate.add_permits(1);
        let r = placed(&d, &gone.id).await;
        assert_eq!((r.status.as_str(), r.delivered_session), ("inbox", None));
        // From a session here too: a3 messages api, whose two other sessions could take it.
        d.register(Some(2), reg("codex:a2", "/work/api/docs"), GitInfo::default()).unwrap();
        d.register(Some(3), reg("codex:a3", "/work/api/src"), GitInfo::default()).unwrap();
        pick(Choice::Session { key: "codex:a1".into(), reason: Why::new("model_picked", "it asked") });
        let sent =
            d.send("codex:a3".into(), &d.addr("api"), "ping", None, true, false, None, Vec::new()).await.unwrap();
        assert_eq!(sent.recipients[0].state, "received");
        gate.add_permits(1);
        let r = placed(&d, &sent.ids[0]).await;
        assert_eq!(r.delivered_session.as_deref(), Some(a1.address.as_str()));
        assert_eq!(unread(&d, &a1.address), [sent.ids[0].clone()]);
        let keys: Vec<String> =
            d.picker.lock().unwrap().asked.last().unwrap().candidates.iter().map(|c| c.key.clone()).collect();
        assert_eq!(keys, ["codex:a1", "codex:a2"]);
    }

    #[tokio::test]
    async fn what_was_taken_and_not_placed_when_the_daemon_stopped_is_placed_once_it_is_back() {
        let dir = std::env::temp_dir().join(format!("reason-network-unplaced-{}", Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let (d, bob) = daemon_at(&dir);
        for (i, (key, cwd)) in [
            ("codex:a1", "/work/api"),
            ("codex:a2", "/work/api/docs"),
            ("codex:w1", "/work/web"),
            ("codex:w2", "/work/web/ui"),
        ]
        .into_iter()
        .enumerate()
        {
            d.register(Some(i as u64), reg(key, cwd), GitInfo::default()).unwrap();
        }
        // It stops while sessions are being picked for two messages, and right after taking a third.
        *d.picker.lock().unwrap() = super::super::choose::Picker {
            choice: Some(Choice::Unsure { reason: Why::new("model_unsure", "never") }),
            gate: Some(Arc::new(tokio::sync::Semaphore::new(0))),
            asked: Vec::new(),
        };
        let (to_api, to_web) = (from_bob(&d, "api"), from_bob(&d, "web"));
        for m in [&to_api, &to_web] {
            assert_eq!(d.receive(bob.public(), m.clone()).unwrap().0, "received");
        }
        let mut just = from_bob(&d, "api");
        taken(&d, &mut just);
        // Back, with one session in api and none in web: each goes where it would now.
        let (back, _) = daemon_at(&dir);
        let b1 = back.register(Some(9), reg("codex:b1", "/work/api"), GitInfo::default()).unwrap();
        back.resume(left(&back)).await;
        let r = |id: &str| back.inner.lock().unwrap().store.record_by_id(id).unwrap().unwrap();
        for id in [&to_api.id, &just.id] {
            assert_eq!(
                (r(id).delivered_session.as_deref(), r(id).selection.as_deref()),
                (Some(b1.address.as_str()), Some("only_session"))
            );
        }
        assert_eq!(unread(&back, &b1.address), sorted([to_api.id.clone(), just.id.clone()]));
        assert_eq!(r(&to_web.id).status, "inbox");
        assert!(left(&back).is_empty());
        drop(back);
        drop(d);
        // Best effort: Windows removes no file that something still has open.
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_message_taken_just_before_a_stop_has_a_session_picked_for_it_once_back() {
        let dir = std::env::temp_dir().join(format!("reason-network-picked-{}", Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let (d, _) = daemon_at(&dir);
        let mut just = from_bob(&d, "api");
        taken(&d, &mut just);
        drop(d);
        // Back, with two sessions in api, and one is picked.
        let (back, _) = daemon_at(&dir);
        back.register(Some(1), reg("codex:b1", "/work/api"), GitInfo::default()).unwrap();
        let b2 = back.register(Some(2), reg("codex:b2", "/work/api/docs"), GitInfo::default()).unwrap();
        *back.picker.lock().unwrap() = super::super::choose::Picker {
            choice: Some(Choice::Session {
                key: "codex:b2".into(),
                reason: Why::new("model_picked", "it works on the docs"),
            }),
            ..Default::default()
        };
        back.resume(left(&back)).await;
        let r = record(&back, &just.id);
        assert_eq!(
            (r.delivered_session.as_deref(), r.selection.as_deref()),
            (Some(b2.address.as_str()), Some("model"))
        );
        let statuses: Vec<&str> = r.timeline.iter().map(|t| t.status.as_str()).collect();
        assert_eq!(statuses, ["received", "routing", "received"]);
        assert_eq!(unread(&back, &b2.address), std::slice::from_ref(&just.id));
        drop(back);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_message_kept_in_a_team_this_machine_left_is_never_placed() {
        let dir = std::env::temp_dir().join(format!("reason-network-left-team-{}", Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let (d, bob) = daemon_at(&dir);
        let a1 = d.register(Some(1), reg("codex:a1", "/work/api"), GitInfo::default()).unwrap();
        let a2 = d.register(Some(2), reg("codex:a2", "/work/api/docs"), GitInfo::default()).unwrap();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *d.picker.lock().unwrap() = super::super::choose::Picker {
            choice: Some(Choice::Session { key: "codex:a1".into(), reason: Why::new("model_picked", "x") }),
            gate: Some(gate.clone()),
            asked: Vec::new(),
        };
        // The person leaves the team, and joins another, while a session is picked for bob's message.
        let picking = from_bob(&d, "api");
        assert_eq!(d.receive(bob.public(), picking.clone()).unwrap().0, "received");
        while d.picker.lock().unwrap().asked.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let other = TeamState::found("other", &d.person, &d.machine, &d.key);
        d.inner.lock().unwrap().team = Some(other.clone());
        gate.add_permits(1);
        while gate.available_permits() > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(record(&d, &picking.id).status, "routing");
        assert!(unread(&d, &a1.address).is_empty() && unread(&d, &a2.address).is_empty());
        // And one taken just before a stop: back in the other team, with a session in its own project called api,
        // neither is placed, nor left to place; they stay in the history as they were.
        let acme = d.inner.lock().unwrap().store.get("team").unwrap().map(|t| serde_json::from_str(&t).unwrap());
        d.inner.lock().unwrap().team = acme;
        let mut just = from_bob(&d, "api");
        taken(&d, &mut just);
        drop(d);
        let (back, _) = daemon_at(&dir);
        back.inner.lock().unwrap().team = Some(other);
        let b1 = back.register(Some(9), reg("codex:b1", "/work/api"), GitInfo::default()).unwrap();
        assert!(left(&back).is_empty());
        for id in [&picking.id, &just.id] {
            back.dispatch(id).await.unwrap();
        }
        assert!(unread(&back, &b1.address).is_empty());
        assert_eq!(
            (record(&back, &picking.id).status, record(&back, &just.id).status),
            ("routing".into(), "received".into())
        );
        drop(back);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn hook(agent: &str, id: &str, event: &str, cwd: &str) -> HookCall {
        HookCall {
            agent: agent.into(),
            event: event.into(),
            session_id: id.into(),
            cwd: Some(cwd.into()),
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

    /// Leave automatic pushes pending while the test supplies the host's delivery and model-read evidence.
    fn hold_mail(d: &Daemon, key: &str, codex_pid: u32) {
        let mut g = d.inner.lock().unwrap();
        let l = g.live.get_mut(key).unwrap();
        l.push_failed = true;
        if l.reg.agent == "codex" {
            l.reg.pid = Some(codex_pid);
        }
    }

    /// Claude confirms its hook output; interactive Codex processes the queued visible message in its next turn.
    async fn read_mail(d: &Arc<Daemon>, agent: &str, sid: &str, cwd: &str, ids: &[String]) {
        let key = format!("{agent}:{sid}");
        let tool = d.hook(hook(agent, sid, "tool", cwd)).await.unwrap();
        if agent == "codex" {
            assert!(tool.ids.is_empty() && tool.text.is_none(), "queued bodies must not arrive through hooks");
            let mut g = d.inner.lock().unwrap();
            for id in ids {
                assert_eq!(g.store.record_by_id(id).unwrap().unwrap().delivery_method.as_deref(), Some("codex_queue"));
            }
            let before = d.transcript_end(&g, &key);
            d.handed(
                &mut g,
                &key,
                ids,
                Some("codex_queue"),
                &Why::new("handed_queue", "test Codex accepted the visible messages"),
                before,
            )
            .unwrap();
            for id in ids {
                g.store
                    .status(
                        id,
                        "seen_by_model",
                        util::now_ms(),
                        &Why::new("seen_in_transcript", "test Codex processed its visible message"),
                    )
                    .unwrap();
            }
        } else {
            let mut actual = tool.ids.clone();
            let mut expected = ids.to_vec();
            actual.sort();
            expected.sort();
            assert_eq!(actual, expected);
            d.handle(10, Request::Delivered { key, ids: tool.ids, via: Some("hook".into()) }).await.unwrap();
        }
    }

    #[tokio::test]
    async fn an_idle_opencode_session_is_given_only_what_may_wake_it() {
        let sleepy = Project { wake: false, ..project("/work/web", None) };
        let (d, bob) = daemon_with(vec![project("/work/api", None), sleepy]);
        let terminal = SessionReg { agent: "cli".into(), name: Some("terminal".into()), ..reg("cli:terminal", "/") };
        d.register(Some(9), terminal, GitInfo::default()).unwrap();
        // opencode's plugin asks for mail when its session is idle, and what it gets starts a turn.
        d.hook(hook("opencode", "o1", "stop", "/work/web")).await.unwrap();
        let name = d.inner.lock().unwrap().live["opencode:o1"].name.clone();
        let fyi = from_bob(&d, &name);
        d.receive(bob.public(), fyi.clone()).unwrap();
        let poll = d.hook(hook("opencode", "o1", "stop", "/work/web")).await.unwrap();
        assert_eq!(poll.text, None);
        // The person's own message wakes it as they ask.
        let mine =
            d.send("cli:terminal".into(), &d.addr(&name), "ping", None, true, false, None, Vec::new()).await.unwrap();
        let poll = d.hook(hook("opencode", "o1", "stop", "/work/web")).await.unwrap();
        assert_eq!(poll.ids, mine.ids);
        // bob's FYI is still there for the session to ask for.
        assert!(unread(&d, &d.addr(&name)).contains(&fyi.id));
    }

    #[tokio::test]
    async fn a_turn_ending_with_a_teammates_request_unanswered_is_held_up_once_to_answer_it() {
        let (mut codex, _) = agent::running_codex();
        let (d, bob) = daemon();
        for (n, (agent, sid)) in [(agent::CLAUDE_CODE, "s1"), ("codex", "t1")].into_iter().enumerate() {
            let key = format!("{agent}:{sid}");
            let delivered = |ids: Vec<String>| {
                let (d, key) = (d.clone(), key.clone());
                async move { d.handle(10 + n as u64, Request::Delivered { key, ids, via: Some("hook".into()) }).await }
            };
            // A session takes bob's request and his answer to something it asked earlier (or a follow-up, taken for
            // one). Claude reads hook context; Codex reads its native queued message in its next turn.
            d.hook(hook(agent, sid, "prompt", "/work/web")).await.unwrap();
            hold_mail(&d, &key, codex.id());
            let name = d.inner.lock().unwrap().live[&key].name.clone();
            let ask = from_bob(&d, &name);
            let answer = Message { reply_to: Some(Ulid::generate().to_string()), ..from_bob(&d, &name) };
            let fyi = Message { wake: false, ..from_bob(&d, &name) };
            for m in [&ask, &answer, &fyi] {
                d.receive(bob.public(), m.clone()).unwrap();
            }
            read_mail(&d, agent, sid, "/work/web", &[ask.id.clone(), answer.id.clone()]).await;
            // Its turn ends with both unanswered: held up once, to answer what asks something, its FYI handed over as
            // well (which asks for nothing).
            let stop = d.hook(hook(agent, sid, "stop", "/work/web")).await.unwrap();
            let text = stop.text.unwrap();
            assert!(text.contains("Starling 待回复："), "{text}");
            for m in [&ask, &answer] {
                assert!(text.contains(&format!("{} from bob/web-codex (\"about the token format\")", m.id)), "{text}");
            }
            assert!(text.contains("无需回复的消息可跳过"), "{text}");
            assert!(!text.contains(&format!("{} from bob/web-codex (", fyi.id)), "{text}");
            assert_eq!(stop.ids, vec![fyi.id.clone()]);
            assert_eq!(d.inner.lock().unwrap().live[&key].status.as_ref().unwrap().0, "busy", "its turn goes on");
            delivered(stop.ids).await.unwrap();
            // Still unanswered at the end of the turn it went on with: not again.
            let again = d.hook(hook(agent, sid, "stop", "/work/web")).await.unwrap();
            assert_eq!((again.text, again.ids), (None, Vec::new()));
            assert_eq!(d.inner.lock().unwrap().live[&key].status.as_ref().unwrap().0, "idle");
            // A request it answered before its turn ended: nothing to say.
            let later = from_bob(&d, &name);
            d.receive(bob.public(), later.clone()).unwrap();
            read_mail(&d, agent, sid, "/work/web", std::slice::from_ref(&later.id)).await;
            let why = Why::new("reply_sent", "reply accepted for delivery: 01R");
            d.inner.lock().unwrap().store.status(&later.id, "replied", util::now_ms(), &why).unwrap();
            assert_eq!(d.hook(hook(agent, sid, "stop", "/work/web")).await.unwrap().text, None);
        }
        let _ = codex.kill();
        let _ = codex.wait();
    }

    #[tokio::test]
    async fn replies_to_this_sessions_messages_need_no_stop_reminder() {
        let (mut codex, _) = agent::running_codex();
        for agent in [agent::CLAUDE_CODE, "codex"] {
            let (d, bob) = daemon();
            Arc::make_mut(&mut d.cfg.write().unwrap()).new_session.off = vec!["api".into(), "web".into()];
            let key = format!("{agent}:s1");
            d.hook(hook(agent, "s1", "prompt", "/work/api")).await.unwrap();
            hold_mail(&d, &key, codex.id());
            let (name, address) = {
                let g = d.inner.lock().unwrap();
                (g.live[&key].name.clone(), d.addr(&g.live[&key].name))
            };
            let mut mine = Message { from: address, to: "bob/site".into(), ..from_bob(&d, "x") };
            {
                let g = d.inner.lock().unwrap();
                let context = RecordContext {
                    direction: Direction::Outgoing,
                    team: g.team.as_ref().map(|t| t.id.clone()),
                    sender_machine: Some(d.machine.clone()),
                    sender_key: Some(d.own_key()),
                    recipient_machine: Some("xps".into()),
                    requested_recipient: mine.to.clone(),
                    sender_project: Some("api".into()),
                    recipient_project: None,
                };
                g.store.record(&mut mine, false, false, &context).unwrap();
            }
            let answer = Message {
                reply_to: Some(mine.id.clone()),
                body: "the port is 8080; please also rerun the migration".into(),
                ..from_bob(&d, "api")
            };
            let new_request = from_bob(&d, "api");
            let followup = Message { reply_to: Some(answer.id.clone()), ..from_bob(&d, &name) };
            let new_followup = Message { reply_to: Some(new_request.id.clone()), ..from_bob(&d, &name) };
            for m in [&answer, &new_request, &followup, &new_followup] {
                d.receive(bob.public(), m.clone()).unwrap();
            }
            assert!(record(&d, &new_request.id).message.reply_to.is_none());
            assert_eq!(record(&d, &new_request.id).root_id, new_request.id);
            {
                let g = d.inner.lock().unwrap();
                assert!(g.store.reply_from_sender(&answer.id).unwrap());
                assert!(g.store.reply_from_sender(&followup.id).unwrap());
                assert!(!g.store.reply_from_sender(&new_request.id).unwrap());
                assert!(g.store.reply_from_sender(&new_followup.id).unwrap());
            }
            read_mail(
                &d,
                agent,
                "s1",
                "/work/api",
                &[answer.id.clone(), new_request.id.clone(), followup.id.clone(), new_followup.id.clone()],
            )
            .await;
            let text = d.hook(hook(agent, "s1", "stop", "/work/api")).await.unwrap().text.unwrap();
            assert!(!text.contains(&answer.id) && !text.contains(&followup.id), "{text}");
            // A new request and its own follow-up need a reply, even after an earlier exchange.
            assert!(text.contains(&new_request.id) && text.contains(&new_followup.id), "{text}");
            assert_eq!(d.hook(hook(agent, "s1", "stop", "/work/api")).await.unwrap().text, None);
        }
        let _ = codex.kill();
        let _ = codex.wait();
    }

    #[tokio::test]
    async fn local_project_requests_only_keep_explicit_reply_links() {
        let (mut codex, _) = agent::running_codex();
        for agent in [agent::CLAUDE_CODE, "codex"] {
            for explicit in [false, true] {
                let (d, _) = daemon();
                Arc::make_mut(&mut d.cfg.write().unwrap()).new_session.off = vec!["api".into(), "web".into()];
                let key = format!("{agent}:s1");
                d.hook(hook(agent, "s1", "prompt", "/work/api")).await.unwrap();
                hold_mail(&d, &key, codex.id());
                let web = SessionReg { agent: "cursor".into(), ..reg("cursor:w1", "/work/web") };
                d.register(Some(2), web, GitInfo::default()).unwrap();
                let old = d
                    .send(key.clone(), &format!("{}/web", d.person), "previous FYI", None, false, false, None, vec![])
                    .await
                    .unwrap()
                    .ids[0]
                    .clone();
                let request = d
                    .send(
                        "cursor:w1".into(),
                        &format!("{}/api", d.person),
                        "please rerun the migration and report back",
                        explicit.then(|| old.clone()),
                        true,
                        false,
                        None,
                        vec![],
                    )
                    .await
                    .unwrap()
                    .ids[0]
                    .clone();
                let r = record(&d, &request);
                assert_eq!(r.message.reply_to.as_deref(), explicit.then_some(old.as_str()));
                assert_eq!(r.selection.as_deref(), Some(if explicit { "reply" } else { "only_session" }));
                assert_eq!(r.root_id, if explicit { old.clone() } else { request.clone() });
                assert_eq!(d.inner.lock().unwrap().store.reply_from_sender(&request).unwrap(), explicit);
                read_mail(&d, agent, "s1", "/work/api", std::slice::from_ref(&request)).await;
                let stop = d.hook(hook(agent, "s1", "stop", "/work/api")).await.unwrap();
                if explicit {
                    assert_eq!(stop.text, None);
                } else {
                    assert!(stop.text.unwrap().contains(&request));
                }
                assert_eq!(d.hook(hook(agent, "s1", "stop", "/work/api")).await.unwrap().text, None);
            }
        }
        let _ = codex.kill();
        let _ = codex.wait();
    }

    #[tokio::test]
    async fn a_new_request_after_an_old_exchange_stays_independent_and_is_reminded_once() {
        let (mut codex, _) = agent::running_codex();
        for agent in [agent::CLAUDE_CODE, "codex"] {
            for project_address in [false, true] {
                for fyi in [false, true] {
                    let (d, bob) = daemon();
                    Arc::make_mut(&mut d.cfg.write().unwrap()).new_session.off = vec!["api".into(), "web".into()];
                    let key = format!("{agent}:s1");
                    d.hook(hook(agent, "s1", "prompt", "/work/api")).await.unwrap();
                    hold_mail(&d, &key, codex.id());
                    let name = d.inner.lock().unwrap().live[&key].name.clone();
                    let mut old = Message {
                        from: d.addr(&name),
                        to: "bob/web-codex".into(),
                        wake: !fyi,
                        sent_at: util::now_ms() - 24 * 3_600_000,
                        ..from_bob(&d, "x")
                    };
                    {
                        let g = d.inner.lock().unwrap();
                        let context = RecordContext {
                            direction: Direction::Outgoing,
                            team: g.team.as_ref().map(|t| t.id.clone()),
                            sender_machine: Some(d.machine.clone()),
                            sender_key: Some(d.own_key()),
                            recipient_machine: Some("xps".into()),
                            requested_recipient: old.to.clone(),
                            sender_project: Some("api".into()),
                            recipient_project: None,
                        };
                        g.store.record(&mut old, false, false, &context).unwrap();
                        if !fyi {
                            g.store
                                .status(
                                    &old.id,
                                    "replied",
                                    util::now_ms(),
                                    &Why::new("reply_received", "answered yesterday"),
                                )
                                .unwrap();
                        }
                    }
                    let request = Message {
                        body: "please rerun the migration and tell me when it finishes".into(),
                        ..from_bob(&d, if project_address { "api" } else { &name })
                    };
                    d.receive(bob.public(), request.clone()).unwrap();
                    assert!(record(&d, &request.id).message.reply_to.is_none());
                    assert_eq!(record(&d, &request.id).root_id, request.id);
                    assert!(!d.inner.lock().unwrap().store.reply_from_sender(&request.id).unwrap());
                    read_mail(&d, agent, "s1", "/work/api", std::slice::from_ref(&request.id)).await;
                    let text = d.hook(hook(agent, "s1", "stop", "/work/api")).await.unwrap().text.unwrap();
                    assert!(text.contains(&format!("Starling 待回复：{}", request.id)), "{text}");
                    assert_eq!(d.hook(hook(agent, "s1", "stop", "/work/api")).await.unwrap().text, None);
                }
            }
        }
        let _ = codex.kill();
        let _ = codex.wait();
    }

    #[tokio::test]
    async fn stop_reminders_are_once_per_message_even_after_redelivery_and_restart() {
        let (mut codex, _) = agent::running_codex();
        for agent in [agent::CLAUDE_CODE, "codex"] {
            let dir = std::env::temp_dir().join(format!("reason-network-reminder-{}", Ulid::generate()));
            std::fs::create_dir_all(&dir).unwrap();
            let (d, bob) = daemon_at(&dir);
            Arc::make_mut(&mut d.cfg.write().unwrap()).new_session.off = vec!["api".into(), "web".into()];
            let key = format!("{agent}:s1");
            d.hook(hook(agent, "s1", "prompt", "/work/api")).await.unwrap();
            hold_mail(&d, &key, codex.id());
            let name = d.inner.lock().unwrap().live[&key].name.clone();
            let request = from_bob(&d, &name);
            let no_reply = from_bob(&d, &name);
            let fyi = Message { wake: false, ..from_bob(&d, &name) };
            for m in [&request, &no_reply, &fyi] {
                d.receive(bob.public(), m.clone()).unwrap();
            }
            read_mail(&d, agent, "s1", "/work/api", &[request.id.clone(), no_reply.id.clone()]).await;
            d.inner.lock().unwrap().store.set_no_reply(std::slice::from_ref(&no_reply.id), true).unwrap();
            let stop = d.hook(hook(agent, "s1", "stop", "/work/api")).await.unwrap();
            let text = stop.text.unwrap();
            assert!(text.contains(&format!("Starling 待回复：{}", request.id)), "{text}");
            assert!(!text.contains(&no_reply.id), "{text}");
            assert!(!text.contains(&format!("{} from bob/web-codex (", fyi.id)), "{text}");
            d.handle(10, Request::Delivered { key: key.clone(), ids: stop.ids, via: Some("hook".into()) })
                .await
                .unwrap();
            // Repeated delivery acknowledgements must not re-arm the reminder.
            d.owe(&mut d.inner.lock().unwrap(), &key, std::slice::from_ref(&request.id));
            assert_eq!(d.hook(hook(agent, "s1", "stop", "/work/api")).await.unwrap().text, None);
            drop(d);
            let (back, _) = daemon_at(&dir);
            Arc::make_mut(&mut back.cfg.write().unwrap()).new_session.off = vec!["api".into(), "web".into()];
            back.hook(hook(agent, "s2", "prompt", "/work/api")).await.unwrap();
            let other = format!("{agent}:s2");
            back.owe(&mut back.inner.lock().unwrap(), &other, std::slice::from_ref(&request.id));
            assert_eq!(back.hook(hook(agent, "s2", "stop", "/work/api")).await.unwrap().text, None);
            assert_eq!(
                record(&back, &request.id)
                    .timeline
                    .iter()
                    .filter(|s| s.evidence_kind.as_deref() == Some("stop_reminder"))
                    .count(),
                1
            );
            drop(back);
            let _ = std::fs::remove_dir_all(&dir);
        }
        let _ = codex.kill();
        let _ = codex.wait();
    }

    #[tokio::test]
    async fn a_request_its_host_holds_back_is_brought_up_at_an_end_of_turn_after_it_is_let_in() {
        let (d, bob) = daemon();
        let (key, now) = (format!("{}:s1", agent::CLAUDE_CODE), util::now_ms());
        d.hook(hook(agent::CLAUDE_CODE, "s1", "prompt", "/work/web")).await.unwrap();
        d.inner.lock().unwrap().live.get_mut(&key).unwrap().push_failed = true;
        let name = d.inner.lock().unwrap().live[&key].name.clone();
        let ask = from_bob(&d, &name);
        d.receive(bob.public(), ask.clone()).unwrap();
        let tool = d.hook(hook(agent::CLAUDE_CODE, "s1", "tool", "/work/web")).await.unwrap();
        d.handle(10, Request::Delivered { key: key.clone(), ids: tool.ids, via: Some("hook".into()) }).await.unwrap();
        let status = |s: &str, code: &'static str, at: i64| {
            let why = Why::new(code, s);
            d.inner.lock().unwrap().store.status(&ask.id, s, at, &why).unwrap();
        };
        // Claude Code holds it for its user: a turn ending meanwhile says nothing of it, which its model hasn't seen.
        status("held_by_host", "held_by_claude", now + 1);
        let stop = || d.hook(hook(agent::CLAUDE_CODE, "s1", "stop", "/work/web"));
        assert_eq!(stop().await.unwrap().text, None);
        assert_eq!(stop().await.unwrap().text, None);
        // Let in (its user approved it): the next end of a turn with it unanswered brings it up, once.
        status("seen_by_model", "seen_in_transcript", now + 2);
        let text = stop().await.unwrap().text.unwrap_or_default();
        assert!(text.contains(&format!("Starling 待回复：{}", ask.id)), "{text}");
        assert_eq!(stop().await.unwrap().text, None);
    }

    #[tokio::test]
    async fn an_fyi_says_it_is_held_here_and_what_hands_it_to_the_session() {
        let sleepy = Project { wake: false, ..project("/work/web", None) };
        let (d, bob) = daemon_with(vec![project("/work/api", None), sleepy]);
        let held = format!("queued as FYI, held on {} for the session: it isn't woken; ", d.machine);
        let fyi = |d: &Arc<Daemon>, to: &str| {
            let m = from_bob(d, to);
            let (state, note) = d.receive(bob.public(), m.clone()).unwrap();
            let method = d.inner.lock().unwrap().store.record_by_id(&m.id).unwrap().unwrap().delivery_method;
            (state, note, method)
        };
        // A Claude Code session with its reason-network mcp, and no hooks: only asking for its mail gets it.
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        d.conns.lock().unwrap().insert(7, tx);
        let claude = SessionReg {
            agent: agent::CLAUDE_CODE.into(),
            agent_session_id: Some("s1".into()),
            tier: Tier::Push,
            ..reg("claude-code:s1", "/work/web")
        };
        let name = d.register(Some(7), claude, GitInfo::default()).unwrap().name;
        let (state, note, method) = fyi(&d, &name);
        assert_eq!(state, "queued");
        assert_eq!(note, format!("{held}it only sees it when it checks its inbox (it has no Starling hooks)"));
        assert_eq!(method.as_deref(), Some("pull"));
        // Once its own hooks have called, they hand it over at its next pause.
        d.hook(hook(agent::CLAUDE_CODE, "s1", "stop", "/work/web")).await.unwrap();
        let (_, note, method) = fyi(&d, &name);
        assert_eq!(note, format!("{held}it gets it when its current turn ends or at its next prompt"));
        assert_eq!(method.as_deref(), Some("hooks"));
        // A Cursor chat, known only by its hooks: the same.
        d.hook(hook("cursor", "c1", "prompt", "/work/web")).await.unwrap();
        let chat = d.inner.lock().unwrap().live["cursor:c1"].name.clone();
        let (_, note, _) = fyi(&d, &chat);
        assert!(note.ends_with("it gets it when its current turn ends or at its next prompt"), "{note}");
    }

    #[tokio::test]
    async fn the_persons_group_message_from_another_of_their_machines_skips_projects_no_one_session_takes() {
        let (d, bob) = daemon();
        let pad = SecretKey::generate();
        let mut team = d.inner.lock().unwrap().team.clone().unwrap();
        team.put_member(&d.key, pad.public(), &d.person, "pad", true);
        d.inner.lock().unwrap().team = Some(team);
        let a1 = d.register(Some(1), reg("codex:a1", "/work/api"), GitInfo::default()).unwrap();
        let group = |to: &str| Message {
            from: format!("{}/terminal", d.person),
            from_project: None,
            via: Some("*".into()),
            body: format!("standup {}", Ulid::generate()),
            ..from_bob(&d, to)
        };
        // web, with no session: skipped, as the person hears; nothing kept, nothing in the inbox, nothing on screen.
        let m = group("web");
        let (state, note) = d.receive(pad.public(), m.clone()).unwrap();
        assert_eq!(state, "skipped");
        let want = format!("skipped: no one session of web on {} to take it (no session of web is online)", d.machine);
        assert!(note.starts_with(&want), "{note}");
        assert!(d.inner.lock().unwrap().store.record_by_id(&m.id).unwrap().is_none());
        assert!(inbox(&d).await.is_empty());
        assert!(!d.popped.lock().unwrap().iter().any(|(_, b)| b.contains(&m.body)));
        // api, with one session: to it.
        let m = group("api");
        assert_ne!(d.receive(pad.public(), m.clone()).unwrap().0, "skipped");
        assert_eq!(unread(&d, &a1.address), std::slice::from_ref(&m.id));
        // api, with two, sessions picked for messages several could take: skipped, and none picked.
        d.register(Some(2), reg("codex:a2", "/work/api/docs"), GitInfo::default()).unwrap();
        *d.picker.lock().unwrap() = super::super::choose::Picker {
            choice: Some(Choice::Session { key: "codex:a2".into(), reason: Why::new("model_picked", "x") }),
            ..Default::default()
        };
        let (state, note) = d.receive(pad.public(), group("api")).unwrap();
        assert_eq!(state, "skipped");
        assert!(note.contains("(2 sessions of api are online)"), "{note}");
        assert!(d.picker.lock().unwrap().asked.is_empty());
        // A teammate's from their terminal goes as any of theirs: web's waits in the inbox.
        let theirs = Message { from: "bob/terminal".into(), via: Some("*".into()), ..from_bob(&d, "web") };
        assert_eq!(d.receive(bob.public(), theirs).unwrap().0, "inbox");
    }

    /// Where a message for a session of web comes from, as `effective_wake` tells them apart.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Source {
        /// bob's.
        Teammate,
        /// bob's, sent as an FYI.
        TeammatesFyi,
        /// The person's, from another of their machines.
        OwnElsewhere,
        /// The person's, from their terminal here.
        OwnHere,
        /// The person's, from their terminal here, as an FYI.
        OwnFyi,
        /// bob's, waiting in the inbox, handed to the session by the person.
        Handed,
    }

    /// The ways a message comes to a session.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Way {
        /// Handed over as it comes (`Handed`: as the person hands it over).
        Arrival,
        /// Held for the person's approval, then approved.
        Approval,
        /// To the project, whose session for it is picked in the background.
        Picked,
        /// Taken just before the daemon stopped, placed once it is back.
        Recovered,
        /// Waiting for the session while it is away; it comes back.
        Reconnect,
        /// Waiting for a Cursor session: its hook mid-turn.
        MidTurn,
        /// Waiting for an opencode session: its plugin's poll while it is idle.
        IdlePoll,
        /// Pushed but not taken, then pushed again (a wait in check_inbox given up on; Reason's sync does the same).
        PushAgain,
    }

    /// The ids pushed into a Claude Code session through its client connection since the last look.
    fn pushed(rx: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> Vec<String> {
        let mut ids = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            let Event::Deliver { ids: more, .. } = serde_json::from_str(&ev).unwrap() else {
                panic!("expected Event::Deliver");
            };
            ids.extend(more);
        }
        ids
    }

    /// Records `m`, to the project called `project`, as a daemon here does just before it places it: from `machine`.
    fn taken_from(d: &Daemon, m: &mut Message, machine: &str, project: &str) {
        let g = d.inner.lock().unwrap();
        let mut context =
            d.message_context(&g, m, Direction::Incoming, Some(machine.into()), Some(d.machine.clone()), m.to.clone());
        context.recipient_project = Some(project.into());
        g.store.record(m, false, false, &context).unwrap();
    }

    /// Whether a message from `source` wakes a session of web that it comes to by `way`, web letting teammates wake its
    /// sessions or not (`wakes`). None where that way doesn't take such a message.
    async fn woken(way: Way, source: Source, wakes: bool) -> Option<bool> {
        use Source::*;
        use Way::*;
        let applies = match way {
            Approval | Recovered => matches!(source, Teammate | TeammatesFyi | OwnElsewhere),
            Picked => source != Handed,
            _ => true,
        };
        if !applies {
            return None;
        }
        let web = Project { wake: wakes, ..project("/work/web", None) };
        let (d, bob) = daemon_with(vec![project("/work/api", None), web]);
        let pad = SecretKey::generate();
        {
            let mut g = d.inner.lock().unwrap();
            let mut team = g.team.clone().unwrap();
            team.put_member(&d.key, pad.public(), &d.person, "pad", true);
            g.team = Some(team);
        }
        let terminal = SessionReg { agent: "cli".into(), name: Some("terminal".into()), ..reg("cli:terminal", "/") };
        d.register(Some(9), terminal, GitInfo::default()).unwrap();
        // bob's for the inbox: there before any session of web.
        let waiting = from_bob(&d, "web");
        if source == Handed {
            assert_eq!(d.receive(bob.public(), waiting.clone()).unwrap().0, "inbox");
        }
        // The session the message is for: a Claude Code one, pushed into through its client connection, unless the way
        // is a hook's.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        d.conns.lock().unwrap().insert(7, tx);
        let claude = || SessionReg {
            agent: agent::CLAUDE_CODE.into(),
            agent_session_id: Some("s1".into()),
            tier: Tier::Push,
            ..reg("claude-code:s1", "/work/web")
        };
        let key = match way {
            MidTurn => {
                d.hook(hook("cursor", "c1", "prompt", "/work/web")).await.unwrap();
                "cursor:c1"
            }
            IdlePoll => {
                d.hook(hook("opencode", "o1", "stop", "/work/web")).await.unwrap();
                "opencode:o1"
            }
            _ => {
                d.register(Some(7), claude(), GitInfo::default()).unwrap();
                "claude-code:s1"
            }
        };
        let address = d.addr(&d.inner.lock().unwrap().live[key].name);
        let name = address.split_once('/').unwrap().1.to_string();
        if way == Picked {
            d.register(Some(2), reg("codex:w2", "/work/web/ui"), GitInfo::default()).unwrap();
            *d.picker.lock().unwrap() = super::super::choose::Picker {
                choice: Some(Choice::Session { key: key.into(), reason: Why::new("model_picked", "x") }),
                ..Default::default()
            };
        }
        if way == Approval {
            let mut cfg = (*d.cfg()).clone();
            cfg.inbound.people.insert("bob".into(), crate::config::Policy::Hold);
            cfg.inbound.people.insert(d.person.clone(), crate::config::Policy::Hold);
            d.set_config(cfg);
        }
        // Away when it comes (handed over by the person: just after, before it took it).
        if way == Reconnect && source != Handed {
            d.inner.lock().unwrap().live.remove(key);
        }
        let to = if way == Picked { "web".to_string() } else { name.clone() };
        let id = match source {
            Handed => {
                d.inbox_assign(&waiting.id, &address).await.unwrap();
                waiting.id.clone()
            }
            OwnHere | OwnFyi => {
                let fyi = source == OwnFyi;
                let target = d.addr(&to);
                let sent = d.send("cli:terminal".into(), &target, "hi", None, !fyi, false, None, Vec::new());
                sent.await.unwrap().ids[0].clone()
            }
            _ => {
                let mut m = match source {
                    TeammatesFyi => Message { wake: false, ..from_bob(&d, &to) },
                    OwnElsewhere => {
                        Message { from: format!("{}/pad-codex", d.person), from_project: None, ..from_bob(&d, &to) }
                    }
                    _ => from_bob(&d, &to),
                };
                let from = if source == OwnElsewhere { pad.public() } else { bob.public() };
                if way == Recovered {
                    m.to = d.addr("web");
                    taken_from(&d, &mut m, if source == OwnElsewhere { "pad" } else { "xps" }, "web");
                    d.resume(left(&d)).await;
                } else {
                    let (state, _) = d.receive(from, m.clone()).unwrap();
                    if way == Approval {
                        assert_eq!(state, "held");
                        d.settle(std::slice::from_ref(&m.id), true).unwrap();
                    }
                }
                m.id
            }
        };
        if way == Picked {
            placed(&d, &id).await;
        }
        let now = || d.inner.lock().unwrap().in_flight.clear();
        Some(match way {
            Arrival | Approval | Picked | Recovered => pushed(&mut rx).contains(&id),
            Reconnect => {
                if source == Handed {
                    // It went before the push was taken.
                    now();
                    d.inner.lock().unwrap().live.remove(key);
                }
                pushed(&mut rx);
                d.register(Some(7), claude(), GitInfo::default()).unwrap();
                pushed(&mut rx).contains(&id)
            }
            MidTurn => d.hook(hook("cursor", "c1", "tool", "/work/web")).await.unwrap().ids.contains(&id),
            IdlePoll => d.hook(hook("opencode", "o1", "stop", "/work/web")).await.unwrap().ids.contains(&id),
            PushAgain => {
                now();
                pushed(&mut rx);
                d.stop_waiting(7, key).await;
                pushed(&mut rx).contains(&id)
            }
        })
    }

    #[tokio::test]
    async fn whether_a_message_wakes_its_session_is_decided_one_way_on_every_way_in() {
        use Source::*;
        use Way::*;
        let ways = [Arrival, Approval, Picked, Recovered, Reconnect, MidTurn, IdlePoll, PushAgain];
        let sources = [Teammate, TeammatesFyi, OwnElsewhere, OwnHere, OwnFyi, Handed];
        let mut tried = 0;
        for way in ways {
            for source in sources {
                for wakes in [true, false] {
                    // An FYI never; the person's own, or theirs to hand over, always; a teammate's as web says.
                    let want = match source {
                        TeammatesFyi | OwnFyi => false,
                        OwnElsewhere | OwnHere | Handed => true,
                        Teammate => wakes,
                    };
                    if let Some(got) = woken(way, source, wakes).await {
                        assert_eq!(got, want, "{way:?}, {source:?}, web wakes: {wakes}");
                        tried += 1;
                    }
                }
            }
        }
        assert_eq!(tried, 2 * (8 * 6 - 3 * 2 - 1));
    }

    #[tokio::test]
    async fn a_projects_wake_setting_counts_as_it_is_when_a_message_would_wake_its_session() {
        let (d, bob) = daemon();
        let set = |wake: bool| {
            let mut cfg = (*d.cfg()).clone();
            cfg.projects.iter_mut().find(|p| p.path == "/work/web").unwrap().wake = wake;
            d.set_config(cfg);
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        d.conns.lock().unwrap().insert(7, tx);
        let claude = || SessionReg {
            agent: agent::CLAUDE_CODE.into(),
            agent_session_id: Some("s1".into()),
            tier: Tier::Push,
            ..reg("claude-code:s1", "/work/web")
        };
        let s = d.register(Some(7), claude(), GitInfo::default()).unwrap();
        let name = s.address.split_once('/').unwrap().1.to_string();
        // Away while web lets teammates wake its sessions: bob's message waits. Waking is turned off before it comes
        // back: not woken. Turned on again: pushed the next time its mail is.
        d.inner.lock().unwrap().live.remove("claude-code:s1");
        let away = from_bob(&d, &name);
        d.receive(bob.public(), away.clone()).unwrap();
        set(false);
        d.register(Some(7), claude(), GitInfo::default()).unwrap();
        assert!(pushed(&mut rx).is_empty());
        set(true);
        d.stop_waiting(7, "claude-code:s1").await;
        assert_eq!(pushed(&mut rx), std::slice::from_ref(&away.id));
        // Held for approval while web wakes; waking turned off; approved; the session comes back: never woken, and
        // there for it to read at its next pause.
        d.inner.lock().unwrap().in_flight.clear();
        d.inner.lock().unwrap().store.mark_read(std::slice::from_ref(&away.id), util::now_ms()).unwrap();
        let mut cfg = (*d.cfg()).clone();
        cfg.inbound.people.insert("bob".into(), crate::config::Policy::Hold);
        d.set_config(cfg);
        let held = from_bob(&d, &name);
        assert_eq!(d.receive(bob.public(), held.clone()).unwrap().0, "held");
        set(false);
        d.settle(std::slice::from_ref(&held.id), true).unwrap();
        d.inner.lock().unwrap().live.remove("claude-code:s1");
        d.register(Some(7), claude(), GitInfo::default()).unwrap();
        assert!(pushed(&mut rx).is_empty());
        assert_eq!(unread(&d, &s.address), std::slice::from_ref(&held.id));
        // The sender's own flag stays as it came: the setting is asked each time, not written over it.
        assert!(d.inner.lock().unwrap().store.message(&held.id).unwrap().unwrap().wake);
    }
}
