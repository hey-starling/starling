//! A session of its own for a message no open session of its project takes: none is open, or the model picking one
//! found none fits. It is started in the project's folder, in the background, as its person would start one: their own
//! settings, Reason Network's tools and hooks among them, and their permissions, nothing more. The message is its first
//! prompt; from then on it is a session like any other, answering with Reason Network's tools, and its person can
//! resume it in their agent. What else comes in that exchange goes to it too, and resumes it once it has ended
//! (`followed`). A person has only so many started (`PER_SENDER`), and only so many run at once (`RUNNING`); past
//! that, the message waits in the inbox, saying why.
//!
//! Codex runs it through its app-server, as its desktop app runs a thread (`codex-turn`, `codex::app_server`), so the app
//! lists it and its person can go on in it there; Claude Code runs it as `claude -p`. Each ends with its turn. Claude
//! Code's is resumed the same way; Codex's as any Codex thread offline here is, whoever started it (`offline`). Either
//! may be resumed by its person (`codex resume <id>`, `claude --resume <id>`). Neither asks for approval with nobody
//! there to give it:
//! Codex runs with approvals off, in the sandbox its config gives (writing in the project when that is trusted, else
//! reading only), Claude Code in its person's permission mode, where what would ask is refused. Either way the session
//! says in its answer what its person has to do.
//!
//! Not for a message its sender sent as an FYI, one a project doesn't let wake its sessions (starting one spends its
//! person's tokens, as waking one does), a group message, or one from a session started for a message, here (whose
//! exchange it is) or on the sender's machine (`Message::from_started`): two such sessions, nobody watching either,
//! would keep each other going. Nor is a Claude Code one resumed more than `RESUMES` times in an hour: past that, what
//! comes for it waits in the inbox, and its person hears so.

use super::{Daemon, Inner, log, offline, route::Route, sessions::Said};
use crate::{
    config::Project,
    hosts::agent,
    proto::{Message, MessageRecord, SessionReg, Tier},
    render,
    store::{ConvState, MessageRoute, Remembered, Why},
    util,
};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

/// How many sessions started here may run at once, and how many one person's messages may start in an hour.
const RUNNING: usize = 3;
const PER_SENDER: usize = 3;
const PER_SENDER_MS: i64 = 3_600_000;
/// How long Codex may take to say which thread it started.
const THREAD_WAIT: Duration = Duration::from_secs(60);
/// How far up its chain of replies a message is followed to the exchange it goes on.
pub(super) const CHAIN: usize = 20;
/// Where each session started here is kept (in `kv`), by its key; and, by each message's id, the started session it went
/// to or came from.
const STARTED: &str = "started:";
const MESSAGE: &str = "started-message:";
/// And, by each message's id, the started session that sent it: one it sends never starts another, whenever it is placed.
const SENT: &str = "started-sent:";
/// By each message's id, the address of the session that sent it, when its machine says that session was started for a
/// message (`Message::from_started`).
const FROM: &str = "started-from:";
/// How often in an hour (`RESUMES_MS`) one started session may be resumed, and when it was (by its key, a list of ms).
const RESUMES: usize = 6;
const RESUMES_MS: i64 = 3_600_000;
const RESUMED: &str = "started-resumed:";
/// The reason a started session isn't resumed again (`RESUMES`).
const RESUME_LIMIT: &str = "new_session_resume_limit";
/// How long a started session's own MCP server may keep it on here after its agent has ended.
const LINGER_STEPS: u32 = 50;
const LINGER_STEP: Duration = Duration::from_millis(100);

#[cfg(all(test, unix))]
mod inbox_tests;

/// Variables an agent sets for what runs inside it: a session started from a daemon that was itself started in one
/// (a developer's) mustn't take that session's for its own.
const AGENT_VARS: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_PID",
    "CODEX_THREAD_ID",
    "CODEX_SESSION_ID",
    "REASON_NETWORK_SESSION",
    "REASON_NETWORK_PICKING",
];

/// The agents a session can be started in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Agent {
    Codex,
    Claude,
    Agy,
    Cursor,
}

impl Agent {
    fn named(name: &str) -> Option<Agent> {
        match name {
            "codex" => Some(Agent::Codex),
            "claude" | agent::CLAUDE_CODE => Some(Agent::Claude),
            agent::AGY => Some(Agent::Agy),
            "cursor" | "cursor-agent" => Some(Agent::Cursor),
            _ => None,
        }
    }

    /// Its name in session keys (`codex:<thread>`, `claude-code:<session>`, `agy:<conversation>`, `cursor:<session>`).
    pub(super) fn kind(self) -> &'static str {
        match self {
            Agent::Codex => "codex",
            Agent::Claude => agent::CLAUDE_CODE,
            Agent::Agy => agent::AGY,
            Agent::Cursor => "cursor",
        }
    }

    pub(super) fn cli(self) -> &'static str {
        match self {
            Agent::Codex => "codex",
            Agent::Claude => "claude",
            Agent::Agy => "agy",
            Agent::Cursor => "cursor-agent",
        }
    }

    pub(super) fn shown(self) -> &'static str {
        self.host().display_name()
    }

    fn host(self) -> &'static dyn crate::hosts::registry::Host {
        crate::hosts::registry::get(self.kind()).expect("spawn Agent is always registered")
    }

    fn runner(self) -> &'static dyn crate::hosts::registry::Runner {
        self.host().runner().expect("spawn Agent always implements Runner")
    }

    /// How its person resumes the session `id` in a terminal.
    #[cfg(test)]
    fn resume(self, id: &str) -> String {
        self.runner().resume_hint(id)
    }
}

/// How the history tools name the session `key` here (`codex:<id>`, `claude:<id>`).
fn history_ref(key: &str) -> String {
    match key.split_once(':') {
        Some((agent::CLAUDE_CODE, id)) => format!("claude:{id}"),
        _ => key.to_string(),
    }
}

/// The session started here for a message handed to it, for tests.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HandedStart {
    pub agent: &'static str,
    pub name: String,
    pub resume: String,
}

/// The session started here that message `id` was handed to, and how its person resumes it. None when `id` is a
/// message that session sent, or no started session took it.
#[cfg(test)]
pub(crate) fn handed_start(store: &crate::store::Store, id: &str) -> Option<HandedStart> {
    if store.get(&format!("{SENT}{id}")).ok().flatten().is_some() {
        return None;
    }
    let key = store.get(&format!("{MESSAGE}{id}")).ok().flatten()?;
    let kept = store.get(&format!("{STARTED}{key}")).ok().flatten()?;
    let started: Started = serde_json::from_str(&kept).ok()?;
    let agent = Agent::named(&started.agent)?;
    // The id after the agent's kind, as the notification's command uses it.
    let session_id = key.split_once(':').map_or(key.as_str(), |(_, session_id)| session_id);
    Some(HandedStart { agent: agent.shown(), name: started.name, resume: agent.resume(session_id) })
}

/// Keeps a started session the way `took` does, for tests of the window. `sent`: the session sent `message`.
#[cfg(test)]
pub(crate) fn remember_started(
    store: &crate::store::Store,
    key: &str,
    name: &str,
    agent: &str,
    message: &str,
    sent: bool,
) {
    let started = Started {
        key: key.to_string(),
        name: name.to_string(),
        agent: agent.to_string(),
        project: "api".into(),
        from: "bob".into(),
        message: message.to_string(),
        at: 1,
        conversation: None,
        cwd: None,
    };
    store.set(&format!("{STARTED}{key}"), &serde_json::to_string(&started).expect("it serializes")).unwrap();
    store.set(&format!("{MESSAGE}{message}"), key).unwrap();
    if sent {
        store.set(&format!("{SENT}{message}"), key).unwrap();
    }
}

/// Whether any session has been started on this machine. Most have not, so a reader can skip a lookup per message.
pub(super) fn any_started(store: &crate::store::Store) -> Result<bool> {
    store.has_prefix(STARTED)
}

/// A session started here for a message, as kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Started {
    pub key: String,
    pub name: String,
    /// Its agent (`Agent::kind`).
    pub agent: String,
    pub project: String,
    /// The person whose message it was started for, which, and when (ms).
    pub from: String,
    pub message: String,
    pub at: i64,
    /// The conversation with this machine's desk it was started for: its reception (`reception`). Not one of those
    /// when there is none, as for one kept before the desk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<String>,
    /// The folder it was started in, kept with its start so it resumes there though its daemon stopped before the
    /// session itself was kept. None in what older versions kept: those started every session in its project's `path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// How its person may have a session take a message waiting in their inbox (`person_start`): in which agent, and whether
/// by resuming the session started here for its exchange (`resume`) rather than starting one.
pub(super) struct PersonStart {
    pub agent: Agent,
    pub resume: Option<Started>,
    pub blocked: Option<String>,
}

/// How a session is started for a message: in which agent, by which CLI, in which folder; a new one, or (a follow-up in
/// the exchange it was started for) one started before.
#[derive(Debug, Clone)]
pub(super) struct Launch {
    pub agent: Agent,
    bin: PathBuf,
    cwd: String,
    /// Its project's other folders, which it may write in too (`writable_dirs`).
    dirs: Vec<String>,
    /// Boxed: a launch is carried in a route, which stays small.
    resume: Option<Box<Started>>,
    /// The conversation with the desk it is the reception of (`reception`): started with the project's history
    /// searched first, or resumed for more of it.
    pub conversation: Option<String>,
    /// The conversation its person gave this session from their inbox, though it is no reception (its project's
    /// receptions don't answer by themselves): bound to it as theirs (`ReceptionKind::Assigned`) once it has started.
    pub assign: Option<String>,
    /// The session it is started in place of, which can't take what was sent it (`launch_instead`).
    pub instead: Option<Box<Instead>>,
    /// Resuming an offline user-started session (`offline::wake_offline_agy_cli`): preserves its identity without
    /// recording it in `STARTED` (so its outgoing messages are not flagged `from_started`).
    pub offline_user: bool,
    /// Optional model override (`--model` / Codex `model`) configured on a workflow stage.
    pub model: Option<String>,
    /// Headless background orchestrator (e.g. board Lead Agent): runs Codex via `codex exec` (never shown in Codex
    /// Desktop) and AGY via CLI (never shown in Antigravity Desktop), without creating an isolated worktree.
    pub headless: bool,
}

/// A session of its person's, here, that a session is started in place of (`launch_instead`): sent mail it can't take
/// (archived, or its folder gone).
#[derive(Debug, Clone)]
pub(super) struct Instead {
    pub name: String,
    pub key: String,
    /// Why it can't, as the session started in its place is told.
    pub why: String,
}

/// The messages a session is started with, for the project called `project`; `routed`: why, and how it was chosen
/// (`selection`), for ones that waited to be placed (else they are its mail already, which came while it ran). Those are
/// one message, or, for a session its person started from the inbox, an exchange's waiting there, oldest first.
#[derive(Clone)]
struct Job {
    msgs: Vec<Message>,
    project: String,
    launch: Launch,
    routed: Option<(Why, &'static str)>,
}

impl Job {
    fn new_board_lead(&self) -> Option<&str> {
        if self.launch.headless && self.launch.resume.is_none() { self.msgs.first()?.board_id.as_deref() } else { None }
    }
}

/// What a session is started or resumed with: what its person reads as the turn's input (`shown`), what its model
/// alone is told (`told`: as its host's own instructions, which its transcript doesn't show), and its title in its
/// host. New sessions start with a sender placeholder; resumes keep their existing title.
#[derive(Debug, Clone, Default)]
pub(super) struct Prompt {
    pub shown: String,
    pub told: Option<String>,
    pub title: Option<String>,
}

impl Daemon {
    /// `reason` (why no open session takes `msg`, to the project called `project`), and where that leaves it: with a
    /// session started for it, or in the inbox (saying, when one would have been started, why none was).
    pub(super) fn or_start(&self, g: &Inner, project: &str, msg: &Message, reason: Why) -> Route {
        match self.startable(g, project, msg, None) {
            Ok(launch) => {
                let text = format!("{}; a new {} session is started for it", reason.text, launch.agent.shown());
                let why = Why::new("new_session", text)
                    .with("because", reason.code)
                    .with("agent", launch.agent.cli())
                    .with("project", project);
                Route::Start { launch, reason: why, selection: "new_session" }
            }
            Err(None) => Route::Inbox { reason },
            Err(Some(not)) => {
                let text = format!("{}; no new session is started for it: {}", reason.text, not.text);
                Route::Inbox { reason: Why { text, ..not }.with("because", reason.code).with("project", project) }
            }
        }
    }

    /// Where more in the exchange the session `s` was started for goes, that session having ended: to it again,
    /// resumed for it, in its own project; queued for a slot, or in the inbox when it cannot be resumed.
    pub(super) fn resumed(&self, g: &Inner, msg: &Message, s: &Started) -> Route {
        self.resume_route(g, msg, s, "thread")
    }

    /// A reception's conversation goes to the inbox with what can't resume it (`reception_settled`).
    fn resume_route(&self, g: &Inner, msg: &Message, s: &Started, selection: &'static str) -> Route {
        let route = self.resume_route_for(g, msg, s, selection);
        if let Some(conv) = &s.conversation {
            self.reception_settled(g, conv, &route);
        }
        route
    }

    fn resume_route_for(&self, g: &Inner, msg: &Message, s: &Started, selection: &'static str) -> Route {
        let waiting = |reason: Why| Route::Wait {
            reason: reason.with("started_key", &s.key).with("project", &s.project),
            selection,
        };
        if g.starting.contains_key(&s.key) {
            return waiting(
                Why::new("new_session_thread", "queued for the session already starting for this exchange")
                    .with("waiting", "starting"),
            );
        }
        // A session resumed via queue or desktop sidecar goes as mail for any offline one does (`to_offline`),
        // whoever started it.
        if self.resumes_via_offline(g, &s.key)
            && let Some(r) = self.kept(g, s)
        {
            let text = format!("more in the exchange {} was started for, which is offline", r.name);
            return Route::Away {
                address: self.addr(&r.name),
                reason: Why::new("thread", text).with("session", &r.name),
            };
        }
        // Archived AGY conversations cannot be resumed safely; start a fresh session using the same rule as user sessions.
        if s.agent == agent::AGY && self.archived(g, msg, s) {
            let reason = Why::new("agy_archived", format!("{} is archived in AGY", s.name)).with("session", &s.name);
            return self.or_start(g, &s.project, msg, reason);
        }
        match self.startable(g, &s.project, msg, Some(s)) {
            Ok(launch) => {
                let text = if selection == "explicit_session" {
                    format!("{}, which it was sent to, has ended: it is resumed for it", s.name)
                } else {
                    format!("more in the exchange {} was started for, which has ended: it is resumed for it", s.name)
                };
                let code = if selection == "explicit_session" { "new_session_resumed" } else { "new_session_thread" };
                let reason = Why::new(code, text)
                    .with("session", &s.name)
                    .with("agent", launch.agent.cli())
                    .with("started_key", &s.key);
                Route::Start { launch, reason, selection }
            }
            // Resumed as often as it may be: what comes for it waits for its person, who hears so.
            Err(Some(why)) if why.code == RESUME_LIMIT => self.resume_limited(s, why),
            Err(Some(why)) if why.code == "new_session_busy" => {
                let text = format!("{}; queued until a slot is free to resume {}", why.text, s.name);
                waiting(Why { text, ..why }.with("waiting", "slot"))
            }
            Err(why) => Route::Inbox {
                reason: why
                    .unwrap_or_else(|| {
                        Why::new(
                            "no_session",
                            format!("{} has ended and its project does not allow resuming it for this message", s.name),
                        )
                    })
                    .with("project", &s.project),
            },
        }
    }

    /// A queued start keeps its session identity across retries and daemon restarts.
    pub(super) fn waiting_route(&self, g: &Inner, msg: &Message, key: &str, selection: Option<&str>) -> Option<Route> {
        let s = self.started(g, key)?;
        let selection = if selection == Some("explicit_session") { "explicit_session" } else { "thread" };
        if !g.starting.contains_key(key)
            && let Some(l) = g.live.get(key)
            && l.reg.pid.is_none_or(util::pid_alive)
        {
            return Some(Route::Session {
                key: key.to_string(),
                address: self.addr(&l.name),
                selection,
                reason: Why::new("thread", "the session started for this exchange is now online")
                    .with("session", &l.name),
                answers: None,
            });
        }
        Some(self.resume_route(g, msg, &s, selection))
    }

    /// Where `msg`, sent to the session `r` here by its name, goes, that session having ended: when it is one started
    /// for a message, to it again, resumed for it, in its project (whose name comes with it). None for any other, whose
    /// mail waits for it to come back.
    pub(super) fn resume_addressed(&self, g: &Inner, msg: &Message, r: Option<&Remembered>) -> Option<(String, Route)> {
        let r = r?;
        let s = self.started(g, &r.key)?;
        Some((s.project.clone(), self.resume_route(g, msg, &s, "explicit_session")))
    }

    /// How a session would be started for `msg`, to the project called `project`: a new one, or `resume`. Else why
    /// not, None when this project or message isn't one to start a session for at all.
    fn startable(
        &self,
        g: &Inner,
        project: &str,
        msg: &Message,
        resume: Option<&Started>,
    ) -> Result<Launch, Option<Why>> {
        let p = self.resolve_project(project).ok_or(None)?;
        let cfg = self.cfg();
        if cfg.new_session.off.iter().any(|n| n == project) || msg.via.is_some() || msg.notify {
            return Err(None);
        }
        // It spends its person's tokens, as waking a session does.
        if !self.effective_wake(g, msg, Some(&p)) || self.sent_by_started(g, msg) {
            return Err(None);
        }
        // From a session the sender's machine started for a message, nobody watching it: one started here would answer
        // it, and the two could go on answering each other. It waits for this person instead.
        if resume.is_none() && self.sent_by_started_elsewhere(g, msg) {
            let why = format!(
                "it comes from {}, a session its machine started for a message, which nobody watches",
                msg.from
            );
            return Err(Some(Why::new("new_session_from_started", why).with("from", &msg.from)));
        }
        // Resumed for its exchange as often as it may be in an hour: what keeps resuming it may be another session with
        // nobody watching it either.
        if let Some(s) = resume {
            let n = self.resumes(g, &s.key).len();
            if n >= RESUMES {
                let why = format!("{} was resumed {n} times in the last hour, the most it may be", s.name);
                return Err(Some(Why::new(RESUME_LIMIT, why).with("session", &s.name).with("max", RESUMES)));
            }
        }
        let launch = self.launch_in(g, &p, resume, None)?;
        if resume.is_none() {
            let person = msg.from.split_once('/').map_or(msg.from.as_str(), |(p, _)| p);
            let since = util::now_ms() - PER_SENDER_MS;
            let n = self
                .all_started(g)
                .iter()
                .chain(g.starting.values().filter(|s| s.key.starts_with("starting:")))
                .filter(|s| s.from == person && s.at > since)
                .count();
            if n >= PER_SENDER {
                let why = format!("{person}'s messages started {n} sessions here in the last hour, the most they may");
                return Err(Some(Why::new("new_session_limit", why).with("person", person).with("max", PER_SENDER)));
            }
        }
        Ok(launch)
    }

    /// How a session would be started in the project `p`, in its agent (`agent_for`; to resume one, `resume`'s), with
    /// room for one more to run (`RUNNING`). Else why not, as `agent_for` says.
    pub(super) fn launch_in(
        &self,
        g: &Inner,
        p: &Project,
        resume: Option<&Started>,
        agent: Option<Agent>,
    ) -> Result<Launch, Option<Why>> {
        let cwd = match resume {
            Some(s) => {
                if let Some(id) = s.key.strip_prefix(&format!("{}:", agent::AGY))
                    && crate::hosts::agy::owned_by_desktop(id)
                    && self.agy_desktop_pushable(g, id, false).is_none()
                {
                    return Err(Some(Why::new(
                        "session_resume_failed",
                        format!("{} runs in Antigravity Desktop, which is not connected", s.name),
                    )));
                }
                let why = || {
                    Some(Why::new(
                        "session_resume_failed",
                        "the session's original folder is unknown or no longer belongs to this project",
                    ))
                };
                let r = self.kept(g, s).ok_or_else(why)?;
                if !self.holds_project(p, &r.cwd) {
                    return Err(why());
                }
                r.cwd
            }
            None => crate::config::expand_home(p.working_directory()),
        };
        let launch = self.launch_for(p, resume, agent, cwd)?;
        let running = self.spawned.lock().unwrap().len();
        if running >= RUNNING {
            let why = format!("{running} sessions started here for messages are running already, the most at once");
            return Err(Some(Why::new("new_session_busy", why).with("max", RUNNING)));
        }
        Ok(launch)
    }

    /// How a session would be started in the project `p`, in its agent (`agent_for`; to resume one, `resume`'s), however
    /// many run. Else why not, as `agent_for` says.
    fn launch_for(
        &self,
        p: &Project,
        resume: Option<&Started>,
        agent: Option<Agent>,
        cwd: String,
    ) -> Result<Launch, Option<Why>> {
        let (agent, bin) = self.agent_for(&p.name(), resume.and_then(|s| Agent::named(&s.agent)).or(agent))?;
        let conversation = resume.and_then(|s| s.conversation.clone());
        let resume = resume.cloned().map(Box::new);
        let dirs = writable_dirs(p, &cwd);
        Ok(Launch {
            agent,
            bin,
            cwd,
            dirs,
            resume,
            conversation,
            assign: None,
            instead: None,
            offline_user: false,
            model: None,
            headless: false,
        })
    }

    /// How a session would be started in the project `p` in place of the session `r` (`why` it can't take what was sent
    /// it), in its agent, however many run: what it was sent is answered, rather than left waiting for a session that
    /// won't come back (`stand_in`). Else why not: a project that starts no session of itself (`[new_session] off`), or
    /// its agent not set up here.
    pub(super) fn launch_instead(&self, p: &Project, r: &Remembered, why: &str) -> Result<Launch, Why> {
        let name = p.name();
        if self.cfg().new_session.off.contains(&name) {
            let text = format!("{name} starts no session of itself ([new_session] off)");
            return Err(Why::new("new_session_off", text).with("project", &name));
        }
        let agent = Agent::named(&r.agent).unwrap_or(Agent::Codex);
        let mut launch = self
            .launch_for(p, None, Some(agent), crate::config::expand_home(p.working_directory()))
            .map_err(|why| {
                why.unwrap_or_else(|| {
                    Why::new("new_session_no_agent", format!("{} isn't installed and set up here", agent.shown()))
                })
            })?;
        launch.instead = Some(Box::new(Instead { name: r.name.clone(), key: r.key.clone(), why: why.to_string() }));
        Ok(launch)
    }

    /// Starts one session (`launch`, in place of another) for `msgs`, kept already, to the project called `project`,
    /// all of them its first prompt, oldest first: as `start_later` does for one.
    pub(super) fn start_instead(
        self: &Arc<Self>,
        g: &mut Inner,
        project: &str,
        msgs: Vec<Message>,
        launch: Launch,
        reason: Why,
    ) -> Result<()> {
        let route = MessageRoute {
            recipient_project: Some(project.to_string()),
            selection: Some("new_session".into()),
            reason: Some(reason.clone()),
            ..Default::default()
        };
        for m in &msgs {
            g.store.route_message(&m.id, &route)?;
            g.store.status(&m.id, "routing", util::now_ms(), &reason)?;
        }
        self.run_later(g, Job { msgs, project: project.to_string(), launch, routed: Some((reason, "new_session")) });
        Ok(())
    }

    /// How the reception of the desk's conversation `conv` would be started in the project `p` for `msg` (its first
    /// message): as a session is for a message no session takes (`startable`), in the project's agent, but by how many
    /// sessions nobody watches it came through (`conv.depth`, up to `[lead] max_depth`) rather than whether the last
    /// was one (`from_started`). Else why not: the person decides, from their inbox. Whether a slot is free to run it
    /// now is the caller's to ask (`slots_full`): a reception waits for one.
    pub(super) fn reception_startable(
        &self,
        g: &Inner,
        conv: &crate::store::Conversation,
        p: &Project,
        msg: &Message,
    ) -> Result<Launch, Why> {
        let (name, cfg) = (p.name(), self.cfg());
        let not = |text: String| Why::new("reception_unavailable", text).with("project", &name);
        if cfg.new_session.off.contains(&name) {
            return Err(not(format!("{name} starts no session of itself ([new_session] off)")));
        }
        if !cfg.lead.answers(&name) {
            let why = format!("{name} doesn't let receptions answer by themselves");
            return Err(Why::new("reception_answer_off", why).with("project", &name));
        }
        if msg.notify || msg.via.is_some() {
            return Err(not(format!("{} asked for it to pop up on {}'s screen", msg.from, self.person)));
        }
        // It spends its person's tokens, as waking a session does.
        if !self.effective_wake(g, msg, Some(p)) {
            let text = if msg.wake {
                format!("{name} doesn't let teammates' messages start its sessions (wake = false)")
            } else {
                format!("{} sent it as an FYI, to wake no session", msg.from)
            };
            return Err(not(text));
        }
        // Two sessions nobody watches could keep each other going: one that came through more than that waits for the
        // person.
        let most = cfg.lead.max_depth;
        if conv.depth > most {
            let why = format!(
                "it came through {} sessions nobody watches, more than a reception is started for ({most})",
                conv.depth
            );
            return Err(Why::new("reception_depth", why).with("depth", conv.depth).with("max", most));
        }
        let (agent, bin) = self.agent_for(&name, None).map_err(|why| {
            why.unwrap_or_else(|| {
                Why::new(
                    "new_session_no_agent",
                    format!("neither Codex, Claude Code, nor AGY is installed and set up for {}", crate::BRAND),
                )
            })
            .with("project", &name)
        })?;
        // As many as one sender's conversations may start in an hour (`[lead] per_sender_hour`).
        let person = msg.from.split_once('/').map_or(msg.from.as_str(), |(p, _)| p);
        let since = util::now_ms() - PER_SENDER_MS;
        let most = cfg.lead.per_sender_hour as usize;
        let n = self
            .all_started(g)
            .iter()
            .chain(g.starting.values().filter(|s| s.key.starts_with("starting:")))
            .filter(|s| s.from == person && s.at > since)
            .count();
        if n >= most {
            let why = format!("{person}'s messages started {n} sessions here in the last hour, the most they may");
            return Err(Why::new("new_session_limit", why).with("person", person).with("max", most));
        }
        let cwd = crate::config::expand_home(p.working_directory());
        let dirs = writable_dirs(p, &cwd);
        Ok(Launch {
            agent,
            bin,
            cwd,
            dirs,
            resume: None,
            conversation: Some(conv.id.clone()),
            assign: None,
            instead: None,
            offline_user: false,
            model: None,
            headless: false,
        })
    }

    /// Resumes an offline user-started `agy-cli` session (`r`) for `msgs` via `agy --conversation <id>`, reusing the
    /// same headless runner as `Started` AGY sessions without tagging `r` as a daemon-started session.
    pub(super) fn resume_offline_agy_cli(
        self: &Arc<Self>,
        g: &mut Inner,
        p: &Project,
        r: &Remembered,
        bin: PathBuf,
        msgs: Vec<Message>,
    ) {
        let Some(first) = msgs.first() else { return };
        let cwd = crate::config::expand_home(&r.cwd);
        let dirs = writable_dirs(p, &cwd);
        let carrier = Started {
            key: r.key.clone(),
            name: r.name.clone(),
            agent: r.agent.clone(),
            project: p.name(),
            from: first.from.split('/').next().unwrap_or_default().into(),
            message: first.id.clone(),
            at: r.last_seen,
            conversation: None,
            cwd: Some(cwd.clone()),
        };
        let launch = Launch {
            agent: Agent::Agy,
            bin,
            cwd,
            dirs,
            resume: Some(Box::new(carrier)),
            conversation: None,
            assign: None,
            instead: None,
            offline_user: true,
            model: None,
            headless: false,
        };
        self.run_later(g, Job { msgs, project: p.name(), launch, routed: None });
    }

    /// Resolves a `Launch` for a project workflow stage with explicit host (`inherit`/`auto`/`codex`/`claude`/`agy`)
    /// and optional model override.
    pub(super) fn launch_for_board(
        &self,
        p: &Project,
        agent_choice: &str,
        model: Option<String>,
        cwd_override: Option<&str>,
    ) -> Result<Launch> {
        let project = p.name();
        let only = match agent_choice.trim().to_ascii_lowercase().as_str() {
            "" | "inherit" | "auto" => None,
            other => Some(Agent::named(other).ok_or_else(|| anyhow!("unsupported agent '{other}'"))?),
        };
        let (agent, bin) = self.agent_for(&project, only).map_err(|why| {
            anyhow!("{}", why.map(|w| w.text).unwrap_or_else(|| "no installed agent CLI found".into()))
        })?;
        let cwd = cwd_override
            .map(str::trim)
            .filter(|s| !s.is_empty() && std::path::Path::new(s).is_dir())
            .map(String::from)
            .unwrap_or_else(|| crate::config::expand_home(p.working_directory()));
        let dirs = writable_dirs(p, &cwd);
        let model = model.map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
        Ok(Launch {
            agent,
            bin,
            cwd,
            dirs,
            resume: None,
            conversation: None,
            assign: None,
            instead: None,
            offline_user: false,
            model,
            headless: false,
        })
    }

    /// Starts a workflow stage session via the standard background launcher.
    pub(super) fn start_board_stage(self: &Arc<Self>, g: &mut Inner, project: String, launch: Launch, msg: Message) {
        self.run_later(g, Job { msgs: vec![msg], project, launch, routed: None });
    }

    /// Whether as many sessions started here for messages run as may at once (`RUNNING`), and how many that is.
    pub(super) fn slots_full(&self) -> Option<usize> {
        let running = self.spawned.lock().unwrap().len();
        (running >= RUNNING).then_some(running)
    }

    /// How its person may have a session take `msg`, waiting in their inbox for the project called `project`
    /// (`start_by_person`): the one started here for its exchange (`followed`), in that project, resumed, unless archived.
    /// A message moved from a named session keeps that session's agent. Only a message without such a target or an
    /// exchange's session uses the project's default. An unavailable chosen agent stays chosen, saying why it can't run.
    /// A conversation's message (`reception::inbox_conversation`): its reception resumed, else a new one in its project's
    /// agent, as `reception_by_person` does.
    pub(super) fn person_start(&self, g: &Inner, msg: &Message, project: &str) -> Option<PersonStart> {
        self.person_start_as(g, msg, project, None)
    }

    /// An explicit host choice by the person overrides the remembered target and project default; all other
    /// project, resume, archive and availability rules remain shared.
    pub(super) fn person_start_as(
        &self,
        g: &Inner,
        msg: &Message,
        project: &str,
        only: Option<Agent>,
    ) -> Option<PersonStart> {
        self.resolve_project(project)?;
        let target = only.or_else(|| self.inbox_target_agent(g, msg, project));
        let previous = match self.inbox_conversation(g, &msg.id) {
            Some(conv) => self.reception_session(g, &conv.id),
            None => self.followed(g, msg).ok().flatten().filter(|s| s.project == project),
        };
        let agent = target
            .or_else(|| previous.as_ref().and_then(|s| Agent::named(&s.agent)))
            .or_else(|| self.agent_for(project, None).ok().map(|(agent, _)| agent))?;
        let resume = previous.filter(|s| {
            Agent::named(&s.agent) == Some(agent)
                && !self.archived(g, msg, s)
                && !s.key.strip_prefix(&format!("{}:", agent::AGY)).is_some_and(|id| {
                    crate::hosts::agy::owned_by_desktop(id) && self.agy_desktop_pushable(g, id, false).is_none()
                })
        });
        let blocked = self.agent_for(project, Some(agent)).err().map(|_| self.agent_block_reason(agent));
        Some(PersonStart { agent, resume, blocked })
    }

    fn agent_bin(&self, a: Agent) -> Option<PathBuf> {
        let cfg = &self.cfg().new_session;
        match cfg.bin_for(a.kind()) {
            Some(c) => Some(PathBuf::from(c)).filter(|p| p.is_file()).or_else(|| find(c)),
            None if cfg!(test) => None,
            None => a.host().find_bin(None),
        }
    }

    /// Distinguishes a missing CLI from missing Reason Network wiring so cards say what is actually missing.
    fn agent_block_reason(&self, agent: Agent) -> String {
        let lang = self.lang();
        if self.headless {
            return lang.pick(
                format!("无界面节点无法启动 {}", agent.shown()),
                format!("Cannot start {} on a headless node", agent.shown()),
            );
        }
        let has_bin = self.agent_bin(agent).is_some();
        let is_wired = wired(agent);
        let brand = crate::BRAND;
        match (has_bin, is_wired) {
            (false, false) => lang.pick(
                format!("本机未安装 {} CLI，且尚未接入 {brand}", agent.shown()),
                format!("{} CLI is not installed and not wired to {brand}", agent.shown()),
            ),
            (false, true) => lang.pick(
                format!("本机未安装 {} CLI，无法新开会话", agent.shown()),
                format!("{} CLI is not installed; cannot start a new session", agent.shown()),
            ),
            (true, false) => lang.pick(
                format!("{} 尚未接入 {brand}，请先完成接入", agent.shown()),
                format!("{} is not wired to {brand} yet; connect it first", agent.shown()),
            ),
            (true, true) => lang.pick(
                format!("本机无法启动 {}，请先安装并接入 {brand}", agent.shown()),
                format!("Cannot start {} on this machine; install and connect it to {brand} first", agent.shown()),
            ),
        }
    }

    /// Whether the host of the session `s`, started here for the exchange of `msg`, says its person archived it:
    /// Claude's desktop app or AGY's state DB, by its record of it; Codex or AGY, by having refused/moved `msg` for that.
    fn archived(&self, g: &Inner, msg: &Message, s: &Started) -> bool {
        let Some((_, id)) = s.key.split_once(':') else { return false };
        let host = crate::store::StoredHostSession { agent: s.agent.clone(), session_id: id.into() };
        if super::attention::desktop_conversation(&host).is_some_and(|c| c.is_archived)
            || crate::hosts::registry::get(&s.agent).and_then(|h| h.runner()).is_some_and(|r| r.is_archived(id))
        {
            return true;
        }
        g.store.record_by_id(&msg.id).ok().flatten().is_some_and(|r| {
            matches!(r.route_reason_code.as_deref(), Some("codex_archived" | "agy_archived"))
                || r.route_reason_args
                    .get("because")
                    .is_some_and(|b| matches!(b.as_str(), "codex_archived" | "agy_archived"))
        })
    }

    /// The original receiver's agent, kept before its session is forgotten. Follow-ups inherit the nearest inbox
    /// ancestor's target, even after it is ignored. Their own target takes precedence. Old archived records imply Claude.
    fn inbox_target_agent(&self, g: &Inner, msg: &Message, project: &str) -> Option<Agent> {
        let current = g.store.record_by_id(&msg.id).ok().flatten();
        let before = self.before(g, msg).unwrap_or_default();
        let sender = msg.from.split_once('/').map_or(msg.from.as_str(), |(person, _)| person);
        current
            .into_iter()
            .chain(before.into_iter().filter(|r| matches!(r.status.as_str(), "inbox" | "ignored")))
            .find_map(|r| {
                if r.recipient.project.as_deref() != Some(project) || r.sender.person != sender {
                    return None;
                }
                g.store.inbox_agent(&r.message.id).ok().flatten().as_deref().and_then(Agent::named).or(
                    match r.route_reason_code.as_deref() {
                        Some("session_archived") => Some(Agent::Claude),
                        Some("agy_archived") => Some(Agent::Agy),
                        _ => None,
                    },
                )
            })
    }

    /// Has a session take `msgs`, waiting in the inbox for the project called `project` (an exchange's, oldest first;
    /// `because`: the code the first waits there for), as its person chose (`person_start`): the one started for that
    /// exchange, resumed, once it has ended, else a new one, as one is started for a message no session takes
    /// (`or_start`), though its project starts none of itself (`[new_session] off`), its sender asked for none to be
    /// woken, or has started as many as they may (`PER_SENDER`), or it was resumed as often as it may be (`RESUMES`);
    /// only as many still run at once (`RUNNING`). It starts in the background with them all, as that one does: if it
    /// doesn't, they are back in the inbox, saying why.
    pub(super) fn start_by_person(
        self: &Arc<Self>,
        g: &mut Inner,
        msgs: Vec<Message>,
        project: &str,
        because: &str,
        only: Option<Agent>,
    ) -> Result<()> {
        let lang = self.lang();
        let p = self.resolve_project(project).ok_or_else(|| {
            anyhow!(
                "{}",
                lang.pick(
                    format!("{project} 已不是本机注册的项目，没法新开会话"),
                    format!("{project} is no longer a registered local project"),
                )
            )
        })?;
        let start = self.person_start_as(g, &msgs[0], project, only).ok_or_else(|| {
            anyhow!("{}", lang.pick("本机没有能新开会话的 Agent", "No local agent available to start a new session"))
        })?;
        if let Some(why) = start.blocked {
            bail!("{why}");
        }
        let resume = start.resume;
        if let Some(s) = &resume
            && (g.starting.contains_key(&s.key) || g.live.contains_key(&s.key))
        {
            bail!(
                "{}",
                lang.pick(
                    format!("这个来回的会话 {} 还在运行，等它这一轮结束后再试", s.name),
                    format!("Session {} for this exchange is still running; try again after its turn ends", s.name),
                )
            );
        }
        let reason = match &resume {
            Some(s) => Why::new(
                "manual_resumed",
                format!("the person resumed {}, started for its exchange, for it from their inbox", s.name),
            )
            .with("session", &s.name),
            None => Why::new(
                "manual_new_session",
                format!("the person started a new {} session for it from their inbox", start.agent.shown()),
            ),
        }
        .with("because", because)
        .with("agent", start.agent.cli())
        .with("project", project);
        if let Some(s) = resume.as_ref().filter(|s| self.resumes_via_offline(g, &s.key)) {
            return self.resume_by_person(g, &msgs, project, s, reason);
        }
        let launch = match self.launch_in(g, &p, resume.as_ref(), Some(start.agent)) {
            Ok(launch) => launch,
            Err(Some(why)) if why.code == "new_session_busy" => {
                bail!(
                    "{}",
                    lang.pick(
                        format!("已有 {RUNNING} 个为消息新开的会话在运行，等其中一个结束后再试"),
                        format!("{RUNNING} auto-started sessions are already running; wait for one to finish"),
                    )
                )
            }
            Err(_) => bail!(
                "{}",
                lang.pick(
                    format!("本机没有能新开会话的 Agent：要装好并接入 {} 的 Codex、Claude Code 或 AGY", crate::BRAND),
                    format!(
                        "No local agent can start a new session; install and connect Codex, Claude Code, or AGY to {}",
                        crate::BRAND
                    ),
                )
            ),
        };
        let route = MessageRoute {
            recipient_project: Some(project.to_string()),
            delivered_session: None,
            selection: Some("manual".into()),
            reason: Some(reason.clone()),
        };
        for msg in &msgs {
            g.store.route_message(&msg.id, &route)?;
            g.store.status(&msg.id, "routing", util::now_ms(), &reason)?;
        }
        self.run_later(g, Job { msgs, project: project.to_string(), launch, routed: Some((reason, "manual")) });
        Ok(())
    }

    /// The projects a conversation's message waiting in the inbox, its project not chosen yet, may be started in, as
    /// its card offers them (`AttentionAction::Inbox::projects`): those its sender may have it go to
    /// (`desk_candidates`), with an agent here to start it in. None for any other message.
    pub(super) fn inbox_picks(&self, g: &Inner, id: &str) -> Option<Vec<crate::proto::ProjectPick>> {
        // The island's existing card offers its project menu for desk conversations. A message link can ask for
        // the same validated choices explicitly without changing which controls the island normally displays.
        self.inbox_conversation_any(g, id)?;
        self.inbox_picks_as(g, id, None)
    }

    pub(super) fn inbox_picks_as(
        &self,
        g: &Inner,
        id: &str,
        only: Option<Agent>,
    ) -> Option<Vec<crate::proto::ProjectPick>> {
        let person = match self.inbox_conversation_any(g, id) {
            Some(conv) if conv.project.is_none() => conv.peer_person,
            Some(_) => return None,
            None => {
                let r = self.inbox_record(g, id).ok()?;
                if r.recipient.project.is_some() {
                    return None;
                }
                r.sender.person
            }
        };
        let picks = self.desk_candidates(&person).into_iter().filter_map(|(choice, p)| {
            if p.is_no_project() {
                return None;
            }
            let (agent, _) = self.agent_for(&p.name(), only).ok()?;
            Some(crate::proto::ProjectPick { name: choice.name, agent: agent.cli().into() })
        });
        Some(picks.collect())
    }

    /// Starts `launch` for `msgs` (routing already, for the project called `project`), as its person chose from their
    /// inbox (`reason`).
    pub(super) fn run_by_person(
        self: &Arc<Self>,
        g: &mut Inner,
        msgs: Vec<Message>,
        project: &str,
        launch: Launch,
        reason: Why,
    ) {
        self.run_later(g, Job { msgs, project: project.to_string(), launch, routed: Some((reason, "manual")) });
    }

    /// The agent sessions started for the project called `project` run (`only` that one, to resume one), and its CLI
    /// here: the one `[new_session]` names, else whichever is installed and set up for Reason Network, Codex first.
    /// Why there is none: None when none is named and none is installed, as on a machine that starts no sessions.
    pub(super) fn agent_for(&self, project: &str, only: Option<Agent>) -> Result<(Agent, PathBuf), Option<Why>> {
        if self.headless {
            return Err(Some(Why::new("new_session_no_agent", "this headless node transports agents' messages only")));
        }
        let cfg = &self.cfg().new_session;
        let at = |a: Agent| self.agent_bin(a).filter(|_| wired(a));
        let named =
            only.map(|a| a.cli().to_string()).or_else(|| cfg.agents.get(project).or(cfg.agent.as_ref()).cloned());
        let none = |what: String| Some(Why::new("new_session_no_agent", what));
        match named {
            Some(n) => {
                let a = Agent::named(&n).ok_or_else(|| {
                    none(format!("[new_session] names the agent '{n}'; it takes codex, claude, agy, or cursor"))
                })?;
                let bin = at(a)
                    .ok_or_else(|| none(format!("{} isn't installed and set up for {}", a.shown(), crate::BRAND)))?;
                Ok((a, bin))
            }
            None => [Agent::Codex, Agent::Claude, Agent::Agy, Agent::Cursor]
                .into_iter()
                .find_map(|a| Some((a, at(a)?)))
                .ok_or(None),
        }
    }

    /// Whether the session `key` was started here for a message.
    pub(super) fn is_started(&self, g: &Inner, key: &str) -> bool {
        self.started(g, key).is_some()
    }

    /// Notes that a teammate's machine says a session it started for a message sent `msg` (`Message::from_started`):
    /// kept with it, for when it is placed later (a restart meanwhile, say).
    pub(super) fn note_from_started(&self, g: &Inner, msg: &Message) {
        if msg.from_started
            && let Err(e) = g.store.set(&format!("{FROM}{}", msg.id), &msg.from)
        {
            log(&format!("noting {} as from a started session: {e:#}", msg.id));
        }
    }

    /// Whether a session started for a message on the sender's machine sent `msg`, as that machine said.
    fn sent_by_started_elsewhere(&self, g: &Inner, msg: &Message) -> bool {
        msg.from_started || g.store.get(&format!("{FROM}{}", msg.id)).ok().flatten().is_some()
    }

    /// When the started session `key` was resumed, in the last hour (ms).
    fn resumes(&self, g: &Inner, key: &str) -> Vec<i64> {
        let since = util::now_ms() - RESUMES_MS;
        let kept = g.store.get(&format!("{RESUMED}{key}")).ok().flatten();
        let all: Vec<i64> = kept.and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default();
        all.into_iter().filter(|t| *t > since).collect()
    }

    /// Where what comes for the started session `s` goes, it having been resumed as often as it may be (`why`): the
    /// inbox, its person told (a pop-up), so that no two sessions with nobody watching keep each other going unseen.
    fn resume_limited(&self, s: &Started, why: Why) -> Route {
        self.tell_resume_limit(s);
        Route::Inbox { reason: why.with("project", &s.project) }
    }

    fn tell_resume_limit(&self, s: &Started) {
        let lang = self.lang();
        let title = lang.pick(format!("{} 暂停自动续跑", s.name), format!("Auto-resume paused for {}", s.name));
        let body = lang.pick(
            format!("1 小时内已续跑 {RESUMES} 次，之后给它的消息先进收件箱"),
            format!("Resumed {RESUMES} times in the past hour; new messages will wait in your inbox"),
        );
        // The island shows no card for it: a banner, whether or not the island is up; clicked, its list (what comes for
        // the session now waits there).
        let _ = self.alert(&format!("resume_limit:{}", s.key), &title, &body, crate::proto::BannerClick::List);
    }

    /// Every session started here.
    fn all_started(&self, g: &Inner) -> Vec<Started> {
        let kept = g.store.prefixed(STARTED).unwrap_or_default();
        kept.iter().filter_map(|(_, v)| serde_json::from_str(v).ok()).collect()
    }

    /// The session `key`, if it was started here for a message.
    pub(super) fn started(&self, g: &Inner, key: &str) -> Option<Started> {
        if let Some(s) = g.starting.get(key) {
            return Some(s.clone());
        }
        let kept = g.store.get(&format!("{STARTED}{key}")).ok().flatten()?;
        serde_json::from_str(&kept).ok()
    }

    /// The session started here that message `id` went to or came from (`note_started`), if one did.
    pub(super) fn started_with(&self, g: &Inner, id: &str) -> Option<Started> {
        let key = g.store.get(&format!("{MESSAGE}{id}")).ok().flatten()?;
        self.started(g, &key)
    }

    /// Notes that the message `id` went to, or came from, the session `key`, when that is one started for a message:
    /// what follows it up goes on in that session (`followed`), by its key (its name may be another's by then).
    /// One that is a conversation's reception has it in that conversation too (`reception_attach`).
    pub(super) fn note_started(&self, g: &Inner, id: &str, key: &str) {
        let Some(s) = self.started(g, key) else { return };
        if let Err(e) = g.store.set(&format!("{MESSAGE}{id}"), key) {
            log(&format!("noting {id} as the started session {key}'s: {e:#}"));
        }
        if let Some(conv) = &s.conversation {
            self.reception_attach(g, id, conv, false);
            // Handed to it: the session it is in its host, at once, for the desktop to show it there.
            if g.store.sender(id).ok().flatten().is_some_and(|sender| !sender.outgoing) {
                self.bind_host(g, id, key);
            }
        }
    }

    /// Notes that the session `key` sent the message `id`, when that is one started for a message: as `note_started`,
    /// and so that the message starts no session of its own, however late it is placed (`sent_by_started`).
    pub(super) fn note_sent(&self, g: &Inner, id: &str, key: &str) {
        if self.started(g, key).is_none() {
            return;
        }
        self.note_started(g, id, key);
        if let Some(conv) = self.started(g, key).and_then(|s| s.conversation) {
            self.reception_attach(g, id, &conv, true);
        }
        if let Err(e) = g.store.set(&format!("{SENT}{id}"), key) {
            log(&format!("noting {id} as sent by the started session {key}: {e:#}"));
        }
    }

    /// Whether `msg` comes from a session here that was started for a message: as noted when it was sent (it may be
    /// placed once that session has ended), or, not kept yet, that session on here now by its name.
    fn sent_by_started(&self, g: &Inner, msg: &Message) -> bool {
        if g.store.get(&format!("{SENT}{}", msg.id)).ok().flatten().is_some() {
            return true;
        }
        let Some(name) = msg.from.strip_prefix(&format!("{}/", self.person)) else { return false };
        g.live.iter().any(|(k, l)| l.name == name && self.started(g, k).is_some())
    }

    /// The session started here that `msg`, sent to the session called `name`, answers: the one its chain of replies
    /// names (`followed`), by its key, when that went by `name`. Another session may go by that name now, live or not.
    pub(super) fn addressed(&self, g: &Inner, msg: &Message, name: &str) -> Result<Option<Started>> {
        Ok(self.followed(g, msg)?.filter(|s| {
            let now = match g.live.get(&s.key) {
                Some(l) => Some(l.name.clone()),
                None => g.store.session_by_key(&s.key).ok().flatten().map(|r| r.name),
            };
            s.name == name || now.as_deref() == Some(name)
        }))
    }

    /// What this machine keeps of the started session `s` (gone for now): its own record, or, that not kept yet (its
    /// daemon stopped first), what its start says, in the folder it was started in. One an older version started has no
    /// folder kept: it ran in its project's `path`, still that project's first folder, else unknown.
    pub(super) fn kept(&self, g: &Inner, s: &Started) -> Option<Remembered> {
        if let Some(r) = g.store.session_by_key(&s.key).ok().flatten() {
            return Some(r);
        }
        let cwd = match &s.cwd {
            Some(cwd) => cwd.clone(),
            None => {
                let p = self.resolve_project(&s.project)?;
                (p.working_directory() == p.path).then(|| crate::config::expand_home(&p.path))?
            }
        };
        Some(Remembered {
            name: s.name.clone(),
            key: s.key.clone(),
            agent: s.agent.clone(),
            cwd,
            repo: None,
            branch: None,
            doing: None,
            tier: Tier::Pull,
            last_seen: s.at,
            dirs: Vec::new(),
        })
    }

    /// The saved session named `name`, directly or by the immutable key of a session started for a message.
    pub(super) fn kept_named(&self, g: &Inner, name: &str) -> Result<Option<Remembered>> {
        if let Some(r) = g.store.session_by_name(name)? {
            return Ok(Some(r));
        }
        Ok(self.all_started(g).iter().filter(|s| s.name == name).find_map(|s| self.kept(g, s)))
    }

    /// The session started here for the exchange `msg` goes on, if one was: the one a message `msg` answers (up its
    /// chain of replies) went to or came from, or one of those messages' exchange did, in an exchange with `msg`'s
    /// sender. So a sender adding to what they sent, naming it, is followed too, though their machine gave it an
    /// exchange of its own.
    pub(super) fn followed(&self, g: &Inner, msg: &Message) -> Result<Option<Started>> {
        self.followed_but(g, msg, None)
    }

    /// As `followed`, passing over the session `but`: the one a session is started in place of (`stand_in`).
    pub(super) fn followed_but(&self, g: &Inner, msg: &Message, but: Option<&str>) -> Result<Option<Started>> {
        // Most messages answer nothing, and most machines start no session.
        if msg.reply_to.is_none() || (g.starting.is_empty() && !any_started(&g.store)?) {
            return Ok(None);
        }
        let person = msg.from.split_once('/').map_or(msg.from.as_str(), |(p, _)| p);
        let compatible = |s: &Started| {
            Some(s.key.as_str()) != but
                && self
                    .inbox_target_agent(g, msg, &s.project)
                    .is_none_or(|target| Agent::named(&s.agent) == Some(target))
        };
        let session_of = |r: &MessageRecord| -> Result<Option<Started>> {
            if r.message.id == msg.id || (r.sender.person != person && r.recipient.person != person) {
                return Ok(None);
            }
            if let Some(s) = g.starting.values().find(|s| s.message == r.message.id) {
                return Ok(Some(s.clone()).filter(compatible));
            }
            let key = g
                .store
                .get(&format!("{MESSAGE}{}", r.message.id))?
                .or_else(|| r.route_reason_args.get("started_key").cloned());
            Ok(key.and_then(|key| self.started(g, &key)).filter(compatible))
        };
        let mut chain: Vec<MessageRecord> = Vec::new();
        let mut next = msg.reply_to.clone();
        while let Some(id) = next.take() {
            if chain.len() >= CHAIN || chain.iter().any(|r| r.message.id == id) {
                break;
            }
            let Some(r) = g.store.record_by_id(&id)? else { break };
            if let Some(s) = session_of(&r)? {
                return Ok(Some(s));
            }
            next = r.message.reply_to.clone();
            chain.push(r);
        }
        let mut roots: Vec<String> = chain.iter().map(|r| r.root_id.clone()).collect();
        roots.dedup();
        for root in roots {
            for r in g.store.thread(&root)?.iter().rev() {
                if let Some(s) = session_of(r)? {
                    return Ok(Some(s));
                }
            }
        }
        Ok(None)
    }

    /// Starts a session for `msg`, kept already as `routing` and to the project called `project`, in the background:
    /// it has it once the agent has started (or, failing that, it waits in the inbox, saying why).
    pub(super) fn start_later(
        self: &Arc<Self>,
        g: &mut Inner,
        msg: Message,
        project: String,
        launch: Launch,
        reason: Why,
        selection: &'static str,
    ) {
        // A conversation's reception starts with all of it that waits for it, oldest first.
        let msgs = match (&launch.conversation, &launch.resume) {
            (Some(conv), None) => self.reception_waiting(g, conv, msg),
            _ => vec![msg],
        };
        self.run_later(g, Job { msgs, project, launch, routed: Some((reason, selection)) });
    }

    fn run_later(self: &Arc<Self>, g: &mut Inner, job: Job) {
        // Counted from now: what comes meanwhile sees the room it takes. A reception is held by its conversation, which
        // what comes for it meanwhile waits on (`reception_follow`).
        let held = match (
            job.new_board_lead(),
            job.launch.conversation.as_ref().or(job.launch.assign.as_ref()),
            &job.launch.resume,
        ) {
            (Some(board_id), _, _) => board_lead_start_key(board_id),
            (_, Some(conv), None) => held_for(conv),
            _ => held_for(&job.msgs[0].id),
        };
        self.spawned.lock().unwrap().insert(held.clone(), 0);
        let first = &job.msgs[0];
        let s = job.launch.resume.as_deref().cloned().unwrap_or_else(|| Started {
            key: held.clone(),
            name: String::new(),
            agent: job.launch.agent.kind().into(),
            project: job.project.clone(),
            from: first.from.split('/').next().unwrap_or_default().into(),
            message: first.id.clone(),
            at: util::now_ms(),
            conversation: job.launch.conversation.clone(),
            cwd: Some(job.launch.cwd.clone()),
        });
        g.starting.insert(s.key.clone(), s.clone());
        let this = self.clone();
        let slot = StartSlot { daemon: this.clone(), held: held.clone(), starting_key: s.key.clone() };
        tokio::spawn(async move {
            let res = this.run(&job, &held).await;
            drop(slot);
            if let Err(e) = res {
                log(&format!("starting a {} session in {}: {e:#}", job.launch.agent.shown(), job.project));
                let why = Why::new(
                    "new_session_failed",
                    format!("a {} session couldn't be started for it: {e:#}", job.launch.agent.shown()),
                )
                .with("agent", job.launch.agent.cli());
                this.back_to_inbox(&job, why);
            }
            this.retry_starts();
            this.arrived.notify_waiters();
        });
    }

    /// Starts the agent for `job`, then hands it its messages, recorded as that session's.
    async fn run(self: &Arc<Self>, job: &Job, held: &str) -> Result<()> {
        if job.routed.is_some() {
            let g = self.lock_inner();
            let r = g.store.record_by_id(&job.msgs[0].id)?;
            // Handled meanwhile, or no longer this machine's: left as it is.
            if !r.is_some_and(|r| r.status == "routing" && self.ours(&g, &r)) {
                return Ok(());
            }
        }
        let expected = self
            .resolve_project(&job.project)
            .ok_or_else(|| anyhow!("the session's project is no longer registered"))?;
        anyhow::ensure!(
            self.holds_project(&expected, &job.launch.cwd),
            "the session's working folder no longer belongs to its project"
        );
        if expected.is_no_project() {
            self.ensure_no_project_dir()?;
        }
        let mut checked = job.clone();
        let original_cwd = job.launch.cwd.clone();
        let is_board_lead_resume = checked.launch.resume.as_ref().is_some_and(|s| {
            checked.msgs.first().and_then(|m| m.board_id.as_deref()).is_some_and(|bid| {
                let g = self.lock_inner();
                self.is_board_lead(&g, bid, &s.name)
            })
        });
        let headless = checked.launch.headless || is_board_lead_resume;
        let board_wt = if !headless && checked.launch.resume.is_none() && checked.launch.conversation.is_none() {
            let g = self.lock_inner();
            self.board_stage_worktree(&g, &checked.msgs, &expected)
        } else {
            None
        };
        if let Some(ref wt) = board_wt
            && checked.launch.cwd != *wt
        {
            checked.launch.cwd = wt.clone();
            checked.launch.dirs = writable_dirs(&expected, wt);
            let mut g = self.lock_inner();
            if let Some(s) = g.starting.get_mut(held) {
                s.cwd = Some(wt.clone());
            }
        }
        let use_agy_desktop = !headless
            && checked.launch.agent == Agent::Agy
            && checked.launch.resume.is_none()
            && self.has_agy_sidecar();
        // Brand-new non-reception project sessions default to an isolated git worktree so external edits never collide
        // with the owner's active checkout. Sessions already assigned to a shared board worktree reuse it directly;
        // AGY desktop sessions and headless board orchestrators do not create per-message worktrees.
        if !use_agy_desktop
            && !headless
            && checked.launch.resume.is_none()
            && checked.launch.conversation.is_none()
            && !expected.is_no_project()
            && board_wt.is_none()
            && !is_isolated_worktree(&checked.launch.cwd)
        {
            let state_home = self.state.home.clone();
            let project_name = checked.project.clone();
            let base_cwd = checked.launch.cwd.clone();
            let msg_id = checked.msgs[0].id.clone();
            let in_use = self.active_worktree_dirs();
            if let Ok(Some(wt)) = tokio::task::spawn_blocking(move || {
                prepare_isolated_worktree(&state_home, &project_name, &base_cwd, &msg_id, &in_use)
            })
            .await
            {
                checked.launch.cwd = wt.clone();
                checked.launch.dirs = writable_dirs(&expected, &wt);
                let mut g = self.lock_inner();
                if let Some(s) = g.starting.get_mut(held) {
                    s.cwd = Some(wt);
                }
            }
        }
        let Launch { agent, bin, cwd, dirs, resume, conversation, .. } = &checked.launch;
        let git = self.git(cwd).await;
        // A conversation's reception: the project's history searched before it starts, what was found its to start with.
        let searched = match (conversation, resume) {
            (Some(conv), None) => Some(self.first_search(conv).await?),
            _ => None,
        };
        // Still to be started as it was chosen to be: its project its sender's to have it go to, as it answers.
        if let (Some(conv), None) = (conversation.as_ref().or(checked.launch.assign.as_ref()), resume) {
            self.still_startable(conv, checked.launch.assign.is_some())?;
        }
        let expected = self
            .resolve_project(&checked.project)
            .ok_or_else(|| anyhow!("the session's project is no longer registered"))?;
        anyhow::ensure!(
            self.holds_project(&expected, cwd),
            "the session's working folder no longer belongs to its project"
        );
        let is_no_project = expected.is_no_project();
        let prompt = {
            let g = self.lock_inner();
            self.first_prompt(&g, &checked, searched.as_ref())
        };
        let job = &checked;
        // Prefer creating new AGY sessions natively inside Antigravity Desktop via `agy-sidecar` so they appear in
        // the user's Antigravity UI and survive Peerly daemon restarts. Fall back to `agy` CLI if unavailable.
        if use_agy_desktop {
            let content = match &prompt.told {
                Some(t) => format!("{t}\n\n{}", prompt.shown),
                None => prompt.shown.clone(),
            };
            let title = prompt
                .title
                .clone()
                .or_else(|| job.msgs.first().and_then(|m| m.summary.as_deref()).and_then(render::board_title))
                .unwrap_or_else(|| format!("{} · {}", crate::BRAND, job.project));
            if let Some(conv) = conversation {
                self.reception_spawning(conv, true);
            }
            match self.start_agy_desktop(cwd, &title, checked.launch.model.as_deref(), &content).await {
                Ok(thread) => {
                    let key = format!("{}:{thread}", Agent::Agy.kind());
                    let name = self.enter(&key, Agent::Agy, cwd, None, &git)?;
                    let mut g = self.lock_inner();
                    self.spawned.lock().unwrap().remove(held);
                    g.starting.remove(held);
                    let took = self.took(&mut g, job, &key, &name).unwrap_or_else(|e| {
                        log(&format!("recording what {} was started with: {e:#}", self.addr(&name)));
                        true
                    });
                    if took {
                        if let Err(e) = self.join_start(&mut g, held, &key) {
                            log(&format!("placing follow-ups for {}: {e:#}", self.addr(&name)));
                        }
                        if let Some(conv) = conversation {
                            self.reception_leftovers(&mut g, conv);
                        }
                    } else {
                        g.live.remove(&key);
                    }
                    return Ok(());
                }
                Err(e) => {
                    log(&format!("Antigravity desktop start failed, falling back to agy CLI: {e:#}"));
                }
            }
        }
        // All that may fail before the agent starts, before anything is put on here for it.
        let run = Run::new()?;
        let codex_headless = *agent == Agent::Codex && headless;
        let shown = if *agent == Agent::Agy {
            let content = match &prompt.told {
                Some(t) => format!("{t}\n\n{}", prompt.shown),
                None => prompt.shown.clone(),
            };
            format!(
                "{}\n",
                serde_json::json!({
                    "event": "user",
                    "message": { "role": "user", "content": content },
                })
            )
        } else if codex_headless {
            match &prompt.told {
                Some(t) => format!("{t}\n\n{}", prompt.shown),
                None => prompt.shown.clone(),
            }
        } else {
            prompt.shown.clone()
        };
        std::fs::write(run.file("prompt.txt"), &shown)?;
        let told = match &prompt.told {
            Some(told) if *agent != Agent::Agy && !codex_headless => {
                std::fs::write(run.file("told.txt"), told)?;
                Some(run.file("told.txt"))
            }
            _ => None,
        };
        let (stdin, stdout, stderr) = (
            std::fs::File::open(run.file("prompt.txt"))?,
            std::fs::File::create(run.file("out.txt"))?,
            std::fs::File::create(run.file("err.txt"))?,
        );
        // Resolve the runner binary before `self.enter` puts a pre-spawn Claude session into `live`, so a missing
        // runner never leaves a dangling entry behind.
        let runner_bin = runner(*agent, bin, headless)?;
        // Claude Code's session is named, as its list shows it: put on here first, by the id it is given, for that name,
        // and taken off again if its agent doesn't start. Codex and AGY say which thread/conversation started once they have.
        let mut key = match resume {
            Some(s) => Some(s.key.clone()),
            None if agent.runner().preallocates_id() => Some(format!("{}:{}", agent.kind(), uuid())),
            None => None,
        };
        let entered = match &key {
            Some(k) if resume.is_none() => Some(self.enter(k, *agent, cwd, None, &git)?),
            _ => None,
        };
        let name = entered.clone().or_else(|| resume.as_ref().map(|s| s.name.clone()));
        let id = key.as_deref().map(|k| k.split_once(':').map_or(k, |(_, id)| id).to_string());
        // Codex runs in the sandbox its config gives a project it trusts; one it doesn't (or the built-in projectless
        // workspace), only reading, as a session its person opened there would. AGY runs sandboxed in the projectless
        // workspace too.
        let trusted = codex_trusts(cwd, git.root.as_deref(), Some(&original_cwd));
        let read_only =
            (*agent == Agent::Codex && (is_no_project || !trusted)) || (*agent == Agent::Agy && is_no_project);
        let mut cmd = tokio::process::Command::new(runner_bin);
        let to = Told {
            told: told.as_deref(),
            title: prompt.title.as_deref(),
            model: checked.launch.model.as_deref(),
            headless,
            no_subagents: checked.msgs.iter().any(|m| m.board_id.is_some()),
        };
        cmd.args(args(*agent, bin, cwd, dirs, id.as_deref(), resume.is_some(), name.as_deref(), read_only, &to));
        cmd.current_dir(cwd).stdin(stdin).stdout(stdout).stderr(stderr);
        cmd.kill_on_drop(true);
        for var in AGENT_VARS {
            cmd.env_remove(var);
        }
        if *agent == Agent::Agy {
            super::pick::strip_agy_env(&mut cmd, std::env::vars_os().map(|(k, _)| k));
        }
        if let Some(conv) = conversation {
            self.reception_spawning(conv, resume.is_none());
        }
        // A group of its own: it finishes its turn though this daemon stops (for an update, say) meanwhile.
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                if let (Some(_), Some(k)) = (&entered, &key) {
                    self.lock_inner().live.remove(k);
                }
                bail!("starting {}: {e}", bin.display());
            }
        };
        let pid = child.id().unwrap_or_default();
        // Running from here: stopped, with all it started, unless it becomes the session here that has its messages
        // (else they would go to the inbox and be answered too).
        let mut stop = super::pick::Tree(Some(pid));
        if key.is_none() {
            match thread_started(&mut child, &run).await {
                Ok(thread) => key = Some(format!("{}:{thread}", agent.kind())),
                Err(e) => {
                    drop(stop);
                    let _ = child.wait().await;
                    return Err(e);
                }
            }
        }
        let key = key.expect("known by now");
        // Seen to its end from here (`after_run`), not as one that left unseen (`left`), from when it is on by its process.
        self.awaited.lock().unwrap().insert(key.clone());
        let name = match self.enter(&key, *agent, cwd, Some(pid), &git) {
            Ok(name) => name,
            Err(e) => {
                self.awaited.lock().unwrap().remove(&key);
                if entered.is_some() {
                    self.lock_inner().live.remove(&key);
                }
                drop(stop);
                let _ = child.wait().await;
                return Err(e);
            }
        };
        let took = {
            let mut g = self.lock_inner();
            let mut spawned = self.spawned.lock().unwrap();
            spawned.remove(held);
            spawned.insert(key.clone(), pid);
            drop(spawned);
            g.starting.remove(resume.as_ref().map_or(held, |s| s.key.as_str()));
            // Started, it has its prompt whatever this says: watched to its end either way, unless it took none of it.
            let took = self.took(&mut g, job, &key, &name).unwrap_or_else(|e| {
                log(&format!("recording what {} was started with: {e:#}", self.addr(&name)));
                true
            });
            if took {
                // Follow-ups accepted before Codex announced its thread keep that same session.
                if let Err(e) = self.join_start(&mut g, held, &key) {
                    log(&format!("placing follow-ups for {}: {e:#}", self.addr(&name)));
                }
                // And what else of its conversation came meanwhile, queued for no start: to it too, not left routing.
                if let Some(conv) = conversation {
                    self.reception_leftovers(&mut g, conv);
                }
            } else {
                self.spawned.lock().unwrap().remove(&key);
                g.live.remove(&key);
            }
            took
        };
        // Refused what it was started with (its conversation changed meanwhile): stopped, with all it started, before it
        // answers any of it. What it was to take is where its binding left it, nothing else undone.
        if !took {
            self.awaited.lock().unwrap().remove(&key);
            drop(stop);
            let _ = child.wait().await;
            log(&format!("stopped {}: what it was started with is no longer its", self.addr(&name)));
            return Ok(());
        }
        stop.0 = None;
        let this = self.clone();
        let (job_ids, agent, offline_user) =
            (job.msgs.iter().map(|m| m.id.clone()).collect::<Vec<_>>(), *agent, job.launch.offline_user);
        let (project, conversation) = (job.project.clone(), conversation.clone().or(job.launch.assign.clone()));
        let agy_dirs = crate::hosts::agy::data_dirs();
        tokio::spawn(async move {
            let status = child.wait().await;
            this.spawned.lock().unwrap().remove(&key);
            let address = this.addr(&name);
            let err = run.last_error();
            drop(run);
            let failed = match status {
                Ok(s) if s.success() => {
                    let kind = if offline_user { "resumed for offline mail" } else { "started for a message" };
                    log(&format!("session {address} ({kind}) ended its turn"));
                    None
                }
                Ok(s) => {
                    let kind = if offline_user { "resumed for offline mail" } else { "started for a message" };
                    log(&format!("session {address} ({kind}) failed ({s}): {err}"));
                    let why = if offline_user {
                        Why::new("session_resume_failed", format!("{name} is offline and couldn't be resumed: {err}"))
                            .with("agent", agent.cli())
                            .with("session", &name)
                    } else {
                        Why::new(
                            "new_session_failed",
                            format!("the {} session started for it failed: {err}", agent.shown()),
                        )
                        .with("agent", agent.cli())
                        .with("session", &name)
                    };
                    let left = this.failed(&job_ids, &project, why);
                    Some((err, left))
                }
                Err(e) => {
                    log(&format!("waiting for session {address}: {e}"));
                    None
                }
            };
            if let Some(conv) = &conversation {
                this.reception_ended(conv, failed.as_ref().map(|(err, left)| (err.as_str(), *left)));
            }
            this.after_run_in(&key, pid, agy_dirs).await;
            this.awaited.lock().unwrap().remove(&key);
            this.retry_starts();
        });
        Ok(())
    }

    /// Puts the session `key` on here, as one the daemon knows by its key alone until its own server and hooks come
    /// (they find it by that key), alive while its agent's process is. Returns its name.
    fn enter(&self, key: &str, agent: Agent, cwd: &str, pid: Option<u32>, git: &crate::git::GitInfo) -> Result<String> {
        if let Some(l) = self.lock_inner().live.get_mut(key) {
            l.reg.pid = pid.or(l.reg.pid);
            l.last_hook = l.last_hook.or(Some(util::now_ms()));
            return Ok(l.name.clone());
        }
        let reg = SessionReg {
            key: key.to_string(),
            agent: agent.kind().to_string(),
            cwd: cwd.to_string(),
            agent_session_id: key.split_once(':').map(|(_, id)| id.to_string()),
            pid,
            tier: Tier::Pull,
            name: Some(unique_name(agent, cwd, git, key)),
        };
        let (registered, _) = self.register_quiet_with(None, reg, git.clone(), Said::Guess, |g, k| {
            if let Some(l) = g.live.get_mut(k) {
                l.reg.pid = pid.or(l.reg.pid);
                l.last_hook = l.last_hook.or(Some(util::now_ms()));
            }
        })?;
        Ok(registered.name)
    }

    /// `job`'s messages, recorded as handed to the session `key` (called `name`) as it started; its person told.
    /// Whether it took them: a conversation's session started for it whose binding was refused (`reception_bound`)
    /// took none, and is to be stopped.
    fn took(self: &Arc<Self>, g: &mut Inner, job: &Job, key: &str, name: &str) -> Result<bool> {
        let address = self.addr(name);
        // Bind while the start slot is being exchanged for the live session, before join_start places its mail.
        if let Some(board_id) = job.new_board_lead() {
            self.bind_board_lead(g, board_id, &address)?;
        }
        let ids: Vec<String> = job.msgs.iter().map(|m| m.id.clone()).collect();
        let resumed = job.launch.resume.is_some();
        // A conversation's session entering it (started for it, or resumed by its person from the inbox): bound to it,
        // with all it took, in one go (`reception_bind`), or not at all.
        let conversation = job.launch.conversation.as_ref().or(job.launch.assign.as_ref());
        let entering = conversation.filter(|conv| {
            !resumed || g.store.conversation(conv).ok().flatten().is_some_and(|c| c.state == ConvState::Starting)
        });
        match (conversation, entering, &job.routed) {
            (_, Some(conv), Some((reason, selection))) => {
                if !self.reception_bound(g, conv, key, name, &ids, reason, selection, &job.project)? {
                    return Ok(false);
                }
            }
            // Resumed for more of the conversation it has (an answer sent to it by name, say): its sender's is the
            // conversation's, as handed it would be; each kept as in it; and it has the conversation again.
            (Some(conv), None, Some(_)) => {
                for id in &ids {
                    self.reception_attach(g, id, conv, false);
                }
                self.reception_resumed(g, conv, key, &ids);
                let why = Why::new("thread", format!("{address} was resumed for it")).with("session", &address);
                self.conversation_to(g, conv, &[ConvState::Inbox], ConvState::Bound, Some(&why));
            }
            // Its mail already, which came while it ran: the session it is in its host, for the desktop.
            (Some(conv), _, None) => self.reception_resumed(g, conv, key, &ids),
            _ => {}
        }
        if let (None, Some((reason, selection))) = (entering, &job.routed) {
            // What follows the first in its exchange goes with it, as more of what the person gave this session.
            let more = Why::new("assigned_thread", format!("more in the exchange the person gave {address}"));
            for (n, id) in ids.iter().enumerate() {
                let (reason, selection) = if n == 0 { (reason, *selection) } else { (&more, "thread") };
                let route = MessageRoute {
                    recipient_project: Some(job.project.clone()),
                    delivered_session: Some(address.clone()),
                    selection: Some(selection.to_string()),
                    reason: Some(reason.clone().with("session", name)),
                };
                g.store.route_message(id, &route)?;
                let why =
                    Why { text: format!("for {address}: {}", reason.text), ..reason.clone() }.with("session", &address);
                g.store.status(id, "received", util::now_ms(), &why)?;
            }
        }
        let (method, evidence) = if job.launch.offline_user {
            ("resumed_session", Why::new("handed_resumed_session", "resumed the offline AGY CLI session for its mail"))
        } else if resumed {
            (
                "resumed_session",
                Why::new("handed_resumed_session", "given to the session started for its exchange, resumed for it"),
            )
        } else {
            ("new_session", Why::new("handed_new_session", "given as the first prompt of a session started for it"))
        };
        self.handed(g, key, &ids, Some(method), &evidence, None)?;
        let first = &job.msgs[0];
        let person = first.from.split_once('/').map_or(first.from.as_str(), |(p, _)| p).to_string();
        if !job.launch.offline_user {
            let kept = match job.launch.resume.as_deref() {
                // By the name it was started with, which its answers gave: what answers them goes by that. One an older
                // version kept learns where it runs now.
                Some(s) => Started { cwd: s.cwd.clone().or_else(|| Some(job.launch.cwd.clone())), ..s.clone() },
                None => Started {
                    key: key.to_string(),
                    name: name.to_string(),
                    agent: job.launch.agent.kind().to_string(),
                    project: job.project.clone(),
                    from: person.clone(),
                    message: first.id.clone(),
                    at: util::now_ms(),
                    conversation: job.launch.conversation.clone(),
                    cwd: Some(job.launch.cwd.clone()),
                },
            };
            g.store.set(&format!("{STARTED}{key}"), &serde_json::to_string(&kept).expect("it serializes"))?;
            for id in &ids {
                self.note_started(g, id, key);
            }
            if resumed {
                let mut times = self.resumes(g, key);
                times.push(util::now_ms());
                g.store.set(&format!("{RESUMED}{key}"), &serde_json::to_string(&times).expect("it serializes"))?;
            }
        }
        let lang = self.lang();
        let agent = job.launch.agent;
        let what = if resumed { "resumed" } else { "started" };
        let place = if job.project == crate::config::NO_PROJECT_NAME {
            lang.pick("无项目会话", "Projectless session").to_string()
        } else {
            lang.pick(format!("{} 项目", job.project), format!("Project {}", job.project))
        };
        let (title, body) = if resumed {
            (lang.pick(format!("{name} 续上了，处理 {person} 的消息"), format!("Resumed {name} for {person}")), place)
        } else {
            (
                lang.pick(
                    format!("新开了 {} 会话处理 {person} 的消息", agent.shown()),
                    format!("Started {} session for {person}", agent.shown()),
                ),
                format!("{name} · {place}"),
            )
        };
        // A reception isn't its person's to take up: nothing pops up for it.
        if job.launch.conversation.is_none() {
            // Clicked, the message it took: its card opens the session.
            let click = match ids.first() {
                Some(id) => crate::proto::BannerClick::Message { message_id: id.clone() },
                None => crate::proto::BannerClick::List,
            };
            let _ = self.alert(&format!("new_session:{key}"), &title, &body, click);
        }
        if job.routed.is_some() {
            let note = format!("given to {address}, a {} session started for it", agent.shown());
            for id in &ids {
                self.placed_anew(g, id, &note);
            }
        }
        log(&format!("session {address} {what} in {} for {}", job.project, ids.join(", ")));
        Ok(true)
    }

    /// What a session starts with: why it was started and what is expected of it, then its messages, framed as any
    /// session is handed them. A conversation's reception reads its messages as its person does (`reception_letter`),
    /// what else it is told apart from them (`Prompt::told`): its host's own instructions when it starts; resumed, a
    /// Codex thread's (its app-server adds them to the thread for its model alone), while Claude Code's keeps those it
    /// started with, so the messages' own note comes under them there too.
    fn first_prompt(&self, g: &Inner, job: &Job, searched: Option<&super::reception::Searched>) -> Prompt {
        let person = &self.person;
        // A conversation's reception starts with what the desk knows of it and the project's history searched.
        if let (Some(conv), None, Some(searched)) = (&job.launch.conversation, &job.launch.resume, searched) {
            return self.reception_prompt(g, conv, &job.msgs, job.launch.agent.kind(), searched);
        }
        let manual = job.routed.as_ref().is_some_and(|(_, selection)| *selection == "manual");
        let projectless = job.project == crate::config::NO_PROJECT_NAME;
        let brand = crate::BRAND;
        let lead = match &job.launch.resume {
            Some(s) if job.launch.conversation.is_some() && projectless => format!(
                "{brand} resumed this projectless session ({}) for more in the conversation it was started \
                 for. Handle it as before: an automatic reception session in an isolated read-only workspace, nothing \
                 approved interactively here.",
                s.name
            ),
            Some(s) if job.launch.conversation.is_some() => format!(
                "{brand} resumed this session ({}) for more in the conversation it was started for. Handle it as \
                 before: an automatic reception session, nothing approved interactively here. What happened in the \
                 project since your last answer is in its history too: search it again (history_search) when the \
                 question may need it.",
                s.name
            ),
            Some(s) if manual => format!(
                "{person} resumed this session ({}) from their inbox, for more in the exchange it was started for. \
                 Handle it as before: {person} isn't watching this session.",
                s.name
            ),
            Some(s) => format!(
                "{brand} resumed this session ({}) for more in the exchange it was started for. Handle it as \
                 before: {person} isn't watching this session.",
                s.name
            ),
            None if let Some(i) = &job.launch.instead => {
                if projectless {
                    format!(
                        "{brand} started this projectless session on {person}'s computer, in place of {}, the \
                         session of {person}'s the message below was sent to: {}. {person} isn't watching this \
                         session, and may resume it later.",
                        i.name, i.why
                    )
                } else {
                    format!(
                        "{brand} started this session in the project {} on {person}'s computer, in place of {}, \
                         the session of {person}'s the message below was sent to: {}. What it did is in the project's \
                         history (history_read with the ref {}). {person} isn't watching this session, and may resume \
                         it later.",
                        job.project,
                        i.name,
                        i.why,
                        history_ref(&i.key)
                    )
                }
            }
            None if manual && projectless => format!(
                "{person} started this projectless session on their computer, from their inbox, for the {} below. \
                 {person} isn't watching this session, and may resume it later.",
                if job.msgs.len() > 1 { "messages" } else { "message" }
            ),
            None if manual => format!(
                "{person} started this session in the project {} on their computer, from their inbox, for the {} below. \
                 {person} isn't watching this session, and may resume it later.",
                job.project,
                if job.msgs.len() > 1 { "messages" } else { "message" }
            ),
            None if projectless => format!(
                "{brand} started this projectless session on {person}'s computer for the message below. \
                 {person} isn't watching this session, and may resume it later."
            ),
            None => format!(
                "{brand} started this session in the project {} on {person}'s computer for the message below: no \
                 open session of the project took it. {person} isn't watching this session, and may resume it later.",
                job.project
            ),
        };
        // Its work is what the message it was started for asks, which no user here set: an answer to what it asked
        // goes on with that work, and only an end to it, never a thanks, ends the exchange.
        let scope = if projectless { "within this projectless read-only session" } else { "within this project" };
        let expect = format!(
            "Do what the message asks, {scope}. If it asks something of you, answer its sender with {brand} \
             as it says below, saying what you did or why you couldn't. A message that answers what this \
             session asked doesn't end the work it was started for: go on with that work, and answer when it's done or \
             you need more from the sender. Once nothing is left of it and you owe no answer, just finish: don't reply \
             only to say a message arrived, or to thank, since another agent's session may answer that in turn. \
             Nothing here can be approved while you work: if something needs {person}'s own approval or action (a \
             command your sandbox or permissions refuse, a decision only they can make), don't wait for it; say in \
             your answer what {person} has to do."
        );
        let worktree_note = if !projectless
            && let Some(c) = crate::git::checkout(std::path::Path::new(&job.launch.cwd))
            && c.top != c.main
        {
            format!(
                " You are working in an isolated git worktree ({}) branched from the local default branch, without \
                 uncommitted changes from {person}'s main checkout ({}). For read-only progress or status questions, \
                 check project history (history_overview / history_search) and inspect {} read-only (never modify it). \
                 For code edits, work in this worktree; if your host sandbox keeps .git read-only and blocks git \
                 commit, leave your edits in this worktree and report the path and summary for {person} to commit.",
                job.launch.cwd,
                c.main.display(),
                c.main.display(),
            )
        } else {
            String::new()
        };
        let expect = format!("{expect}{worktree_note}");
        let actual = self.resolve_project(&job.project).filter(|p| self.holds_project(p, &job.launch.cwd));
        let origin = |m: &Message| match &job.launch.resume {
            Some(s) if g.live.contains_key(&s.key) => self.origin_to(g, &s.key, m),
            Some(s) => {
                let role = self.reception_role(g, &s.key);
                self.with_execution_mode(actual.as_ref(), self.received_origin(g, role.as_ref(), m))
            }
            None => self.with_execution_mode(actual.as_ref(), self.origin(g, m)),
        };
        if let (Some(_), Some(s)) = (&job.launch.conversation, &job.launch.resume) {
            let address = self.addr(&s.name);
            let agent = job.launch.agent.kind();
            let note =
                render::reception_mail_note(&job.msgs, origin, |m| self.answers_own(g, m, &address), agent, person);
            let told = format!("{lead} {expect}\n\n{note}");
            // Claude Code keeps the instructions it started with, whatever a resume says: the note goes with them.
            let footer = if job.launch.agent == Agent::Claude { note.as_str() } else { "" };
            let codex = job.launch.agent == Agent::Codex;
            let shown = render::reception_letter(&job.msgs, |m| self.teammate_shown(g, &m.from), false, footer, codex);
            return Prompt { shown, told: Some(told), title: None };
        }
        let msgs = render::for_agent(&job.msgs, origin, Some(job.launch.agent.kind()), false);
        let title = if job.launch.resume.is_none() {
            job.msgs.first().map(|m| {
                m.board_id
                    .as_deref()
                    .filter(|id| !id.trim().is_empty())
                    .and(m.summary.as_deref())
                    .and_then(render::board_title)
                    .unwrap_or_else(|| render::mail_title(&self.teammate_written(g, &m.from)))
            })
        } else {
            None
        };
        // In place of another session: what was said before in the exchange, which only that one had.
        let earlier = match &job.launch.instead {
            Some(_) => render::earlier_in_exchange(&self.before(g, &job.msgs[0]).unwrap_or_default()),
            None => String::new(),
        };
        Prompt { shown: format!("{lead} {expect}\n\n{earlier}{msgs}"), title, ..Prompt::default() }
    }

    /// `job`'s messages, which waited for a session that couldn't be started, to the inbox, saying why. A reception's:
    /// all it was to start with, its conversation with them.
    fn back_to_inbox(self: &Arc<Self>, job: &Job, why: Why) {
        let Some((reason, _)) = &job.routed else {
            // Mail left for a reception that couldn't be resumed for it stays its mail.
            if let Some(conv) = &job.launch.conversation {
                self.reception_ended(conv, Some((&why.text, 0)));
            } else if job.launch.offline_user {
                let ids: Vec<String> = job.msgs.iter().map(|m| m.id.clone()).collect();
                let name = job.launch.resume.as_deref().map_or("session", |s| s.name.as_str());
                let why = Why::new(
                    "session_resume_failed",
                    format!("{name} is offline and couldn't be resumed: {}", why.text),
                )
                .with("session", name);
                self.failed(&ids, &job.project, why);
            } else if let Some(msg) = job.msgs.first()
                && let Some(bid) = msg.board_id.as_deref()
            {
                self.on_board_stage_launch_failed(bid, msg, &why.text);
            }
            return;
        };
        if let Some(conv) = job.launch.conversation.as_ref().or(job.launch.assign.as_ref()) {
            let why = Why { text: format!("{}; but {}", reason.text, why.text), ..why }.with("project", &job.project);
            self.reception_unstarted(conv, &job.msgs, &job.project, why, job.launch.resume.is_none());
            return;
        }
        let mut g = self.lock_inner();
        let why = Why { text: format!("{}; but {}", reason.text, why.text), ..why }.with("project", &job.project);
        for msg in &job.msgs {
            let id = &msg.id;
            let Ok(Some(r)) = g.store.record_by_id(id) else { continue };
            if r.status != "routing" || !self.ours(&g, &r) {
                continue;
            }
            let msg = r.message.clone();
            if let Err(e) = self.place(&mut g, &msg, &job.project, Route::Inbox { reason: why.clone() }) {
                log(&format!("leaving {id} in the inbox: {e:#}"));
            }
            self.placed_anew(&mut g, id, &why.text);
        }
    }

    /// The messages `ids`, unanswered, back to the inbox, saying why: a session started for them failed on them, or
    /// isn't resumed for them again.
    /// How many it left there.
    fn failed(self: &Arc<Self>, ids: &[String], project: &str, why: Why) -> usize {
        let g = self.lock_inner();
        let mut left = 0;
        for id in ids {
            let Ok(Some(r)) = g.store.record_by_id(id) else { continue };
            if r.status == "replied" || !self.ours(&g, &r) {
                continue;
            }
            let route = MessageRoute {
                recipient_project: Some(project.to_string()),
                delivered_session: None,
                selection: Some("inbox".into()),
                reason: Some(why.clone()),
            };
            let msg = r.message.clone();
            if let Err(e) =
                g.store.route_message(id, &route).and_then(|_| self.to_inbox(&g, &msg, Some(project), &why).map(|_| ()))
            {
                log(&format!("leaving {id} in the inbox: {e:#}"));
            } else {
                left += 1;
            }
        }
        left
    }

    /// The session `key`, its process `pid`, left (its process ended, its connection closed, its hooks said it ended).
    /// One started here for a message that no one here sees through to its end (it ran on through a restart of this
    /// daemon, which started it) is seen to as one that is (`after_run`), once its process has ended (`see_to_left`):
    /// one that left with its process still running (its hooks saying it ends, its server gone) may still take its
    /// mail, and is never resumed alongside itself. With no process known, nothing says it ended: it is left alone.
    pub(super) fn left(&self, g: &mut Inner, key: &str, pid: Option<u32>) {
        let Some(pid) = pid else { return };
        if self.awaited.lock().unwrap().contains(key) || g.left_started.iter().any(|(k, _)| k == key) {
            return;
        }
        let wake_agy_cli = !self.headless
            && key.strip_prefix(&format!("{}:", agent::AGY)).is_some_and(crate::hosts::agy::owned_by_cli)
            && g.store.session_by_key(key).ok().flatten().is_some_and(|r| {
                let project = self.project_for_cwd(&r.cwd, &r.dirs);
                g.pending(&self.addr(&r.name))
                    .unwrap_or_default()
                    .iter()
                    .any(|m| self.effective_wake(g, m, project.as_ref()))
            });
        if !self.is_started(g, key) && !wake_agy_cli {
            return;
        }
        g.left_started.push((key.to_string(), pid));
    }

    /// Sees to what the started sessions that left unseen (`left`) left, each as one this daemon started, once its
    /// process has ended. One whose process still runs waits for that, unless it is on here again (its own once more).
    pub(super) fn see_to_left(self: &Arc<Self>) {
        let left = std::mem::take(&mut self.lock_inner().left_started);
        let agy_dirs = crate::hosts::agy::data_dirs();
        let mut running = Vec::new();
        for (key, pid) in left {
            if util::pid_alive(pid) {
                if !self.lock_inner().live.contains_key(&key) {
                    running.push((key, pid));
                }
                continue;
            }
            if !self.awaited.lock().unwrap().insert(key.clone()) {
                continue;
            }
            let this = self.clone();
            let dirs = agy_dirs.clone();
            tokio::spawn(async move {
                this.after_run_in(&key, pid, dirs).await;
                this.awaited.lock().unwrap().remove(&key);
            });
        }
        self.lock_inner().left_started.extend(running);
    }

    /// Once the agent of the session `key`, started here as process `pid`, has ended: what came for it meanwhile that
    /// it didn't take, it is resumed for. Its own MCP server may keep it on here a moment longer: that is waited out
    /// (it is as good as gone anyway), unless another process has it by then (its person, resuming it), which takes its
    /// mail as any session does.
    async fn after_run_in(self: &Arc<Self>, key: &str, pid: u32, agy_dirs: Vec<PathBuf>) {
        let elsewhere =
            |g: &Inner| g.live.get(key).and_then(|l| l.reg.pid).is_some_and(|p| p != pid && util::pid_alive(p));
        for _ in 0..LINGER_STEPS {
            {
                let mut g = self.lock_inner();
                self.prune(&mut g);
                if elsewhere(&g) {
                    return;
                }
                if !g.live.contains_key(key) {
                    break;
                }
            }
            tokio::time::sleep(LINGER_STEP).await;
        }
        {
            let mut g = self.lock_inner();
            if elsewhere(&g) {
                return;
            }
            let Some(s) = self.started(&g, key) else {
                // Offline user-started `agy-cli` session whose process has exited while waking mail waited in its
                // mailbox (either arrived while idle before exit, or arrived mid-turn during an offline resume).
                if !self.headless
                    && key
                        .strip_prefix(&format!("{}:", agent::AGY))
                        .is_some_and(|id| crate::hosts::agy::owned_by_cli_in(&agy_dirs, id))
                    && !g.starting.contains_key(key)
                    && let Some(r) = g.store.session_by_key(key).ok().flatten()
                {
                    let project = self.project_for_cwd(&r.cwd, &r.dirs);
                    let pending = g.pending(&self.addr(&r.name)).unwrap_or_default();
                    if pending.iter().any(|m| self.effective_wake(&g, m, project.as_ref())) {
                        g.live.remove(key);
                        self.wake_offline_agy_cli_in(&mut g, r, agy_dirs);
                    }
                }
                return;
            };
            let name = match g.live.get(key) {
                Some(l) => l.name.clone(),
                None => g.store.session_by_key(key).ok().flatten().map_or(s.name.clone(), |r| r.name),
            };
            let pending = g.pending(&self.addr(&name)).unwrap_or_default();
            // A Codex thread is resumed for what may wake it as any offline one is (`to_offline`), whoever started it:
            // what its lingering server keeps of it on here is as good as gone.
            if offline::queued_into(key) {
                if pending.iter().any(|m| m.wake)
                    && !g.starting.contains_key(key)
                    && let Some(r) = self.kept(&g, &s)
                {
                    g.live.remove(key);
                    self.wake_offline(&mut g, r);
                }
                return;
            }
            let project = self.resolve_project(&s.project);
            let msgs: Vec<Message> =
                pending.into_iter().filter(|m| self.effective_wake(&g, m, project.as_ref())).collect();
            let Some(first) = msgs.first() else { return };
            if g.starting.contains_key(key) {
                return;
            }
            match self.startable(&g, &s.project, first, Some(&s)) {
                Ok(launch) => self.run_later(&mut g, Job { msgs, project: s.project.clone(), launch, routed: None }),
                Err(_) => {
                    for msg in msgs {
                        let route = self.resumed(&g, &msg, &s);
                        if let Err(e) = self.placed_late(&mut g, &msg, &s.project, route) {
                            log(&format!("placing mail left for {}: {e:#}", s.name));
                        }
                    }
                }
            }
        }
    }

    fn join_start(self: &Arc<Self>, g: &mut Inner, held: &str, key: &str) -> Result<()> {
        let waiting = g.store.unplaced(g.team.as_ref().map(|t| t.id.as_str()))?;
        for id in waiting {
            let Some(r) = g.store.record_by_id(&id)? else { continue };
            if r.route_reason_args.get("started_key").is_some_and(|k| k == held)
                && let Some(route) = self.waiting_route(g, &r.message, key, r.selection.as_deref())
            {
                self.placed_late(g, &r.message, r.recipient.project.as_deref().unwrap_or_default(), route)?;
            }
        }
        Ok(())
    }

    /// A person resumed this session themselves: its queued resumes are now ordinary mail, before registration or
    /// hooks read its mailbox. No background slot has to become free, and no other session's queue is retried.
    pub(super) fn waiting_mail(&self, g: &mut Inner, key: &str) -> Result<()> {
        if g.starting.contains_key(key) || self.started(g, key).is_none() {
            return Ok(());
        }
        let ids = g.store.unplaced(g.team.as_ref().map(|t| t.id.as_str()))?;
        for id in ids {
            let Some(r) = g.store.record_by_id(&id)? else { continue };
            if r.route_reason_args.get("started_key").map(String::as_str) != Some(key) || !self.ours(g, &r) {
                continue;
            }
            let Some(project) = r.recipient.project.as_deref() else { continue };
            if let Some(route @ Route::Session { .. }) = self.waiting_route(g, &r.message, key, r.selection.as_deref())
            {
                let route = route.record(project);
                g.store.route_message(&id, &route)?;
                if let Some(why) = route.reason {
                    g.store.status(&id, "received", util::now_ms(), &why)?;
                }
                self.note_started(g, &id, key);
            }
        }
        self.arrived.notify_waiters();
        Ok(())
    }

    /// A slot freed by any start/turn can resume another session's queued mail, not just its own.
    pub(super) fn retry_starts(self: &Arc<Self>) {
        let mut g = self.lock_inner();
        let ids = g.store.unplaced(g.team.as_ref().map(|t| t.id.as_str())).unwrap_or_default();
        for id in ids {
            let Ok(Some(r)) = g.store.record_by_id(&id) else { continue };
            let Some(key) = r.route_reason_args.get("started_key") else { continue };
            if !self.ours(&g, &r) || g.starting.contains_key(key) {
                continue;
            }
            // Waiting for a conversation's reception that hadn't a slot to start in.
            if let Some(conv) = r.route_reason_args.get("reception").cloned() {
                self.reception_retry(&mut g, &conv, &r);
                continue;
            }
            let Some(project) = r.recipient.project.as_deref() else { continue };
            let route =
                self.waiting_route(&g, &r.message, key, r.selection.as_deref()).unwrap_or_else(|| Route::Inbox {
                    reason: Why::new(
                        "new_session_failed",
                        "the session starting for this exchange could not be started",
                    ),
                });
            if matches!(route, Route::Wait { .. }) {
                continue;
            }
            if let Err(e) = self.placed_late(&mut g, &r.message, project, route) {
                log(&format!("resuming queued message {id}: {e:#}"));
            }
        }
        drop(g);
        self.arrived.notify_waiters();
    }
}

/// What the reception of the desk's conversation `conv` goes by while it starts (`Reception::start_key`), and what
/// waits for it meanwhile waits on (`started_key`).
pub(super) fn held_for(conv: &str) -> String {
    format!("starting:{conv}")
}

pub(super) fn board_lead_start_key(board_id: &str) -> String {
    format!("starting:board-lead:{board_id}")
}

/// A started session's name: its folder's and agent's, as any session's, and the end of its id, so that no other started
/// session shares it (each is known by its key besides, `MESSAGE`). Codex's ids begin with the time: the end is random.
fn unique_name(agent: Agent, cwd: &str, git: &crate::git::GitInfo, key: &str) -> String {
    let id: String = key.rsplit(':').next().unwrap_or(key).chars().filter(char::is_ascii_alphanumeric).collect();
    let tail = id[id.len().saturating_sub(6)..].to_lowercase();
    util::joined(&agent::default_name(agent.kind(), cwd, git), &tail)
}

/// The folders of `p` a session working in `cwd` may write in besides: its others that are there. Not the one it works
/// in (in a worktree, its repository's), nor one holding the home folder, which would let a session started for a
/// teammate's message write anywhere of its person's.
fn writable_dirs(p: &Project, cwd: &str) -> Vec<String> {
    let here = crate::config::real(std::path::Path::new(cwd));
    let own = crate::config::real(&crate::config::project_root(&here));
    let mut out: Vec<String> = Vec::new();
    for folder in p.folder_paths() {
        let dir = crate::config::real(std::path::Path::new(&crate::config::expand_home(folder)));
        if !dir.is_dir() || crate::config::holds_home(&dir) || here.starts_with(&dir) || own.starts_with(&dir) {
            continue;
        }
        let dir = dir.display().to_string();
        if !out.contains(&dir) {
            out.push(dir);
        }
    }
    out
}

/// What runs a session's turn: Claude Code's CLI `bin`; for Codex, this program (`codex-turn`), which runs Codex's
/// app-server. Tests' fake stands in for both.
/// Releases the `RUNNING` start slot (`spawned`) and `Inner::starting` reservation if a start task exits early,
/// panics, or is cancelled before handing off to the live session key.
struct StartSlot {
    daemon: Arc<Daemon>,
    held: String,
    starting_key: String,
}

impl Drop for StartSlot {
    fn drop(&mut self) {
        let mut g = self.daemon.lock_inner();
        if self.daemon.spawned.lock().unwrap().remove(&self.held).is_some() {
            g.starting.remove(&self.starting_key);
        }
    }
}

fn runner(agent: Agent, bin: &std::path::Path, headless: bool) -> Result<PathBuf> {
    match agent {
        Agent::Codex if !cfg!(test) && !headless => Ok(util::current_exe()?),
        _ => Ok(bin.to_path_buf()),
    }
}

/// What a session is told apart from what its person reads (`Prompt::told`, in the file `told`), its title, and optional model.
#[derive(Default)]
struct Told<'a> {
    told: Option<&'a std::path::Path>,
    title: Option<&'a str>,
    model: Option<&'a str>,
    headless: bool,
    no_subagents: bool,
}

/// Its runner's arguments (`runner`): a new session (`id`, for Claude Code, named `name`), or `resume` the one `id`;
/// its prompt on its standard input, what else it is told (`to`) as its host's own instructions, and its title there
/// (Claude Code's in place of `name`). `bin`: the agent's CLI. `read_only`: Codex's sandbox narrowed to reading.
/// `dirs`: folders it may work in besides `cwd`, given again on each run, as both CLIs take them (`--add-dir`).
#[allow(clippy::too_many_arguments)]
fn args(
    agent: Agent,
    bin: &std::path::Path,
    cwd: &str,
    dirs: &[String],
    id: Option<&str>,
    resume: bool,
    name: Option<&str>,
    read_only: bool,
    to: &Told,
) -> Vec<String> {
    let req = crate::hosts::registry::SpawnReq {
        bin,
        cwd,
        dirs,
        id,
        resume,
        name,
        read_only,
        headless: to.headless,
        no_subagents: to.no_subagents,
        title: to.title,
        model: to.model,
        told: to.told,
    };
    agent.runner().spawn_args(&req)
}

/// The thread/conversation its runner says it runs (`codex exec --json`'s `thread.started`, AGY's `init`, etc.), once it has.
async fn thread_started(child: &mut tokio::process::Child, run: &Run) -> Result<String> {
    let until = Instant::now() + THREAD_WAIT;
    loop {
        let out = std::fs::read_to_string(run.file("out.txt")).unwrap_or_default();
        for line in out.lines() {
            if let Some(id) = crate::hosts::registry::runners().find_map(|(_, r)| r.parse_started_id(line)) {
                return Ok(id);
            }
        }
        if let Some(status) = child.try_wait()? {
            bail!("it ended ({status}) before starting a thread: {}", run.last_error());
        }
        if Instant::now() > until {
            bail!("it started no thread within {THREAD_WAIT:?}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(all(test, unix))]
fn uuid_like(s: &str) -> bool {
    s.len() == 36 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// A new session's id, as Claude Code takes one (`--session-id`): a random UUID.
fn uuid() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("system randomness");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = data_encoding::HEXLOWER.encode(&b);
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// Whether Codex trusts the folder `cwd` (or `root`, its git checkout), as its person's config says: read, never
/// written. Tests' never does.
/// Whether `cwd` is already an isolated git worktree (its top-level differs from the repository's main checkout).
pub(super) fn is_isolated_worktree(cwd: &str) -> bool {
    let p = std::path::Path::new(cwd);
    p.is_dir() && crate::git::checkout(p).is_some_and(|c| c.top != c.main)
}

/// Best-effort `git fetch --quiet origin` with a short timeout so new worktrees start from the latest remote default
/// branch without ever blocking offline or slow networks.
fn fetch_origin_quiet(cwd: &str) {
    let has_origin = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["remote", "get-url", "origin"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !has_origin {
        return;
    }
    let Ok(mut child) = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["fetch", "--quiet", "origin"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return;
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                log(&format!("git fetch origin timed out in {cwd}; using local ref"));
                return;
            }
        }
    }
}

/// Appends `entry` to the repository's local `.git/info/exclude` if not already present, keeping `git status` clean
/// without touching tracked `.gitignore`.
fn ensure_git_info_exclude(main_repo: &std::path::Path, entry: &str) {
    let Ok(out) =
        std::process::Command::new("git").arg("-C").arg(main_repo).args(["rev-parse", "--git-common-dir"]).output()
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if raw.is_empty() {
        return;
    }
    let common_dir = {
        let p = PathBuf::from(&raw);
        if p.is_absolute() { p } else { main_repo.join(p) }
    };
    let info_dir = common_dir.join("info");
    if std::fs::create_dir_all(&info_dir).is_err() {
        return;
    }
    let exclude = info_dir.join("exclude");
    let existing = std::fs::read_to_string(&exclude).unwrap_or_default();
    if existing.lines().any(|line| line.trim() == entry) {
        return;
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(entry);
    updated.push('\n');
    let _ = std::fs::write(&exclude, updated);
}

const BOARD_WORKTREES_DIR: &str = concat!(".", crate::brand_slug!(), "-worktrees");

fn is_board_worktrees_dir(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|n| crate::brand::all_slugs().any(|slug| n == format!(".{slug}-worktrees")))
}

fn is_our_worktree_branch(branch: &str) -> bool {
    crate::brand::all_slugs().any(|slug| branch.starts_with(&format!("{slug}/")))
}

fn short_id_suffix(id: &str) -> String {
    let short: String = id
        .chars()
        .rev()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>()
        .to_ascii_lowercase();
    if short.is_empty() {
        ulid::Ulid::generate().to_string().to_ascii_lowercase().chars().take(8).collect()
    } else {
        short
    }
}

/// Creates or reuses a single shared git worktree `<repo>/.starling-worktrees/<short>` branched from the latest remote
/// default branch (`origin/HEAD` -> `origin/main` -> `main` -> `HEAD`) so every stage on a board shares one baseline.
pub(super) fn prepare_board_worktree(cwd: &str, board_id: &str) -> Option<(String, String)> {
    let expanded = crate::config::expand_home(cwd);
    let base = std::path::Path::new(&expanded);
    let base_checkout = base.is_dir().then(|| crate::git::checkout(base)).flatten()?;
    let main_str = base_checkout.main.display().to_string();
    let short = short_id_suffix(board_id);
    let root = base_checkout.main.join(BOARD_WORKTREES_DIR);
    ensure_git_info_exclude(&base_checkout.main, &format!("{BOARD_WORKTREES_DIR}/"));
    if let Err(e) = std::fs::create_dir_all(&root) {
        log(&format!("creating board worktrees folder {}: {e}", root.display()));
        return None;
    }
    let wt = root.join(&short);
    if wt.is_dir() && crate::git::checkout(&wt).is_some_and(|c| c.main == base_checkout.main) {
        let branch = std::process::Command::new("git")
            .arg("-C")
            .arg(&wt)
            .args(["branch", "--show-current"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| format!("{}/{short}", crate::BRAND_SLUG));
        return Some((wt.display().to_string(), branch));
    }
    fetch_origin_quiet(&main_str);
    let base_ref = default_base_ref(&main_str);
    let extra = ulid::Ulid::generate().to_string().to_ascii_lowercase().chars().rev().take(4).collect::<String>();
    let slug = crate::BRAND_SLUG;
    let attempts =
        [(wt, format!("{slug}/{short}")), (root.join(format!("{short}-{extra}")), format!("{slug}/{short}-{extra}"))];
    for (target, branch) in attempts {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&base_checkout.main)
            .args(["worktree", "add", "-b", &branch])
            .arg(&target)
            .arg(&base_ref)
            .output();
        match out {
            Ok(o) if o.status.success() => return Some((target.display().to_string(), branch)),
            Ok(o) => {
                let err = String::from_utf8_lossy(&o.stderr);
                log(&format!("git worktree add {branch} in {main_str} failed: {}", err.trim()));
            }
            Err(e) => {
                log(&format!("running git worktree add in {main_str}: {e}"));
                return None;
            }
        }
    }
    None
}

/// Safely removes a board's shared worktree on archive when it is not in use, has no uncommitted changes, and has no
/// local commits ahead of the default branch (or its upstream).
pub(super) fn remove_clean_board_worktree(
    worktree: &str,
    expected_branch: Option<&str>,
    in_use: &std::collections::HashSet<PathBuf>,
) -> bool {
    let path = std::path::Path::new(worktree);
    if !path.is_dir() {
        return false;
    }
    let under_board_dir = path.parent().and_then(|p| p.file_name()).is_some_and(is_board_worktrees_dir);
    if !under_board_dir || in_use.contains(&crate::config::real(path)) {
        return false;
    }
    let Some(checkout) = crate::git::checkout(path) else { return false };
    let branch = std::process::Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["branch", "--show-current"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    if !is_our_worktree_branch(&branch) {
        return false;
    }
    if expected_branch.is_some_and(|b| !b.is_empty() && b != branch) {
        return false;
    }
    let dirty = std::process::Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["status", "--porcelain"])
        .output()
        .ok()
        .is_none_or(|o| !o.status.success() || !o.stdout.is_empty());
    if dirty {
        return false;
    }
    let main_str = checkout.main.display().to_string();
    let base_ref = default_base_ref(&main_str);
    let ahead_base = std::process::Command::new("git")
        .arg("-C")
        .arg(&checkout.main)
        .args(["rev-list", "--count", &format!("{base_ref}..{branch}")])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok())
        .unwrap_or(1);
    let unpushed = std::process::Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["rev-list", "--count", "@{u}..HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok());
    if ahead_base > 0 && unpushed != Some(0) {
        return false;
    }
    if std::process::Command::new("git")
        .arg("-C")
        .arg(&checkout.main)
        .args(["worktree", "remove"])
        .arg(path)
        .output()
        .is_ok_and(|o| o.status.success())
    {
        let _ =
            std::process::Command::new("git").arg("-C").arg(&checkout.main).args(["branch", "-d", &branch]).output();
        return true;
    }
    false
}

/// Picks the default base ref to branch an isolated worktree from:
/// `origin/HEAD` → `origin/main` → `origin/master` → `main` → `master` → `HEAD`.
fn default_base_ref(cwd: &str) -> String {
    if let Ok(o) = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"])
        .output()
        && o.status.success()
    {
        let sym = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !sym.is_empty() {
            return sym;
        }
    }
    for (ref_name, short) in [
        ("refs/remotes/origin/main", "origin/main"),
        ("refs/remotes/origin/master", "origin/master"),
        ("refs/heads/main", "main"),
        ("refs/heads/master", "master"),
    ] {
        if let Ok(o) = std::process::Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(["rev-parse", "--verify", "--quiet", ref_name])
            .output()
            && o.status.success()
        {
            return short.to_string();
        }
    }
    "HEAD".to_string()
}

impl Daemon {
    /// Worktree directories currently used by live, starting, or recently started sessions (must never be pruned).
    pub(super) fn active_worktree_dirs(&self) -> std::collections::HashSet<PathBuf> {
        let g = self.lock_inner();
        let cutoff = util::now_ms() - 24 * 3_600_000;
        let mut dirs = std::collections::HashSet::new();
        for l in g.live.values() {
            dirs.insert(crate::config::real(std::path::Path::new(&l.reg.cwd)));
        }
        for s in g.starting.values() {
            if let Some(cwd) = &s.cwd {
                dirs.insert(crate::config::real(std::path::Path::new(cwd)));
            }
        }
        for s in self.all_started(&g) {
            if s.at >= cutoff
                && let Some(cwd) = &s.cwd
            {
                dirs.insert(crate::config::real(std::path::Path::new(cwd)));
            }
        }
        dirs
    }
}

/// Safely removes stale isolated worktrees under `<state_home>/worktrees/` that are not in `in_use`, have no
/// uncommitted changes, and have no commits ahead of the repository's local default branch.
fn prune_clean_worktrees(state_home: &std::path::Path, max_age: Duration, in_use: &std::collections::HashSet<PathBuf>) {
    let root = state_home.join("worktrees");
    let Ok(entries) = std::fs::read_dir(&root) else { return };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if in_use.contains(&crate::config::real(&path)) {
            continue;
        }
        if let Ok(meta) = entry.metadata()
            && let Ok(modified) = meta.modified()
            && now.duration_since(modified).unwrap_or_default() < max_age
        {
            continue;
        }
        let Some(checkout) = crate::git::checkout(&path) else { continue };
        let branch = std::process::Command::new("git")
            .arg("-C")
            .arg(&path)
            .args(["branch", "--show-current"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        if !is_our_worktree_branch(&branch) {
            continue;
        }
        let dirty = std::process::Command::new("git")
            .arg("-C")
            .arg(&path)
            .args(["status", "--porcelain"])
            .output()
            .ok()
            .is_none_or(|o| !o.status.success() || !o.stdout.is_empty());
        if dirty {
            continue;
        }
        let main_str = checkout.main.display().to_string();
        let base_ref = default_base_ref(&main_str);
        let ahead = std::process::Command::new("git")
            .arg("-C")
            .arg(&checkout.main)
            .args(["rev-list", "--count", &format!("{base_ref}..{branch}")])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok())
            .unwrap_or(1);
        if ahead > 0 {
            continue;
        }
        if std::process::Command::new("git")
            .arg("-C")
            .arg(&checkout.main)
            .args(["worktree", "remove"])
            .arg(&path)
            .output()
            .is_ok_and(|o| o.status.success())
        {
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(&checkout.main)
                .args(["branch", "-d", &branch])
                .output();
        }
    }
}

/// Creates or reuses an isolated git worktree `<state_home>/worktrees/<project>-<short>` branched from the repo's
/// local default branch (`main` → `master` → `HEAD`). Returns `None` when `cwd` is not a git repository or when
/// worktree creation fails (caller falls back to `cwd`).
fn prepare_isolated_worktree(
    state_home: &std::path::Path,
    project: &str,
    cwd: &str,
    msg_id: &str,
    in_use: &std::collections::HashSet<PathBuf>,
) -> Option<String> {
    let base = std::path::Path::new(cwd);
    let base_checkout = base.is_dir().then(|| crate::git::checkout(base)).flatten()?;
    prune_clean_worktrees(state_home, Duration::from_secs(24 * 3600), in_use);
    let short: String = msg_id
        .chars()
        .rev()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>()
        .to_ascii_lowercase();
    let short = if short.is_empty() {
        ulid::Ulid::generate().to_string().to_ascii_lowercase().chars().take(8).collect()
    } else {
        short
    };
    let slug = util::slug(project);
    let root = state_home.join("worktrees");
    if let Err(e) = std::fs::create_dir_all(&root) {
        log(&format!("creating worktrees folder {}: {e}", root.display()));
        return None;
    }
    let dir_name = if slug.is_empty() { format!("session-{short}") } else { format!("{slug}-{short}") };
    let wt = root.join(&dir_name);
    // Retrying the same message reuses its existing isolated worktree instead of falling back to the main checkout.
    if wt.is_dir() && crate::git::checkout(&wt).is_some_and(|c| c.main == base_checkout.main) {
        return Some(wt.display().to_string());
    }
    fetch_origin_quiet(cwd);
    let base_ref = default_base_ref(cwd);
    let branch_slug = crate::BRAND_SLUG;
    let attempts = [
        (wt, format!("{branch_slug}/{short}")),
        (
            root.join(format!(
                "{dir_name}-{}",
                ulid::Ulid::generate().to_string().to_ascii_lowercase().chars().rev().take(4).collect::<String>()
            )),
            format!(
                "{branch_slug}/{short}-{}",
                ulid::Ulid::generate().to_string().to_ascii_lowercase().chars().rev().take(4).collect::<String>()
            ),
        ),
    ];
    for (target, branch) in attempts {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(["worktree", "add", "-b", &branch])
            .arg(&target)
            .arg(&base_ref)
            .output();
        match out {
            Ok(o) if o.status.success() => return Some(target.display().to_string()),
            Ok(o) => {
                let err = String::from_utf8_lossy(&o.stderr);
                log(&format!("git worktree add {branch} in {cwd} failed: {}", err.trim()));
            }
            Err(e) => {
                log(&format!("running git worktree add in {cwd}: {e}"));
                return None;
            }
        }
    }
    None
}

fn codex_trusts(cwd: &str, root: Option<&str>, original_cwd: Option<&str>) -> bool {
    if cfg!(test) {
        return false;
    }
    let text = std::fs::read_to_string(crate::hosts::codex::home().join("config.toml")).unwrap_or_default();
    trusted_in(&text, cwd, root, original_cwd)
}

/// Whether the Codex config `config` marks `cwd`, its git checkout (`root` or the main checkout of a linked worktree),
/// or `original_cwd` `trusted` (`[projects."<path>"] trust_level`), by the path as written or where it really is.
/// An explicit non-trusted entry on `cwd` itself always takes precedence.
fn trusted_in(config: &str, cwd: &str, root: Option<&str>, original_cwd: Option<&str>) -> bool {
    let Ok(doc) = config.parse::<toml::Table>() else { return false };
    let Some(projects) = doc.get("projects").and_then(|p| p.as_table()) else { return false };
    let real = |p: &str| std::fs::canonicalize(p).ok();
    let cwd_real = real(cwd);
    if projects.iter().any(|(path, p)| {
        p.get("trust_level").and_then(|t| t.as_str()).is_some_and(|t| t != "trusted")
            && (cwd == path.as_str() || (cwd_real.is_some() && cwd_real == real(path)))
    }) {
        return false;
    }
    let checkout_main = crate::git::checkout(std::path::Path::new(cwd)).map(|c| c.main.to_string_lossy().into_owned());
    let mut folders: Vec<(&str, Option<PathBuf>)> = vec![(cwd, cwd_real)];
    for extra in [root, checkout_main.as_deref(), original_cwd].into_iter().flatten() {
        if !extra.is_empty() && !folders.iter().any(|(f, _)| *f == extra) {
            folders.push((extra, real(extra)));
        }
    }
    projects.iter().any(|(path, p)| {
        let at = real(path);
        p.get("trust_level").and_then(|t| t.as_str()) == Some("trusted")
            && folders.iter().any(|(f, r)| *f == path.as_str() || (r.is_some() && *r == at))
    })
}

/// Where a CLI is installed here: Codex's, the one its desktop app ships first (`desktop::codex_cli`). Tests find none:
/// one that starts a session names its fake in `[new_session]`.
fn find(name: &str) -> Option<PathBuf> {
    match name {
        _ if cfg!(test) => None,
        "codex" => crate::setup::desktop::codex_cli(),
        _ => agent::find_bin(name),
    }
}

/// Whether the agent is set up for Reason Network here: a session started in it has Reason Network's tools to answer
/// with. (Tests' fakes are.)
fn wired(a: Agent) -> bool {
    if cfg!(test) {
        return true;
    }
    util::current_exe().is_ok_and(|exe| a.host().wired(&exe))
}

/// A started session's folder (`reason-network-session-<id>` in the temporary folder, only for this user): its first
/// prompt is a teammate's message, and what the agent printed. It goes when the agent ends.
struct Run(PathBuf);

/// How long a started session's folder may be left (by a daemon that stopped while it ran) before another start clears it.
const RUN_LEFT: Duration = Duration::from_secs(24 * 3600);

impl Run {
    fn new() -> Result<Run> {
        let tmp = std::env::temp_dir();
        // What a daemon that stopped while its session ran left behind.
        for e in std::fs::read_dir(&tmp).into_iter().flatten().flatten() {
            let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a > RUN_LEFT));
            if old && e.file_name().to_string_lossy().starts_with("reason-network-session-") {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        let dir = tmp.join(format!("reason-network-session-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).map_err(|e| anyhow!("making a folder for it: {e}"))?;
        #[cfg(unix)]
        let _ = util::chmod(&dir, 0o700);
        Ok(Run(dir))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// The last line it wrote to its errors (or AGY's stream-json result error if stderr is empty), for the person.
    fn last_error(&self) -> String {
        let err = std::fs::read_to_string(self.file("err.txt")).unwrap_or_default();
        if let Some(last) = err.lines().rev().find(|l| !l.trim().is_empty()) {
            return util::one_line(last, 200);
        }
        let out = std::fs::read_to_string(self.file("out.txt")).unwrap_or_default();
        let json_err = out.lines().rev().find_map(|l| {
            let v: serde_json::Value = serde_json::from_str(l.trim()).ok()?;
            v["result"]["error"]
                .as_str()
                .or_else(|| v["error"].as_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
        });
        let last = json_err
            .or_else(|| out.lines().rev().find(|l| !l.trim().is_empty()).map(str::to_string))
            .unwrap_or_else(|| "no message".into());
        util::one_line(&last, 200)
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod window {
    use super::*;

    #[test]
    fn the_window_reuses_the_notification_resume_command_and_skips_what_the_session_sent() {
        let d = super::super::test_daemon_as_is(crate::config::Config::default());
        let store = &d.inner.lock().unwrap().store;
        let id = "11111111-2222-4333-8444-555555555555";
        let key = format!("claude-code:{id}");
        remember_started(store, &key, "api-claude-555555", "claude-code", "handed", false);
        let got = handed_start(store, "handed").unwrap();
        assert_eq!(got.agent, "Claude Code");
        assert_eq!(got.name, "api-claude-555555");
        assert_eq!(got.resume, Agent::Claude.resume(id));
        let thread = "01a1727f-1292-7af1-a22b-760f7585e800";
        let key = format!("codex:{thread}");
        remember_started(store, &key, "api-codex-85e800", "codex", "also", false);
        let got = handed_start(store, "also").unwrap();
        assert_eq!((got.agent, got.resume.as_str()), ("Codex", Agent::Codex.resume(thread).as_str()));
        let agy_key = format!("agy:{thread}");
        remember_started(store, &agy_key, "api-agy-85e800", "agy", "handed-agy", false);
        let got_agy = handed_start(store, "handed-agy").unwrap();
        assert_eq!((got_agy.agent, got_agy.resume.as_str()), ("AGY", Agent::Agy.resume(thread).as_str()));
        remember_started(store, &key, "api-codex-85e800", "codex", "sent-by-it", true);
        assert!(handed_start(store, "sent-by-it").is_none());
        assert!(handed_start(store, "missing").is_none());
    }
}

#[cfg(all(test, unix))]
pub(in crate::daemon) mod tests {
    use super::*;
    use crate::daemon::{once, placed, record};
    use crate::{
        config::{Config, NewSession, Project},
        git::GitInfo,
        proto::*,
    };

    /// A session may write in its project's other folders: not its own (nor, in a worktree, its repository's), not
    /// one gone, not one holding the home folder.
    #[test]
    fn a_session_may_write_in_its_projects_other_folders_that_are_there() {
        let d = std::env::temp_dir().join(format!("reason-network-dirs-{}", Ulid::generate()));
        let (api, docs) = (d.join("api"), d.join("docs"));
        std::fs::create_dir_all(api.join("sub")).unwrap();
        std::fs::create_dir_all(&docs).unwrap();
        let (api, docs) = (std::fs::canonicalize(api).unwrap(), std::fs::canonicalize(docs).unwrap());
        let shown = |p: &Path| p.display().to_string();
        let p = Project {
            folders: vec![
                shown(&api),
                shown(&docs),
                shown(&d.join("gone")),
                crate::paths::user_home().display().to_string(),
            ],
            ..Project::at(shown(&api))
        };
        assert_eq!(writable_dirs(&p, &shown(&api)), [shown(&docs)]);
        assert_eq!(writable_dirs(&p, &shown(&api.join("sub"))), [shown(&docs)]);
        assert_eq!(writable_dirs(&p, &shown(&docs)), [shown(&api)]);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_resume_without_its_original_folder_cannot_use_the_new_default() {
        let p = Project { folders: vec!["/work/new-default".into()], ..Project::at("/work/original") };
        let d = super::super::test_daemon_as_is(Config { projects: vec![p.clone()], ..Config::default() });
        let g = d.inner.lock().unwrap();
        remember_started(&g.store, "claude-code:unknown", "api-claude", "claude-code", "mail", false);
        let started = d.started(&g, "claude-code:unknown").unwrap();
        assert!(d.kept(&g, &started).is_none());
        assert!(d.launch_in(&g, &p, Some(&started), None).is_err());
    }
    use iroh::SecretKey;
    use std::path::Path;
    use ulid::Ulid;

    pub(in crate::daemon) const THREAD: &str = "01a1727f-1292-7af1-a22b-760f7585e800";

    /// A folder of its own for a test: the project `api` in it, and a fake CLI that keeps its arguments (one a line,
    /// `args<n>` for its n-th run), its prompt (`prompt<n>`) and what it was told apart from it (`told<n>`), then runs
    /// `then`.
    pub(in crate::daemon) fn lab(then: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("reason-network-spawn-{}", Ulid::generate()));
        let (project, runs) = (dir.join("api"), dir.join("runs"));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(dir.join("web")).unwrap();
        std::fs::create_dir_all(&runs).unwrap();
        let bin = dir.join("fake");
        let r = runs.display();
        // `--warm`: its first run, before the test's (`first_run`), which keeps nothing. Its prompt shows whole or not at
        // all, so `prompt<n>` being there says the run has given it everything (`ran_with`).
        let script = format!(
            "#!/bin/sh\n[ \"$1\" = --warm ] && exit 0\nwhile ! mkdir {r}/lock 2>/dev/null; do sleep 0.01; done\nn=$(ls {r} | grep -c '^args')\nprintf '%s\\n' \"$@\" > {r}/args$n\nrmdir {r}/lock\npwd > {r}/cwd$n\nprev=\nfor a; do case \"$prev\" in --instructions|--append-system-prompt-file) cp \"$a\" {r}/told$n;; esac; prev=$a; done\ncat > {r}/.prompt$n\nmv {r}/.prompt$n {r}/prompt$n\n{then}\n"
        );
        std::fs::write(&bin, script).unwrap();
        util::chmod(&bin, 0o755).unwrap();
        super::super::first_run(&bin, "--warm");
        (project, runs, bin)
    }

    /// alex's daemon, in a team with bob, with the projects `api` (at `project`) and `web` (beside it), starting
    /// sessions as `new_session` says.
    pub(in crate::daemon) fn daemon(project: &Path, new_session: NewSession) -> (Arc<Daemon>, SecretKey) {
        let p = |path: PathBuf| Project::at(path.display().to_string());
        let projects = vec![p(project.to_path_buf()), p(project.with_file_name("web"))];
        let cfg = Config { person: Some("alex".into()), projects, new_session, ..Config::default() };
        let d = Arc::new(super::super::test_daemon(cfg));
        let bob = crate::daemon::test_team(&d);
        (d, bob)
    }

    /// carol, in `d`'s team too.
    fn carol(d: &Daemon) -> SecretKey {
        let carol = SecretKey::generate();
        let mut g = d.inner.lock().unwrap();
        g.team.as_mut().unwrap().put_member(&d.key, carol.public(), "carol", "air", true);
        carol
    }

    /// A message from `person`'s session to alex's `to` (a project or a session).
    pub(in crate::daemon) fn from(person: &str, to: &str, body: &str, reply_to: Option<&str>) -> Message {
        Message { from: format!("{person}/site-codex"), to: format!("alex/{to}"), ..from_bob(body, reply_to) }
    }

    pub(in crate::daemon) fn claude(bin: &Path) -> NewSession {
        NewSession { agent: Some("claude".into()), claude: Some(bin.display().to_string()), ..NewSession::default() }
    }

    pub(in crate::daemon) fn codex(bin: &Path) -> NewSession {
        NewSession { agent: Some("codex".into()), codex: Some(bin.display().to_string()), ..NewSession::default() }
    }

    pub(in crate::daemon) fn agy(bin: &Path) -> NewSession {
        NewSession { agent: Some("agy".into()), agy: Some(bin.display().to_string()), ..NewSession::default() }
    }

    /// A fresh thread per launch, or the same thread on resume, as the real CLI announces.
    pub(in crate::daemon) const ANNOUNCE: &str = "id=$(printf '00000000-0000-4000-8000-%012d' \"$n\")\nprev=\nfor arg; do [ \"$prev\" = --resume ] && id=$arg; prev=$arg; done\necho \"{\\\"type\\\":\\\"thread.started\\\",\\\"thread_id\\\":\\\"$id\\\"}\"";

    /// A fresh AGY conversation per launch, or the same conversation on `--conversation` resume.
    pub(in crate::daemon) const ANNOUNCE_AGY: &str = "id=$(printf '00000000-0000-4000-8000-%012d' \"$n\")\nprev=\nfor arg; do [ \"$prev\" = --conversation ] && id=$arg; prev=$arg; done\necho \"{\\\"event\\\":\\\"init\\\",\\\"conversation_id\\\":\\\"$id\\\"}\"";

    /// One whose `codex queue` takes what is queued, resuming its thread (`codex_queue_resumes`); run otherwise, it goes
    /// on as `then` says.
    pub(in crate::daemon) const QUEUES: &str = "if [ \"$1\" = queue ]; then [ \"$2\" = --help ] && printf 'Usage: codex \
                                                queue --thread <THREAD>\\n      --resume\\n'; exit 0; fi";

    pub(in crate::daemon) fn from_bob(body: &str, reply_to: Option<&str>) -> Message {
        Message {
            from_agent: Some("codex".into()),
            from_project: Some("site".into()),
            reply_to: reply_to.map(Into::into),
            ..Message::plain("bob/web-codex", "alex/api", body)
        }
    }

    /// Once every session started here has ended, and been seen to.
    pub(in crate::daemon) async fn ended(d: &Daemon) {
        for _ in 0..2000 {
            if d.spawned.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("a started session is still running: {:?}", d.spawned.lock().unwrap());
    }

    pub(in crate::daemon) fn read(runs: &Path, file: &str) -> String {
        std::fs::read_to_string(runs.join(file)).unwrap_or_default()
    }

    /// All its `n`-th run was given: what it was told apart (`told<n>`), then its prompt.
    pub(in crate::daemon) fn given(runs: &Path, n: usize) -> String {
        let told = read(runs, &format!("told{n}"));
        let prompt = read(runs, &format!("prompt{n}"));
        if told.is_empty() { prompt } else { format!("{told}\n\n{prompt}") }
    }

    /// The arguments of the fake's `n`-th run, once it has started.
    pub(in crate::daemon) async fn ran_with(runs: &Path, n: usize) -> Vec<String> {
        for _ in 0..2000 {
            if runs.join(format!("prompt{n}")).exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        read(runs, &format!("args{n}")).lines().map(String::from).collect()
    }

    /// Each run of the fake, by the arguments it was given.
    pub(in crate::daemon) fn runs_with(runs: &Path) -> Vec<Vec<String>> {
        let mut found: Vec<Vec<String>> = std::fs::read_dir(runs)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("args"))
            .map(|e| std::fs::read_to_string(e.path()).unwrap().lines().map(String::from).collect())
            .collect();
        found.sort();
        found
    }

    /// The arguments `codex queue` was run with to resume a thread, once it was.
    pub(in crate::daemon) fn queued_with(runs: &Path) -> Option<Vec<String>> {
        runs_with(runs).into_iter().find(|a| a.first().is_some_and(|a| a == "queue") && a.len() > 2)
    }

    pub(in crate::daemon) fn code(r: &MessageRecord) -> &str {
        r.route_reason_code.as_deref().unwrap_or_default()
    }

    /// The reasons its timeline gave while it was being placed, in order, with what each waited for.
    fn placing(r: &MessageRecord) -> Vec<(&str, Option<&str>)> {
        r.timeline
            .iter()
            .filter(|t| t.status == "routing")
            .map(|t| {
                (t.evidence_kind.as_deref().unwrap_or_default(), t.evidence_args.get("waiting").map(String::as_str))
            })
            .collect()
    }

    /// No session of the project open: a Claude Code session is started for the message, in the project's folder, named
    /// for its person to find it, the message its first prompt, framed as a teammate's; its person is told. More from
    /// the sender in that exchange, naming what they sent though their machine gave it an exchange of its own, resumes
    /// that session once it has ended.
    #[tokio::test]
    async fn a_message_no_session_takes_gets_a_session_of_its_own_and_its_exchange_goes_on_there() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let first = from_bob(&format!("look at the token format {}", Ulid::generate()), None);
        let (state, note) = d.receive(bob.public(), first.clone()).unwrap();
        assert_eq!(state, "received", "{note}");
        assert!(note.contains("a new Claude Code session is started for it"), "{note}");
        let r = placed(&d, &first.id).await;
        assert_eq!((r.selection.as_deref(), r.delivery_method.as_deref()), (Some("new_session"), Some("new_session")));
        assert_eq!(code(&r), "new_session");
        assert_eq!(r.route_reason_args.get("because").map(String::as_str), Some("no_session"));
        let a = ran_with(&runs, 0).await;
        assert_eq!(a[0], "-p");
        assert_eq!(a[1], "--session-id");
        assert!(uuid_like(&a[2]), "{a:?}");
        // A name no other started session has: its folder's and agent's, and the end of its id.
        let name = format!("api-claude-{}", &a[2][a[2].len() - 6..]);
        let address = format!("alex/{name}");
        assert_eq!(r.delivered_session.as_ref(), Some(&address), "{:?}", r.timeline);
        assert_eq!(a[3..], ["--name", "bob的来信", "--output-format", "json"]);
        let prompt = read(&runs, "prompt0");
        assert!(prompt.contains(&first.body) && prompt.contains(crate::render::MAIL_HEAD), "{prompt}");
        assert!(prompt.contains("alex isn't watching this session"), "{prompt}");
        // No user here set it a goal: an answer to what it asked goes on with the message's work, a thanks with none.
        assert!(prompt.contains("doesn't end the work it was started for"), "{prompt}");
        assert!(prompt.contains("another agent's session may answer that in turn"), "{prompt}");
        assert!(!prompt.contains("user-authorized") && !prompt.contains("已授权"), "{prompt}");
        let popped = d.popped.lock().unwrap().clone();
        let told = |(t, b): &(String, String)| {
            t == "新开了 Claude Code 会话处理 bob 的消息" && b == &format!("{name} · api 项目")
        };
        // The island has no card for a started session: a banner, there as anywhere.
        assert!(popped.iter().any(told), "{popped:?}");
        let key = format!("claude-code:{}", a[2]);
        assert!(d.inner.lock().unwrap().store.get(&format!("{STARTED}{key}")).unwrap().is_some());
        ended(&d).await;
        assert!(!d.inner.lock().unwrap().live.contains_key(&key));

        let more = from_bob(&format!("in the warehouse, that is {}", Ulid::generate()), Some(&first.id));
        d.receive(bob.public(), more.clone()).unwrap();
        let r = placed(&d, &more.id).await;
        assert_eq!(r.delivered_session.as_ref(), Some(&address), "{:?}", r.timeline);
        assert_eq!(code(&r), "new_session_thread");
        assert_eq!(r.delivery_method.as_deref(), Some("resumed_session"));
        assert_eq!(ran_with(&runs, 1).await[..3], ["-p".to_string(), "--resume".into(), a[2].clone()]);
        assert!(read(&runs, "prompt1").contains(&more.body));
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// While the session started for it runs, more in its exchange goes to it, as to any session; what it hadn't taken
    /// when its turn ended, it is resumed for.
    #[tokio::test]
    async fn more_in_the_exchange_goes_to_its_session_while_it_runs_and_resumes_it_if_left() {
        let (project, runs, bin) = lab("");
        let go = runs.join("go");
        let gate = format!("while [ ! -e {} ]; do sleep 0.05; done", go.display());
        std::fs::write(&bin, std::fs::read_to_string(&bin).unwrap().replace("\n\n", &format!("\n{gate}\n"))).unwrap();
        let (d, bob) = daemon(&project, claude(&bin));
        let first = from_bob("look at the token format", None);
        d.receive(bob.public(), first.clone()).unwrap();
        let address = placed(&d, &first.id).await.delivered_session.unwrap();
        let more = from_bob("and the expiry", Some(&first.id));
        d.receive(bob.public(), more.clone()).unwrap();
        let r = record(&d, &more.id);
        assert_eq!((r.selection.as_deref(), code(&r)), (Some("thread"), "thread"));
        assert_eq!(r.delivered_session, Some(address));
        std::fs::write(&go, "").unwrap();
        // The fake has no hooks to take it with.
        assert_eq!(ran_with(&runs, 1).await[..2], ["-p".to_string(), "--resume".into()]);
        assert!(read(&runs, "prompt1").contains("and the expiry"));
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// Codex, when the model picking among the project's sessions finds none fits: a Codex turn run in the project's
    /// folder (`codex-turn`), known by the thread it says it started. A model that was unsure, or gave no answer in time, leaves the
    /// message in the inbox: one of those sessions may be the one.
    #[tokio::test]
    async fn codex_takes_what_no_open_session_fits_and_not_what_the_model_couldnt_tell() {
        let (project, runs, bin) = lab(&format!("echo '{{\"type\":\"thread.started\",\"thread_id\":\"{THREAD}\"}}'"));
        let ns = NewSession { codex: Some(bin.display().to_string()), ..NewSession::default() };
        let (d, bob) = daemon(&project, ns);
        let reg =
            |key: &str| SessionReg { agent: "codex".into(), ..SessionReg::at(key, project.display().to_string()) };
        d.register(Some(1), reg("codex:1"), GitInfo::default()).unwrap();
        d.register(Some(2), reg("codex:2"), GitInfo::default()).unwrap();
        let unsure = |code: &'static str| super::super::choose::Choice::Unsure { reason: Why::new(code, "no") };
        d.picker.lock().unwrap().choice = Some(unsure("model_timeout"));
        let late = from_bob("which of you?", None);
        d.receive(bob.public(), late.clone()).unwrap();
        let r = placed(&d, &late.id).await;
        assert_eq!((r.status.as_str(), code(&r)), ("inbox", "model_timeout"));

        d.picker.lock().unwrap().choice = Some(unsure("model_none_fits"));
        let m = from_bob("a new problem", None);
        d.receive(bob.public(), m.clone()).unwrap();
        let r = placed(&d, &m.id).await;
        assert_eq!(code(&r), "new_session", "{:?}", r.timeline);
        assert_eq!(r.route_reason_args.get("because").map(String::as_str), Some("model_none_fits"));
        // Its timeline says the model picked, then that a session was started: not picking still.
        assert_eq!(placing(&r), [("picking", None), ("new_session", None)], "{:?}", r.timeline);
        let name = r.delivered_session.unwrap();
        let cwd = project.display().to_string();
        // Codex doesn't trust it (tests' never does): reading only.
        let fake = bin.display().to_string();
        let want =
            ["codex-turn", "--codex", fake.as_str(), "--cwd", cwd.as_str(), "--read-only", "--name", "bob的来信"];
        assert_eq!(ran_with(&runs, 0).await, want);
        let key = format!("codex:{THREAD}");
        let kept = d.inner.lock().unwrap().store.get(&format!("{STARTED}{key}")).unwrap().unwrap();
        let s: Started = serde_json::from_str(&kept).unwrap();
        assert_eq!((format!("alex/{}", s.name), s.from.as_str(), s.message.as_str()), (name, "bob", m.id.as_str()));
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// Only so many: a person's messages start a few sessions an hour, and only a few run at once; past that, and when
    /// the agent can't be started, the message waits in the inbox, saying why. A project that starts none, and an FYI,
    /// go there as before.
    #[tokio::test]
    async fn past_the_limits_or_failing_to_start_it_waits_in_the_inbox_saying_why() {
        let (project, _runs, bin) = lab("echo 'not signed in' >&2; exit 1");
        let (d, bob) = daemon(&project, claude(&bin));
        let at = util::now_ms();
        for n in 0..PER_SENDER {
            let s = Started {
                key: format!("claude-code:old-{n}"),
                name: format!("old-{n}"),
                agent: agent::CLAUDE_CODE.into(),
                project: "api".into(),
                from: "bob".into(),
                message: format!("m{n}"),
                at,
                conversation: None,
                cwd: None,
            };
            d.inner
                .lock()
                .unwrap()
                .store
                .set(&format!("{STARTED}{}", s.key), &serde_json::to_string(&s).unwrap())
                .unwrap();
        }
        let m = from_bob("one more", None);
        let (state, note) = d.receive(bob.public(), m.clone()).unwrap();
        assert_eq!(state, "inbox", "{note}");
        let r = record(&d, &m.id);
        assert_eq!(code(&r), "new_session_limit");
        assert!(note.contains("no new session is started for it: bob's messages started 3 sessions"), "{note}");
        let kept = d.inner.lock().unwrap().store.prefixed(STARTED).unwrap();
        for (k, _) in kept {
            d.inner.lock().unwrap().store.set(&k, "{}").unwrap();
        }

        for n in 0..RUNNING {
            d.spawned.lock().unwrap().insert(format!("running-{n}"), 1);
        }
        let m = from_bob("and another", None);
        d.receive(bob.public(), m.clone()).unwrap();
        assert_eq!(code(&record(&d, &m.id)), "new_session_busy");
        d.spawned.lock().unwrap().clear();

        let fyi = Message { wake: false, ..from_bob("just so you know", None) };
        d.receive(bob.public(), fyi.clone()).unwrap();
        assert_eq!(code(&record(&d, &fyi.id)), "no_session");

        // It starts, and fails: back to the inbox, saying so.
        let m = from_bob("try now", None);
        d.receive(bob.public(), m.clone()).unwrap();
        let mut r = placed(&d, &m.id).await;
        ended(&d).await;
        for _ in 0..2000 {
            r = record(&d, &m.id);
            if r.status == "inbox" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            (r.status.as_str(), code(&r), r.delivered_session.as_deref()),
            ("inbox", "new_session_failed", None)
        );
        assert!(r.selection_reason.unwrap().contains("not signed in"));

        let off = NewSession { off: vec!["api".into()], ..claude(&bin) };
        let (d, bob) = daemon(&project, off);
        let m = from_bob("hello", None);
        d.receive(bob.public(), m.clone()).unwrap();
        assert_eq!(code(&record(&d, &m.id)), "no_session");
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// Its person may start a session from the inbox for a message none would be started for (its project starts none
    /// of itself, its sender asked for none to be woken), from its card, which offers it in the agent it would start in.
    /// Started from what follows in that exchange, it starts with how the exchange began, and the rest goes there too.
    /// With as many running as may (`RUNNING`), it says so, and the message stays. A reply once it has ended waits in
    /// the inbox (its project resumes none of itself either), where its card goes on in that session, resumed.
    #[tokio::test]
    async fn its_person_starts_a_session_from_the_inbox_where_none_would_be_started() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, NewSession { off: vec!["api".into()], ..claude(&bin) });
        let first = Message { wake: false, ..from_bob(&format!("just so you know {}", Ulid::generate()), None) };
        d.receive(bob.public(), first.clone()).unwrap();
        let more = from_bob(&format!("and one more thing {}", Ulid::generate()), Some(&first.id));
        d.receive(bob.public(), more.clone()).unwrap();
        assert_eq!((code(&record(&d, &first.id)), code(&record(&d, &more.id))), ("no_session", "inbox_thread"));
        let cards = d.attention().unwrap().items;
        let card = cards.iter().find(|c| c.status == "inbox").expect("its card");
        assert!(matches!(&card.action, AttentionAction::Inbox { agent, .. } if agent == "claude"), "{:?}", card.action);

        for n in 0..RUNNING {
            d.spawned.lock().unwrap().insert(format!("running-{n}"), 1);
        }
        let busy = d.inbox_start(&more.id).await.unwrap_err().to_string();
        assert!(busy.contains("等其中一个结束后再试"), "{busy}");
        assert_eq!((record(&d, &first.id).status.as_str(), record(&d, &more.id).status.as_str()), ("inbox", "inbox"));
        d.spawned.lock().unwrap().clear();

        d.inbox_start(&more.id).await.unwrap();
        let r = placed(&d, &first.id).await;
        assert_eq!((r.selection.as_deref(), code(&r)), (Some("manual"), "manual_new_session"), "{:?}", r.timeline);
        assert_eq!(r.route_reason_args.get("because").map(String::as_str), Some("no_session"));
        let key = claude_key(&runs, 0).await;
        let prompt = read(&runs, "prompt0");
        assert!(prompt.contains("alex started this session in the project api"), "{prompt}");
        let a = ran_with(&runs, 0).await;
        assert!(a.windows(2).any(|w| w[0] == "--name" && w[1] == "bob的来信"), "{a:?}");
        let (at_first, at_more) = (prompt.find(&first.body), prompt.find(&more.body));
        assert!(at_first.is_some() && at_first < at_more, "both, oldest first: {prompt}");
        let later = placed(&d, &more.id).await;
        assert_eq!((later.selection.as_deref(), code(&later)), (Some("thread"), "assigned_thread"));
        assert_eq!(later.delivered_session, r.delivered_session);
        assert!(d.inbox_start(&first.id).await.is_err(), "no longer in the inbox");
        ended(&d).await;

        let reply = from_bob(&format!("thanks, and one question {}", Ulid::generate()), Some(&more.id));
        d.receive(bob.public(), reply.clone()).unwrap();
        let waiting = placed(&d, &reply.id).await;
        assert_eq!((waiting.status.as_str(), waiting.delivered_session.as_deref()), ("inbox", None));
        let cards = d.attention().unwrap().items;
        let card = cards.iter().find(|c| c.status == "inbox").expect("its card");
        assert!(matches!(&card.action, AttentionAction::Inbox { resume: true, .. }), "{:?}", card.action);
        assert_eq!(card.note.as_deref(), Some("原会话已结束"));
        d.inbox_start(&reply.id).await.unwrap();
        let resumed = placed(&d, &reply.id).await;
        assert_eq!((resumed.selection.as_deref(), code(&resumed)), (Some("manual"), "manual_resumed"));
        assert_eq!(resumed.delivered_session, r.delivered_session, "the same session: {:?}", resumed.timeline);
        assert_eq!(resumed.delivery_method.as_deref(), Some("resumed_session"));
        let id = key.split_once(':').unwrap().1;
        let resumed_args = ran_with(&runs, 1).await;
        assert_eq!(resumed_args[..3], ["-p".to_string(), "--resume".into(), id.to_string()]);
        assert!(!resumed_args.iter().any(|a| a == "--name"), "a resume keeps its title: {resumed_args:?}");
        let prompt = read(&runs, "prompt1");
        assert!(prompt.contains("alex resumed this session") && prompt.contains(&reply.body), "{prompt}");
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// An inbox-created Codex thread has a sender placeholder even when the first message is long. A reply resumes
    /// that thread (queued into it, as any offline Codex thread is) without resetting its title, and the complete
    /// message remains its input.
    #[tokio::test]
    async fn an_inbox_codex_thread_is_named_without_copying_its_long_message() {
        let (project, runs, bin) = lab(&format!("{QUEUES}\n{ANNOUNCE}"));
        let (d, bob) = daemon(&project, NewSession { off: vec!["api".into()], ..codex(&bin) });
        let body = format!("请转交这份设计稿。\n{}\n最后的问题：如何按项目授权？", "资料与背景。".repeat(2000));
        let first = from_bob(&body, None);
        d.receive(bob.public(), first.clone()).unwrap();
        d.inbox_start(&first.id).await.unwrap();
        let session = placed(&d, &first.id).await.delivered_session;
        let a = ran_with(&runs, 0).await;
        assert!(a.windows(2).any(|w| w[0] == "--name" && w[1] == "bob的来信"), "{a:?}");
        let prompt = read(&runs, "prompt0");
        assert!(body.lines().all(|line| prompt.contains(line)), "naming must not shorten the message");
        ended(&d).await;

        // Though its project starts no session of itself for a message, as for any offline thread.
        let reply = from_bob("继续解释授权范围", Some(&first.id));
        d.receive(bob.public(), reply.clone()).unwrap();
        let r = once(&d, &reply.id, |r| r.status == "handed_to_session").await;
        assert_eq!(r.delivered_session, session, "{:?}", r.timeline);
        let key = d.started_with(&d.lock_inner(), &first.id).expect("started for it").key;
        let a = queued_with(&runs).expect("codex queue ran");
        assert_eq!(a[..4], ["queue", "--thread", key.strip_prefix("codex:").unwrap(), "--resume"]);
        assert!(!a.iter().any(|arg| arg == "--name"), "a resume keeps its title: {a:?}");
        assert!(a.iter().any(|arg| arg.contains(&reply.body)), "{a:?}");
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// One its person started that fails leaves the whole exchange in the inbox again, its card saying so.
    #[tokio::test]
    async fn a_session_its_person_started_that_fails_leaves_its_exchange_in_the_inbox_saying_so() {
        let (project, _runs, bin) = lab("echo 'not signed in' >&2; exit 1");
        let (d, bob) = daemon(&project, NewSession { off: vec!["api".into()], ..claude(&bin) });
        let first = from_bob(&format!("first {}", Ulid::generate()), None);
        d.receive(bob.public(), first.clone()).unwrap();
        let more = from_bob(&format!("more {}", Ulid::generate()), Some(&first.id));
        d.receive(bob.public(), more.clone()).unwrap();
        d.inbox_start(&first.id).await.unwrap();
        ended(&d).await;
        for id in [&first.id, &more.id] {
            let mut r = record(&d, id);
            for _ in 0..2000 {
                if r.status == "inbox" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
                r = record(&d, id);
            }
            assert_eq!(
                (r.status.as_str(), code(&r), r.delivered_session.as_deref()),
                ("inbox", "new_session_failed", None)
            );
        }
        let cards = d.attention().unwrap().items;
        let card = cards.iter().find(|c| c.status == "inbox").expect("its card");
        assert_eq!(card.note.as_deref(), Some("新开的 Claude Code 会话没能启动或运行出错"));
        assert!(matches!(&card.action, AttentionAction::Inbox { .. }), "it may be started again: {:?}", card.action);
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// The key of the Claude Code session the fake's `n`-th run was started as.
    pub(in crate::daemon) async fn claude_key(runs: &Path, n: usize) -> String {
        let a = ran_with(runs, n).await;
        format!("claude-code:{}", a[a.iter().position(|x| x == "--session-id" || x == "--resume").unwrap() + 1])
    }

    /// An answer sent to the started session itself (its address, as the sender's agent is told to reply to), once it
    /// has ended, resumes it: from a teammate, and from a session here.
    #[tokio::test]
    async fn an_answer_to_a_started_session_that_has_ended_resumes_it() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let first = from_bob("look at the token format", None);
        d.receive(bob.public(), first.clone()).unwrap();
        let address = placed(&d, &first.id).await.delivered_session.unwrap();
        let key = claude_key(&runs, 0).await;
        ended(&d).await;
        let answer = from("bob", address.strip_prefix("alex/").unwrap(), "thanks, and the expiry?", None);
        let (state, note) = d.receive(bob.public(), answer.clone()).unwrap();
        assert_eq!(state, "received", "{note}");
        let r = placed(&d, &answer.id).await;
        assert_eq!((r.selection.as_deref(), code(&r)), (Some("explicit_session"), "new_session_resumed"));
        assert_eq!(
            (r.delivered_session.as_ref(), r.delivery_method.as_deref()),
            (Some(&address), Some("resumed_session"))
        );
        assert_eq!(claude_key(&runs, 1).await, key);
        assert!(read(&runs, "prompt1").contains("and the expiry?"));
        ended(&d).await;

        let reg = SessionReg::at("codex:w", project.with_file_name("web").display().to_string());
        d.register(Some(5), reg, GitInfo::default()).unwrap();
        let sent = d.send("codex:w".into(), &address, "from next door", None, true, false, None, Vec::new());
        let id = sent.await.unwrap().ids[0].clone();
        let r = placed(&d, &id).await;
        assert_eq!((code(&r), r.delivered_session.as_ref()), ("new_session_resumed", Some(&address)));
        assert_eq!(claude_key(&runs, 2).await, key);
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// A Claude Code session started here for a message is run here again for more in its exchange, as many at once as
    /// may be: what comes for it while none may waits for a slot. (A Codex thread is queued into, run here by nothing:
    /// `offline`.)
    #[tokio::test]
    async fn replies_to_an_ended_session_wait_for_a_slot_and_survive_mailbox_expiry() {
        let script = format!(
            "{ANNOUNCE}\nif [ $n -ge 1 ] && [ $n -le 3 ]; then while [ ! -e $(dirname $0)/runs/go$n ]; do sleep 0.05; done; fi"
        );
        let (project, runs, bin) = lab(&script);
        let (d, bob) = daemon(&project, claude(&bin));
        let first = from_bob("the original question", None);
        d.receive(bob.public(), first.clone()).unwrap();
        let address = placed(&d, &first.id).await.delivered_session.unwrap();
        ended(&d).await;
        let carol = carol(&d);
        let mut cfg = (*d.cfg()).clone();
        for n in 1..=RUNNING {
            let path = project.with_file_name(format!("busy{n}"));
            std::fs::create_dir_all(&path).unwrap();
            cfg.projects.push(Project { path: path.display().to_string(), ..cfg.projects[0].clone() });
        }
        *d.cfg.write().unwrap() = Arc::new(cfg);
        for n in 1..=RUNNING {
            let m = from("carol", &format!("busy{n}"), &format!("block slot {n}"), None);
            d.receive(carol.public(), m.clone()).unwrap();
            placed(&d, &m.id).await;
        }
        assert_eq!(d.spawned.lock().unwrap().len(), RUNNING);
        let answer = from("bob", address.strip_prefix("alex/").unwrap(), "remote follow-up", Some(&first.id));
        let (state, note) = d.receive(bob.public(), answer.clone()).unwrap();
        assert_eq!(state, "queued", "{note}");
        assert!(note.contains("queued until a slot is free") && !note.contains("expires"), "{note}");
        let reg = SessionReg::at("codex:neighbor", project.with_file_name("web").display().to_string());
        d.register(Some(5), reg, GitInfo::default()).unwrap();
        let local = d
            .send(
                "codex:neighbor".into(),
                &address,
                "local follow-up",
                Some(first.id.clone()),
                true,
                false,
                None,
                Vec::new(),
            )
            .await
            .unwrap();
        assert_eq!(local.recipients[0].state, "queued");
        let ids = [&answer.id, &local.ids[0]];
        {
            let g = d.lock_inner();
            for id in ids {
                let r = g.store.record_by_id(id).unwrap().unwrap();
                assert_eq!(
                    (r.status.as_str(), code(&r), r.delivered_session.as_deref()),
                    ("routing", "new_session_busy", None)
                );
                assert_eq!(r.route_reason_args.get("waiting").map(String::as_str), Some("slot"));
                assert!(handed_start(&g.store, id).is_none(), "queued is not handed to its started session yet");
            }
            assert!(g.store.unread(&address).unwrap().is_empty(), "queued starts are not offline mailbox mail");
            assert_eq!(g.store.unread_count(&address).unwrap(), 0);
            assert!(!g.store.unread_wakes(&address, g.team.as_ref().map(|t| t.id.as_str())).unwrap());
            let live = g.live.values().map(|l| l.name.as_str()).collect();
            g.store
                .forget_sessions(util::now_ms() + 1, &live, "alex", g.team.as_ref().map(|t| t.id.as_str()), |_, _| None)
                .unwrap();
        }
        assert_eq!(record(&d, &answer.id).status, "routing");
        assert_eq!(record(&d, &local.ids[0]).status, "routing");
        // Its MCP connection can outlive the agent: that is not a session able to take the queued mail.
        let key = d.lock_inner().store.get(&format!("{MESSAGE}{}", first.id)).unwrap().unwrap();
        let mut exited = std::process::Command::new("true").spawn().unwrap();
        let pid = exited.id();
        exited.wait().unwrap();
        let reg = SessionReg {
            agent: Agent::Claude.kind().into(),
            pid: Some(pid),
            name: Some(address.strip_prefix("alex/").unwrap().into()),
            ..SessionReg::at(key.clone(), project.display().to_string())
        };
        d.register(Some(88), reg, GitInfo::default()).unwrap();
        d.retry_starts();
        assert_eq!(record(&d, &answer.id).status, "routing");
        assert_eq!(record(&d, &local.ids[0]).status, "routing");
        d.lock_inner().live.remove(&key);
        std::fs::write(runs.join("go1"), "").unwrap();
        let mut resumed = 0;
        for id in ids {
            let r = placed(&d, id).await;
            assert_eq!(r.delivered_session.as_ref(), Some(&address));
            // Its timeline says it waited for a slot, then (the one that resumes the session) that it was resumed
            // for it, not that it still waits. The other goes to that session once it is online, having waited
            // for it to start, or not.
            let said = placing(&r);
            assert_eq!(said[0], ("new_session_busy", Some("slot")), "{:?}", r.timeline);
            match said[1..] {
                [] | [("new_session_thread", Some("starting"))] => {}
                [("new_session_thread" | "new_session_resumed", None)] => resumed += 1,
                _ => panic!("{:?}", r.timeline),
            }
        }
        assert_eq!(resumed, 1, "one of them resumed the session");
        for n in 2..=RUNNING {
            std::fs::write(runs.join(format!("go{n}")), "").unwrap();
        }
        ended(&d).await;
        for id in ids {
            assert_eq!(record(&d, id).delivery_method.as_deref(), Some("resumed_session"));
        }
        assert!(d.lock_inner().starting.is_empty());
        std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
    }

    /// Its person resuming a Claude Code session started here takes what waits for a slot to run it here again. (Mail
    /// for a Codex thread waits for none: `offline`.)
    #[tokio::test]
    async fn a_person_resuming_the_target_takes_queued_mail_without_a_background_slot_being_freed() {
        for via in ["register", "hook", "refresh"] {
            let (project, runs, bin) = lab(ANNOUNCE);
            let (d, bob) = daemon(&project, claude(&bin));
            let first = from_bob("the original question", None);
            d.receive(bob.public(), first.clone()).unwrap();
            let address = placed(&d, &first.id).await.delivered_session.unwrap();
            let key = d.lock_inner().store.get(&format!("{MESSAGE}{}", first.id)).unwrap().unwrap();
            ended(&d).await;
            for n in 0..RUNNING {
                d.spawned.lock().unwrap().insert(format!("occupied-{n}"), 0);
            }
            let held = d.spawned.lock().unwrap().clone();
            let name = address.strip_prefix("alex/").unwrap();
            let one = from("bob", name, "first follow-up", Some(&first.id));
            let two = from("bob", name, "second follow-up", Some(&one.id));
            for msg in [&one, &two] {
                assert_eq!(d.receive(bob.public(), msg.clone()).unwrap().0, "queued");
                assert_eq!(record(&d, &msg.id).status, "routing");
            }
            let reg = |pid| SessionReg {
                agent: Agent::Claude.kind().into(),
                agent_session_id: key.split_once(':').map(|(_, id)| id.to_string()),
                pid: Some(pid),
                name: Some(name.into()),
                ..SessionReg::at(key.clone(), project.display().to_string())
            };
            if via == "refresh" {
                let mut old = std::process::Command::new("true").spawn().unwrap();
                let pid = old.id();
                old.wait().unwrap();
                d.register(Some(88), reg(pid), GitInfo::default()).unwrap();
                assert_eq!(record(&d, &one.id).status, "routing", "a lingering MCP server is not a resumed agent");
            }
            let ids = if via == "register" {
                let registered = d.register(Some(99), reg(std::process::id()), GitInfo::default()).unwrap();
                assert_eq!(registered.unread, 2, "via {via}");
                d.inbox(key.clone(), 0, true).await.unwrap().messages.into_iter().map(|m| m.id).collect::<Vec<_>>()
            } else {
                let call = |event: &str, mail| HookCall {
                    agent: Agent::Claude.kind().into(),
                    event: event.into(),
                    session_id: key.split_once(':').unwrap().1.into(),
                    cwd: Some(project.display().to_string()),
                    pid: Some(std::process::id()),
                    mail,
                    transcript: None,
                    doing: None,
                    name: Some(name.into()),
                    dirs: Vec::new(),
                    from_host: true,
                    bubbles: Vec::new(),
                    typed: false,
                };
                let reply =
                    d.hook(call(if via == "refresh" { "tool" } else { "start" }, via == "refresh")).await.unwrap();
                if via == "refresh" {
                    reply.ids
                } else {
                    assert!(reply.ids.is_empty(), "a start hook that cannot show mail leaves it for check_inbox");
                    d.inbox(key.clone(), 0, true).await.unwrap().messages.into_iter().map(|m| m.id).collect()
                }
            };
            assert_eq!(ids, [one.id.clone(), two.id.clone()], "via {via}");
            for msg in [&one, &two] {
                let r = record(&d, &msg.id);
                assert_eq!((r.status.as_str(), r.delivered_session.as_ref()), ("received", Some(&address)));
            }
            assert_eq!(*d.spawned.lock().unwrap(), held, "no background run ended or started");
            assert!(d.lock_inner().starting.is_empty());
            assert!(!runs.join("args1").exists(), "the person's session took it without an automatic resume");
            std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
        }
    }

    #[tokio::test]
    async fn replies_to_an_ended_session_go_to_the_inbox_when_resuming_is_disabled_or_the_cli_is_missing() {
        for missing in [false, true] {
            let (project, runs, bin) = lab("exit 0");
            let (d, bob) = daemon(&project, claude(&bin));
            let first = from_bob("the original question", None);
            d.receive(bob.public(), first.clone()).unwrap();
            let address = placed(&d, &first.id).await.delivered_session.unwrap();
            ended(&d).await;
            let mut cfg = (*d.cfg()).clone();
            if missing {
                cfg.new_session.claude = Some(project.join("no-such-cli").display().to_string());
            } else {
                cfg.new_session.off.push("api".into());
            }
            *d.cfg.write().unwrap() = Arc::new(cfg);
            let answer = from("bob", address.strip_prefix("alex/").unwrap(), "please continue", Some(&first.id));
            let (state, note) = d.receive(bob.public(), answer.clone()).unwrap();
            assert_eq!(state, "inbox", "{note}");
            assert!(note.contains("alex's inbox") && !note.contains("expires"), "{note}");
            let r = record(&d, &answer.id);
            assert_eq!(code(&r), if missing { "new_session_no_agent" } else { "no_session" });
            assert_eq!((r.status.as_str(), r.expect.as_deref(), r.delivered_session), ("inbox", Some("person"), None));
            let reg = SessionReg::at("codex:neighbor", project.with_file_name("web").display().to_string());
            d.register(Some(5), reg, GitInfo::default()).unwrap();
            let local = d
                .send(
                    "codex:neighbor".into(),
                    &address,
                    "local follow-up",
                    Some(first.id.clone()),
                    true,
                    false,
                    None,
                    Vec::new(),
                )
                .await
                .unwrap();
            assert_eq!(local.recipients[0].state, "inbox");
            assert_eq!(code(&record(&d, &local.ids[0])), if missing { "new_session_no_agent" } else { "no_session" });
            assert!(d.lock_inner().store.unread(&address).unwrap().is_empty());
            assert!(!runs.join("args1").exists());
            std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
        }
    }

    #[tokio::test]
    async fn follow_ups_during_codex_startup_join_one_thread_even_when_delivered_as_a_burst() {
        let script = format!(
            "{QUEUES}\nwhile [ ! -e $(dirname $0)/runs/announce ]; do sleep 0.05; done\n{ANNOUNCE}\nwhile [ ! -e $(dirname $0)/runs/end ]; do sleep 0.05; done"
        );
        let (project, runs, bin) = lab(&script);
        let (d, bob) = daemon(&project, codex(&bin));
        let first = from_bob("the original question", None);
        d.receive(bob.public(), first.clone()).unwrap();
        // Both an offline outbox burst and a follow-up after the process starts but before thread.started.
        let second = from_bob("another detail", Some(&first.id));
        d.receive(bob.public(), second.clone()).unwrap();
        ran_with(&runs, 0).await;
        let third = from_bob("one more detail", Some(&second.id));
        d.receive(bob.public(), third.clone()).unwrap();
        for id in [&second.id, &third.id] {
            let r = record(&d, id);
            assert_eq!((r.status.as_str(), r.selection.as_deref()), ("routing", Some("thread")));
            assert_eq!(code(&r), "new_session_thread");
            assert_eq!(r.route_reason_args.get("waiting").map(String::as_str), Some("starting"));
            assert!(handed_start(&d.lock_inner().store, id).is_none());
        }
        assert_eq!(d.spawned.lock().unwrap().len(), 1);
        std::fs::write(runs.join("announce"), "").unwrap();
        let address = placed(&d, &first.id).await.delivered_session.unwrap();
        for id in [&second.id, &third.id] {
            let r = placed(&d, id).await;
            assert_eq!((r.delivered_session.as_ref(), r.selection.as_deref()), (Some(&address), Some("thread")));
        }
        assert!(!runs.join("args1").exists(), "no second new session");
        std::fs::write(runs.join("end"), "").unwrap();
        ended(&d).await;
        // The fake has no hooks: the follow-ups are left for the same thread, queued into it (as for any offline one).
        for id in [&second.id, &third.id] {
            let queued = |r: &MessageRecord| r.delivery_method.as_deref() == Some("codex_queue");
            let r = once(&d, id, |r| r.status == "handed_to_session" && queued(r)).await;
            assert_eq!(r.delivered_session.as_ref(), Some(&address), "{:?}", r.timeline);
        }
        let key = d.started_with(&d.lock_inner(), &first.id).expect("started for it").key;
        let queued = queued_with(&runs).expect("codex queue ran");
        assert_eq!(queued[..4], ["queue", "--thread", key.strip_prefix("codex:").unwrap(), "--resume"]);
        let g = d.lock_inner();
        assert_eq!(d.all_started(&g).len(), 1);
        assert!(g.starting.is_empty());
        std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
    }

    #[tokio::test]
    async fn the_hourly_limit_counts_starts_before_codex_announces_a_thread() {
        let (project, runs, bin) =
            lab(&format!("while [ ! -e $(dirname $0)/runs/announce ]; do sleep 0.05; done\n{ANNOUNCE}"));
        let (d, bob) = daemon(&project, codex(&bin));
        {
            let g = d.lock_inner();
            for n in 0..PER_SENDER - 1 {
                remember_started(&g.store, &format!("codex:old-{n}"), "old", "codex", &format!("old-{n}"), false);
                let mut s = d.all_started(&g).into_iter().find(|s| s.key == format!("codex:old-{n}")).unwrap();
                s.from = "bob".into();
                s.at = util::now_ms();
                g.store.set(&format!("{STARTED}{}", s.key), &serde_json::to_string(&s).unwrap()).unwrap();
            }
        }
        let third = from_bob("third new topic", None);
        d.receive(bob.public(), third.clone()).unwrap();
        ran_with(&runs, 0).await;
        let fourth = from_bob("fourth new topic", None);
        let (state, note) = d.receive(bob.public(), fourth.clone()).unwrap();
        assert_eq!(state, "inbox", "{note}");
        assert_eq!(code(&record(&d, &fourth.id)), "new_session_limit");
        assert!(note.contains("started 3 sessions"), "{note}");
        assert_eq!(d.spawned.lock().unwrap().len(), 1);
        std::fs::write(runs.join("announce"), "").unwrap();
        placed(&d, &third.id).await;
        ended(&d).await;
        assert_eq!(d.all_started(&d.lock_inner()).len(), PER_SENDER);
        std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
    }

    #[tokio::test]
    async fn a_queued_resume_is_recovered_after_restart_even_without_a_reply_link() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let db = project.parent().unwrap().join("network.db");
        let inbox = project.parent().unwrap().join("inbox");
        d.lock_inner().store = crate::store::Store::open(&db, inbox.clone()).unwrap();
        let first = from_bob("the original question", None);
        d.receive(bob.public(), first.clone()).unwrap();
        let address = placed(&d, &first.id).await.delivered_session.unwrap();
        ended(&d).await;
        for n in 0..RUNNING {
            d.spawned.lock().unwrap().insert(format!("occupied-{n}"), 0);
        }
        let answer = from("bob", address.strip_prefix("alex/").unwrap(), "continue here", None);
        assert_eq!(d.receive(bob.public(), answer.clone()).unwrap().0, "queued");
        let cfg = (*d.cfg()).clone();
        let key = d.key.clone();
        {
            let g = d.lock_inner();
            g.store.set("team", &serde_json::to_string(g.team.as_ref().unwrap()).unwrap()).unwrap();
        }
        let next = Arc::new(Daemon::with(cfg, crate::store::Store::open(&db, inbox).unwrap(), key).unwrap());
        let ids = {
            let g = next.lock_inner();
            g.store.unplaced(g.team.as_ref().map(|t| t.id.as_str())).unwrap()
        };
        assert_eq!(ids.as_slice(), std::slice::from_ref(&answer.id));
        for id in ids {
            next.dispatch(&id).await.unwrap();
        }
        assert!(handed_start(&next.lock_inner().store, &answer.id).is_none());
        let r = placed(&next, &answer.id).await;
        assert_eq!((r.delivered_session.as_ref(), r.selection.as_deref()), (Some(&address), Some("explicit_session")));
        assert_eq!(claude_key(&runs, 1).await, claude_key(&runs, 0).await);
        ended(&next).await;
        drop(next);
        drop(d);
        std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
    }

    #[tokio::test]
    async fn a_queued_resume_moves_to_the_inbox_if_disabled_before_a_slot_is_freed() {
        let (project, _runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let first = from_bob("the original question", None);
        d.receive(bob.public(), first.clone()).unwrap();
        let address = placed(&d, &first.id).await.delivered_session.unwrap();
        ended(&d).await;
        for n in 0..RUNNING {
            d.spawned.lock().unwrap().insert(format!("occupied-{n}"), 0);
        }
        let answer = from("bob", address.strip_prefix("alex/").unwrap(), "continue here", Some(&first.id));
        assert_eq!(d.receive(bob.public(), answer.clone()).unwrap().0, "queued");
        let mut cfg = (*d.cfg()).clone();
        cfg.new_session.off.push("api".into());
        *d.cfg.write().unwrap() = Arc::new(cfg);
        d.spawned.lock().unwrap().clear();
        d.retry_starts();
        let r = record(&d, &answer.id);
        assert_eq!((r.status.as_str(), code(&r), r.delivered_session.as_deref()), ("inbox", "no_session", None));
        std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
    }

    /// Codex that ends before starting a thread starts no session: the message and what followed it wait in the inbox,
    /// saying why, and nothing is kept for it.
    #[tokio::test]
    async fn failure_before_thread_started_leaves_all_follow_ups_in_the_inbox_and_releases_the_reservation() {
        let (project, runs, bin) =
            lab("while [ ! -e $(dirname $0)/runs/end ]; do sleep 0.05; done\necho 'not signed in' >&2; exit 1");
        let (d, bob) = daemon(&project, codex(&bin));
        let first = from_bob("the original question", None);
        d.receive(bob.public(), first.clone()).unwrap();
        let more = from_bob("another detail", Some(&first.id));
        d.receive(bob.public(), more.clone()).unwrap();
        ran_with(&runs, 0).await;
        std::fs::write(runs.join("end"), "").unwrap();
        for id in [&first.id, &more.id] {
            let r = placed(&d, id).await;
            assert_eq!((r.status.as_str(), code(&r)), ("inbox", "new_session_failed"), "{:?}", r.timeline);
        }
        let why = record(&d, &first.id).selection_reason.unwrap_or_default();
        assert!(why.contains("not signed in"), "{why}");
        ended(&d).await;
        assert!(d.lock_inner().starting.is_empty() && d.spawned.lock().unwrap().is_empty());
        assert!(!runs.join("args1").exists());
        std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
    }

    /// A message from a session the sender's machine started for a message (`from_started`), to a project here with no
    /// session open, starts none: nobody watches either session, and the two would go on answering each other. It
    /// waits for alex, saying why. One that answers a session started here still resumes it.
    #[tokio::test]
    async fn a_message_from_a_session_started_on_the_senders_machine_starts_none_here() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let asked = Message { from_started: true, ..from_bob("which table keeps the stock?", None) };
        let (state, note) = d.receive(bob.public(), asked.clone()).unwrap();
        assert_eq!(state, "inbox", "{note}");
        let r = placed(&d, &asked.id).await;
        assert_eq!((r.status.as_str(), code(&r)), ("inbox", "new_session_from_started"));
        assert!(r.selection_reason.as_deref().unwrap_or_default().contains("bob/web-codex"), "{r:?}");
        assert!(!runs.join("args0").exists(), "nothing started");
        // Kept so, should it be placed again later (a restart meanwhile).
        let kept =
            d.sent_by_started_elsewhere(&d.inner.lock().unwrap(), &Message { from_started: false, ..asked.clone() });
        assert!(kept);

        // bob's own session's message starts one; what bob's started session answers it with resumes it.
        let first = from_bob("look at the token format", None);
        d.receive(bob.public(), first.clone()).unwrap();
        let address = placed(&d, &first.id).await.delivered_session.unwrap();
        ended(&d).await;
        let answer = Message {
            from_started: true,
            ..from("bob", address.strip_prefix("alex/").unwrap(), "the expiry is an hour", None)
        };
        d.receive(bob.public(), answer.clone()).unwrap();
        assert_eq!(code(&placed(&d, &answer.id).await), "new_session_resumed");
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// A started session is resumed at most `RESUMES` times in an hour: past that, what comes for it waits in the inbox,
    /// and alex hears so. Two sessions with nobody watching, on two machines, can't keep each other going unseen.
    #[tokio::test]
    async fn a_started_session_is_resumed_only_so_often_then_its_mail_waits_and_its_person_hears() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let first = from_bob("look at the token format", None);
        d.receive(bob.public(), first.clone()).unwrap();
        let address = placed(&d, &first.id).await.delivered_session.unwrap();
        let name = address.strip_prefix("alex/").unwrap().to_string();
        ended(&d).await;
        let answer = |n: usize| Message { from_started: true, ..from("bob", &name, &format!("and {n}?"), None) };
        for n in 1..=RESUMES {
            let m = answer(n);
            d.receive(bob.public(), m.clone()).unwrap();
            assert_eq!(code(&placed(&d, &m.id).await), "new_session_resumed", "{n}");
            ended(&d).await;
        }
        let m = answer(RESUMES + 1);
        let (state, note) = d.receive(bob.public(), m.clone()).unwrap();
        assert_eq!(state, "inbox", "{note}");
        let r = placed(&d, &m.id).await;
        assert_eq!((r.status.as_str(), code(&r), r.delivered_session.as_deref()), ("inbox", RESUME_LIMIT, None));
        assert!(!runs.join(format!("args{}", RESUMES + 1)).exists(), "not resumed again");
        let popped = d.popped.lock().unwrap().clone();
        assert!(popped.iter().any(|(t, _)| *t == format!("{name} 暂停自动续跑")), "{popped:?}");
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// A started session that ran on through a restart of the daemon that started it, and so ends with none here
    /// waiting for it: what was left for it is seen to as for one this daemon started (resumed for it). One this daemon
    /// started and saw to its end isn't seen to twice.
    #[tokio::test]
    async fn mail_left_for_a_started_session_that_ran_on_through_a_restart_resumes_it_once_it_ends() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let id = "11111111-2222-4333-8444-555555555555";
        let key = format!("claude-code:{id}");
        let mut agent = util::running_child();
        remember_started(&d.inner.lock().unwrap().store, &key, "api-claude-555555", "claude-code", "first", false);
        // On here again by its hooks, as after the restart, its process running.
        let reg = SessionReg {
            agent: agent::CLAUDE_CODE.into(),
            agent_session_id: Some(id.into()),
            pid: Some(agent.id()),
            name: Some("api-claude-555555".into()),
            ..SessionReg::at(key.clone(), project.display().to_string())
        };
        let address = d.register_quiet(None, reg, GitInfo::default(), Said::Hooks(Vec::new())).unwrap().0.address;
        d.inner.lock().unwrap().live.get_mut(&key).unwrap().last_hook = Some(util::now_ms());
        let more = from("bob", "api-claude-555555", "and the expiry?", None);
        d.receive(bob.public(), more.clone()).unwrap();
        assert_eq!(record(&d, &more.id).delivered_session.as_deref(), Some(address.as_str()));
        // Its last turn over, it ends without taking it.
        agent.kill().unwrap();
        agent.wait().unwrap();
        d.prune(&mut d.inner.lock().unwrap());
        d.see_to_left();
        let args = ran_with(&runs, 0).await;
        assert!(args.windows(2).any(|w| w == ["--resume", id]), "{args:?}");
        assert!(read(&runs, "prompt0").contains("and the expiry?"));
        ended(&d).await;

        // One this daemon started, ended: seen to once, not again as one that left.
        let first = from_bob("look at the token format", None);
        d.receive(bob.public(), first.clone()).unwrap();
        placed(&d, &first.id).await;
        ended(&d).await;
        d.prune(&mut d.inner.lock().unwrap());
        d.see_to_left();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!runs.join("args2").exists(), "nothing more ran");
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// A started session not seen to from here (restored after a restart) that leaves while its process still runs
    /// isn't resumed for what was left for it until that process has ended: never a second run of the same conversation
    /// beside it. However it leaves: its hooks say it ends before it exits, or none has vouched for it too long.
    #[tokio::test]
    async fn a_started_session_that_leaves_with_its_process_running_is_resumed_only_once_that_ends() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        for (n, how) in ["its hooks say it ends", "its hooks went quiet"].into_iter().enumerate() {
            let id = format!("11111111-2222-4333-8444-66666666666{n}");
            let (key, name) = (format!("claude-code:{id}"), format!("api-claude-66666{n}"));
            let mut agent = util::running_child();
            remember_started(&d.inner.lock().unwrap().store, &key, &name, "claude-code", &format!("first{n}"), false);
            let reg = SessionReg {
                agent: agent::CLAUDE_CODE.into(),
                agent_session_id: Some(id.clone()),
                pid: Some(agent.id()),
                name: Some(name.clone()),
                ..SessionReg::at(key.clone(), project.display().to_string())
            };
            d.register_quiet(None, reg, GitInfo::default(), Said::Hooks(Vec::new())).unwrap();
            d.inner.lock().unwrap().live.get_mut(&key).unwrap().last_hook = Some(util::now_ms());
            let more = from("bob", &name, "and the expiry?", None);
            d.receive(bob.public(), more.clone()).unwrap();
            // It leaves; its process is still running.
            if n == 0 {
                let end = HookCall {
                    agent: agent::CLAUDE_CODE.into(),
                    event: "end".into(),
                    session_id: id.clone(),
                    cwd: Some(project.display().to_string()),
                    pid: Some(agent.id()),
                    mail: false,
                    transcript: None,
                    doing: None,
                    name: None,
                    dirs: Vec::new(),
                    from_host: true,
                    bubbles: Vec::new(),
                    typed: false,
                };
                d.hook(end).await.unwrap();
            } else {
                d.inner.lock().unwrap().live.get_mut(&key).unwrap().last_hook = Some(0);
                d.prune(&mut d.inner.lock().unwrap());
            }
            assert!(!d.inner.lock().unwrap().live.contains_key(&key), "{how}");
            for _ in 0..3 {
                d.see_to_left();
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            assert!(!runs.join(format!("args{n}")).exists(), "{how}: not resumed while its process runs");
            // Once it has ended: resumed for it, once.
            agent.kill().unwrap();
            agent.wait().unwrap();
            d.see_to_left();
            let args = ran_with(&runs, n).await;
            assert!(args.windows(2).any(|w| w == ["--resume", id.as_str()]), "{how}: {args:?}");
            ended(&d).await;
            d.see_to_left();
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(!runs.join(format!("args{}", n + 1)).exists(), "{how}: once");
        }
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// A teammate machine's notice about what a started session sent it (its turn failed there; it was given up on) is
    /// no answer: kept for alex, it resumes nothing, goes in no mailbox, and leaves what it is about unanswered. An
    /// answer resumes it.
    #[tokio::test]
    async fn a_notice_about_what_a_started_session_sent_resumes_nothing() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let first = from_bob("look at the token format", None);
        d.receive(bob.public(), first.clone()).unwrap();
        let address = placed(&d, &first.id).await.delivered_session.unwrap();
        ended(&d).await;
        // It asked bob's session something before it ended.
        let mut asked = Message {
            from: address.clone(),
            to: "bob/web-codex".into(),
            sent_at: util::now_ms(),
            ..from_bob("which expiry?", None)
        };
        {
            let g = d.inner.lock().unwrap();
            let context = d.message_context(
                &g,
                &asked,
                Direction::Outgoing,
                Some(d.machine.clone()),
                Some("xps".into()),
                asked.to.clone(),
            );
            g.store.record(&mut asked, false, false, &context).unwrap();
        }
        let failed = "reached bob/web-codex, but its turn failed before its model got to it (unknown: API Error: 529 \
                      Overloaded). It is handed over again in 2m: nothing to do meanwhile.";
        let gave_up = "to bob/web-codex wasn't handled: its turn failed 4 times (unknown: API Error: 529 Overloaded). \
                       Send it again later, or to another of their sessions.";
        for (urgent, said) in [(false, failed), (true, gave_up)] {
            let notice = Message {
                to: address.clone(),
                body: format!("Reason Network: your message {} {said}", asked.id),
                wake: urgent,
                notify: urgent,
                sent_at: util::now_ms(),
                ..from_bob("", Some(&asked.id))
            };
            let (state, note) = d.receive(bob.public(), notice.clone()).unwrap();
            assert_eq!(state, "notice", "{note}");
            let r = record(&d, &notice.id);
            let kept = (r.status.as_str(), r.stage.as_str(), r.delivered_session.as_deref(), r.root_id.as_str());
            assert_eq!(kept, ("notice", "notice", None, asked.id.as_str()));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(d.spawned.lock().unwrap().is_empty() && !runs.join("args1").exists(), "nothing started or resumed");
        assert!(d.inner.lock().unwrap().store.unread(&address).unwrap().is_empty());
        let r = record(&d, &asked.id);
        assert_eq!(r.status, "sending", "not answered by it");
        let noted: Vec<_> = r.timeline.iter().filter(|t| t.evidence_kind.as_deref() == Some("peer_notice")).collect();
        // The page says it was given up on by the second's mark, not that it expired unread.
        let marked: Vec<_> = noted.iter().map(|t| t.evidence_args.get("gave_up").map(String::as_str)).collect();
        assert_eq!(marked, [None, Some("true")]);
        // The one that needs alex popped up, as Reason Network's word, not the session's.
        let popped = d.popped.lock().unwrap().clone();
        let told =
            ("发给 bob 的消息没处理成".to_string(), "对方会话连续 4 次运行失败。稍后重发，或换个会话发".to_string());
        assert_eq!(popped.iter().filter(|(t, _)| t.starts_with("发给 bob ")).collect::<Vec<_>>(), [&told]);
        // An answer does resume it, and answers what it asked.
        let answer = Message { to: address.clone(), sent_at: util::now_ms(), ..from_bob("an hour", Some(&asked.id)) };
        d.receive(bob.public(), answer.clone()).unwrap();
        assert_eq!(code(&placed(&d, &answer.id).await), "new_session_resumed");
        assert_eq!(record(&d, &asked.id).status, "replied");
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// Each started session has a name of its own, which no other comes to go by while it is remembered, renamed to it
    /// or not: what answers it, sent to that name, goes to it, by its key, whether the other runs or has ended too. So
    /// does more in its exchange sent to its project.
    #[tokio::test]
    async fn an_answer_goes_to_the_started_session_it_answers_whoever_goes_by_its_name() {
        // Each run waits for its own go-ahead (`go<n>`).
        let (project, runs, bin) = lab(&format!("while [ ! -e {}/go$n ]; do sleep 0.05; done", "$(dirname $0)/runs"));
        let go = |n: usize| std::fs::write(runs.join(format!("go{n}")), "").unwrap();
        let (d, bob) = daemon(&project, claude(&bin));
        let carol = carol(&d);
        let first = from_bob("look at the token format", None);
        d.receive(bob.public(), first.clone()).unwrap();
        let bobs_address = placed(&d, &first.id).await.delivered_session.unwrap();
        let bobs_name = bobs_address.strip_prefix("alex/").unwrap().to_string();
        let bobs = claude_key(&runs, 0).await;
        go(0);
        ended(&d).await;
        let hers = from("carol", "api", "a question of my own", None);
        d.receive(carol.public(), hers.clone()).unwrap();
        assert_ne!(placed(&d, &hers.id).await.delivered_session.as_ref(), Some(&bobs_address), "a name of its own");
        let carols = claude_key(&runs, 1).await;
        // Hers can't be renamed to his, while it runs: his has ended, and is still his.
        let e = d.set_status(&carols, None, Some(bobs_name.clone())).unwrap_err();
        assert!(e.to_string().contains("offline"), "{e}");
        let answer = |body: &str| from("bob", &bobs_name, body, Some(&first.id));
        let (state, note) = d.receive(bob.public(), answer("while hers runs")).unwrap();
        assert_eq!(state, "received", "{note}");
        assert_eq!(claude_key(&runs, 2).await, bobs);
        assert!(read(&runs, "prompt2").contains("while hers runs"));
        go(1);
        go(2);
        ended(&d).await;
        // Hers has ended too.
        d.receive(bob.public(), answer("once hers has ended")).unwrap();
        assert_eq!(claude_key(&runs, 3).await, bobs);
        go(3);
        ended(&d).await;
        let more = from_bob("in the warehouse, that is", Some(&first.id));
        d.receive(bob.public(), more.clone()).unwrap();
        assert_eq!(code(&placed(&d, &more.id).await), "new_session_thread");
        assert_eq!(claude_key(&runs, 4).await, bobs);
        go(4);
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// What a started session sends starts no session of its own, though it is placed once that session has ended
    /// (after a pick, say).
    #[tokio::test]
    async fn what_a_started_session_sent_starts_none_however_late_it_is_placed() {
        let (project, runs, bin) = lab(&format!("while [ ! -e {}/go ]; do sleep 0.05; done", "$(dirname $0)/runs"));
        let (d, bob) = daemon(&project, claude(&bin));
        let web = project.with_file_name("web").display().to_string();
        for (conn, key) in [(5, "codex:w1"), (6, "codex:w2")] {
            let reg = SessionReg { agent: "codex".into(), ..SessionReg::at(key, web.clone()) };
            d.register(Some(conn), reg, GitInfo::default()).unwrap();
        }
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        {
            let mut picker = d.picker.lock().unwrap();
            picker.choice = Some(super::super::choose::Choice::Unsure { reason: Why::new("model_none_fits", "no") });
            picker.gate = Some(gate.clone());
        }
        let first = from_bob("look at the token format", None);
        d.receive(bob.public(), first.clone()).unwrap();
        placed(&d, &first.id).await;
        let key = claude_key(&runs, 0).await;
        let sent = d.send(key, "alex/web", "web team: is the token format yours?", None, true, false, None, Vec::new());
        let id = sent.await.unwrap().ids[0].clone();
        std::fs::write(runs.join("go"), "").unwrap();
        ended(&d).await;
        gate.add_permits(1);
        let r = placed(&d, &id).await;
        assert_eq!((r.status.as_str(), code(&r)), ("inbox", "model_none_fits"), "{:?}", r.timeline);
        assert!(!runs.join("args1").exists(), "no session was started for it");
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// More in an exchange, sent to another project, is that project's: a session of its own there, in its folder,
    /// never the started session of the first one's resumed in the wrong folder.
    #[tokio::test]
    async fn more_for_another_project_is_that_projects() {
        let (project, runs, bin) = lab("exit 0");
        let (d, bob) = daemon(&project, claude(&bin));
        let first = from_bob("look at the token format", None);
        d.receive(bob.public(), first.clone()).unwrap();
        placed(&d, &first.id).await;
        ended(&d).await;
        let other = from("bob", "web", "and on the web side?", Some(&first.id));
        d.receive(bob.public(), other.clone()).unwrap();
        let r = placed(&d, &other.id).await;
        assert_eq!(code(&r), "new_session");
        assert!(r.delivered_session.unwrap().starts_with("alex/web-claude-"));
        assert!(ran_with(&runs, 1).await.contains(&"--session-id".to_string()));
        assert!(read(&runs, "cwd1").trim_end().ends_with("/web"), "{}", read(&runs, "cwd1"));
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// What it hadn't taken when its turn ended resumes it for what may wake it, though an FYI came first.
    #[tokio::test]
    async fn left_mail_resumes_it_for_what_may_wake_it_though_an_fyi_came_first() {
        let (project, runs, bin) = lab("");
        let go = runs.join("go");
        let gate = format!("while [ ! -e {} ]; do sleep 0.05; done", go.display());
        std::fs::write(&bin, std::fs::read_to_string(&bin).unwrap().replace("\n\n", &format!("\n{gate}\n"))).unwrap();
        let (d, bob) = daemon(&project, claude(&bin));
        let first = from_bob("look at the token format", None);
        d.receive(bob.public(), first.clone()).unwrap();
        placed(&d, &first.id).await;
        let fyi = Message { wake: false, ..from_bob("fyi: it's friday", Some(&first.id)) };
        d.receive(bob.public(), fyi).unwrap();
        d.receive(bob.public(), from_bob("and the expiry", Some(&first.id))).unwrap();
        std::fs::write(&go, "").unwrap();
        assert_eq!(ran_with(&runs, 1).await[..2], ["-p".to_string(), "--resume".into()]);
        let prompt = read(&runs, "prompt1");
        assert!(prompt.contains("and the expiry") && !prompt.contains("friday"), "{prompt}");
        std::fs::write(&go, "").unwrap();
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// A Claude Code session whose CLI doesn't start leaves nothing on here to take the project's messages.
    #[tokio::test]
    async fn a_claude_session_that_doesnt_start_leaves_nothing_on_here() {
        let (project, _runs, bin) = lab("exit 0");
        util::chmod(&bin, 0o644).unwrap();
        let (d, bob) = daemon(&project, claude(&bin));
        for body in ["one", "two"] {
            let m = from_bob(body, None);
            d.receive(bob.public(), m.clone()).unwrap();
            let r = placed(&d, &m.id).await;
            assert_eq!((r.status.as_str(), code(&r)), ("inbox", "new_session_failed"), "{:?}", r.timeline);
            assert!(d.inner.lock().unwrap().live.is_empty());
        }
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// One whose agent starts but can't be put on here (its thread kept off, say) is stopped, with all it started, and
    /// its message goes to the inbox: never answered there and from the inbox both.
    #[tokio::test]
    async fn a_session_that_cant_be_put_on_here_is_stopped() {
        // Its pid down before it says it started: the daemon may stop it as soon as it does.
        let (project, runs, bin) = lab(&format!(
            "echo $$ > {}/pid\necho '{{\"type\":\"thread.started\",\"thread_id\":\"{THREAD}\"}}'\nsleep 30",
            "$(dirname $0)/runs"
        ));
        let ns =
            NewSession { agent: Some("codex".into()), codex: Some(bin.display().to_string()), ..NewSession::default() };
        let (d, bob) = daemon(&project, ns);
        let off = super::super::Off { busy: false, at: util::now_ms(), folders: vec!["/elsewhere".into()] };
        d.inner.lock().unwrap().off.insert(format!("codex:{THREAD}"), off);
        let m = from_bob("anyone?", None);
        d.receive(bob.public(), m.clone()).unwrap();
        let r = placed(&d, &m.id).await;
        assert_eq!((r.status.as_str(), code(&r)), ("inbox", "new_session_failed"), "{:?}", r.timeline);
        let pid: u32 = read(&runs, "pid").trim().parse().unwrap();
        for _ in 0..200 {
            if !util::pid_alive(pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!util::pid_alive(pid), "its agent was stopped");
        assert!(d.spawned.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// Its own MCP server may keep a started session on here a moment after its agent has ended: what it left is
    /// resumed anyway, once that is waited out.
    #[tokio::test]
    async fn a_lingering_server_doesnt_keep_it_from_being_resumed() {
        let (project, runs, bin) = lab("");
        let go = runs.join("go");
        let gate = format!("while [ ! -e {} ]; do sleep 0.05; done", go.display());
        std::fs::write(&bin, std::fs::read_to_string(&bin).unwrap().replace("\n\n", &format!("\n{gate}\n"))).unwrap();
        let (d, bob) = daemon(&project, claude(&bin));
        let first = from_bob("look at the token format", None);
        d.receive(bob.public(), first.clone()).unwrap();
        placed(&d, &first.id).await;
        let key = claude_key(&runs, 0).await;
        // Its server, connected (and staying so).
        let reg = SessionReg {
            agent: agent::CLAUDE_CODE.into(),
            agent_session_id: key.split_once(':').map(|(_, id)| id.to_string()),
            ..SessionReg::at(key.clone(), project.display().to_string())
        };
        d.register(Some(77), reg, GitInfo::default()).unwrap();
        d.receive(bob.public(), from_bob("and the expiry", Some(&first.id))).unwrap();
        std::fs::write(&go, "").unwrap();
        assert_eq!(claude_key(&runs, 1).await, key);
        assert!(read(&runs, "prompt1").contains("and the expiry"));
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// Codex trusts a folder its person's config marks `trusted`, by its own path or its checkout's, as written or where
    /// it really is; not one marked `untrusted`, nor one it says nothing of.
    #[test]
    fn codex_trusts_what_its_config_marks_trusted_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!("reason-network-trust-{}", Ulid::generate()));
        let (api, web, link) = (dir.join("api"), dir.join("web"), dir.join("api-link"));
        std::fs::create_dir_all(&api).unwrap();
        std::fs::create_dir_all(&web).unwrap();
        std::os::unix::fs::symlink(&api, &link).unwrap();
        let config = format!(
            "sandbox_mode = \"workspace-write\"\n[projects.\"{}\"]\ntrust_level = \"trusted\"\n[projects.\"{}\"]\ntrust_level = \"untrusted\"\n",
            link.display(),
            web.display()
        );
        let at = |p: &Path| p.display().to_string();
        assert!(trusted_in(&config, &at(&api), None, None));
        assert!(trusted_in(&config, &at(&api.join("sub")), Some(&at(&api)), None));
        assert!(!trusted_in(&config, &at(&web), None, None));
        assert!(!trusted_in(&config, &at(&dir), None, None));
        assert!(!trusted_in("not toml [", &at(&api), None, None));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn codex_trusts_linked_board_worktree_via_main_checkout_unless_explicitly_untrusted() {
        let dir = std::env::temp_dir().join(format!("reason-network-wt-trust-{}", Ulid::generate()));
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let run_git = |cwd: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .output()
                .expect("git");
            assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
        };
        run_git(&repo, &["init", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        run_git(&repo, &["add", "README.md"]);
        run_git(&repo, &["commit", "-m", "init"]);

        let (wt, _branch) =
            prepare_board_worktree(&repo.display().to_string(), "01M93GPH1ZXRFRMXD8A840CEAD").expect("board worktree");
        let repo_key = toml_edit::Key::new(repo.display().to_string()).to_string();
        let wt_key = toml_edit::Key::new(&wt).to_string();

        // Main checkout is trusted, board worktree is launched with cwd == root == original_cwd == wt.
        let main_trusted =
            format!("sandbox_mode = \"workspace-write\"\n[projects.{repo_key}]\ntrust_level = \"trusted\"\n");
        assert!(trusted_in(&main_trusted, &wt, Some(&wt), Some(&wt)));

        // Explicit untrusted entry on the worktree itself still wins over the main checkout's trust.
        let wt_untrusted = format!("{main_trusted}[projects.{wt_key}]\ntrust_level = \"untrusted\"\n");
        assert!(!trusted_in(&wt_untrusted, &wt, Some(&wt), Some(&wt)));

        // Untrusted main checkout keeps the worktree untrusted.
        let none_trusted = "sandbox_mode = \"workspace-write\"\n";
        assert!(!trusted_in(none_trusted, &wt, Some(&wt), Some(&wt)));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn each_cli_is_started_as_its_person_would_with_no_flag_that_widens_what_it_may_do() {
        let bin = Path::new("/bin/codex");
        let none = Told::default();
        let codex = args(Agent::Codex, bin, "/w/api", &[], Some(THREAD), true, None, false, &none);
        assert_eq!(codex, ["codex-turn", "--codex", "/bin/codex", "--cwd", "/w/api", "--resume", THREAD]);
        // In a project Codex doesn't trust, only reading.
        let reading = args(Agent::Codex, bin, "/w/api", &[], None, false, None, true, &none);
        assert_eq!(reading, ["codex-turn", "--codex", "/bin/codex", "--cwd", "/w/api", "--read-only"]);
        let claude = args(
            Agent::Claude,
            Path::new("/bin/claude"),
            "/w/api",
            &[],
            Some("s1"),
            false,
            Some("api-claude"),
            false,
            &none,
        );
        assert_eq!(claude, ["-p", "--session-id", "s1", "--name", "api-claude", "--output-format", "json"]);
        // A reception: told apart from what its person reads, and titled by who asked what; resumed, only told.
        let told = Told {
            told: Some(Path::new("/r/told.txt")),
            title: Some("bob问：expiry?"),
            model: None,
            headless: false,
            no_subagents: false,
        };
        let headless_told = Told { headless: true, ..Default::default() };
        let headless_new = args(Agent::Codex, bin, "/w/api", &[], None, false, None, false, &headless_told);
        assert_eq!(headless_new, ["exec", "--json", "--skip-git-repo-check", "-s", "read-only", "-C", "/w/api", "-"]);
        let headless_resume = args(Agent::Codex, bin, "/w/api", &[], Some(THREAD), true, None, false, &headless_told);
        assert_eq!(headless_resume, ["exec", "resume", THREAD, "--json", "--skip-git-repo-check", "-"]);
        let board_headless = Told { headless: true, no_subagents: true, ..Default::default() };
        let board_headless_args = args(Agent::Codex, bin, "/w/api", &[], None, false, None, false, &board_headless);
        assert_eq!(
            &board_headless_args[..7],
            [
                "-c",
                "features.multi_agent=false",
                "-c",
                "features.multi_agent_v2=false",
                "-c",
                "agents.enabled=false",
                "exec",
            ]
        );
        let board_worker = Told { no_subagents: true, ..Default::default() };
        let board_worker_args = args(Agent::Codex, bin, "/w/api", &[], None, false, None, false, &board_worker);
        assert!(board_worker_args.contains(&"--no-subagents".to_string()));
        let reception = args(Agent::Codex, bin, "/w/api", &[], None, false, None, false, &told);
        let want = ["--cwd", "/w/api", "--instructions", "/r/told.txt", "--name", "bob问：expiry?"];
        assert_eq!(reception[3..], want);
        let again = args(Agent::Codex, bin, "/w/api", &[], Some(THREAD), true, None, false, &told);
        assert_eq!(again[3..], ["--cwd", "/w/api", "--resume", THREAD, "--instructions", "/r/told.txt"]);
        let claude_reception = args(
            Agent::Claude,
            Path::new("/bin/claude"),
            "/w/api",
            &[],
            Some("s1"),
            false,
            Some("api-claude"),
            false,
            &told,
        );
        let want =
            ["-p", "--session-id", "s1", "--name", "bob问：expiry?", "--append-system-prompt-file", "/r/told.txt"];
        assert_eq!(claude_reception[..7], want);
        let claude_again =
            args(Agent::Claude, Path::new("/bin/claude"), "/w/api", &[], Some("s1"), true, None, false, &told);
        assert_eq!(claude_again[..5], ["-p", "--resume", "s1", "--append-system-prompt-file", "/r/told.txt"]);
        // A project of several folders: its others are added, on a new run and a resumed one alike, in both CLIs.
        let dirs = ["/w/docs".to_string()];
        let codex_dirs = args(Agent::Codex, bin, "/w/api", &dirs, Some(THREAD), true, None, false, &none);
        assert_eq!(codex_dirs[3..], ["--cwd", "/w/api", "--add-dir", "/w/docs", "--resume", THREAD]);
        let claude_dirs =
            args(Agent::Claude, Path::new("/bin/claude"), "/w/api", &dirs, Some("s1"), true, None, false, &none);
        assert_eq!(claude_dirs[..5], ["-p", "--resume", "s1", "--add-dir", "/w/docs"]);
        let agy_new = args(Agent::Agy, Path::new("/bin/agy"), "/w/api", &[], None, false, None, false, &told);
        assert_eq!(agy_new, ["-p", "", "--input-format", "stream-json", "--output-format", "stream-json"]);
        let agy_dirs = args(Agent::Agy, Path::new("/bin/agy"), "/w/api", &dirs, None, false, None, false, &told);
        assert_eq!(
            agy_dirs,
            ["-p", "", "--input-format", "stream-json", "--output-format", "stream-json", "--add-dir", "/w/docs"]
        );
        let agy_sandbox = args(Agent::Agy, Path::new("/bin/agy"), "/w/api", &dirs, None, false, None, true, &told);
        assert_eq!(
            agy_sandbox,
            [
                "-p",
                "",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--add-dir",
                "/w/docs",
                "--sandbox",
            ]
        );
        assert!(!agy_sandbox.iter().any(|x| {
            x.contains("dangerous")
                || x.contains("bypass")
                || x.contains("full-auto")
                || x.contains("permission")
                || matches!(x.as_str(), "-m" | "--model" | "--ignore-user-config")
        }));
        let agy_again = args(Agent::Agy, Path::new("/bin/agy"), "/w/api", &[], Some(THREAD), true, None, false, &told);
        assert_eq!(
            agy_again,
            ["-p", "", "--input-format", "stream-json", "--output-format", "stream-json", "--conversation", THREAD]
        );
        for a in [
            codex,
            reading,
            claude,
            reception,
            again,
            claude_reception,
            claude_again,
            codex_dirs,
            claude_dirs,
            agy_new,
            agy_dirs,
            agy_again,
        ] {
            let widened = a.iter().enumerate().any(|(i, x)| {
                x.contains("dangerous")
                    || x.contains("bypass")
                    || x.contains("full-auto")
                    || x.contains("permission")
                    || ((x == "--sandbox" || x == "-s") && a.get(i + 1).map(String::as_str) != Some("read-only"))
            });
            assert!(!widened, "{a:?}");
            // The person's own config and the model it names (or the CLI's default), never one of ours.
            assert!(!a.iter().any(|x| matches!(x.as_str(), "-m" | "--model" | "--ignore-user-config")), "{a:?}");
        }
        assert!(uuid_like(&uuid()));
    }

    #[tokio::test]
    async fn agy_starts_with_ndjson_init_resumes_by_conversation_id_and_starts_fresh_when_archived() {
        let (project, runs, bin) = lab(ANNOUNCE_AGY);
        let (d, bob) = daemon(&project, agy(&bin));
        let first = from_bob("fix auth token expiry", None);
        d.receive(bob.public(), first.clone()).unwrap();
        let r = placed(&d, &first.id).await;
        assert_eq!(code(&r), "new_session", "{:?}", r.timeline);
        assert_eq!(
            ran_with(&runs, 0).await,
            ["-p", "", "--input-format", "stream-json", "--output-format", "stream-json"]
        );
        let prompt0: serde_json::Value = serde_json::from_str(read(&runs, "prompt0").trim()).unwrap();
        assert_eq!(prompt0["event"], "user");
        assert_eq!(prompt0["message"]["role"], "user");
        assert!(prompt0["message"]["content"].as_str().unwrap().contains("fix auth token expiry"));
        let first_id = "00000000-0000-4000-8000-000000000000";
        ended(&d).await;

        // Unarchived: follow-up resumes the same conversation via --conversation.
        let second = from_bob("also rotate refresh keys", Some(&first.id));
        d.receive(bob.public(), second.clone()).unwrap();
        let r2 = placed(&d, &second.id).await;
        assert_eq!(code(&r2), "new_session_thread", "{:?}", r2.timeline);
        assert_eq!(
            ran_with(&runs, 1).await,
            ["-p", "", "--input-format", "stream-json", "--output-format", "stream-json", "--conversation", first_id,]
        );
        ended(&d).await;

        // Archived AGY conversation: follow-up must start a fresh AGY session rather than resuming it.
        let agy_dir = project.parent().unwrap().join("agy-state");
        std::fs::create_dir_all(&agy_dir).unwrap();
        crate::hosts::agy::init_test_db(&agy_dir, &[(first_id, "Old chat", "[]", "", 0, 0, true)]);
        let third = from_bob("one more check after archive", Some(&first.id));
        crate::hosts::agy::with_data_dirs(std::slice::from_ref(&agy_dir), || {
            d.receive(bob.public(), third.clone()).unwrap()
        });
        let r3 = placed(&d, &third.id).await;
        assert_eq!(code(&r3), "new_session", "{:?}", r3.timeline);
        assert_eq!(r3.route_reason_args.get("because").map(String::as_str), Some("agy_archived"));
        assert!(!ran_with(&runs, 2).await.iter().any(|a| a == "--conversation"));
        ended(&d).await;
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    #[tokio::test]
    async fn start_slot_guard_releases_spawned_and_starting_when_task_is_aborted() {
        let (project, _runs, bin) = lab("exit 0");
        let (d, _) = daemon(&project, claude(&bin));
        let held = "starting:aborted-1".to_string();
        d.spawned.lock().unwrap().insert(held.clone(), 0);
        d.lock_inner().starting.insert(
            held.clone(),
            Started {
                key: held.clone(),
                name: String::new(),
                agent: "claude-code".into(),
                project: "api".into(),
                from: "bob".into(),
                message: "aborted-1".into(),
                at: util::now_ms(),
                conversation: None,
                cwd: Some(project.display().to_string()),
            },
        );
        let slot = StartSlot { daemon: d.clone(), held: held.clone(), starting_key: held.clone() };
        let handle = tokio::spawn(async move {
            let _slot = slot;
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        handle.abort();
        let _ = handle.await;
        assert!(!d.spawned.lock().unwrap().contains_key(&held), "slot must be released on task abort");
        assert!(!d.lock_inner().starting.contains_key(&held), "starting reservation must be released on task abort");
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// When a spawned Codex process exits without announcing a thread (`thread_started` fails), `run()` reaps the
    /// child, releases the start slot, and falls the message back to the inbox.
    #[tokio::test]
    async fn thread_started_failure_reaps_child_and_releases_start_slot() {
        let (project, _runs, bin) = lab("echo 'bad output' >&2\nexit 1");
        let (d, bob) = daemon(&project, codex(&bin));
        let msg = from_bob("will fail to announce", None);
        d.receive(bob.public(), msg.clone()).unwrap();
        let r = placed(&d, &msg.id).await;
        assert_eq!(r.status, "inbox");
        assert_eq!(code(&r), "new_session_failed");
        assert!(d.spawned.lock().unwrap().is_empty());
        assert!(d.lock_inner().starting.is_empty());
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    #[test]
    fn prepare_isolated_worktree_creates_git_worktree_and_skips_non_git_folders() {
        let dir = std::env::temp_dir().join(format!("rn-wt-test-{}", ulid::Ulid::generate()));
        let state = dir.join("state");
        let plain = dir.join("plain");
        let repo = dir.join("repo");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(&repo).unwrap();

        let empty = std::collections::HashSet::new();
        assert_eq!(
            prepare_isolated_worktree(&state, "plain", &plain.display().to_string(), "01ABCDEF1234", &empty),
            None
        );

        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-m", "init"]);

        let wt = prepare_isolated_worktree(
            &state,
            "demo",
            &repo.display().to_string(),
            "01ARZ3NDEKTSV4RRFFQ69G5FAV",
            &empty,
        )
        .expect("git repo should get an isolated worktree");
        let wt_path = std::path::Path::new(&wt);
        assert!(wt_path.is_dir() && wt_path.join("README.md").is_file());
        assert!(wt_path.starts_with(state.join("worktrees")));
        let branch = std::process::Command::new("git")
            .arg("-C")
            .arg(wt_path)
            .args(["branch", "--show-current"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&branch.stdout).trim().starts_with(&format!("{}/", crate::BRAND_SLUG)));

        // Retrying the same message reuses the existing isolated worktree instead of falling back to main checkout.
        let retried = prepare_isolated_worktree(
            &state,
            "demo",
            &repo.display().to_string(),
            "01ARZ3NDEKTSV4RRFFQ69G5FAV",
            &empty,
        )
        .expect("retry should reuse the existing worktree");
        assert_eq!(retried, wt);

        // An active (in_use) clean worktree must never be pruned.
        let in_use = std::collections::HashSet::from([crate::config::real(wt_path)]);
        prune_clean_worktrees(&state, Duration::ZERO, &in_use);
        assert!(wt_path.is_dir(), "in-use worktree must never be pruned");

        // A dirty worktree is preserved by pruning; a clean unused worktree with no commits ahead of base is pruned.
        std::fs::write(wt_path.join("uncommitted.txt"), "keep me\n").unwrap();
        prune_clean_worktrees(&state, Duration::ZERO, &empty);
        assert!(wt_path.is_dir(), "dirty worktree must never be pruned");

        std::fs::remove_file(wt_path.join("uncommitted.txt")).unwrap();
        prune_clean_worktrees(&state, Duration::ZERO, &empty);
        assert!(!wt_path.exists(), "clean unused worktree with no new commits should be pruned");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn prepare_board_worktree_fetches_origin_excludes_dir_reuses_and_cleans_on_archive() {
        let dir = std::env::temp_dir().join(format!("rn-board-wt-test-{}", ulid::Ulid::generate()));
        let remote = dir.join("remote.git");
        let seed = dir.join("seed");
        let repo = dir.join("repo");
        std::fs::create_dir_all(&dir).unwrap();

        let git = |at: &std::path::Path, args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(at)
                .args(args)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} in {} failed", at.display());
        };

        // 1. Set up a local bare origin with commit v1, clone into `repo`.
        std::fs::create_dir_all(&remote).unwrap();
        git(&remote, &["init", "--bare", "-b", "main"]);
        std::fs::create_dir_all(&seed).unwrap();
        git(&seed, &["init", "-b", "main"]);
        std::fs::write(seed.join("version.txt"), "v1\n").unwrap();
        git(&seed, &["add", "version.txt"]);
        git(&seed, &["commit", "-m", "v1"]);
        git(&seed, &["remote", "add", "origin", &remote.display().to_string()]);
        git(&seed, &["push", "-u", "origin", "main"]);

        let cloned = std::process::Command::new("git")
            .args(["clone", &remote.display().to_string(), &repo.display().to_string()])
            .status()
            .unwrap();
        assert!(cloned.success());

        // 2. Advance origin/main to v2 from `seed` WITHOUT pulling in `repo` (reproduces stale local origin/main).
        std::fs::write(seed.join("version.txt"), "v2\n").unwrap();
        git(&seed, &["add", "version.txt"]);
        git(&seed, &["commit", "-m", "v2"]);
        git(&seed, &["push", "origin", "main"]);
        assert_eq!(std::fs::read_to_string(repo.join("version.txt")).unwrap(), "v1\n");

        // 3. prepare_board_worktree must fetch origin, start from v2, and keep main checkout git status clean.
        let board_id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let (wt, branch) =
            prepare_board_worktree(&repo.display().to_string(), board_id).expect("board worktree should be created");
        let wt_path = std::path::Path::new(&wt);
        assert!(wt_path.is_dir());
        assert!(crate::config::real(wt_path).starts_with(crate::config::real(&repo.join(BOARD_WORKTREES_DIR))));
        assert!(branch.starts_with(&format!("{}/", crate::BRAND_SLUG)));
        assert_eq!(
            std::fs::read_to_string(wt_path.join("version.txt")).unwrap(),
            "v2\n",
            "board worktree must branch from freshly fetched origin/main"
        );
        assert!(is_isolated_worktree(&wt));
        assert!(!is_isolated_worktree(&repo.display().to_string()));

        // Main checkout must remain clean thanks to .git/info/exclude.
        let status =
            std::process::Command::new("git").arg("-C").arg(&repo).args(["status", "--porcelain"]).output().unwrap();
        assert!(
            status.stdout.is_empty(),
            "main repo status must stay clean: {}",
            String::from_utf8_lossy(&status.stdout)
        );

        // 4. Subsequent dispatches for the same board reuse the exact same worktree and branch.
        let (wt2, branch2) =
            prepare_board_worktree(&repo.display().to_string(), board_id).expect("reuse should succeed");
        assert_eq!(wt2, wt);
        assert_eq!(branch2, branch);

        // 5. Dirty worktree is preserved on archive; clean worktree is removed.
        let empty = std::collections::HashSet::new();
        std::fs::write(wt_path.join("draft.txt"), "wip\n").unwrap();
        assert!(!remove_clean_board_worktree(&wt, Some(&branch), &empty));
        assert!(wt_path.is_dir(), "dirty board worktree must be preserved");

        std::fs::remove_file(wt_path.join("draft.txt")).unwrap();
        assert!(remove_clean_board_worktree(&wt, Some(&branch), &empty));
        assert!(!wt_path.exists(), "clean board worktree should be removed on archive");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn board_session_uses_stage_summary_title_instead_of_mail_title() {
        let dir = std::env::temp_dir().join(format!("spawn-board-title-{}", Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut p = Project::at(dir.display().to_string());
        p.name = Some("api".into());
        let d = Arc::new(crate::daemon::test_daemon(Config { projects: vec![p], ..Default::default() }));

        let make_job = |msg: Message, resume: Option<Started>| Job {
            msgs: vec![msg],
            project: "api".into(),
            launch: Launch {
                agent: Agent::Agy,
                bin: PathBuf::from("/bin/agy"),
                cwd: dir.display().to_string(),
                dirs: Vec::new(),
                resume: resume.map(Box::new),
                conversation: None,
                assign: None,
                instead: None,
                offline_user: false,
                model: None,
                headless: false,
            },
            routed: None,
        };

        let sender = d.addr("terminal");
        let sender_placeholder = render::mail_title(&d.person);
        let board_msg = Message {
            summary: Some("stage-1 · cross-project workflow".into()),
            board_id: Some("01BOARD".into()),
            ..Message::plain(&sender, format!("{}/api", d.person), "draft plan")
        };

        let g = d.lock_inner();
        // 1. New board stage session uses its stage summary rather than the sender mail placeholder.
        let p_new = d.first_prompt(&g, &make_job(board_msg.clone(), None), None);
        assert_eq!(p_new.title.as_deref(), Some("stage-1 · cross-project workflow"));
        assert_ne!(p_new.title.as_deref(), Some(sender_placeholder.as_str()));

        // 2. Resumed board session keeps its existing title (`None`).
        let started = Started {
            key: "agy:01934f56-7890-7000-8000-000000000001".into(),
            name: "api-agy".into(),
            agent: "agy".into(),
            project: "api".into(),
            from: d.person.clone(),
            message: board_msg.id.clone(),
            at: 0,
            conversation: None,
            cwd: Some(dir.display().to_string()),
        };
        let p_resume = d.first_prompt(&g, &make_job(board_msg.clone(), Some(started)), None);
        assert_eq!(p_resume.title, None);

        // 3. Board message without usable summary falls back to the sender placeholder.
        let blank_board_msg = Message { summary: Some("   \n ".into()), ..board_msg.clone() };
        let p_blank = d.first_prompt(&g, &make_job(blank_board_msg, None), None);
        assert_eq!(p_blank.title.as_deref(), Some(sender_placeholder.as_str()));

        // 4. Non-board message with a summary still keeps the sender mail placeholder.
        let plain_msg = Message { board_id: None, ..board_msg };
        let p_plain = d.first_prompt(&g, &make_job(plain_msg, None), None);
        assert_eq!(p_plain.title.as_deref(), Some(sender_placeholder.as_str()));
        drop(g);

        let _ = std::fs::remove_dir_all(dir);
    }
}
