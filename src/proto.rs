//! The local API between the daemon and its clients (`reason network mcp`, the CLI, hooks): one JSON object per line
//! over `~/.peerly/network.sock`. Requests carry an `id` and get a [`Reply`] with the same id; a connection that
//! registered sessions also receives [`Event`]s for them.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Local relay sends support retry keys and an atomic expected-team check.
pub const RELAY_SEND_FEATURE: &str = "relay-send-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleCadence {
    Daily,
    Weekly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntervalUnit {
    Minutes,
    Hours,
    Days,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutomationTrigger {
    Schedule {
        cadence: ScheduleCadence,
        hour: u8,
        minute: u8,
        /// ISO weekdays, Monday = 1.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        weekdays: Vec<u8>,
    },
    Interval {
        every: u32,
        unit: IntervalUnit,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationInput {
    /// Absent on creation. An edit must name an existing rule.
    pub id: Option<String>,
    pub name: String,
    pub project: String,
    pub workflow_id: Option<String>,
    pub prompt: String,
    pub trigger: AutomationTrigger,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Automation {
    pub id: String,
    pub name: String,
    pub project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    pub prompt: String,
    pub trigger: AutomationTrigger,
    pub next_run_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_board_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// How quickly a session sees a message (ordered fastest first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    /// Injected into the conversation right away; wakes the session if it is idle.
    Push,
    /// Injected at the next tool call or when the turn ends; an idle session waits for its human.
    Turn,
    /// Seen only when the agent checks its inbox.
    Pull,
    /// Not on Reason Network: cannot receive.
    None,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Push => "push",
            Tier::Turn => "turn",
            Tier::Pull => "pull",
            Tier::None => "none",
        }
    }

    pub fn parse(s: &str) -> Tier {
        match s {
            "push" => Tier::Push,
            "turn" => Tier::Turn,
            "pull" => Tier::Pull,
            _ => Tier::None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionReg {
    /// Stable id for this agent session: `<agent>:<agent's session id>`, or `proc:<pid>` when the agent gives none.
    pub key: String,
    pub agent: String,
    pub cwd: String,
    #[serde(default)]
    pub agent_session_id: Option<String>,
    /// The agent's process, used to match Claude Code's own session registry.
    #[serde(default)]
    pub pid: Option<u32>,
    pub tier: Tier,
    #[serde(default)]
    pub name: Option<String>,
}

#[cfg(test)]
impl SessionReg {
    /// Session `key` (`<agent>:<id>`, the agent's own) in `cwd`, as tests write one: it sees messages when it checks
    /// (`Pull`), with no agent session id, process or name.
    pub fn at(key: impl Into<String>, cwd: impl Into<String>) -> Self {
        let key = key.into();
        let agent = key.split_once(':').map_or(key.as_str(), |(agent, _)| agent).to_string();
        Self { key, agent, cwd: cwd.into(), agent_session_id: None, pid: None, tier: Tier::Pull, name: None }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookCall {
    pub agent: String,
    /// `start`, `prompt`, `tool`, `stop`, `end`, or `doing` (only reports what the session is doing).
    pub event: String,
    pub session_id: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    /// False when this event can't show the agent anything (so mail stays for a later event).
    #[serde(default = "yes")]
    pub mail: bool,
    /// The agent's transcript, which says what the session is doing.
    #[serde(default)]
    pub transcript: Option<String>,
    /// What the session is doing, from agents that say so themselves (the opencode plugin).
    #[serde(default)]
    pub doing: Option<String>,
    /// The session's name, for sessions that pick one (`reason network listen --as`).
    #[serde(default)]
    pub name: Option<String>,
    /// Every folder the agent says the session is in (besides `cwd`): one turned off keeps it off.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirs: Vec<String>,
    /// Sent by the agent's own hooks. False when a command of ours registers a session the way a hook would (a Codex
    /// shell's, the person's terminal): that shows nothing of hooks that will run in it.
    #[serde(default = "yes")]
    pub from_host: bool,
    /// At a Codex prompt hook: the ids of the messages its prompt carries as Reason Network queued them
    /// (`render::bubble_ids`), whose note its model is to get now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bubbles: Vec<String>,
    /// At a Claude Code or Codex prompt hook: its person typed the prompt (`hook::typed`), so it is their own turn, where
    /// what Reason Network couldn't show them otherwise is passed on (`Daemon::session_reminders`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub typed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Register {
        session: SessionReg,
        /// The client's version, from 1.0.1 on. Older clients leave it out, and are refused a session in the words
        /// they know (`config::OFF_HERE`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
    },
    SetStatus {
        key: String,
        #[serde(default)]
        doing: Option<String>,
        #[serde(default)]
        name: Option<String>,
    },
    Who {
        #[serde(default)]
        me: Option<String>,
        #[serde(default)]
        filter: Option<String>,
        #[serde(default)]
        all: bool,
        /// This machine's sessions as a scan of them a few seconds old has them will do: `@` sends, which look the
        /// directory up for every prompt (`daemon::directory::RECENT_SCAN`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        recent: bool,
    },
    FindRecipient {
        key: String,
        question: String,
    },
    /// Antigravity sidecar registers itself to push messages into idle/running Desktop App sessions via `agentapi`.
    RegisterAgySidecar,
    /// Antigravity sidecar reports the result of creating a new Desktop App conversation for [`Event::AgyStart`].
    AgyStarted {
        req_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conversation_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// From an agent session: its key (or, for agents that reply through the CLI, its address or name).
    Send {
        from: String,
        to: String,
        body: String,
        /// Optional one-line plain-text summary for desktop notifications and the island.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        /// A relay job's retry key. Replays return the original messages for this team and sender session.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency_key: Option<String>,
        /// Refuse a queued relay job if this daemon has switched away from its claimed team.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_team: Option<String>,
        #[serde(default)]
        reply_to: Option<String>,
        #[serde(default = "yes")]
        wake: bool,
        /// Also tell the person themselves: in Peerly, else at their next turn in Claude Code or Codex. With it, `to`
        /// may be your own user.
        #[serde(default)]
        notify: bool,
        /// Files that go with the message (the client takes a copy of each from the sender's paths, and names it by its
        /// hash).
        #[serde(default)]
        files: Vec<Attachment>,
        /// Sent from the prompt box (`crate::at`): its person typed it, and the session's model never saw it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        typed: bool,
        /// Optional collaboration board this message belongs to (inherited from `reply_to` parent when omitted).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        board_id: Option<String>,
    },
    /// Resends a failed message sent from this machine. Only available over the local socket.
    MessageResend {
        message_id: String,
    },
    /// A session's unread messages. With `peek` nothing is marked read: the client acknowledges with `Delivered`
    /// after showing the messages, so nothing is lost if it goes away first.
    Inbox {
        key: String,
        #[serde(default)]
        wait_secs: u64,
        #[serde(default)]
        peek: bool,
        /// At most this many messages, before framing. None preserves older clients' unbounded inbox.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    /// A session's unread messages, counted.
    Unread {
        key: String,
    },
    /// Durable message history, independent of the unread mailbox and sending queue.
    Messages {
        #[serde(default)]
        filter: MessageFilter,
    },
    /// All locally recorded messages in a thread; accepts its root or any member's id.
    MessageThread {
        message_id: String,
    },
    /// Local projects and cached candidates; only an explicit refresh scans agent records.
    Projects {
        #[serde(default)]
        refresh_candidates: bool,
    },
    ProjectSave(ProjectEdit),
    Automations,
    AutomationSave {
        automation: AutomationInput,
    },
    AutomationDelete {
        id: String,
    },
    Workflows,
    WorkflowSave {
        workflow: crate::config::Workflow,
    },
    WorkflowDelete {
        id: String,
    },
    /// Local host agent integration statuses (for Peerly desktop window).
    HostAgents,
    /// Wires one local host agent (or all installed hosts when `agent` is None), optionally installing `agy` CLI.
    SetupAgents {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        #[serde(default)]
        install_cli: bool,
    },
    /// Toggles Codex's `[sandbox_workspace_write] network_access` in `~/.codex/config.toml` and optionally retries
    /// a blocked workflow stage on `retry_board_id`.
    CodexSandboxNetwork {
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_board_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_task_id: Option<String>,
    },
    /// The person's project GUI manages their cloud receiver configuration; never a public MCP tool.
    Grok {
        action: String,
        #[serde(default = "empty_object")]
        data: serde_json::Value,
    },
    /// A fresh, short-lived one-use local URL for the Peerly desktop window. Only available over the local socket.
    Gui,
    /// Reason-only state for the native desktop. Never exposed through MCP or the browser.
    Attention,
    AttentionViewed {
        updates: Vec<AttentionRevision>,
    },
    /// The island showed its person these reminders (`AttentionItem::reminders`): a card it popped up, or rows of its
    /// list in view. None of them pops up again, by the island or a banner. Only over the local socket; it leaves what
    /// was viewed as it is.
    AttentionReminded {
        keys: Vec<ReminderKey>,
    },
    /// Peerly's tray asks for the banners Peerly is to post (`Banner`), every couple of seconds while Peerly is open:
    /// its asking is Peerly being open (Peerly presence). It says whether the system lets Peerly show banners
    /// (`allowed`, unknown until Peerly says), and what came of those it took (`posted`). Only over the local socket.
    Banners {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allowed: Option<bool>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        posted: Vec<BannerPosted>,
    },
    /// Native updater status. Only available over the local socket.
    UpdateStatus {
        #[serde(default)]
        check: bool,
        #[serde(default)]
        after: Option<u64>,
    },
    FocusAsk {
        request_id: String,
    },
    /// Native human click on a local message link. Never exposed through the browser or the peer protocol.
    MessageOpen {
        message_id: String,
        #[serde(default)]
        project: Option<String>,
        /// Only the original human click may initiate a handoff. Later polls must not retry a failed start.
        #[serde(default)]
        start_if_unassigned: bool,
    },
    SessionWindow {
        message_id: String,
    },
    /// Human actions on an incoming, unassigned message whose current status is `inbox`.
    InboxAssign {
        message_id: String,
        session: String,
    },
    InboxReply {
        message_id: String,
        body: String,
    },
    InboxIgnore {
        message_id: String,
    },
    /// Has a session take it, in the background, though its project starts none of itself: the one started for its
    /// exchange, resumed, else a new one of that project.
    InboxStart {
        message_id: String,
        /// The project its person picked for it (`AttentionAction::Inbox::projects`), for one whose project isn't
        /// chosen yet: checked as it is picked and again as its session starts. An island from before says none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
    /// Asks this machine's person with a pop-up, for the session `key`, and waits (up to 10 minutes) for the answer.
    Ask {
        key: String,
        question: String,
        /// A teammate's message the question is about: shown with it, and sent the answer, signed.
        #[serde(default)]
        about: Option<String>,
    },
    /// The client gave up on this session's `Inbox` or `Ask` wait (the agent cancelled it): end it, and push what it
    /// was waiting for the usual way.
    StopWaiting {
        key: String,
    },
    /// The client handed these messages to its agent (`via`: `push` into its conversation, `pull` as `check_inbox`'s
    /// result, `hook` printed by a hook, `listen` printed by `reason-network listen`). Whether its model saw them is for
    /// the agent's own records to show.
    Delivered {
        key: String,
        ids: Vec<String>,
        #[serde(default)]
        via: Option<String>,
    },
    /// The client couldn't push these messages into its agent's conversation (it knows no inbox for it): they stay
    /// unread.
    PushFailed {
        key: String,
        ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// An agent hook fired (`reason network hook`): keeps hook-only sessions alive and returns mail to inject.
    Hook(HookCall),
    /// For agents whose MCP calls carry no session id (Cursor, opencode): the hook-known session of this agent
    /// that is most likely making the call.
    Attach {
        agent: String,
        cwd: String,
    },
    CreateTeam {
        name: String,
        person: String,
        /// The name as typed (`陈汉斌`), where `person` is what was made of it (`chen-han-bin`), or a nickname given
        /// (`--nickname`): kept as their nickname, to show beside `person` and find them by (`util::person_name`).
        /// Without it, `person` is as typed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        written: Option<String>,
        #[serde(default)]
        relay: Option<String>,
        /// A Reason sign-in proof for this machine: then the name is the proof's.
        #[serde(default)]
        proof: Option<String>,
    },
    Join {
        ticket: String,
        person: String,
        /// Bound enrollment must verify a full ticket's team before changing this logical node.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_team: Option<String>,
        /// The name as typed (`陈汉斌`), where `person` is what was made of it (`chen-han-bin`), or a nickname given
        /// (`--nickname`): kept as their nickname, to show beside `person` and find them by (`util::person_name`).
        /// Without it, `person` is as typed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        written: Option<String>,
        #[serde(default)]
        proof: Option<String>,
    },
    /// Attach or refresh this machine's Reason sign-in proof.
    Proof {
        jws: String,
    },
    Invite {
        #[serde(default)]
        me: bool,
        #[serde(default = "day")]
        hours: u64,
    },
    Team,
    /// The team link, which anyone can use to join; `new` replaces it.
    Link {
        #[serde(default)]
        new: bool,
    },
    /// Remove a person (all their machines) or one machine from the team.
    Remove {
        who: String,
    },
    Leave {
        /// Leave even if no teammate is online to hear it (they'll need to `reason network remove` this machine).
        #[serde(default)]
        force: bool,
    },
    SetRelay {
        #[serde(default)]
        url: Option<String>,
    },
    Held,
    /// Approve (`release`) or drop held messages; no ids means all of them.
    Settle {
        #[serde(default)]
        ids: Vec<String>,
        release: bool,
    },
    /// Registers the project folder `path` is in (`project add`), or names or describes one registered already. With
    /// `confirm` (asked from an agent's shell) a new one waits for the person to approve it in a pop-up; `agent` says
    /// whose shell asked.
    AddProject {
        path: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        confirm: bool,
        #[serde(default)]
        agent: Option<String>,
    },
    /// Triggers a Peerly update on this machine via the daemon's updater, following the global `execution_mode`
    /// (`auto` runs directly; `review` asks the owner first when triggered by a teammate's message `about`).
    UpdatePeerly {
        key: String,
        #[serde(default)]
        about: Option<String>,
    },
    /// Takes a project off the network, by its name or folder (`project remove`).
    RemoveProject {
        project: String,
    },
    /// This machine's person's nickname (`reason-network name`, the message window): with `name`, set to it first
    /// (empty: none), where it can be one (`config::checked_person_name`). Answers `NameInfo`. Older engines answer
    /// `bad request: unknown variant`.
    DisplayName {
        #[serde(default)]
        name: Option<String>,
    },
    /// Desktop UI language (`"zh"`, `"en"`, or `""`/`"auto"` to follow system locale). Omit `language` to read.
    Language {
        #[serde(default)]
        language: Option<String>,
    },
    /// Global execution permission mode (`"auto"` or `"review"`). Omit `mode` to read.
    ExecutionMode {
        #[serde(default)]
        mode: Option<String>,
    },
    Shutdown,
    /// How the messages a session sent get on (their records, the latest first, `reports` filled in), or one of them:
    /// `from` as `Send` takes it.
    Sent {
        from: String,
        #[serde(default)]
        message_id: Option<String>,
    },
    /// Which engine the daemon is, and its version (`EngineInfo`). Engines before 1.0.5, and the official ones, don't
    /// know it: they answer `bad request: unknown variant`.
    Version,
    /// The project whose history the session `key` may search (`HistoryScope`): the one a reception was started for,
    /// else the one it works in. Engines from before the desk answer `bad request: unknown variant`.
    HistoryScope {
        key: String,
    },
    /// Collaboration board operations from an agent session or desktop window (`create`, `read`, `post`, `archive`).
    Board {
        key: String,
        #[serde(flatten)]
        action: BoardRequestAction,
    },
    /// List collaboration boards in the current team (for Peerly desktop window).
    Boards {
        #[serde(default)]
        include_archived: bool,
    },
    /// Full view of one collaboration board (for Peerly desktop window).
    BoardDetail {
        board_id: String,
    },
    /// Start a new collaboration board from a shared workflow template (for Peerly desktop window).
    BoardStart {
        project: String,
        #[serde(default)]
        workflow_id: Option<String>,
        title: String,
        #[serde(default)]
        goal: String,
        #[serde(default)]
        files: Vec<Attachment>,
        /// Optional stage overrides (agent, model, confirm_before_next, instructions) for this run.
        #[serde(default)]
        stages: Option<Vec<crate::config::WorkflowStage>>,
    },
    /// Advance a workflow board to its next stage (`"next"`, default) or bounce back to the previous stage (`"bounce"`).
    BoardAdvance {
        board_id: String,
        #[serde(default)]
        action: String,
    },
    /// Add an owner note from the desktop without changing tasks or answering a decision.
    BoardComment {
        board_id: String,
        body: String,
    },
    /// Submit an owner decision from the desktop board decision card and wake the board's Lead Agent.
    BoardDecide {
        board_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision_seq: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ref_seq: Option<i64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        answers: Vec<BoardDecisionAnswer>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        option_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        option_label: Option<String>,
        #[serde(default)]
        custom_input: String,
    },
    /// Refresh Codex's local managed daemon credentials and re-wake a board's Lead Agent after an auth error.
    BoardRecoverAuth {
        board_id: String,
    },
}

/// What [`Request::HistoryScope`] answers: a registered project (by its name and folder), and the conversation the
/// session is the reception of, if it is one. No project: the session works in none, and may search none.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryScope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ScopedProject>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reception: Option<String>,
    /// The agents' own ids of the project's receptions (`codex` threads, Claude Code sessions): their records tell what
    /// was said to teammates, not the project's work.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub receptions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScopedProject {
    pub name: String,
    pub path: String,
}

fn day() -> u64 {
    24
}

fn yes() -> bool {
    true
}

/// `*`, `person/*` or `repo:<name>`, on any machine (`…@machine`): for a person at a terminal, never an agent.
pub fn is_group(to: &str) -> bool {
    let to = to.rsplit_once('@').map_or(to, |(s, _)| s);
    to == "*" || to.starts_with("repo:") || to.ends_with("/*")
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Frame<T> {
    pub id: u64,
    #[serde(flatten)]
    pub body: T,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Reply {
    pub id: u64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// For a failure the Reason CLI handles: `name_taken` or `same_account_needs_owner` (see [`error_code`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

impl Reply {
    pub fn ok(id: u64, result: Value) -> Self {
        Reply { id, ok: true, result: Some(result), error: None, code: None }
    }

    pub fn err(id: u64, e: anyhow::Error) -> Self {
        let error = format!("{e:#}");
        Reply { id, ok: false, result: None, code: error_code(&error).map(String::from), error: Some(error) }
    }
}

/// The failures a client acts on, by what the message says (as every build says it, a joiner hears an inviting machine's
/// own words): `same_account_needs_owner` when one of the person's own computers should let this one in, `name_taken`
/// when the name is someone else's in the team.
pub fn error_code(error: &str) -> Option<&'static str> {
    if error.contains(crate::network::team::SAME_ACCOUNT) {
        Some(crate::network::team::SAME_ACCOUNT)
    } else if error.contains("is already in this team") {
        Some("name_taken")
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// Inject `text` into the conversation of session `key`, then acknowledge with [`Request::Delivered`].
    Deliver { key: String, ids: Vec<String>, text: String },
    /// Push `text` into an Antigravity desktop conversation via the official `agentapi` sidecar channel, then
    /// acknowledge with [`Request::Delivered`] or report failure with [`Request::PushFailed`].
    AgyDeliver { key: String, conversation_id: String, ids: Vec<String>, title: String, text: String },
    /// Create and start a new Antigravity desktop conversation via the sidecar, then reply with
    /// [`Request::AgyStarted`].
    AgyStart { req_id: String, cwd: String, title: String, model: Option<String>, prompt: String },
}

/// A person's answer in an `ask_user` pop-up about a teammate's request, signed by the machine they gave it on: it
/// names the request, so it can't be passed off as the answer to another.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Approval {
    /// The request (a message id) and the session that sent it.
    pub about: String,
    pub asker: String,
    pub approver: String,
    pub approved: bool,
    /// What the person saw: the agent's question and the request.
    pub question: String,
    pub request: String,
    pub note: String,
    pub at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    /// The agent session it came from (`person/session`).
    pub from: String,
    pub from_agent: Option<String>,
    pub from_repo: Option<String>,
    /// The project of the session it came from, on its machine. Engines from before projects leave it out, and ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_project: Option<String>,
    /// The resolved recipient address.
    pub to: String,
    /// The address as the sender typed it, when it was a group (`*`, `repo:api`, `alex/*`).
    pub via: Option<String>,
    pub reply_to: Option<String>,
    pub body: String,
    /// Optional one-line plain-text summary of the message's point for people (island, banners, Feishu).
    /// Older engines drop or omit this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub wake: bool,
    /// Notify the person through ready Feishu, falling back to Peerly (only a notification when sent to your own user).
    #[serde(default)]
    pub notify: bool,
    pub sent_at: i64,
    /// A person's signed answer to the request this replies to (`ask_user` with `about`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<Box<crate::network::team::Signed<Approval>>>,
    /// Files that came with it. An engine from before files drops this field, so a sender only puts it on
    /// a message for a machine whose presence says it takes files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<Attachment>,
    /// Sent by a session its machine started for a message (`daemon::spawn`), which nobody watches: a reply to it may
    /// resume it, but it starts no session of its own on the machine it goes to. An engine from before this ignores it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_started: bool,
    /// What it is in a conversation with a machine's front desk (`<person>/-lead`, `daemon::desk`). Engines from before
    /// the desk drop it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desk: Option<DeskTag>,
    /// Optional collaboration board this message belongs to. Engines from before boards ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_id: Option<String>,
}

#[cfg(test)]
impl Message {
    /// `body` from `from` to `to`, as tests write one: a fresh id, sent at 0, waking, and nothing else on it (no
    /// sender's agent, repository or project, group, reply, popup, approval, files or desk tag).
    pub fn plain(from: impl Into<String>, to: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            id: ulid::Ulid::generate().to_string(),
            from: from.into(),
            from_agent: None,
            from_repo: None,
            from_project: None,
            to: to.into(),
            via: None,
            reply_to: None,
            body: body.into(),
            summary: None,
            wake: true,
            notify: false,
            sent_at: 0,
            approval: None,
            files: Vec::new(),
            from_started: false,
            desk: None,
            board_id: None,
        }
    }
}

/// A message's place in a conversation with a machine's front desk. Only what its sender's machine says: the receiving
/// machine routes by the reply ids it checks itself, never by this.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DeskTag {
    /// On a new request to a machine's desk: how many sessions nobody watches it came through (0: one a person opened).
    /// The receiving machine starts no session for one past its limit.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub depth: u8,
    /// On what a desk sends back (its questions, a reception session's answers): the conversation there, for its
    /// sender to show and group by. Never taken from a peer to join one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<String>,
    /// `clarify`, `declined`, `expired` or `answer`: for its sender to show. Never routed by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// The kinds a [`DeskTag`] may say.
pub const DESK_KINDS: &[&str] = &["clarify", "declined", "expired", "answer"];

fn is_zero(n: &u8) -> bool {
    *n == 0
}

/// A file that goes with a message: its text, carried in the message itself, or the size and hash of its bytes, which
/// the recipient's machine fetches apart from it (`files`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    /// The text of one carried in the message: on the wire, in the outbox and while held. Empty once it is saved in the
    /// recipient's inbox folder, and for one named by its hash.
    #[serde(default)]
    pub content: String,
    /// How many bytes it is, and their BLAKE3 hash: the name they are kept by in the blobs folder until it is saved.
    /// Older engines leave them out, and read around them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// Where it is saved on this computer: only in what the daemon tells its own clients, never taken from a peer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl Attachment {
    /// How many bytes it is.
    pub fn bytes(&self) -> usize {
        self.size.map_or(self.content.len(), |s| usize::try_from(s).unwrap_or(usize::MAX))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Incoming,
    Outgoing,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Incoming => "incoming",
            Self::Outgoing => "outgoing",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MessageFilter {
    pub direction: Option<Direction>,
    /// Matches either sender or intended recipient, exactly.
    pub person: Option<String>,
    pub project: Option<String>,
    pub status: Option<String>,
    /// Inclusive bounds on sent_at, in milliseconds since epoch.
    pub since: Option<i64>,
    pub until: Option<i64>,
    /// Defaults to 100, capped at 500. Newest first, with id breaking ties.
    pub limit: Option<u32>,
    #[serde(default)]
    pub offset: u32,
    /// Only what waits in the person's inbox: messages to a project here that no session took yet.
    #[serde(default)]
    pub inbox: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MessageParty {
    pub team: Option<String>,
    pub person: String,
    pub machine: Option<String>,
    pub project: Option<String>,
    /// Session name, not the host's private session id.
    pub session: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedAttachment {
    pub name: String,
    pub bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageStatus {
    pub status: String,
    pub at: i64,
    pub evidence: String,
    /// `evidence` as a stable code and what fills it in, for the GUI to word for people; none on entries from before
    /// codes.
    #[serde(default)]
    pub evidence_kind: Option<String>,
    #[serde(default)]
    pub evidence_args: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageRecord {
    pub message: Message,
    pub direction: Direction,
    pub sender: MessageParty,
    pub requested_recipient: String,
    pub recipient: MessageParty,
    /// Resolved local address; unknown on outgoing remote messages until a peer supplies routing evidence.
    pub delivered_session: Option<String>,
    pub selection: Option<String>,
    pub selection_reason: Option<String>,
    /// `selection_reason` as a stable code and what fills it in, for the GUI to word for people; none on records from
    /// before codes.
    #[serde(default)]
    pub route_reason_code: Option<String>,
    #[serde(default)]
    pub route_reason_args: BTreeMap<String, String>,
    pub delivery_method: Option<String>,
    pub status: String,
    /// Where it is, as its sender sees it (`progress::stage`): delivered (unread), read, replied, or off that way.
    #[serde(default)]
    pub stage: String,
    /// While delivered and not read yet: what to expect (`progress::EXPECT`), as the receiving machine said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<String>,
    /// The session it went to has no tool to answer with (no shell, and no Reason Network tools of its own), as the
    /// receiving machine said: it may not answer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_reply: bool,
    /// Sent from here and waiting in its person's inbox there: why, as that machine said (`progress::WHY`), which this
    /// one words (`progress::because`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_why: Option<String>,
    /// Sent from here: whether where it went says how it gets on (this machine, or one whose engine reports it); an
    /// older engine there leaves it delivered, as far as this machine knows. Filled in by the daemon (`mark_reports`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reports: Option<bool>,
    pub read_at: Option<i64>,
    pub root_id: String,
    /// Permanent manifest, even after the existing attachment-payload cleanup.
    pub attachments: Vec<RecordedAttachment>,
    pub timeline: Vec<MessageStatus>,
    /// Optional collaboration board this message belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Attention {
    pub items: Vec<AttentionItem>,
    /// Active desktop UI language, for the tray and island to stay in sync with the daemon. Older daemons omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<crate::i18n::Lang>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AttentionRevision {
    pub message_id: String,
    pub revision: i64,
}

/// One reason the desktop reminds its person of a message, by which they are reminded of it once: by the island
/// (`Request::AttentionReminded`), a Peerly banner (`Request::Banners`) or a session reminder.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ReminderKey {
    pub message_id: String,
    /// `explicit_notify` (its sender asked it to pop up), `inbox` (no session has it), `held` (for its person's
    /// approval), `held_by_host` (Claude Code holds it for theirs), or `failed` (sent from here, it won't arrive).
    pub reason: String,
}

/// A banner Peerly posts under its own name, for what its person is to be told while the island can't show it
/// (`Request::Banners`): the system's notification, never one of ours.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Banner {
    pub id: String,
    pub title: String,
    pub body: String,
    pub click: BannerClick,
}

/// Where a click on a banner takes its person.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BannerClick {
    /// The card of this message, as a click on the collapsed island takes it (`card::go`): its one place to go, else
    /// the card in the island; without a card, the island's list.
    Message { message_id: String },
    /// The island's list.
    List,
}

/// What came of a banner Peerly's tray took: whether Peerly showed it (the system took it, and lets Peerly show
/// banners).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BannerPosted {
    pub id: String,
    pub shown: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AttentionItem {
    pub id: String,
    pub revision: i64,
    /// The card's unviewed content as captured by this snapshot; its display revision is never an acknowledgement.
    #[serde(default)]
    pub updates: Vec<AttentionRevision>,
    /// For a host conversation, its original title rather than its Reason routing address.
    pub title: String,
    /// The historical sender's person name; for a question, the sender of its associated message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    /// One-line human-readable summary shown on notification cards and list rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Recipient project name when known, shown beside the sender on notification cards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub body: String,
    pub status: String,
    /// Since when the card is as it is (ms): what it waits for, or its failure, began; else its message was sent.
    /// Cards are ordered by it.
    pub at: i64,
    /// When its message was sent (ms): the time the card shows. 0 from an older daemon, whose `at` it shows instead.
    #[serde(default)]
    pub sent_at: i64,
    /// The Reason routing address shown as secondary information, separate from the host title and ID.
    pub session: Option<String>,
    /// For a message sent from here that won't arrive, on a card its session names: who it was for, which the card
    /// says in place of that session.
    #[serde(default)]
    pub recipient: Option<String>,
    pub pending: bool,
    pub interrupt: bool,
    /// What it pops up for (`interrupt`): its person's reminders not yet shown, within 15 minutes of each happening,
    /// all its messages' on a card of several. Empty when it doesn't pop up. Once the card pops up, or is a row of the
    /// list in view, these go back in `Request::AttentionReminded`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reminders: Vec<ReminderKey>,
    pub action: AttentionAction,
    /// When Claude Code drops a message it holds unless its person approves it (ms).
    #[serde(default)]
    pub deadline: Option<i64>,
    /// What the card says where it has no session to name: what happens next, or where it came from.
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AttentionAction {
    /// The local sending queue and unconfirmed send failures, shown as one entry with a secondary message list.
    Outbox {
        items: Vec<AttentionItem>,
    },
    Ask {
        request_id: String,
    },
    /// The session the message reached, to open. One that can't be opened now says why (`blocked`): a Codex session
    /// started here whose turn runs here, which Codex's app can't have till it is over.
    Session {
        message_id: String,
        agent: String,
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blocked: Option<String>,
    },
    /// A message held for its person's approval: the card lets it in or drops it (`Request::Settle`).
    Held {
        message_id: String,
    },
    /// A message waiting in the inbox, no session having it: the card has one take it, in `agent` (`codex` or
    /// `claude`; `Request::InboxStart`), the session started for its exchange resumed (`resume`) or a new one of its
    /// project, or ignores it (`Request::InboxIgnore`). One whose project isn't chosen yet has none to start in
    /// (`agent` empty): the projects it may go to, to pick one of (`projects`). One that can't be started now says why
    /// (`blocked`); ignoring it can be done all the same.
    Inbox {
        message_id: String,
        agent: String,
        #[serde(default)]
        resume: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        projects: Vec<ProjectPick>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blocked: Option<String>,
    },
    /// Nothing to open: the card only tells.
    Info,
    /// There should be a session to open, but it can't be verified. One its person archived in Claude's desktop app
    /// (`archived`) can't be opened at all: its card counts as viewed once its details were opened, and goes once they
    /// close.
    Unavailable {
        reason: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        archived: bool,
    },
}

/// A project a message waiting in the inbox may be started in, as its card offers it to be picked: its name only, and
/// the agent its session would be started in there (`codex` or `claude`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectPick {
    pub name: String,
    pub agent: String,
}

/// The current result of a human opening a message: exact host, project choices, or a handoff in progress.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageOpening {
    Window { window: SessionWindow },
    Projects { projects: Vec<ProjectPick> },
    Starting,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionWindow {
    pub pid: u32,
    pub tty: Option<String>,
    pub agent: String,
    pub session_id: String,
    pub host_session_id: Option<String>,
    /// A session started here for a message, with no window of its own: its agent's desktop app opens it once its turn
    /// here is over. Codex's by its thread; Claude's takes it in first, when it runs nowhere (`pid` 0).
    #[serde(default)]
    pub started: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Registered {
    pub name: String,
    pub address: String,
    pub unread: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Directory {
    pub team: Option<String>,
    pub person: String,
    pub machine: String,
    pub machines: Vec<MachineInfo>,
    pub sessions: Vec<SessionInfo>,
    /// `Join the Reason Network: <team link>`, for agents to pass on.
    #[serde(default)]
    pub invite_line: Option<String>,
}

impl Directory {
    /// Every account it has: its machines' people and its rows'.
    pub fn accounts(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .machines
            .iter()
            .map(|m| m.person.clone())
            .chain(self.sessions.iter().map(|s| s.person.clone()))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// `written` as `person`'s nickname here (`util::person_name`), never one naming another account it has
    /// (`util::names_another`): `@` takes that as theirs, whether they have anything to pick or not, and whenever they
    /// joined (a nickname set before them included).
    pub fn nickname(&self, person: &str, written: Option<&str>) -> Option<String> {
        let accounts = self.accounts();
        written
            .and_then(|w| crate::util::person_name(w, person))
            .filter(|n| crate::util::names_another(n, person, &accounts).is_none())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineInfo {
    pub person: String,
    pub machine: String,
    pub endpoint: String,
    pub is_me: bool,
    pub online: bool,
    /// `direct` or `relay` while connected.
    pub link: Option<String>,
    pub rtt_ms: Option<u64>,
    pub last_seen: Option<i64>,
    /// The person is verified (it's per person, the same on each of their machines): a machine of theirs carries a
    /// Reason sign-in proof for their name, good now.
    #[serde(default)]
    pub verified: bool,
    /// This machine carries such a proof itself.
    #[serde(default)]
    pub has_proof: bool,
    /// The machine takes messages to it as a whole (`person`, `person@machine`), and its front desk picks the project:
    /// its latest presence says so (`daemon::desk::FEATURE`; an offline machine's as last heard). This one's: its
    /// `[lead]` is on. Engines before the desk leave it out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub desk: bool,
    /// The name the machine goes by, where its person gave it one (`陈汉斌的个人电脑`): shown in place of their name
    /// (and its machine's), never sent to. Kept for when machines say one; none do yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum FindRecipientResult {
    Matched { address: String },
    Ambiguous { clarification: String },
    NoMatch,
}

/// What a daemon answers to `display_name`: the name its person goes by, and their nickname, where set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NameInfo {
    pub person: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// What a daemon answers to `language`: the explicit override (if any) and the resolved effective desktop language.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured: Option<crate::i18n::Lang>,
    pub effective: crate::i18n::Lang,
}

/// What a daemon answers to `execution_mode`: the global default execution mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionModeInfo {
    pub mode: crate::config::ExecutionMode,
}

/// What a daemon answers to `version`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineInfo {
    /// Whose engine: this one's is `takeover::ENGINE`.
    pub engine: String,
    pub version: String,
    pub pid: u32,
    /// The version it restarts on once nothing is under way here: an update it installed over its binary. A client or
    /// daemon of that version (or an older one) talks to it rather than taking its place meanwhile. Older engines
    /// leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restarting_onto: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamInfo {
    /// The team's id, 32 hex digits (the Reason CLI and connector route by it).
    #[serde(default, rename = "team_id")]
    pub id: String,
    pub name: String,
    /// `name` again, under the name `team --json` gives it.
    #[serde(default)]
    pub team_name: String,
    pub relay: Option<String>,
    /// Whether this machine is on its relay right now (`None` while the network isn't up).
    #[serde(default)]
    pub relay_connected: Option<bool>,
    pub person: String,
    pub machine: String,
    pub machines: Vec<MachineInfo>,
    /// What this engine takes beyond what every version does (`files`), for local clients that pass such things on
    /// for others. Older engines leave it out.
    #[serde(default)]
    pub features: Vec<String>,
    /// Per-day totals of messages sent and received on this machine, returned to local clients on the socket: sent
    /// once the receiving machine took them, received once in a mailbox here (a held one once approved). For the days
    /// (UTC) from six before today to tomorrow that had any. Older engines leave it out.
    #[serde(default)]
    pub messages: Vec<DayCount>,
    /// The UDP port the network is on (`None` while it isn't up). Older engines leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub udp: Option<UdpPort>,
}

/// The UDP port direct paths come in on, and the one `port` in the config asked for, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UdpPort {
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed: Option<u16>,
    /// `fixed` couldn't be bound, so `port` is a random one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fell_back: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DayCount {
    /// `YYYY-MM-DD`, UTC.
    pub day: String,
    pub sent: u64,
    pub received: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkInfo {
    pub team: String,
    /// An HTTPS invitation: a short encrypted link on a team's own relay when available, otherwise the full ticket
    /// in a join page's fragment. The fragment never reaches the server.
    pub url: String,
    pub ticket: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InviteInfo {
    /// An HTTPS invitation on the team's relay. A short encrypted link is preferred; the full HTTPS form is the
    /// fallback. Older clients could return four-word codes, which are still accepted as input.
    pub code: String,
    /// The same invite as a long `rn1-…` string, for when the inviting machine will be offline.
    pub ticket: String,
    pub hours: u64,
}

/// A human edit in the local window. Broad registrations require explicit confirmation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectEdit {
    pub path: String,
    /// All associated folders. Omitted by older clients to keep the project's existing folders.
    #[serde(default)]
    pub folders: Option<Vec<String>>,
    /// A registration form creates a new project; it must never update a project found at the same folder.
    #[serde(default)]
    pub create_only: bool,
    pub name: Option<String>,
    pub description: Option<String>,
    pub senders: Option<Vec<String>>,
    pub wake: bool,
    /// Whether a model picks which of its sessions gets a message; as it is without it (on for a new project).
    #[serde(default)]
    pub pick: Option<bool>,
    /// Whether a message no open session takes gets a session started for it (`[new_session] off`). Without it, as the
    /// project is (on for a new one).
    #[serde(default)]
    pub new_session: Option<bool>,
    /// Which agent starts that session: `auto`, `codex` or `claude` (`[new_session] agents`). Without it, as the
    /// project is (`auto` for a new one).
    #[serde(default)]
    pub new_session_agent: Option<String>,
    /// Whether the sessions this machine starts for a teammate's question to it as a whole (receptions) answer about
    /// this project by themselves (out of `[lead] answer_off`). Without it, as the project is (on for a new one).
    #[serde(default)]
    pub auto_answer: Option<bool>,
    /// Per-project execution mode override: `"inherit"` (follow global), `"auto"`, or `"review"`. Without it, as the
    /// project is (`inherit` for a new one).
    #[serde(default)]
    pub execution_mode: Option<String>,
    /// Legacy input. Project saves must omit this field.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "legacy_workflows")]
    pub workflows: Option<Vec<crate::config::ProjectWorkflow>>,
    #[serde(default)]
    pub allow_home: bool,
    /// The project's `revision` as the page loaded it, for a form of a registered project: a save is refused when the
    /// project changed elsewhere since (the command line, another page). Without it, nothing is checked.
    #[serde(default)]
    pub revision: Option<String>,
}

// Even a legacy client sending null has explicitly supplied the retired field.
fn legacy_workflows<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<crate::config::ProjectWorkflow>>, D::Error> {
    serde::de::IgnoredAny::deserialize(deserializer)?;
    Ok(Some(Vec::new()))
}

/// How long the daemon holds an `Inbox` or `Ask` call open for a message or the person's answer, at most (seconds).
pub const MAX_WAIT: u64 = 600;

fn empty_object() -> serde_json::Value {
    serde_json::json!({})
}

/// How long `AddProject` with `confirm` waits for the person to approve a new project in its pop-up, at most (seconds).
pub const CONFIRM_SECS: u64 = 300;

/// What `AddProject` did to the project: `added`, `updated` (its name or description) or `unchanged`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSaved {
    pub project: crate::config::Project,
    pub state: String,
    /// Whether this project starts a session when none fits, and which agent (`auto`, `codex`, `claude`). The message
    /// window fills them in; other callers leave them out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_session: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_session_agent: Option<String>,
    /// Whether its receptions answer about it by themselves (`ProjectEdit::auto_answer`). The message window fills it
    /// in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_answer: Option<bool>,
    /// What the person should know of it, shown beside what was done: another machine of theirs has a project of the
    /// same name, and how teammates now tell the two apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The saved project's revision, for the message window's next save (`ProjectEdit::revision`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

/// Integration status of one local coding agent host on this machine (for Peerly's "本机 Agent" panel).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostAgentStatus {
    pub id: String,
    pub name: String,
    /// Primary spawn-capable hosts (`codex`, `claude`, `agy`): always listed in the UI.
    pub primary: bool,
    pub installed: bool,
    pub wired: bool,
    /// Whether the CLI required to spawn new sessions is available (`true` for non-spawn hosts).
    pub cli_installed: bool,
    /// Whether Peerly can spawn a new session in this host (`primary && wired && cli_installed`).
    pub can_spawn: bool,
    /// Whether Peerly offers one-click CLI installation for this host (`agy` when missing CLI).
    pub can_install_cli: bool,
    /// Problems keeping a wired host from working cleanly (e.g., disabled MCP, untrusted Codex hook).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<String>,
    /// Whether the UI should highlight this host as needing attention.
    pub needs_attention: bool,
}

/// One selectable model exposed by a local host CLI (e.g., `agy models`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostModelOption {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSkillOption {
    pub name: String,
    pub description: String,
    pub path: String,
    pub sources: Vec<String>,
}

/// Snapshot of local host agents and optional summary of a just-completed setup run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostAgentsReport {
    pub agents: Vec<HostAgentStatus>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, Vec<HostModelOption>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<LocalSkillOption>,
    #[serde(default)]
    pub codex_sandbox_network: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wired_now: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cli_installed_now: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub path_updated: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_restart: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_login: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HookReply {
    pub address: Option<String>,
    /// Messages to put in the agent's context, framed.
    pub text: Option<String>,
    /// Their ids, to acknowledge with `Delivered` once shown.
    #[serde(default)]
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub address: String,
    pub name: String,
    pub person: String,
    pub machine: String,
    pub agent: String,
    pub cwd: String,
    pub repo: Option<String>,
    pub branch: Option<String>,
    /// `busy`, `idle`, `live` (running, activity unknown) or `offline`.
    pub status: String,
    /// When `status` last changed (for `offline`: last seen), ms since epoch.
    pub since: Option<i64>,
    pub doing: Option<String>,
    pub tier: Tier,
    pub unread: u32,
    pub is_me: bool,
    /// On a project's row (what a machine shows teammates in place of its sessions): how many of its sessions are
    /// online. Engines from before projects leave it out, and read the row as a session's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<u32>,
    /// On a session's row on its own machine: the project it is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// On a project's row: its sessions online, from a machine that says which (`None`: one that doesn't, as engines
    /// before it). What `at` offers to send to one of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members: Option<Vec<ProjectSession>>,
    /// On a project's row: its person's nickname (`春林`, which others may go by too), from a machine that says (engines
    /// before it don't, and ignore it), as plain text (`util::person_name`). Engines from before free nicknames keep it
    /// only where it reads as `person`. For showing beside `person` and finding them by it; never who they are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person_name: Option<String>,
}

/// A session in a project, as much of it as picking it to send to takes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectSession {
    pub name: String,
    pub agent: String,
    /// `busy`, `idle` or `live`.
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendResult {
    pub ids: Vec<String>,
    pub recipients: Vec<Recipient>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recipient {
    pub address: String,
    /// The receiving machine's recorded route, not the project or address requested. Older engines omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_session: Option<String>,
    /// `pushed`, `queued` or `inbox`.
    pub state: String,
    pub note: String,
    /// Taken: what to expect of it (`progress::EXPECT`), when the receiving machine says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<String>,
    /// Taken by a session with no tool to answer with: it may not answer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_reply: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Inbox {
    pub messages: Vec<Message>,
    /// The messages framed for an agent's context.
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Unread {
    pub count: u32,
    pub from: Vec<String>,
}

/// Lifecycle state of a collaboration board.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardState {
    Active,
    Archived,
}

impl BoardState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Archived => "archived",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "active" => Some(Self::Active),
            "archived" => Some(Self::Archived),
            _ => None,
        }
    }
}

/// Execution state of a task on a collaboration board.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardTaskState {
    Queued,
    Active,
    Review,
    Blocked,
    Done,
}

impl BoardTaskState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Active => "active",
            Self::Review => "review",
            Self::Blocked => "blocked",
            Self::Done => "done",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "queued" => Some(Self::Queued),
            "active" => Some(Self::Active),
            "review" => Some(Self::Review),
            "blocked" => Some(Self::Blocked),
            "done" => Some(Self::Done),
            _ => None,
        }
    }
}

/// Kind of event recorded on a board's `#seq` log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardEventKind {
    Post,
    TaskUpsert,
    BoardMeta,
    Archive,
    Decision,
    DecisionReply,
}

impl BoardEventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Post => "post",
            Self::TaskUpsert => "task_upsert",
            Self::BoardMeta => "board_meta",
            Self::Archive => "archive",
            Self::Decision => "decision",
            Self::DecisionReply => "decision_reply",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "post" => Some(Self::Post),
            "task_upsert" => Some(Self::TaskUpsert),
            "board_meta" => Some(Self::BoardMeta),
            "archive" => Some(Self::Archive),
            "decision" => Some(Self::Decision),
            "decision_reply" => Some(Self::DecisionReply),
            _ => None,
        }
    }
}

/// One selectable option inside a board decision card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardDecisionOption {
    #[serde(default)]
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recommended: bool,
}

/// One individual review issue / decision item inside a board decision card deck.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardDecisionItem {
    #[serde(default)]
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub context: String,
    #[serde(default)]
    pub options: Vec<BoardDecisionOption>,
}

/// Structured decision card deck posted to a board so the owner can resolve each review issue one by one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardDecision {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<BoardDecisionItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<BoardDecisionOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

/// Owner's choice for a single decision item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardDecisionAnswer {
    pub item_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub item_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_label: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub custom_input: String,
}

/// Owner's submitted decision recorded on the board timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardDecisionReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_seq: Option<i64>,
    /// Blocking task event answered by a fallback card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<BoardDecisionAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_label: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub custom_input: String,
}

/// Active unresolved decision card derived from board events for the desktop board view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardPendingDecision {
    pub seq: i64,
    pub author_addr: String,
    pub created_at: i64,
    #[serde(flatten)]
    pub decision: BoardDecision,
}

/// Payload for creating or updating a task on a board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardTaskUpdate {
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<BoardTaskState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Payload for updating a board's title or goal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardMetaUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
}

/// Action carried by [`Request::Board`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BoardRequestAction {
    Create {
        title: String,
        #[serde(default)]
        goal: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tasks: Vec<BoardTaskUpdate>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        op_id: Option<String>,
    },
    Read {
        board_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_seq: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seqs: Option<Vec<i64>>,
    },
    Post {
        board_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        op_id: Option<String>,
        #[serde(default)]
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<BoardTaskUpdate>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meta: Option<BoardMetaUpdate>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision: Option<Box<BoardDecision>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<Attachment>,
    },
    /// Dispatch a local worker session on a specific host and model for a board task (used by the board's Lead Agent).
    Dispatch {
        board_id: String,
        task_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default)]
        agent: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default)]
        body: String,
    },
    /// Commit changes in the board's shared worktree, push its dedicated branch, and create (or reuse) a GitHub PR
    /// from the host daemon so sandboxed agents (e.g. Codex `workspace-write` with read-only `.git`) can ship PRs.
    PublishPr {
        board_id: String,
        commit_message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default)]
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<String>,
    },
    /// Query and optionally wait for GitHub PR CI checks on the board's dedicated branch from the host daemon.
    PrChecks {
        board_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_secs: Option<u64>,
    },
    Archive {
        board_id: String,
        #[serde(default = "yes")]
        archived: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        op_id: Option<String>,
    },
}

/// One workflow stage or ad hoc task in the board list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardStepSummary {
    pub id: String,
    pub title: String,
    pub state: BoardTaskState,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub current: bool,
}

/// Summary row for a collaboration board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardSummary {
    pub board_id: String,
    pub team: String,
    pub orderer_key: String,
    pub title: String,
    #[serde(default)]
    pub goal: String,
    pub state: BoardState,
    pub head_seq: i64,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub done_tasks: u32,
    #[serde(default)]
    pub total_tasks: u32,
    /// UI-only grouping flag: active board with 24h inactivity and no pending local items. Never persisted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inactive: bool,
    #[serde(default)]
    pub pending_count: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_pending_decision: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stalled: bool,
    /// Dynamic read-time flag: latest board dispatch failed due to host authentication (e.g. Codex `unauthorized`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auth_error: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<BoardStepSummary>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub work_complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_decision_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_name: Option<String>,
}

/// One sequential event (`#seq`) on a collaboration board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardEvent {
    pub board_id: String,
    pub seq: i64,
    pub op_id: String,
    pub author_addr: String,
    pub author_key: String,
    pub kind: BoardEventKind,
    #[serde(default)]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<Attachment>,
    pub created_at: i64,
}

/// Stored task projection for a collaboration board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardTask {
    pub board_id: String,
    pub task_id: String,
    pub title: String,
    pub assignee: String,
    pub state: BoardTaskState,
    #[serde(default)]
    pub note: String,
    pub last_seq: i64,
    pub updated_at: i64,
}

/// Task view enriched at read time with live session activity, conflict warnings, and click-to-open info.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardTaskView {
    #[serde(flatten)]
    pub task: BoardTask,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doing: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stand_in: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_open: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_unavailable_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict_with: Vec<String>,
}

/// One active waiting edge (`from` sent a non-FYI message to `to` under this board and has not heard back yet).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardWaitingEdge {
    pub from: String,
    pub to: String,
    pub message_id: String,
    pub sent_at: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stalled: bool,
}

/// Workflow snapshot for a board in its target project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardWorkflowRun {
    pub project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    pub workflow_name: String,
    #[serde(default)]
    pub stages: Vec<crate::config::WorkflowStage>,
    /// Zero-based index of the currently active (or just-finished awaiting-confirm) stage.
    #[serde(default)]
    pub current_stage: usize,
    /// True when the current stage finished and `confirm_before_next` paused progression for user confirmation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub awaiting_confirm: bool,
    /// Number of review bounce-back rounds executed so far.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub bounce_rounds: u32,
    /// Hidden Lead Agent session address (`<person>/<session>`) woken automatically when worker tasks finish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_session: Option<String>,
    /// Shared git worktree path created for this board so every stage works on the same baseline and branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// Git branch checked out in `worktree` (e.g. `peerly/<short>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Workflow Skill Markdown snapshotted at `board_start` for lazy Lead Agent orchestration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_md: Option<String>,
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

/// Host authentication failure detected on an active board (computed dynamically, never persisted).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardAuthError {
    pub agent: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub at: i64,
}

/// Full detail snapshot of a collaboration board for the desktop window and MCP `read`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardDetail {
    pub board: BoardSummary,
    /// Derived from the complete event log, including when the requested page only shows a few posts.
    #[serde(default)]
    pub has_running_stage: bool,
    #[serde(default)]
    pub tasks: Vec<BoardTaskView>,
    #[serde(default)]
    pub events: Vec<BoardEvent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<BoardWaitingEdge>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stalled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall_since: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_items: Vec<AttentionItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_decision: Option<BoardPendingDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<BoardWorkflowRun>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_error: Option<BoardAuthError>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attention_cards_default_to_no_updates_and_view_requests_preserve_the_clicked_batch() {
        let item: AttentionItem = serde_json::from_value(serde_json::json!({
            "id": "session:codex:original", "revision": 7, "title": "progress", "body": "delivered",
            "status": "received", "at": 1, "session": null, "pending": false, "interrupt": false,
            "action": {"kind": "unavailable", "reason": "original session unknown"}
        }))
        .unwrap();
        assert!(item.updates.is_empty(), "older cards never implicitly acknowledge a display revision");
        assert_eq!(item.sender, None, "older daemons do not supply a message source");
        assert!(serde_json::to_value(&item).unwrap().get("sender").is_none());
        let item = AttentionItem { sender: Some("bob".into()), ..item };
        let decoded: AttentionItem = serde_json::from_value(serde_json::to_value(&item).unwrap()).unwrap();
        assert_eq!(decoded.sender, item.sender);
        let updates = vec![
            AttentionRevision { message_id: "incoming".into(), revision: 3 },
            AttentionRevision { message_id: "reply".into(), revision: 9 },
        ];
        let frame = Frame { id: 8, body: Request::AttentionViewed { updates: updates.clone() } };
        let value = serde_json::to_value(frame).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"id": 8, "op": "attention_viewed", "updates": [
                {"message_id": "incoming", "revision": 3}, {"message_id": "reply", "revision": 9}
            ]})
        );
        let decoded: Frame<Request> = serde_json::from_value(value).unwrap();
        assert!(matches!(decoded.body, Request::AttentionViewed { updates: batch } if batch == updates));
    }

    /// A card from an older daemon has no reminders (the island goes by what it pops up as before); one that pops up
    /// nothing says none. What the island showed goes back as it came.
    #[test]
    fn reminders_default_to_none_and_go_back_as_they_came() {
        let mut item: AttentionItem = serde_json::from_value(serde_json::json!({
            "id": "thread:m", "revision": 7, "title": "inbox", "body": "waiting",
            "status": "inbox", "at": 1, "session": null, "pending": true, "interrupt": true,
            "action": {"kind": "info"}
        }))
        .unwrap();
        assert!(item.reminders.is_empty());
        assert!(serde_json::to_value(&item).unwrap().get("reminders").is_none());
        let keys = vec![
            ReminderKey { message_id: "m".into(), reason: "inbox".into() },
            ReminderKey { message_id: "m".into(), reason: "explicit_notify".into() },
        ];
        item.reminders = keys.clone();
        assert_eq!(serde_json::to_value(&item).unwrap()["reminders"][1]["reason"], "explicit_notify");
        let frame = Frame { id: 9, body: Request::AttentionReminded { keys: keys.clone() } };
        let value = serde_json::to_value(frame).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"id": 9, "op": "attention_reminded", "keys": [
                {"message_id": "m", "reason": "inbox"}, {"message_id": "m", "reason": "explicit_notify"}
            ]})
        );
        let decoded: Frame<Request> = serde_json::from_value(value).unwrap();
        assert!(matches!(decoded.body, Request::AttentionReminded { keys: back } if back == keys));
    }

    #[test]
    fn recipient_session_is_optional_for_older_clients_and_daemons() {
        let old = serde_json::json!({"address": "bob/web", "state": "received", "note": "accepted"});
        let r: Recipient = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(r.delivered_session, None);
        assert_eq!(serde_json::to_value(&r).unwrap(), old);
        let r = Recipient { delivered_session: Some("bob/web-claude".into()), ..r };
        #[derive(Deserialize)]
        struct OlderRecipient {
            address: String,
            state: String,
            note: String,
        }
        let older: OlderRecipient = serde_json::from_value(serde_json::to_value(&r).unwrap()).unwrap();
        assert_eq!(
            (older.address.as_str(), older.state.as_str(), older.note.as_str()),
            ("bob/web", "received", "accepted")
        );
    }

    /// A request's fields sit beside the frame's own `id`: none of them may be called that.
    #[test]
    fn asking_how_sent_messages_get_on_goes_in_a_frame_as_it_is() {
        let body = Request::Sent { from: "codex:1".into(), message_id: Some("01M".into()) };
        let line = serde_json::to_string(&Frame { id: 7, body }).unwrap();
        assert_eq!(line, r#"{"id":7,"op":"sent","from":"codex:1","message_id":"01M"}"#);
        let back: Frame<Request> = serde_json::from_str(&line).unwrap();
        assert!(matches!(back.body, Request::Sent { message_id: Some(ref m), .. } if m == "01M") && back.id == 7);
    }

    #[test]
    fn history_requests_round_trip_on_the_local_socket() {
        let list: Frame<Request> = serde_json::from_value(serde_json::json!({"id": 1, "op": "messages"})).unwrap();
        assert!(matches!(list.body, Request::Messages { filter } if filter.limit.is_none()));
        let frame = Frame { id: 2, body: Request::MessageThread { message_id: "01MESSAGE".into() } };
        let json = serde_json::to_value(frame).unwrap();
        assert_eq!(json, serde_json::json!({"id": 2, "op": "message_thread", "message_id": "01MESSAGE"}));
        let parsed: Frame<Request> = serde_json::from_value(json).unwrap();
        assert!(matches!(parsed.body, Request::MessageThread { message_id } if message_id == "01MESSAGE"));
    }

    #[test]
    fn the_team_reply_names_the_team_by_id_and_name() {
        let t = TeamInfo {
            id: "00112233445566778899aabbccddeeff".into(),
            name: "vibes".into(),
            team_name: "vibes".into(),
            relay: None,
            relay_connected: None,
            person: "alex".into(),
            machine: "mbp".into(),
            machines: vec![],
            features: vec![],
            messages: vec![DayCount { day: "2026-10-20".into(), sent: 3, received: 1 }],
            udp: Some(UdpPort { port: 41641, fixed: Some(41641), fell_back: false }),
        };
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(v["team_id"], "00112233445566778899aabbccddeeff");
        assert_eq!((v["team_name"].as_str(), v["name"].as_str()), (Some("vibes"), Some("vibes")));
        assert_eq!(v["messages"], serde_json::json!([{"day": "2026-10-20", "sent": 3, "received": 1}]));
        // A reply from a daemon before these fields still reads.
        let old: TeamInfo =
            serde_json::from_value(serde_json::json!({"name": "vibes", "relay": null, "person": "alex",
            "machine": "mbp", "machines": []}))
            .unwrap();
        assert_eq!((old.id.as_str(), old.name.as_str()), ("", "vibes"));
        assert!(old.messages.is_empty());
        assert_eq!(v["udp"], serde_json::json!({"port": 41641, "fixed": 41641}));
        assert!(old.udp.is_none());
    }

    #[test]
    fn error_replies_carry_a_code_the_reason_cli_acts_on() {
        let reply = |m: &str| serde_json::to_value(Reply::err(7, anyhow::anyhow!(m.to_string()))).unwrap();
        assert_eq!(
            reply("'alex' is already in this team; join with another name (--as)"),
            serde_json::json!({"id": 7, "ok": false, "error": "'alex' is already in this team; join with another name (--as)",
                               "code": "name_taken"})
        );
        let same = "only one of alex's own computers lets this one in as alex (same_account_needs_owner)";
        assert_eq!(reply(same)["code"], "same_account_needs_owner");
        // Anything else, and every success, has none.
        assert_eq!(reply("this sign-in proof expired; sign in again").get("code"), None);
        assert_eq!(serde_json::to_value(Reply::ok(7, serde_json::json!(1))).unwrap().get("code"), None);
    }

    #[test]
    fn push_failed_serde_keeps_reason_backward_compatible() {
        let legacy = serde_json::json!({"op": "push_failed", "key": "agy:1", "ids": ["m1"]});
        let parsed: Request = serde_json::from_value(legacy.clone()).unwrap();
        assert!(matches!(
            &parsed,
            Request::PushFailed { key, ids, reason } if key == "agy:1" && ids.as_slice() == ["m1"] && reason.is_none()
        ));
        assert_eq!(serde_json::to_value(&parsed).unwrap(), legacy);

        let with_reason =
            Request::PushFailed { key: "agy:1".into(), ids: vec!["m1".into()], reason: Some("LS unreachable".into()) };
        let encoded = serde_json::to_value(&with_reason).unwrap();
        assert_eq!(encoded["reason"], "LS unreachable");
        let parsed_reason: Request = serde_json::from_value(encoded).unwrap();
        assert!(matches!(
            parsed_reason,
            Request::PushFailed { reason: Some(ref r), .. } if r == "LS unreachable"
        ));
    }

    #[test]
    fn board_requests_and_message_board_id_round_trip_wire_compatibly() {
        let create = Frame {
            id: 1,
            body: Request::Board {
                key: "codex:1".into(),
                action: BoardRequestAction::Create {
                    title: "Phase 2".into(),
                    goal: "Ship local boards".into(),
                    tasks: vec![BoardTaskUpdate {
                        task_id: "t1".into(),
                        title: Some("Storage".into()),
                        assignee: Some("alex/api".into()),
                        state: Some(BoardTaskState::Queued),
                        note: None,
                    }],
                    op_id: Some("op-1".into()),
                },
            },
        };
        let v = serde_json::to_value(&create).unwrap();
        assert_eq!(v["op"], "board");
        assert_eq!(v["action"], "create");
        assert_eq!(v["key"], "codex:1");
        let decoded: Frame<Request> = serde_json::from_value(v).unwrap();
        assert!(matches!(
            decoded.body,
            Request::Board {
                key,
                action: BoardRequestAction::Create { title, tasks, .. }
            } if key == "codex:1" && title == "Phase 2" && tasks.len() == 1
        ));

        let archive_default: Frame<Request> = serde_json::from_value(serde_json::json!({
            "id": 2, "op": "board", "key": "ui", "action": "archive", "board_id": "b1"
        }))
        .unwrap();
        assert!(matches!(
            archive_default.body,
            Request::Board { action: BoardRequestAction::Archive { board_id, archived: true, .. }, .. } if board_id == "b1"
        ));

        let reopen: Frame<Request> = serde_json::from_value(serde_json::json!({
            "id": 3, "op": "board", "key": "ui", "action": "archive", "board_id": "b1", "archived": false
        }))
        .unwrap();
        assert!(matches!(
            reopen.body,
            Request::Board { action: BoardRequestAction::Archive { archived: false, .. }, .. }
        ));

        let list: Frame<Request> = serde_json::from_value(serde_json::json!({"id": 4, "op": "boards"})).unwrap();
        assert!(matches!(list.body, Request::Boards { include_archived: false }));

        let detail: Frame<Request> =
            serde_json::from_value(serde_json::json!({"id": 5, "op": "board_detail", "board_id": "b1"})).unwrap();
        assert!(matches!(detail.body, Request::BoardDetail { board_id } if board_id == "b1"));

        // Message without board_id omits the field on wire; older JSON without board_id decodes to None.
        let plain = Message::plain("alex/api", "bob/web", "hi");
        let encoded = serde_json::to_value(&plain).unwrap();
        assert!(encoded.get("board_id").is_none());
        let back: Message = serde_json::from_value(encoded).unwrap();
        assert_eq!(back.board_id, None);
    }
}
