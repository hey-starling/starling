//! Conversations with this machine's front desk (`daemon::desk`): a teammate's machine messages this one, not one of
//! its projects (`<person>/-lead`), and the desk picks the project, asking the sender when it isn't clear, then has a
//! session of its own take the conversation (a reception). Kept here: each conversation and where it is
//! (`conversations`), what was asked and answered on the way and each decision (`conversation_steps`), the session that
//! took it (`receptions`), and the search of the project's history that session was started with (`first_searches`).
//! Every message of a conversation, in or out, names it (`messages.conversation_id`).
//!
//! A conversation is known by the id of the message that began it. Its sender is a machine, by its key: what the
//! message says of itself never decides who takes part. Every change of state is compared and swapped on `rev`, which
//! every change to the conversation bumps, so a decision made on what it was is never written over what it has become.

use super::{Store, Why};
use crate::proto::{DeskTag, MessageRecord};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// The reasons the desk and receptions give, beside [`super::WHY_CODES`]: on messages' timelines, and on conversations.
pub const LEAD_WHY_CODES: &[&str] = &[
    // Where a message to the desk is while the desk has it.
    "lead_routing",
    "lead_clarifying",
    // How its project was chosen.
    "lead_only_project",
    "lead_projectless",
    "lead_project",
    "lead_answered_option",
    // What else became of it.
    "lead_follow_up",
    "lead_no_action",
    "lead_reply_to_asker",
    "lead_unavailable",
    "lead_no_project",
    "lead_rounds_out",
    "lead_expired",
    "lead_authorized",
    "lead_owner",
    "lead_refused",
    "lead_rules_invalid",
    "lead_unverified",
    // Why a reception wasn't started for it.
    "reception_unavailable",
    "reception_depth",
    "reception_answer_off",
];

/// Where a conversation is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConvState {
    /// The desk is deciding: which project, or which conversation a message goes on.
    Routing,
    /// The desk asked its sender which project they mean, and waits for the answer.
    Clarifying,
    /// Its project is chosen and a reception is starting for it (its first search included).
    Starting,
    /// A session took it: its reception, running or ended (it is resumed for more).
    Bound,
    /// Its messages wait in the person's inbox, for them to hand on: the desk has them no more.
    Inbox,
    /// It went on another (`merged_into`): a message the desk found follows that one.
    Merged,
    /// No project could take it (none would, or its sender was asked as often as they may be); they were told.
    Failed,
    /// Its sender didn't answer which project they meant in time; they were told.
    Expired,
    /// Only an acknowledgement or thanks: nothing to do.
    Closed,
    /// The person ignored it in their inbox.
    Ignored,
}

impl ConvState {
    pub const ALL: [ConvState; 10] = [
        ConvState::Routing,
        ConvState::Clarifying,
        ConvState::Starting,
        ConvState::Bound,
        ConvState::Inbox,
        ConvState::Merged,
        ConvState::Failed,
        ConvState::Expired,
        ConvState::Closed,
        ConvState::Ignored,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ConvState::Routing => "routing",
            ConvState::Clarifying => "clarifying",
            ConvState::Starting => "starting",
            ConvState::Bound => "bound",
            ConvState::Inbox => "inbox",
            ConvState::Merged => "merged",
            ConvState::Failed => "failed",
            ConvState::Expired => "expired",
            ConvState::Closed => "closed",
            ConvState::Ignored => "ignored",
        }
    }

    pub fn parse(s: &str) -> Option<ConvState> {
        ConvState::ALL.into_iter().find(|c| c.as_str() == s)
    }

    /// One more message may go on it: what a message without a reply id may follow (`Store::open_conversations`).
    pub fn is_open(self) -> bool {
        matches!(
            self,
            ConvState::Routing | ConvState::Clarifying | ConvState::Starting | ConvState::Bound | ConvState::Inbox
        )
    }

    /// The desk has its messages: nothing counts them as waiting for the person, and nothing pops up for them.
    pub fn with_desk(self) -> bool {
        matches!(self, ConvState::Routing | ConvState::Clarifying)
    }

    /// Over: a message that answers one of its messages begins a conversation of its own.
    pub fn is_over(self) -> bool {
        matches!(
            self,
            ConvState::Merged | ConvState::Failed | ConvState::Expired | ConvState::Closed | ConvState::Ignored
        )
    }
}

/// A registered project, as a conversation keeps it: by its folder (as it really is, links followed), which a new name
/// doesn't change, and by the name it had then, to show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRef {
    pub path: String,
    pub name: String,
}

/// A conversation with this machine's desk.
#[derive(Debug, Clone, PartialEq)]
pub struct Conversation {
    /// The id of the message that began it.
    pub id: String,
    pub team: String,
    /// The machine of its sender, by its key: who takes part in it.
    pub peer_key: String,
    /// Its sender's person and machine names when it began: shown, never compared.
    pub peer_person: String,
    pub peer_machine: Option<String>,
    /// The address that began it (`person/session`): what the desk's own messages go to.
    pub peer_session: String,
    pub state: ConvState,
    pub state_at: i64,
    /// Bumped by every change to it: what `conversation_move` compares.
    pub rev: i64,
    pub project: Option<ProjectRef>,
    /// How many sessions nobody watches its first message came through (`proto::DeskTag::depth`).
    pub depth: u8,
    /// How many times its sender was asked which project they mean.
    pub rounds: u32,
    pub merged_into: Option<String>,
    /// Why it is where it is: the last decision's reason (`Why`, as kept).
    pub why: Option<KeptWhy>,
    pub opened_at: i64,
    /// When its latest message came or went.
    pub last_at: i64,
}

/// A [`Why`] as kept: its code read back as text.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KeptWhy {
    pub code: String,
    pub text: String,
    pub args: BTreeMap<String, String>,
}

/// A conversation as it begins.
#[derive(Debug, Clone)]
pub struct NewConversation<'a> {
    pub id: &'a str,
    pub team: &'a str,
    pub peer_key: &'a str,
    pub peer_person: &'a str,
    pub peer_machine: Option<&'a str>,
    pub peer_session: &'a str,
    pub depth: u8,
    pub at: i64,
}

/// What a move of a conversation changes besides its state; what is None stays as it is.
#[derive(Debug, Clone, Default)]
pub struct ConvChange<'a> {
    pub project: Option<&'a ProjectRef>,
    pub rounds: Option<u32>,
    pub merged_into: Option<&'a str>,
    pub why: Option<&'a Why>,
}

/// What a step of a conversation was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    /// The message that began it.
    Request,
    /// More from its sender.
    FollowUp,
    /// The desk asked its sender which project they mean (with the projects it offered).
    Clarify,
    /// Its sender's answer to that.
    ClarifyAnswer,
    /// What the desk decided, and on what.
    Decision,
    /// Something the desk told its sender: that no project could take it, or that it expired.
    Notice,
}

impl StepKind {
    pub fn as_str(self) -> &'static str {
        match self {
            StepKind::Request => "request",
            StepKind::FollowUp => "follow_up",
            StepKind::Clarify => "clarify",
            StepKind::ClarifyAnswer => "clarify_answer",
            StepKind::Decision => "decision",
            StepKind::Notice => "notice",
        }
    }

    pub fn parse(s: &str) -> Option<StepKind> {
        [
            StepKind::Request,
            StepKind::FollowUp,
            StepKind::Clarify,
            StepKind::ClarifyAnswer,
            StepKind::Decision,
            StepKind::Notice,
        ]
        .into_iter()
        .find(|k| k.as_str() == s)
    }
}

/// A project as the desk offered it to a sender, numbered as it was shown: what "the second" in their answer is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectOption {
    pub n: u32,
    pub path: String,
    pub name: String,
    /// The line it was shown with.
    pub line: String,
}

/// A step as it is kept.
#[derive(Debug, Clone, PartialEq)]
pub struct ConvStep {
    pub seq: i64,
    pub conversation: String,
    pub kind: StepKind,
    pub message_id: Option<String>,
    pub options: Vec<ProjectOption>,
    pub decision: Option<Value>,
    pub at: i64,
}

/// A step as it is taken.
#[derive(Debug, Clone)]
pub struct NewStep<'a> {
    pub conversation: &'a str,
    pub kind: StepKind,
    pub message_id: Option<&'a str>,
    pub options: &'a [ProjectOption],
    pub decision: Option<&'a Value>,
    pub at: i64,
}

/// Where a conversation's reception is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceptionState {
    /// Taken for the conversation; nothing run yet.
    Reserved,
    /// Its first search of the project's history is running.
    Searching,
    /// Its agent is being started.
    Spawning,
    /// Its agent runs.
    Running,
    /// Its agent ended its turn: resumed for more.
    Idle,
    /// It couldn't be started: the conversation's messages went to the inbox. Another may be reserved.
    Failed,
}

impl ReceptionState {
    pub fn as_str(self) -> &'static str {
        match self {
            ReceptionState::Reserved => "reserved",
            ReceptionState::Searching => "searching",
            ReceptionState::Spawning => "spawning",
            ReceptionState::Running => "running",
            ReceptionState::Idle => "idle",
            ReceptionState::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<ReceptionState> {
        [
            ReceptionState::Reserved,
            ReceptionState::Searching,
            ReceptionState::Spawning,
            ReceptionState::Running,
            ReceptionState::Idle,
            ReceptionState::Failed,
        ]
        .into_iter()
        .find(|s2| s2.as_str() == s)
    }
}

/// Who had a session take a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceptionKind {
    /// The desk, once its project was chosen.
    Started,
    /// The person, from their inbox: a session started or resumed for it.
    Person,
    /// The person, from their inbox: handed to a session of theirs that was open already.
    Assigned,
}

impl ReceptionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ReceptionKind::Started => "started",
            ReceptionKind::Person => "person",
            ReceptionKind::Assigned => "assigned",
        }
    }

    pub fn parse(s: &str) -> Option<ReceptionKind> {
        [ReceptionKind::Started, ReceptionKind::Person, ReceptionKind::Assigned].into_iter().find(|k| k.as_str() == s)
    }
}

/// The session that took a conversation.
#[derive(Debug, Clone, PartialEq)]
pub struct Reception {
    pub conversation: String,
    pub project: ProjectRef,
    /// Its agent (`daemon::spawn::Agent::kind`: `codex`, `claude-code`).
    pub agent: String,
    pub kind: ReceptionKind,
    /// What it goes by while it starts (`starting:<message id>`, as `daemon::spawn` holds it).
    pub start_key: String,
    /// Its key here once its agent says which session it is (`codex:<thread>`, `claude-code:<id>`), and that id.
    pub session_key: Option<String>,
    pub native_id: Option<String>,
    pub state: ReceptionState,
    pub reserved_at: i64,
    /// When its agent was started: after its first search ended, before it answered.
    pub started_at: Option<i64>,
    pub updated_at: i64,
    pub error: Option<String>,
}

/// A reception as it is reserved.
#[derive(Debug, Clone)]
pub struct NewReception<'a> {
    pub conversation: &'a str,
    pub project: &'a ProjectRef,
    pub agent: &'a str,
    pub kind: ReceptionKind,
    pub start_key: &'a str,
    /// Known already: a session the person handed it to (`Assigned`).
    pub session_key: Option<&'a str>,
}

/// A conversation bound to the session that took it (`Store::reception_bind`).
pub struct ReceptionBind<'a> {
    pub conversation: &'a str,
    /// The states it may be bound from: `starting`, and (resumed, or the person's choice from the inbox) `inbox` or
    /// `bound`.
    pub expect: &'a [ConvState],
    /// What its reception was reserved as: one reserved anew since (or failed meanwhile) isn't bound by this.
    pub start_key: &'a str,
    pub session_key: &'a str,
    pub native_id: &'a str,
    pub agent: &'a str,
    /// The session in its host (`receiver_host_session`): what the desktop shows its messages under.
    pub host: &'a super::StoredHostSession,
    pub messages: &'a [BoundMessage<'a>],
}

/// One of the messages a conversation's session took: where it went, and why.
pub struct BoundMessage<'a> {
    pub id: &'a str,
    pub route: &'a super::MessageRoute,
    pub why: &'a Why,
}

/// What a change to a reception sets; what is None stays as it is.
#[derive(Debug, Clone, Default)]
pub struct ReceptionChange<'a> {
    pub state: Option<ReceptionState>,
    pub agent: Option<&'a str>,
    pub session_key: Option<&'a str>,
    pub native_id: Option<&'a str>,
    pub started_at: Option<i64>,
    pub error: Option<&'a str>,
}

/// How a first search of a project's history came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchStatus {
    Running,
    /// It read what there was, and found something.
    Found,
    /// It read what there was, and found nothing: an answer in itself.
    Empty,
    /// Some of what there was couldn't be read: what was found is only part.
    Partial,
    /// Nothing could be read (or it took too long): never to be taken for "no history".
    Failed,
}

impl SearchStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            SearchStatus::Running => "running",
            SearchStatus::Found => "found",
            SearchStatus::Empty => "empty",
            SearchStatus::Partial => "partial",
            SearchStatus::Failed => "failed",
        }
    }

    #[cfg(test)] // Read back by the tests only: nothing shows a first search yet.
    pub fn parse(s: &str) -> Option<SearchStatus> {
        [SearchStatus::Running, SearchStatus::Found, SearchStatus::Empty, SearchStatus::Partial, SearchStatus::Failed]
            .into_iter()
            .find(|k| k.as_str() == s)
    }
}

/// The search of its project's history a reception was started with.
#[cfg(test)] // Read back by the tests only: nothing shows a first search yet.
#[derive(Debug, Clone, PartialEq)]
pub struct FirstSearch {
    pub conversation: String,
    pub project_path: String,
    /// 1, and one more for each time it was done again (after a restart).
    pub attempt: u32,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub status: SearchStatus,
    pub query: String,
    /// What was read: worktrees, sessions of each agent, what couldn't be read and why (as the history service says).
    pub coverage: Option<Value>,
    /// What was found: references, excerpts (secrets masked), the overview.
    pub results: Option<Value>,
    pub error: Option<String>,
}

const CONVERSATION_COLS: &str = "id, team, peer_key, peer_person, peer_machine, peer_session, state, state_at, rev, \
     project_path, project_name, depth, rounds, merged_into, why_code, why_text, why_args, opened_at, last_at";
const RECEPTION_COLS: &str = "conversation, project_path, project_name, agent, kind, start_key, session_key, \
     native_id, state, reserved_at, started_at, updated_at, error";

/// Makes this module's tables, and the column that puts a message in its conversation. Run by `Store::open`.
pub(super) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS conversations (
            id TEXT PRIMARY KEY,
            team TEXT NOT NULL,
            peer_key TEXT NOT NULL,
            peer_person TEXT NOT NULL,
            peer_machine TEXT,
            peer_session TEXT NOT NULL,
            state TEXT NOT NULL,
            state_at INTEGER NOT NULL,
            rev INTEGER NOT NULL DEFAULT 0,
            project_path TEXT,
            project_name TEXT,
            depth INTEGER NOT NULL DEFAULT 0,
            rounds INTEGER NOT NULL DEFAULT 0,
            merged_into TEXT,
            why_code TEXT,
            why_text TEXT,
            why_args TEXT,
            opened_at INTEGER NOT NULL,
            last_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS conversations_peer ON conversations (team, peer_key, last_at);
        CREATE INDEX IF NOT EXISTS conversations_state ON conversations (state, state_at);
        CREATE TABLE IF NOT EXISTS conversation_steps (
            seq INTEGER PRIMARY KEY,
            conversation TEXT NOT NULL,
            kind TEXT NOT NULL,
            message_id TEXT,
            options TEXT,
            decision TEXT,
            at INTEGER NOT NULL
        );
        CREATE UNIQUE INDEX IF NOT EXISTS conversation_steps_once
            ON conversation_steps (conversation, kind, COALESCE(message_id, ''));
        CREATE TABLE IF NOT EXISTS receptions (
            conversation TEXT PRIMARY KEY,
            project_path TEXT NOT NULL,
            project_name TEXT NOT NULL,
            agent TEXT NOT NULL,
            kind TEXT NOT NULL,
            start_key TEXT NOT NULL,
            session_key TEXT,
            native_id TEXT,
            state TEXT NOT NULL,
            reserved_at INTEGER NOT NULL,
            started_at INTEGER,
            updated_at INTEGER NOT NULL,
            error TEXT
        );
        DROP INDEX IF EXISTS receptions_session;
        CREATE UNIQUE INDEX IF NOT EXISTS receptions_own_session ON receptions (session_key)
            WHERE session_key IS NOT NULL AND kind != 'assigned';
        CREATE INDEX IF NOT EXISTS receptions_session_key ON receptions (session_key);
        CREATE INDEX IF NOT EXISTS receptions_start ON receptions (start_key);
        CREATE TABLE IF NOT EXISTS message_desk (
            message_id TEXT PRIMARY KEY,
            depth INTEGER NOT NULL DEFAULT 0,
            conversation TEXT,
            kind TEXT
        );
        CREATE TABLE IF NOT EXISTS first_searches (
            conversation TEXT PRIMARY KEY,
            project_path TEXT NOT NULL,
            attempt INTEGER NOT NULL DEFAULT 1,
            started_at INTEGER NOT NULL,
            finished_at INTEGER,
            status TEXT NOT NULL,
            query TEXT NOT NULL,
            coverage TEXT,
            results TEXT,
            error TEXT
        );",
    )?;
    if !db.prepare("SELECT 1 FROM pragma_table_info('messages') WHERE name = 'conversation_id'")?.exists([])? {
        db.execute("ALTER TABLE messages ADD COLUMN conversation_id TEXT", [])?;
    }
    db.execute_batch("CREATE INDEX IF NOT EXISTS messages_conversation ON messages (conversation_id, sent_at, id);")?;
    Ok(())
}

fn kept_why(code: Option<String>, text: Option<String>, args: Option<String>) -> Option<KeptWhy> {
    let code = code?;
    Some(KeptWhy { code, text: text.unwrap_or_default(), args: super::args(args) })
}

fn conversation_row(r: &Row) -> rusqlite::Result<Conversation> {
    let state: String = r.get(6)?;
    let project = match (r.get::<_, Option<String>>(9)?, r.get::<_, Option<String>>(10)?) {
        (Some(path), name) => Some(ProjectRef { name: name.unwrap_or_default(), path }),
        _ => None,
    };
    Ok(Conversation {
        id: r.get(0)?,
        team: r.get(1)?,
        peer_key: r.get(2)?,
        peer_person: r.get(3)?,
        peer_machine: r.get(4)?,
        peer_session: r.get(5)?,
        // A state an engine after this one wrote: as one the desk has no part in.
        state: ConvState::parse(&state).unwrap_or(ConvState::Closed),
        state_at: r.get(7)?,
        rev: r.get(8)?,
        project,
        depth: r.get::<_, i64>(11)?.clamp(0, u8::MAX as i64) as u8,
        rounds: r.get::<_, i64>(12)?.max(0) as u32,
        merged_into: r.get(13)?,
        why: kept_why(r.get(14)?, r.get(15)?, r.get(16)?),
        opened_at: r.get(17)?,
        last_at: r.get(18)?,
    })
}

fn reception_row(r: &Row) -> rusqlite::Result<Reception> {
    let kind: String = r.get(4)?;
    let state: String = r.get(8)?;
    Ok(Reception {
        conversation: r.get(0)?,
        project: ProjectRef { path: r.get(1)?, name: r.get(2)? },
        agent: r.get(3)?,
        kind: ReceptionKind::parse(&kind).unwrap_or(ReceptionKind::Started),
        start_key: r.get(5)?,
        session_key: r.get(6)?,
        native_id: r.get(7)?,
        state: ReceptionState::parse(&state).unwrap_or(ReceptionState::Failed),
        reserved_at: r.get(9)?,
        started_at: r.get(10)?,
        updated_at: r.get(11)?,
        error: r.get(12)?,
    })
}

fn step_row(r: &Row) -> rusqlite::Result<ConvStep> {
    let kind: String = r.get(2)?;
    let options: Option<String> = r.get(4)?;
    let decision: Option<String> = r.get(5)?;
    Ok(ConvStep {
        seq: r.get(0)?,
        conversation: r.get(1)?,
        kind: StepKind::parse(&kind).unwrap_or(StepKind::Notice),
        message_id: r.get(3)?,
        options: options.and_then(|o| serde_json::from_str(&o).ok()).unwrap_or_default(),
        decision: decision.and_then(|d| serde_json::from_str(&d).ok()),
        at: r.get(6)?,
    })
}

fn json(v: Option<&Value>) -> Option<String> {
    v.map(|v| serde_json::to_string(v).expect("JSON values serialize"))
}

impl Store {
    /// Begins a conversation, in `routing`, unless one with its id began already. Whether it began now.
    pub fn conversation_open(&self, c: &NewConversation) -> Result<bool> {
        let n = self.db.execute(
            "INSERT OR IGNORE INTO conversations (id, team, peer_key, peer_person, peer_machine, peer_session, state,
             state_at, depth, opened_at, last_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'routing', ?7, ?8, ?7, ?7)",
            params![c.id, c.team, c.peer_key, c.peer_person, c.peer_machine, c.peer_session, c.at, c.depth],
        )?;
        Ok(n == 1)
    }

    pub fn conversation(&self, id: &str) -> Result<Option<Conversation>> {
        let sql = format!("SELECT {CONVERSATION_COLS} FROM conversations WHERE id = ?1");
        Ok(self.db.query_row(&sql, [id], conversation_row).optional()?)
    }

    /// Moves conversation `id` to `to`, with `change`, if it is still as it was when read (`rev`). Whether it moved: if
    /// not, something changed it meanwhile, and what was decided on it is to be decided again.
    pub fn conversation_move(&self, id: &str, rev: i64, to: ConvState, change: &ConvChange) -> Result<bool> {
        move_conversation(&self.db, id, rev, to, change)
    }

    /// `conversation_move`, and `step` taken with it, in one: both or neither. What the desk is to say, kept as the step
    /// (`NewStep::decision`), is kept so, once and for all, with the decision to say it.
    pub fn conversation_decide(
        &self,
        id: &str,
        rev: i64,
        to: ConvState,
        change: &ConvChange,
        step: &NewStep,
    ) -> Result<bool> {
        let tx = self.db.unchecked_transaction()?;
        if !move_conversation(&tx, id, rev, to, change)? {
            return Ok(false);
        }
        let options =
            (!step.options.is_empty()).then(|| serde_json::to_string(step.options).expect("options serialize"));
        tx.execute(
            "INSERT OR IGNORE INTO conversation_steps (conversation, kind, message_id, options, decision, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![step.conversation, step.kind.as_str(), step.message_id, options, json(step.decision), step.at],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Takes message `id` out of the outbox, as its machine taking it does: for tests of what is sent again.
    #[cfg(test)]
    pub fn outbox_remove_for_test(&self, id: &str) {
        self.db.execute("DELETE FROM outbox WHERE id = ?1", [id]).unwrap();
    }

    /// Keeps what message `id` says of its place in a conversation with a desk (`Message::desk`), sent or received:
    /// what its record shows besides (`desk_tag`). Once.
    pub fn keep_desk_tag(&self, id: &str, tag: &DeskTag) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO message_desk (message_id, depth, conversation, kind) VALUES (?1, ?2, ?3, ?4)",
            params![id, tag.depth, tag.conversation, tag.kind],
        )?;
        Ok(())
    }

    /// What message `id` said of its place in a conversation with a desk, as kept.
    #[cfg(test)]
    pub fn desk_tag(&self, id: &str) -> Result<Option<DeskTag>> {
        Ok(self
            .db
            .query_row("SELECT depth, conversation, kind FROM message_desk WHERE message_id = ?1", [id], |r| {
                Ok(DeskTag {
                    depth: r.get::<_, i64>(0)?.clamp(0, u8::MAX as i64) as u8,
                    conversation: r.get(1)?,
                    kind: r.get(2)?,
                })
            })
            .optional()?)
    }

    /// The receptions of the project in the folder `path`: whose records are a reception's, not its project's work.
    pub fn receptions_in(&self, path: &str) -> Result<Vec<Reception>> {
        let sql = format!("SELECT {RECEPTION_COLS} FROM receptions WHERE project_path = ?1 ORDER BY reserved_at");
        let mut st = self.db.prepare(&sql)?;
        let rows = st.query_map([path], reception_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Whether message `id` waits in the outbox for its machine.
    pub fn outbox_has(&self, id: &str) -> Result<bool> {
        Ok(self.db.prepare_cached("SELECT 1 FROM outbox WHERE id = ?1")?.exists([id])?)
    }
}

fn move_conversation(db: &Connection, id: &str, rev: i64, to: ConvState, change: &ConvChange) -> Result<bool> {
    {
        let why = change.why;
        let n = db.execute(
            "UPDATE conversations SET state = ?3, state_at = ?4, rev = rev + 1,
             project_path = COALESCE(?5, project_path), project_name = COALESCE(?6, project_name),
             rounds = COALESCE(?7, rounds), merged_into = COALESCE(?8, merged_into),
             why_code = COALESCE(?9, why_code), why_text = CASE WHEN ?9 IS NULL THEN why_text ELSE ?10 END,
             why_args = CASE WHEN ?9 IS NULL THEN why_args ELSE ?11 END
             WHERE id = ?1 AND rev = ?2",
            params![
                id,
                rev,
                to.as_str(),
                crate::util::now_ms(),
                change.project.map(|p| &p.path),
                change.project.map(|p| &p.name),
                change.rounds,
                change.merged_into,
                why.map(|w| w.code),
                why.map(|w| &w.text),
                why.and_then(Why::args_json),
            ],
        )?;
        Ok(n == 1)
    }
}

impl Store {
    /// Puts message `id` in conversation `conversation`, unless it is in one already, and notes that the conversation
    /// had a message at `at` (bumping it: a decision made before it came is made again with it). Whether it was put in.
    pub fn attach_message(&self, id: &str, conversation: &str, at: i64) -> Result<bool> {
        let tx = self.db.unchecked_transaction()?;
        let n = tx.execute(
            "UPDATE messages SET conversation_id = ?2 WHERE id = ?1 AND conversation_id IS NULL",
            params![id, conversation],
        )?;
        if n == 1 {
            tx.execute(
                "UPDATE conversations SET last_at = MAX(last_at, ?2), rev = rev + 1 WHERE id = ?1",
                params![conversation, at],
            )?;
        }
        tx.commit()?;
        Ok(n == 1)
    }

    /// Moves message `id`, put in the conversation `from` while the desk decided where it goes, to `to`: the one it
    /// found it follows. Only from `from`.
    pub fn move_message(&self, id: &str, from: &str, to: &str, at: i64) -> Result<bool> {
        let tx = self.db.unchecked_transaction()?;
        let n = tx.execute(
            "UPDATE messages SET conversation_id = ?3 WHERE id = ?1 AND conversation_id = ?2",
            params![id, from, to],
        )?;
        if n == 1 {
            tx.execute(
                "UPDATE conversations SET last_at = MAX(last_at, ?2), rev = rev + 1 WHERE id = ?1",
                params![to, at],
            )?;
        }
        tx.commit()?;
        Ok(n == 1)
    }

    /// The conversation message `id` is in.
    pub fn conversation_of(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT conversation_id FROM messages WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .flatten())
    }

    /// The messages of conversation `id`, in and out, oldest first.
    pub fn conversation_records(&self, id: &str) -> Result<Vec<MessageRecord>> {
        let ids: Vec<String> = {
            let mut st =
                self.db.prepare_cached("SELECT id FROM messages WHERE conversation_id = ?1 ORDER BY sent_at, rowid")?;
            st.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(r) = self.record_by_id(&id)? {
                out.push(r);
            }
        }
        Ok(out)
    }

    /// The conversations the machine `peer_key` began here in `team` that more may go on (`ConvState::is_open`), with a
    /// message since `since` (ms): latest first, at most 20.
    pub fn open_conversations(&self, team: &str, peer_key: &str, since: i64) -> Result<Vec<Conversation>> {
        let sql = format!(
            "SELECT {CONVERSATION_COLS} FROM conversations WHERE team = ?1 AND peer_key = ?2 AND last_at >= ?3
             AND state IN ('routing', 'clarifying', 'starting', 'bound', 'inbox') ORDER BY last_at DESC, id DESC LIMIT 20"
        );
        let mut st = self.db.prepare_cached(&sql)?;
        let rows = st.query_map(params![team, peer_key, since], conversation_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The conversations in one of `states`, and there since before `before` (ms) when it is given: oldest first.
    pub fn conversations_in(&self, states: &[ConvState], before: Option<i64>) -> Result<Vec<Conversation>> {
        if states.is_empty() {
            return Ok(Vec::new());
        }
        let list: Vec<String> = states.iter().map(|s| format!("'{}'", s.as_str())).collect();
        let sql = format!(
            "SELECT {CONVERSATION_COLS} FROM conversations WHERE state IN ({}) AND (?1 IS NULL OR state_at < ?1)
             ORDER BY state_at, id",
            list.join(", ")
        );
        let mut st = self.db.prepare(&sql)?;
        let rows = st.query_map(params![before], conversation_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Takes a step in a conversation, unless the same step for the same message was taken already. Whether it was.
    pub fn conversation_step(&self, s: &NewStep) -> Result<bool> {
        let options = (!s.options.is_empty()).then(|| serde_json::to_string(s.options).expect("options serialize"));
        let n = self.db.execute(
            "INSERT OR IGNORE INTO conversation_steps (conversation, kind, message_id, options, decision, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![s.conversation, s.kind.as_str(), s.message_id, options, json(s.decision), s.at],
        )?;
        Ok(n == 1)
    }

    /// The steps of conversation `id`, in the order they were taken.
    pub fn conversation_steps(&self, id: &str) -> Result<Vec<ConvStep>> {
        let mut st = self.db.prepare_cached(
            "SELECT seq, conversation, kind, message_id, options, decision, at FROM conversation_steps
             WHERE conversation = ?1 ORDER BY seq",
        )?;
        let rows = st.query_map([id], step_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// What message `id` is in its conversation (its first step naming it): a request or more of it, which are what a
    /// conversation is about; an answer to which project, or something the desk said, which only route it.
    pub fn message_role(&self, id: &str) -> Result<Option<StepKind>> {
        let kind: Option<String> = self
            .db
            .query_row("SELECT kind FROM conversation_steps WHERE message_id = ?1 ORDER BY seq LIMIT 1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(kind.as_deref().and_then(StepKind::parse))
    }

    /// The projects the desk last offered conversation `id`'s sender, as numbered then.
    pub fn last_offer(&self, id: &str) -> Result<Option<Vec<ProjectOption>>> {
        let options: Option<Option<String>> = self
            .db
            .query_row(
                "SELECT options FROM conversation_steps WHERE conversation = ?1 AND kind = 'clarify'
                 ORDER BY seq DESC LIMIT 1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(options.map(|o| o.and_then(|o| serde_json::from_str(&o).ok()).unwrap_or_default()))
    }

    /// Reserves the reception of a conversation: whether this call has it to start. Only one does, unless the one
    /// before couldn't be started (`Failed`), which this one takes the place of.
    pub fn reception_reserve(&self, r: &NewReception) -> Result<bool> {
        let now = crate::util::now_ms();
        let n = self.db.execute(
            "INSERT INTO receptions (conversation, project_path, project_name, agent, kind, start_key, session_key,
             native_id, state, reserved_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, 'reserved', ?8, ?8)
             ON CONFLICT (conversation) DO UPDATE SET project_path = excluded.project_path,
             project_name = excluded.project_name, agent = excluded.agent, kind = excluded.kind,
             start_key = excluded.start_key, session_key = excluded.session_key, native_id = NULL,
             state = 'reserved', reserved_at = excluded.reserved_at, started_at = NULL,
             updated_at = excluded.updated_at, error = NULL
             WHERE receptions.state = 'failed'",
            params![
                r.conversation,
                r.project.path,
                r.project.name,
                r.agent,
                r.kind.as_str(),
                r.start_key,
                r.session_key,
                now
            ],
        )?;
        Ok(n == 1)
    }

    pub fn reception(&self, conversation: &str) -> Result<Option<Reception>> {
        let sql = format!("SELECT {RECEPTION_COLS} FROM receptions WHERE conversation = ?1");
        Ok(self.db.query_row(&sql, [conversation], reception_row).optional()?)
    }

    /// The reception that goes by `key` here: its session's key, or, while it starts, the key it is held by.
    pub fn reception_by_key(&self, key: &str) -> Result<Option<Reception>> {
        let sql = format!(
            "SELECT {RECEPTION_COLS} FROM receptions WHERE session_key = ?1 OR (session_key IS NULL AND start_key = ?1)
             ORDER BY kind = 'assigned', session_key IS NULL, reserved_at DESC LIMIT 1"
        );
        Ok(self.db.query_row(&sql, [key], reception_row).optional()?)
    }

    /// Changes a conversation's reception as `change` says.
    pub fn reception_update(&self, conversation: &str, change: &ReceptionChange) -> Result<()> {
        self.db.execute(
            "UPDATE receptions SET state = COALESCE(?2, state), agent = COALESCE(?3, agent),
             session_key = COALESCE(?4, session_key), native_id = COALESCE(?5, native_id),
             started_at = COALESCE(?6, started_at), error = COALESCE(?7, error), updated_at = ?8
             WHERE conversation = ?1",
            params![
                conversation,
                change.state.map(ReceptionState::as_str),
                change.agent,
                change.session_key,
                change.native_id,
                change.started_at,
                change.error,
                crate::util::now_ms()
            ],
        )?;
        Ok(())
    }

    /// Binds conversation `b.conversation` to the session that took it, in one transaction: its reception (still the one
    /// reserved as `b.start_key`, not failed) to that session, the conversation to `bound` (from one of `b.expect`, by
    /// state alone: what comes for it meanwhile changes its `rev`), and each of `b.messages` (incoming, of this
    /// conversation, still `routing` or in the inbox) to that session: where it went and why, `received`, and the
    /// session it is in its host (`receiver_host_session`, as `bind_message_session` keeps it). Whether it was: if
    /// anything is not as expected, nothing is written. A session another reception has as its own is an error.
    pub fn reception_bind(&self, b: &ReceptionBind) -> Result<bool> {
        if b.expect.is_empty() {
            return Ok(false);
        }
        let tx = self.db.unchecked_transaction()?;
        let now = crate::util::now_ms();
        let reception = tx.execute(
            "UPDATE receptions SET state = 'running', session_key = ?3, native_id = ?4, agent = ?5, updated_at = ?6
             WHERE conversation = ?1 AND start_key = ?2 AND state != 'failed'",
            params![b.conversation, b.start_key, b.session_key, b.native_id, b.agent, now],
        )?;
        if reception != 1 {
            return Ok(false);
        }
        let states: Vec<String> = b.expect.iter().map(|s| format!("'{}'", s.as_str())).collect();
        let moved = tx.execute(
            &format!(
                "UPDATE conversations SET state = 'bound', state_at = ?2, rev = rev + 1 WHERE id = ?1 AND state IN ({})",
                states.join(", ")
            ),
            params![b.conversation, now],
        )?;
        if moved != 1 {
            return Ok(false);
        }
        for m in b.messages {
            let waiting = tx
                .prepare_cached(
                    "SELECT 1 FROM messages WHERE id = ?1 AND conversation_id = ?2 AND direction = 'incoming'
                     AND status IN ('routing', 'inbox')",
                )?
                .exists(params![m.id, b.conversation])?;
            if !waiting {
                return Ok(false);
            }
        }
        let host = serde_json::to_string(b.host)?;
        for m in b.messages {
            super::route_on(&tx, m.id, m.route)?;
            super::transition(&tx, m.id, "received", now, m.why)?;
            tx.execute("UPDATE messages SET receiver_host_session = ?2 WHERE id = ?1", params![m.id, host])?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Begins the first search of a conversation's project, or begins it again (after a restart): which attempt it is.
    pub fn first_search_begin(&self, conversation: &str, project_path: &str, query: &str) -> Result<u32> {
        let now = crate::util::now_ms();
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO first_searches (conversation, project_path, attempt, started_at, status, query)
             VALUES (?1, ?2, 1, ?3, 'running', ?4)
             ON CONFLICT (conversation) DO UPDATE SET project_path = excluded.project_path,
             attempt = first_searches.attempt + 1, started_at = excluded.started_at, finished_at = NULL,
             status = 'running', query = excluded.query, coverage = NULL, results = NULL, error = NULL",
            params![conversation, project_path, now, query],
        )?;
        let attempt: i64 =
            tx.query_row("SELECT attempt FROM first_searches WHERE conversation = ?1", [conversation], |r| r.get(0))?;
        tx.commit()?;
        Ok(attempt.max(1) as u32)
    }

    /// Ends attempt `attempt` of a conversation's first search as it came out. Whether it was that attempt still (one
    /// begun again since ends by itself).
    pub fn first_search_end(
        &self,
        conversation: &str,
        attempt: u32,
        status: SearchStatus,
        coverage: Option<&Value>,
        results: Option<&Value>,
        error: Option<&str>,
    ) -> Result<bool> {
        anyhow::ensure!(status != SearchStatus::Running, "a search ends found, empty, partial or failed");
        let n = self.db.execute(
            "UPDATE first_searches SET finished_at = ?3, status = ?4, coverage = ?5, results = ?6, error = ?7
             WHERE conversation = ?1 AND attempt = ?2",
            params![
                conversation,
                attempt,
                crate::util::now_ms(),
                status.as_str(),
                json(coverage),
                json(results),
                error
            ],
        )?;
        Ok(n == 1)
    }

    #[cfg(test)] // Read back by the tests only: nothing shows a first search yet.
    pub fn first_search(&self, conversation: &str) -> Result<Option<FirstSearch>> {
        Ok(self
            .db
            .query_row(
                "SELECT conversation, project_path, attempt, started_at, finished_at, status, query, coverage, results,
                 error FROM first_searches WHERE conversation = ?1",
                [conversation],
                |r| {
                    let status: String = r.get(5)?;
                    let coverage: Option<String> = r.get(7)?;
                    let results: Option<String> = r.get(8)?;
                    Ok(FirstSearch {
                        conversation: r.get(0)?,
                        project_path: r.get(1)?,
                        attempt: r.get::<_, i64>(2)?.max(1) as u32,
                        started_at: r.get(3)?,
                        finished_at: r.get(4)?,
                        status: SearchStatus::parse(&status).unwrap_or(SearchStatus::Failed),
                        query: r.get(6)?,
                        coverage: coverage.and_then(|c| serde_json::from_str(&c).ok()),
                        results: results.and_then(|c| serde_json::from_str(&c).ok()),
                        error: r.get(9)?,
                    })
                },
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{Direction, Message};
    use crate::store::RecordContext;
    use std::path::Path;

    fn store() -> Store {
        let inbox = std::env::temp_dir().join(format!("reason-network-inbox-{}", ulid::Ulid::generate()));
        Store::open(Path::new(":memory:"), inbox).unwrap()
    }

    fn opened<'a>(id: &'a str, peer: &'a str) -> NewConversation<'a> {
        NewConversation {
            id,
            team: "acme-id",
            peer_key: peer,
            peer_person: "bob",
            peer_machine: Some("xps"),
            peer_session: "bob/api-codex",
            depth: 0,
            at: 100,
        }
    }

    fn incoming(store: &Store, id: &str) {
        let mut m = Message {
            id: id.into(),
            sent_at: 100,
            ..Message::plain("bob/api-codex", "alex/-lead", "how is the parser going?")
        };
        let context = RecordContext {
            direction: Direction::Incoming,
            team: Some("acme-id".into()),
            sender_machine: Some("xps".into()),
            sender_key: Some("bob-key".into()),
            recipient_machine: Some("mbp".into()),
            requested_recipient: "alex/-lead".into(),
            sender_project: None,
            recipient_project: None,
        };
        store.record(&mut m, false, false, &context).unwrap();
    }

    fn project(name: &str) -> ProjectRef {
        ProjectRef { path: format!("/work/{name}"), name: name.into() }
    }

    /// A conversation is bound to the session that took it all at once: its reception, its state, and each message's
    /// place, status and host session. Not from a state it may not be bound from, for a reception reserved anew or
    /// failed, or with a message that isn't waiting for it (ignored, say): then nothing at all is written.
    #[test]
    fn a_conversation_is_bound_all_at_once_or_not_at_all() {
        let host = super::super::StoredHostSession {
            agent: "claude-code".into(),
            session_id: "7d1f0b4e-2c9a-4e57-8a63-0f5b9d2e1c00".into(),
        };
        let route = super::super::MessageRoute {
            recipient_project: Some("api".into()),
            delivered_session: Some("alex/api-claude-1c00".into()),
            selection: Some("new_session".into()),
            reason: Some(Why::new("new_session", "a reception was started for it")),
        };
        let why = Why::new("new_session", "for alex/api-claude-1c00: a reception was started for it");
        // A conversation of two messages, starting its reception (`starting:01C`).
        let setup = || {
            let s = store();
            for id in ["01C", "01D"] {
                incoming(&s, id);
                s.status(id, "routing", 100, &Why::new("lead_routing", "the desk has it")).unwrap();
            }
            assert!(s.conversation_open(&opened("01C", "bob-key")).unwrap());
            for id in ["01C", "01D"] {
                s.attach_message(id, "01C", 100).unwrap();
            }
            let c = s.conversation("01C").unwrap().unwrap();
            let change = ConvChange { project: Some(&project("api")), ..Default::default() };
            assert!(s.conversation_move("01C", c.rev, ConvState::Starting, &change).unwrap());
            let at = project("api");
            let reserve = NewReception {
                conversation: "01C",
                project: &at,
                agent: "claude-code",
                kind: ReceptionKind::Started,
                start_key: "starting:01C",
                session_key: None,
            };
            assert!(s.reception_reserve(&reserve).unwrap());
            s
        };
        let messages = [
            BoundMessage { id: "01C", route: &route, why: &why },
            BoundMessage { id: "01D", route: &route, why: &why },
        ];
        let bind = |s: &Store, start_key: &str, expect: &[ConvState]| {
            s.reception_bind(&ReceptionBind {
                conversation: "01C",
                expect,
                start_key,
                session_key: "claude-code:7d1f0b4e-2c9a-4e57-8a63-0f5b9d2e1c00",
                native_id: "7d1f0b4e-2c9a-4e57-8a63-0f5b9d2e1c00",
                agent: "claude-code",
                host: &host,
                messages: &messages,
            })
            .unwrap()
        };
        // What is kept of it, to compare: its reception, the conversation (its rev too), and each message's status,
        // place and host session.
        type Snapshot =
            (Reception, Conversation, Vec<(String, Option<String>, Option<super::super::StoredHostSession>)>);
        let snapshot = |s: &Store| -> Snapshot {
            let messages = ["01C", "01D"]
                .iter()
                .map(|id| {
                    let m = s.record_by_id(id).unwrap().unwrap();
                    (m.status, m.delivered_session, s.message_host_session(id, false).unwrap())
                })
                .collect();
            (s.reception("01C").unwrap().unwrap(), s.conversation("01C").unwrap().unwrap(), messages)
        };

        let s = setup();
        let rev = s.conversation("01C").unwrap().unwrap().rev;
        // What came meanwhile changed its rev: no matter.
        s.attach_message("01D", "01C", 200).unwrap();
        assert!(bind(&s, "starting:01C", &[ConvState::Starting]));
        let r = s.reception("01C").unwrap().unwrap();
        assert_eq!((r.state, r.session_key.as_deref()), (ReceptionState::Running, Some(host_key())));
        assert_eq!(r.native_id.as_deref(), Some(host.session_id.as_str()));
        let c = s.conversation("01C").unwrap().unwrap();
        assert_eq!(c.state, ConvState::Bound);
        assert!(c.rev > rev);
        for id in ["01C", "01D"] {
            let m = s.record_by_id(id).unwrap().unwrap();
            assert_eq!((m.status.as_str(), m.delivered_session.as_deref()), ("received", Some("alex/api-claude-1c00")));
            assert_eq!(m.route_reason_code.as_deref(), Some("new_session"));
            assert_eq!(s.message_host_session(id, false).unwrap().as_ref(), Some(&host));
        }

        // Not from a state it may not be bound from.
        let s = setup();
        let before = snapshot(&s);
        assert!(!bind(&s, "starting:01C", &[ConvState::Inbox]));
        assert_eq!(snapshot(&s), before);
        // Not for a reception reserved anew, or failed meanwhile.
        let s = setup();
        let before = snapshot(&s);
        assert!(!bind(&s, "starting:other", &[ConvState::Starting]));
        assert_eq!(snapshot(&s), before);
        let s = setup();
        let failed = ReceptionChange { state: Some(ReceptionState::Failed), ..Default::default() };
        s.reception_update("01C", &failed).unwrap();
        let before = snapshot(&s);
        assert!(!bind(&s, "starting:01C", &[ConvState::Starting]));
        assert_eq!(snapshot(&s), before);
        // Not with a message the person ignored meanwhile: and that one stays ignored.
        let s = setup();
        s.status("01D", "ignored", 300, &Why::new("ignored_by_person", "the person ignored it")).unwrap();
        let before = snapshot(&s);
        assert!(!bind(&s, "starting:01C", &[ConvState::Starting]));
        assert_eq!(snapshot(&s), before);
        assert_eq!(before.2[1].0, "ignored");

        // A session another reception has as its own: an error, nothing written.
        let s = setup();
        s.conversation_open(&opened("01E", "bob-key")).unwrap();
        let at = project("api");
        let other = NewReception {
            conversation: "01E",
            project: &at,
            agent: "claude-code",
            kind: ReceptionKind::Started,
            start_key: "starting:01E",
            session_key: Some(host_key()),
        };
        assert!(s.reception_reserve(&other).unwrap());
        let before = snapshot(&s);
        let taken = s.reception_bind(&ReceptionBind {
            conversation: "01C",
            expect: &[ConvState::Starting],
            start_key: "starting:01C",
            session_key: host_key(),
            native_id: &host.session_id,
            agent: "claude-code",
            host: &host,
            messages: &messages,
        });
        assert!(taken.is_err());
        assert_eq!(snapshot(&s), before);
    }

    fn host_key() -> &'static str {
        "claude-code:7d1f0b4e-2c9a-4e57-8a63-0f5b9d2e1c00"
    }

    /// Every reason the desk gives is unique and is none of the others' codes.
    #[test]
    fn each_desk_reason_is_unique_and_none_is_another_code() {
        for code in LEAD_WHY_CODES {
            assert!(!super::super::WHY_CODES.contains(code), "{code} is in WHY_CODES too");
        }
        let mut codes = LEAD_WHY_CODES.to_vec();
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), LEAD_WHY_CODES.len());
    }

    /// A conversation begins once, by the id of its first message, whatever sends it again; and is kept as begun.
    #[test]
    fn a_conversation_begins_once_by_its_first_message() {
        let s = store();
        assert!(s.conversation_open(&opened("01A", "bob-key")).unwrap());
        assert!(!s.conversation_open(&NewConversation { peer_key: "carol-key", ..opened("01A", "bob-key") }).unwrap());
        let c = s.conversation("01A").unwrap().unwrap();
        assert_eq!((c.state, c.peer_key.as_str(), c.rev, c.last_at), (ConvState::Routing, "bob-key", 0, 100));
        assert_eq!((c.project, c.rounds, c.why), (None, 0, None));
        assert!(s.conversation("01B").unwrap().is_none());
    }

    /// A move is made only on the conversation as it was read: one made on what it was before something else changed
    /// it (another move, a message put in it) changes nothing.
    #[test]
    fn a_move_on_what_a_conversation_was_changes_nothing() {
        let s = store();
        s.conversation_open(&opened("01A", "bob-key")).unwrap();
        incoming(&s, "01A");
        let c = s.conversation("01A").unwrap().unwrap();
        let api = project("api");
        let why = Why::new("lead_only_project", "the only project that takes it");
        let change = ConvChange { project: Some(&api), why: Some(&why), ..Default::default() };
        assert!(s.conversation_move("01A", c.rev, ConvState::Starting, &change).unwrap());
        assert!(!s.conversation_move("01A", c.rev, ConvState::Inbox, &ConvChange::default()).unwrap());
        let c = s.conversation("01A").unwrap().unwrap();
        assert_eq!((c.state, c.rev, c.project.as_ref()), (ConvState::Starting, 1, Some(&api)));
        assert_eq!(c.why.as_ref().map(|w| w.code.as_str()), Some("lead_only_project"));
        // A message put in it moves it on too.
        incoming(&s, "01B");
        assert!(s.attach_message("01B", "01A", 200).unwrap());
        assert!(!s.conversation_move("01A", c.rev, ConvState::Bound, &ConvChange::default()).unwrap());
        let c = s.conversation("01A").unwrap().unwrap();
        assert_eq!((c.rev, c.last_at), (2, 200));
        // What a move leaves out stays as it was.
        assert!(s.conversation_move("01A", c.rev, ConvState::Bound, &ConvChange::default()).unwrap());
        let c = s.conversation("01A").unwrap().unwrap();
        assert_eq!(
            (c.project.as_ref(), c.why.as_ref().map(|w| w.code.as_str())),
            (Some(&api), Some("lead_only_project"))
        );
    }

    /// A message is put in one conversation, once; the desk moves it only from the one it put it in.
    #[test]
    fn a_message_is_in_one_conversation() {
        let s = store();
        for id in ["01A", "01B"] {
            s.conversation_open(&opened(id, "bob-key")).unwrap();
            incoming(&s, id);
        }
        assert!(s.attach_message("01A", "01A", 100).unwrap());
        assert!(!s.attach_message("01A", "01B", 100).unwrap());
        assert_eq!(s.conversation_of("01A").unwrap().as_deref(), Some("01A"));
        assert!(s.attach_message("01B", "01B", 150).unwrap());
        assert!(!s.move_message("01B", "01X", "01A", 150).unwrap());
        assert!(s.move_message("01B", "01B", "01A", 150).unwrap());
        let ids: Vec<String> = s.conversation_records("01A").unwrap().into_iter().map(|r| r.message.id).collect();
        assert_eq!(ids, ["01A", "01B"]);
        assert!(s.conversation_records("01B").unwrap().is_empty());
        assert_eq!(s.conversation_of("nothing").unwrap(), None);
    }

    /// What a message without a reply id may follow: the same machine's conversations that are still going, lately.
    #[test]
    fn open_conversations_are_the_same_machines_and_still_going() {
        let s = store();
        s.conversation_open(&opened("01A", "bob-key")).unwrap();
        s.conversation_open(&NewConversation { at: 300, ..opened("01B", "bob-key") }).unwrap();
        s.conversation_open(&NewConversation { at: 300, ..opened("01C", "carol-key") }).unwrap();
        s.conversation_open(&NewConversation { at: 300, ..opened("01D", "bob-key") }).unwrap();
        let d = s.conversation("01D").unwrap().unwrap();
        s.conversation_move("01D", d.rev, ConvState::Failed, &ConvChange::default()).unwrap();
        let ids = |since| -> Vec<String> {
            s.open_conversations("acme-id", "bob-key", since).unwrap().into_iter().map(|c| c.id).collect()
        };
        assert_eq!(ids(0), ["01B", "01A"]);
        assert_eq!(ids(200), ["01B"]);
        assert!(s.open_conversations("other-team", "bob-key", 0).unwrap().is_empty());
        let waiting = s.conversations_in(&[ConvState::Routing], Some(200)).unwrap();
        assert_eq!(waiting.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["01A"]);
        assert_eq!(s.conversations_in(&[ConvState::Failed], None).unwrap().len(), 1);
    }

    /// Steps are kept once each, with the projects offered: the latest offer is what an answer is read against.
    #[test]
    fn steps_are_kept_once_and_the_latest_offer_is_read_back() {
        let s = store();
        s.conversation_open(&opened("01A", "bob-key")).unwrap();
        assert_eq!(s.last_offer("01A").unwrap(), None);
        let offer = |n: u32, name: &str| ProjectOption {
            n,
            path: format!("/work/{name}"),
            name: name.into(),
            line: format!("{name}: what it is"),
        };
        let first = [offer(1, "api"), offer(2, "web")];
        let step = |kind, message_id, options: &'static [ProjectOption]| NewStep {
            conversation: "01A",
            kind,
            message_id,
            options,
            decision: None,
            at: 1,
        };
        assert!(s.conversation_step(&step(StepKind::Request, Some("01A"), &[])).unwrap());
        assert!(!s.conversation_step(&step(StepKind::Request, Some("01A"), &[])).unwrap());
        let first: &'static [ProjectOption] = Box::leak(Box::new(first));
        assert!(s.conversation_step(&step(StepKind::Clarify, Some("01L1"), first)).unwrap());
        let second: &'static [ProjectOption] = Box::leak(Box::new([offer(1, "web")]));
        assert!(s.conversation_step(&step(StepKind::Clarify, Some("01L2"), second)).unwrap());
        let decision = serde_json::json!({ "verdict": "project", "id": "p1" });
        let decided = NewStep { decision: Some(&decision), ..step(StepKind::Decision, None, &[]) };
        assert!(s.conversation_step(&decided).unwrap());
        assert_eq!(s.last_offer("01A").unwrap().unwrap(), second);
        let steps = s.conversation_steps("01A").unwrap();
        let kinds: Vec<StepKind> = steps.iter().map(|s| s.kind).collect();
        assert_eq!(kinds, [StepKind::Request, StepKind::Clarify, StepKind::Clarify, StepKind::Decision]);
        assert_eq!(steps[1].options, first);
        assert_eq!(steps[3].decision.as_ref(), Some(&decision));
    }

    /// One reservation of a conversation's reception wins; another may take its place only once it failed. It is found
    /// by the key it starts with until its session's own is known, then by that.
    #[test]
    fn one_reception_per_conversation_found_by_its_keys() {
        let s = store();
        let api = project("api");
        let reserve = |start_key| NewReception {
            conversation: "01A",
            project: &api,
            agent: "codex",
            kind: ReceptionKind::Started,
            start_key,
            session_key: None,
        };
        assert!(s.reception_reserve(&reserve("starting:01A")).unwrap());
        assert!(!s.reception_reserve(&reserve("starting:01B")).unwrap());
        let r = s.reception("01A").unwrap().unwrap();
        assert_eq!((r.state, r.start_key.as_str(), r.session_key), (ReceptionState::Reserved, "starting:01A", None));
        assert_eq!(s.reception_by_key("starting:01A").unwrap().unwrap().conversation, "01A");
        s.reception_update(
            "01A",
            &ReceptionChange {
                state: Some(ReceptionState::Running),
                session_key: Some("codex:t1"),
                native_id: Some("t1"),
                started_at: Some(5),
                ..Default::default()
            },
        )
        .unwrap();
        let r = s.reception_by_key("codex:t1").unwrap().unwrap();
        assert_eq!((r.state, r.native_id.as_deref(), r.started_at), (ReceptionState::Running, Some("t1"), Some(5)));
        assert!(s.reception_by_key("starting:01A").unwrap().is_none(), "known by its session's key once it has one");
        assert!(!s.reception_reserve(&reserve("starting:01C")).unwrap());
        s.reception_update(
            "01A",
            &ReceptionChange { state: Some(ReceptionState::Failed), error: Some("it ended"), ..Default::default() },
        )
        .unwrap();
        // Failed: the person starting one from their inbox takes its place, afresh.
        let person = NewReception { kind: ReceptionKind::Person, agent: "claude-code", ..reserve("starting:01D") };
        assert!(s.reception_reserve(&person).unwrap());
        let r = s.reception("01A").unwrap().unwrap();
        assert_eq!(
            (r.kind, r.agent.as_str(), r.state),
            (ReceptionKind::Person, "claude-code", ReceptionState::Reserved)
        );
        assert_eq!((r.session_key, r.native_id, r.error, r.started_at), (None, None, None, None));
    }

    /// A first search that failed is never kept as one that found nothing; one begun again (after a restart) is a new
    /// attempt, and the old attempt's end changes nothing.
    #[test]
    fn a_first_search_keeps_empty_failed_and_partial_apart() {
        let s = store();
        assert_eq!(s.first_search_begin("01A", "/work/api", "how is the parser going?").unwrap(), 1);
        let running = s.first_search("01A").unwrap().unwrap();
        assert_eq!((running.status, running.finished_at), (SearchStatus::Running, None));
        assert_eq!(s.first_search_begin("01A", "/work/api", "how is the parser going?").unwrap(), 2);
        let coverage = serde_json::json!({ "worktrees": 2, "codex": 3, "claude": 1, "failed": [] });
        assert!(!s.first_search_end("01A", 1, SearchStatus::Empty, Some(&coverage), None, None).unwrap());
        assert!(
            s.first_search_end("01A", 2, SearchStatus::Failed, None, None, Some("couldn't read ~/.codex")).unwrap()
        );
        let f = s.first_search("01A").unwrap().unwrap();
        assert_eq!(
            (f.attempt, f.status, f.error.as_deref()),
            (2, SearchStatus::Failed, Some("couldn't read ~/.codex"))
        );
        assert!(f.finished_at.is_some());
        assert!(s.first_search_end("01A", 2, SearchStatus::Running, None, None, None).is_err());
        assert_eq!(s.first_search_begin("01A", "/work/api", "again").unwrap(), 3);
        let results = serde_json::json!({ "hits": [{ "ref": "codex:t1#12" }] });
        s.first_search_end("01A", 3, SearchStatus::Partial, Some(&coverage), Some(&results), None).unwrap();
        let f = s.first_search("01A").unwrap().unwrap();
        assert_eq!(
            (f.status, f.coverage, f.results, f.error),
            (SearchStatus::Partial, Some(coverage), Some(results), None)
        );
    }

    /// A session a reception was started for is that one reception's; one the person handed conversations to (assigned)
    /// may have several, and is found as the reception it is when it is one.
    #[test]
    fn a_session_is_one_receptions_own_but_may_be_handed_several() {
        let s = store();
        let api = project("api");
        let reserve = |conversation, kind, session_key| NewReception {
            conversation,
            project: &api,
            agent: "codex",
            kind,
            start_key: "starting:x",
            session_key: Some(session_key),
        };
        assert!(s.reception_reserve(&reserve("01A", ReceptionKind::Assigned, "codex:work")).unwrap());
        assert!(s.reception_reserve(&reserve("01B", ReceptionKind::Assigned, "codex:work")).unwrap());
        assert_eq!(s.reception_by_key("codex:work").unwrap().unwrap().kind, ReceptionKind::Assigned);
        assert!(s.reception_reserve(&reserve("01C", ReceptionKind::Started, "codex:r1")).unwrap());
        assert!(
            s.reception_reserve(&reserve("01D", ReceptionKind::Started, "codex:r1")).is_err(),
            "one reception's own"
        );
        // One handed to a reception's session too: found as the reception.
        assert!(s.reception_reserve(&reserve("01E", ReceptionKind::Assigned, "codex:r1")).unwrap());
        let r = s.reception_by_key("codex:r1").unwrap().unwrap();
        assert_eq!((r.conversation.as_str(), r.kind), ("01C", ReceptionKind::Started));
    }

    /// A message's role is the first step that names it.
    #[test]
    fn a_messages_role_is_the_first_step_naming_it() {
        let s = store();
        let step = |kind, message_id| NewStep {
            conversation: "01A",
            kind,
            message_id: Some(message_id),
            options: &[],
            decision: None,
            at: 1,
        };
        s.conversation_step(&step(StepKind::Request, "01A")).unwrap();
        s.conversation_step(&step(StepKind::ClarifyAnswer, "01B")).unwrap();
        s.conversation_step(&step(StepKind::Decision, "01B")).unwrap();
        assert_eq!(s.message_role("01A").unwrap(), Some(StepKind::Request));
        assert_eq!(s.message_role("01B").unwrap(), Some(StepKind::ClarifyAnswer));
        assert_eq!(s.message_role("01C").unwrap(), None);
    }

    /// What is kept stays kept when the database is opened again.
    #[test]
    fn conversations_receptions_and_searches_last_across_a_restart() {
        let dir = std::env::temp_dir().join(format!("reason-network-conversations-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("db.sqlite");
        {
            let s = Store::open(&path, dir.join("inbox")).unwrap();
            s.conversation_open(&opened("01A", "bob-key")).unwrap();
            incoming(&s, "01A");
            s.attach_message("01A", "01A", 100).unwrap();
            let api = project("api");
            let c = s.conversation("01A").unwrap().unwrap();
            let change = ConvChange { project: Some(&api), rounds: Some(1), ..Default::default() };
            s.conversation_move("01A", c.rev, ConvState::Clarifying, &change).unwrap();
            let reserve = NewReception {
                conversation: "01A",
                project: &api,
                agent: "codex",
                kind: ReceptionKind::Started,
                start_key: "starting:01A",
                session_key: None,
            };
            s.reception_reserve(&reserve).unwrap();
            s.first_search_begin("01A", &api.path, "q").unwrap();
        }
        let s = Store::open(&path, dir.join("inbox")).unwrap();
        let c = s.conversation("01A").unwrap().unwrap();
        assert_eq!((c.state, c.rounds, c.project.map(|p| p.name)), (ConvState::Clarifying, 1, Some("api".into())));
        assert_eq!(s.conversation_of("01A").unwrap().as_deref(), Some("01A"));
        assert_eq!(s.reception("01A").unwrap().unwrap().state, ReceptionState::Reserved);
        assert_eq!(s.first_search("01A").unwrap().unwrap().status, SearchStatus::Running);
        drop(s);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// States read back as they were written, and each says what the desk does with it.
    #[test]
    fn states_read_back_and_say_what_the_desk_does_with_them() {
        for s in ConvState::ALL {
            assert_eq!(ConvState::parse(s.as_str()), Some(s));
            assert!(s.is_open() != s.is_over(), "{s:?} is either still going or over");
        }
        assert!(ConvState::Routing.with_desk() && ConvState::Clarifying.with_desk());
        assert!(!ConvState::Inbox.with_desk() && !ConvState::Bound.with_desk());
        assert_eq!(ConvState::parse("later"), None);
    }
}
