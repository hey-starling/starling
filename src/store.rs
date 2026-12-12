//! SQLite: messages, and the sessions this machine has seen: live ones, ones gone for less than a day, and the
//! person's own mailboxes (`cli`, such as `terminal`). Files that came with messages are saved in the inbox folder, one
//! folder per message, and go with their message.

use crate::{
    files,
    proto::{
        Attachment, DayCount, Direction, Message, MessageFilter, MessageParty, MessageRecord, MessageStatus,
        RecordedAttachment, Tier,
    },
};
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

mod automations;
mod boards;
pub use boards::{BoardEventInput, NewBoard};
mod conversations;
pub use conversations::*;
mod notifications;
pub use notifications::NotificationChannel;

pub struct Store {
    db: Connection,
    inbox: PathBuf,
}

/// Who sent a message from where, as recorded (`Store::sender`).
#[derive(Debug, Clone, PartialEq)]
pub struct Sender {
    /// Sent from here: only this machine's own clients make these.
    pub outgoing: bool,
    pub person: Option<String>,
    /// The machine's name: its own choice, which another teammate's may share.
    pub machine: Option<String>,
    /// The machine's key (`RecordContext::sender_key`).
    pub key: Option<String>,
}

/// Supplied by the daemon, rather than trusted from a peer. Projects remain optional until project routing fills them.
pub struct RecordContext {
    pub direction: Direction,
    pub team: Option<String>,
    pub sender_machine: Option<String>,
    /// The key of the machine it was sent from, as its connection proved it (this machine's for what is sent here);
    /// `None`: not known. Unlike its name (`sender_machine`), which two teammates' machines may share, no other
    /// machine has it.
    pub sender_key: Option<String>,
    pub recipient_machine: Option<String>,
    pub requested_recipient: String,
    pub sender_project: Option<String>,
    pub recipient_project: Option<String>,
}

/// The routing layer can fill or replace these without changing the address originally requested.
#[derive(Default)]
pub struct MessageRoute {
    pub recipient_project: Option<String>,
    pub delivered_session: Option<String>,
    pub selection: Option<String>,
    pub reason: Option<Why>,
}

/// A native conversation recorded locally, independent of mutable message addresses and reply routing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredHostSession {
    pub agent: String,
    pub session_id: String,
}

/// Metadata that must survive a crash together with an accepted local send.
pub struct SendAcceptance<'a> {
    pub sender: &'a str,
    pub host: Option<&'a StoredHostSession>,
    pub outbox: Option<(&'a str, &'a Message)>,
}

/// Why a message went where it did, or a step in its timeline: in English, as agents, senders and the record's text
/// have it, and as a stable code with what fills it in, which the GUI words for people.
#[derive(Debug, Clone, PartialEq)]
pub struct Why {
    pub code: &'static str,
    pub args: BTreeMap<&'static str, String>,
    pub text: String,
}

/// Every code a [`Why`] has. Records keep them as stable codes, so they stay as they are:
/// a new reason gets a new code.
pub const WHY_CODES: &[&str] = &[
    // Why a message went to a session, or to the inbox; also its timeline's steps.
    "reply",
    "reply_waiting",
    "reply_inbox",
    "only_session",
    "no_session",
    "no_other_session",
    "choosing",
    "picking",
    "pick_off",
    "no_picker",
    "not_picked",
    "project_gone",
    "model_picked",
    "model_unsure",
    "model_none_fits",
    "model_failed",
    "model_timeout",
    "no_candidates",
    "picked_gone",
    "picked_instead",
    "picked_stuck",
    "thread",
    "new_session",
    "new_session_thread",
    "new_session_resumed",
    "new_session_busy",
    "new_session_limit",
    "new_session_from_started",
    "new_session_resume_limit",
    "new_session_no_agent",
    "new_session_failed",
    "explicit_session",
    "manual",
    "manual_new_session",
    "manual_resumed",
    "assigned_thread",
    "inbox_thread",
    "person_thread",
    "expired_notice",
    "sender_notice",
    "output_reply_found",
    "sent_from_output",
    "output_reply_failed",
    // The other steps of its timeline.
    "recorded",
    "send_accepted",
    "held_for_approval",
    "reply_received",
    "reply_sent",
    "person_replied",
    "approved",
    "person_rejected",
    "held_files_expired",
    "held_expired",
    "peer_approved",
    "peer_rejected",
    "peer_ignored",
    "send_gave_up",
    "peer_received",
    "peer_inbox",
    "peer_held",
    "peer_refused",
    "peer_skipped",
    "peer_unanswered",
    "peer_handed",
    "peer_seen",
    "peer_replied",
    "peer_turn_failed",
    "peer_expired",
    "notified",
    "not_notified",
    "feishu_notified",
    "feishu_failed",
    "notification_peerly",
    "local_accepted",
    "refused_by_person",
    "refused_unknown",
    "refused_by_project",
    "refused_loop",
    "too_many_pairs",
    "refused_group",
    "refused_files",
    "handed_push",
    "handed_pull",
    "handed_hook",
    "handed_listen",
    "read_by_listen",
    "handed_by_client",
    "handed_new_session",
    "handed_resumed_session",
    "handed_socket",
    "handed_queue",
    "handed_inbox_api",
    "held_by_claude",
    "seen_in_transcript",
    "stop_reminder",
    "dropped_by_claude",
    "session_gone",
    "session_offline",
    "session_archived",
    // Mail for a session that is offline (`Daemon::to_offline`): resumed for it, a session started in its place, or
    // in the inbox; and why it couldn't be resumed.
    "session_resumed",
    "session_instead",
    "session_resume_failed",
    "session_resume_unsupported",
    "codex_archived",
    "agy_archived",
    "session_folder_gone",
    "session_not_resumable",
    "new_session_off",
    "turn_failed",
    "handing_again",
    "retry_gave_up",
    "retry_session_gone",
    "system_notice",
    "peer_notice",
    "not_taken",
    "assigned_by_person",
    "ignored_by_person",
];

impl Why {
    pub fn new(code: &'static str, text: impl Into<String>) -> Self {
        debug_assert!(
            WHY_CODES.contains(&code) || LEAD_WHY_CODES.contains(&code),
            "{code} isn't in WHY_CODES or LEAD_WHY_CODES"
        );
        Why { code, args: BTreeMap::new(), text: text.into() }
    }

    pub fn with(mut self, name: &'static str, value: impl ToString) -> Self {
        self.args.insert(name, value.to_string());
        self
    }

    fn args_json(&self) -> Option<String> {
        (!self.args.is_empty()).then(|| serde_json::to_string(&self.args).expect("strings serialize"))
    }
}

/// A message between a session here and a teammate's (`Store::exchanges`).
#[derive(Debug, Clone, PartialEq)]
pub struct Exchange {
    /// The session here, by its address.
    pub session: String,
    /// It wrote to them; else it was handed their message.
    pub wrote: bool,
    pub at: i64,
    pub body: String,
}

/// What the `files` column keeps of a message's files: their folder in the inbox folder, named by an id made here
/// (never the sender's message id, which a teammate could pick to name another's folder, in another case, or a device
/// name), their size, and their names as saved (and their text while the message is held).
#[derive(Serialize, Deserialize)]
struct Kept {
    dir: String,
    bytes: usize,
    files: Vec<Attachment>,
}

/// What [`Store::count`] counts: a message a session here sent, once the receiving machine took it, or one that reached
/// a mailbox here (counted by whoever stores it, or once approved if it was held).
#[derive(Clone, Copy)]
pub enum Counted {
    Sent,
    Received,
}

/// The days whose message counts are shown: today, the six before it, and tomorrow (SQLite date modifiers).
const COUNTS_FROM: &str = "-6 days";
const COUNTS_TO: &str = "+1 day";
/// Days of counts kept: the last ones started, in the order they started rather than by date, so a clock that jumps
/// doesn't push out the real ones.
const COUNTS_KEPT: i64 = 8;

/// A held message that can't be approved now, and why (it stays held).
pub type Unsaved = (String, String);

/// What a session's hooks last said (`Store::hooked`): its agent's process, when, whether mid-turn, and whether they
/// were its agent's own (not something else vouching that it is alive).
#[derive(Debug, Clone, PartialEq)]
pub struct Hooked {
    /// Its agent's process; `None` for a mailbox (`listen`), which has none of its own.
    pub pid: Option<u32>,
    pub at: i64,
    pub busy: bool,
    pub host: bool,
}

#[derive(Debug, Clone)]
pub struct Remembered {
    pub name: String,
    pub key: String,
    pub agent: String,
    pub cwd: String,
    pub repo: Option<String>,
    pub branch: Option<String>,
    pub doing: Option<String>,
    pub tier: Tier,
    pub last_seen: i64,
    /// The other folders its agent works in, besides `cwd`: it is on the network only while all of them are in
    /// registered projects.
    pub dirs: Vec<String>,
}

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
CREATE TABLE IF NOT EXISTS messages (
    id TEXT PRIMARY KEY,
    sender TEXT NOT NULL,
    sender_agent TEXT,
    sender_repo TEXT,
    recipient TEXT NOT NULL,
    via TEXT,
    reply_to TEXT,
    body TEXT NOT NULL,
    wake INTEGER NOT NULL,
    sent_at INTEGER NOT NULL,
    read_at INTEGER,
    held INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS messages_unread ON messages (recipient, read_at);
CREATE TABLE IF NOT EXISTS outbox (
    id TEXT PRIMARY KEY,
    target TEXT NOT NULL,
    msg TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS message_status (
    seq INTEGER PRIMARY KEY,
    message_id TEXT NOT NULL,
    status TEXT NOT NULL,
    at INTEGER NOT NULL,
    evidence TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS message_status_message ON message_status (message_id, seq);
CREATE INDEX IF NOT EXISTS message_status_at ON message_status (at);
CREATE TABLE IF NOT EXISTS kv (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS send_keys (
    key TEXT PRIMARY KEY,
    fingerprint TEXT NOT NULL,
    nonce TEXT NOT NULL,
    receipt TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS send_keys_created_at ON send_keys(created_at);
CREATE TABLE IF NOT EXISTS sessions (
    name TEXT PRIMARY KEY,
    key TEXT NOT NULL,
    agent TEXT NOT NULL,
    cwd TEXT NOT NULL,
    repo TEXT,
    branch TEXT,
    doing TEXT,
    tier TEXT NOT NULL,
    last_seen INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS sessions_key ON sessions (key);
CREATE TABLE IF NOT EXISTS session_names (
    name TEXT PRIMARY KEY,
    key TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS session_names_key ON session_names (key);
CREATE TABLE IF NOT EXISTS counts (
    day TEXT PRIMARY KEY,
    sent INTEGER NOT NULL DEFAULT 0,
    received INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS desktop_reminders (
    message_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    via TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (message_id, reason)
) WITHOUT ROWID;
";

/// How long a write waits for the database while another process holds it, before it fails.
pub const LOCK_WAIT: Duration = Duration::from_secs(5);
/// The same, for work that is tried again if it fails (see `Daemon::inner_briefly`).
pub const BRIEF_LOCK_WAIT: Duration = Duration::from_secs(1);

thread_local! {
    /// How long a write on this thread waits for the database while another process holds it (`wait_for_locks`).
    static LOCK_WAIT_HERE: Cell<Duration> = const { Cell::new(LOCK_WAIT) };
    /// When this thread's write started waiting.
    static WAITING_SINCE: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// SQLite's busy handler for the daemon's connection, in place of its busy timeout: waits, in steps that lengthen as
/// SQLite's own do, until this thread's wait has passed (by the clock: sleeps run long), each step out of the async
/// runtime's way (`util::blocking`), so a write that waits on another process doesn't hold up the tasks queued behind
/// it on the same worker.
fn wait_for_lock(attempt: i32) -> bool {
    let now = Instant::now();
    if attempt == 0 {
        WAITING_SINCE.set(Some(now));
    }
    let left = LOCK_WAIT_HERE.get().saturating_sub(now - WAITING_SINCE.get().unwrap_or(now));
    if left.is_zero() {
        return false;
    }
    let step = Duration::from_millis(match attempt {
        0..=2 => 1,
        3..=5 => 5,
        6..=9 => 10,
        _ => 25,
    });
    crate::util::blocking(|| std::thread::sleep(step.min(left)));
    true
}

/// How long a message waits in the outbox for its machine before it is given up on.
const OUTBOX_WEEK: i64 = 7 * 86_400_000;

const MESSAGE_COLS: &str =
    "id, sender, sender_agent, sender_repo, recipient, via, reply_to, body, wake, sent_at, approval, files, board_id";
/// What the person's inbox holds: messages to a project here that no session took, from a teammate or from a session
/// here (kept on this machine).
/// Mail to a session that it hasn't taken yet (`recipient = ?1`, its address): not read, nor held for the person, nor
/// ended, nor in the person's inbox or being placed, which is no session's whatever it is addressed to.
const UNREAD: &str = "recipient = ?1 AND read_at IS NULL AND held = 0
    AND local_delivery = 1 AND status NOT IN ('expired', 'rejected', 'inbox', 'routing', 'ignored')";
const IN_INBOX: &str = "status = 'inbox' AND delivered_session IS NULL
    AND (direction = 'incoming' OR (local_delivery = 1 AND sender_machine IS recipient_machine))";
const SESSION_COLS: &str = "name, key, agent, cwd, repo, branch, doing, tier, last_seen, dirs";
/// When a held message was placed on hold here (falling back to `sent_at` if no `held` timeline row exists).
const HELD_AT_SQL: &str =
    "COALESCE((SELECT MIN(at) FROM message_status s WHERE s.message_id = m.id AND s.status = 'held'), m.sent_at)";

fn held_cutoff(now: i64) -> i64 {
    now - files::KEEP_HELD_MS
}

fn write_check(db: &mut Connection) -> rusqlite::Result<()> {
    // Commit a real main-database write: opening or rolling back a transaction can miss storage failures.
    // Keep the header value unchanged, and hold the write lock while reading it so another writer isn't overwritten.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    tx.pragma_update(None, "user_version", version)?;
    tx.commit()
}

impl Store {
    /// Checks an existing database without creating it or changing its contents.
    pub fn check_writable(path: &Path) -> Result<()> {
        let check = || {
            let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            write_check(&mut db)
        };
        check().with_context(|| format!("database {} is not writable", path.display()))
    }

    /// The database at `path`, and the folder `inbox` that messages' files are saved in.
    pub fn open(path: &Path, inbox: PathBuf) -> Result<Self> {
        let mut db = Connection::open(path).with_context(|| format!("opening database {}", path.display()))?;
        if db.is_readonly(rusqlite::MAIN_DB)? {
            anyhow::bail!("database {} is not writable: SQLite opened it read-only", path.display());
        }
        db.busy_handler(Some(wait_for_lock))?;
        db.execute_batch(SCHEMA)?;
        // Deleted rows are overwritten, not just let go (see `scrub`).
        db.execute_batch("PRAGMA secure_delete = ON;")?;
        // Added in 0.10.7.
        if !db.prepare("SELECT 1 FROM pragma_table_info('messages') WHERE name = 'approval'")?.exists([])? {
            db.execute("ALTER TABLE messages ADD COLUMN approval TEXT", [])?;
        }
        // Added with files: their names, and their text while the message is held (once saved, it is in the inbox
        // folder instead).
        if !db.prepare("SELECT 1 FROM pragma_table_info('messages') WHERE name = 'files'")?.exists([])? {
            db.execute("ALTER TABLE messages ADD COLUMN files TEXT", [])?;
        }
        for (name, ty) in [
            ("direction", "TEXT NOT NULL DEFAULT 'incoming'"),
            ("local_delivery", "INTEGER NOT NULL DEFAULT 1"),
            ("sender_team", "TEXT"),
            ("sender_person", "TEXT"),
            ("sender_machine", "TEXT"),
            ("sender_key", "TEXT"),
            ("sender_project", "TEXT"),
            ("sender_session", "TEXT"),
            ("requested_recipient", "TEXT"),
            ("recipient_person", "TEXT"),
            ("recipient_machine", "TEXT"),
            ("recipient_project", "TEXT"),
            ("recipient_session", "TEXT"),
            ("delivered_session", "TEXT"),
            ("selection", "TEXT"),
            ("selection_reason", "TEXT"),
            ("delivery_method", "TEXT"),
            ("status", "TEXT NOT NULL DEFAULT 'received'"),
            ("root_id", "TEXT"),
            ("attachments", "TEXT NOT NULL DEFAULT '[]'"),
            ("route_reason_code", "TEXT"),
            ("route_reason_args", "TEXT"),
            // What to expect of it while it is delivered and not read yet (`progress::EXPECT`).
            ("expect", "TEXT"),
            // Taken by a session with no tool to answer with (`progress::Progress::no_reply`).
            ("no_reply", "INTEGER NOT NULL DEFAULT 0"),
            // Sent from here and waiting in its person's inbox there: why, as that machine says (`progress::WHY`).
            ("peer_why", "TEXT"),
            // Latest actual route: this machine's clock locally, the receiving machine's on remote mail.
            ("session_at", "INTEGER NOT NULL DEFAULT 0"),
            // Unknown older links and links inferred by the receiver cannot suppress a Stop reminder.
            ("reply_from_sender", "INTEGER NOT NULL DEFAULT 0"),
            // Sent by a session here: which (its key), so what answers it finds it by any name (`sent_from_session`).
            ("sender_session_key", "TEXT"),
            ("sender_host_session", "TEXT"),
            ("receiver_host_session", "TEXT"),
            // The original target's agent when its unread mail moves to the person's inbox.
            ("inbox_agent", "TEXT"),
            ("desktop_seen_seq", "INTEGER NOT NULL DEFAULT 0"),
            // Its sender asked it to pop up for its person (`Message::notify`): Reason's desktop reminds them of it.
            ("notify", "INTEGER NOT NULL DEFAULT 0"),
            // Optional one-line plain-text summary for people (`Message::summary`).
            ("summary", "TEXT"),
            // Sent from the prompt box (`Request::Send::typed`): the sending session's model never saw it.
            ("typed", "INTEGER NOT NULL DEFAULT 0"),
            // Optional collaboration board id (`Message::board_id`).
            ("board_id", "TEXT"),
        ] {
            if !db.prepare("SELECT 1 FROM pragma_table_info('messages') WHERE name = ?1")?.exists([name])? {
                db.execute(&format!("ALTER TABLE messages ADD COLUMN {name} {ty}"), [])?;
            }
        }
        // Added with codes for people: older entries keep only their text.
        for name in ["evidence_kind", "evidence_args"] {
            if !db.prepare("SELECT 1 FROM pragma_table_info('message_status') WHERE name = ?1")?.exists([name])? {
                db.execute(&format!("ALTER TABLE message_status ADD COLUMN {name} TEXT"), [])?;
            }
        }
        // Added with projects: a session's other folders, as JSON.
        if !db.prepare("SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'dirs'")?.exists([])? {
            db.execute("ALTER TABLE sessions ADD COLUMN dirs TEXT NOT NULL DEFAULT '[]'", [])?;
        }
        // How long a message has waited in the outbox, by a clock that doesn't jump (see `outbox_waited`). Older engines
        // name their columns, and leave it at 0.
        if !db.prepare("SELECT 1 FROM pragma_table_info('outbox') WHERE name = 'waited'")?.exists([])? {
            db.execute("ALTER TABLE outbox ADD COLUMN waited INTEGER NOT NULL DEFAULT 0", [])?;
        }
        // Added so a restart keeps the sessions known through hooks: what their hooks last said (`hooked`).
        for (name, ty) in [("pid", "INTEGER"), ("hooked_at", "INTEGER"), ("busy", "INTEGER"), ("host", "INTEGER")] {
            if !db.prepare("SELECT 1 FROM pragma_table_info('sessions') WHERE name = ?1")?.exists([name])? {
                db.execute(&format!("ALTER TABLE sessions ADD COLUMN {name} {ty}"), [])?;
            }
        }
        // Hook installation survives a Codex app-server restart; it is separate from a hook's current liveness.
        if !db.prepare("SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'has_hooks'")?.exists([])? {
            let tx = db.unchecked_transaction()?;
            tx.execute("ALTER TABLE sessions ADD COLUMN has_hooks INTEGER NOT NULL DEFAULT 0", [])?;
            tx.execute("UPDATE sessions SET has_hooks = 1 WHERE agent = 'codex' AND host = 1", [])?;
            tx.commit()?;
        }
        db.execute_batch(
            "CREATE INDEX IF NOT EXISTS messages_thread ON messages (root_id, sent_at, id);
             CREATE INDEX IF NOT EXISTS messages_time ON messages (sent_at, id);
             CREATE INDEX IF NOT EXISTS messages_history ON messages (direction, sent_at, id);
             CREATE INDEX IF NOT EXISTS messages_sender ON messages (sender_person, sender_session, sender_machine);
             CREATE INDEX IF NOT EXISTS messages_recipient ON messages (recipient_person, recipient_session, recipient_machine);",
        )?;
        // Added with the front desk: conversations, their receptions and first searches.
        conversations::migrate(&db)?;
        // Added with Phase 2 collaboration boards.
        boards::migrate(&db)?;
        automations::migrate(&db)?;
        write_check(&mut db).with_context(|| format!("database {} is not writable", path.display()))?;
        // Only this user reads it, like machine.key: it holds the team link. (SQLite gives the log files the mode the
        // database has, but older installs made them with the default.)
        #[cfg(unix)]
        for suffix in ["", "-wal", "-shm"] {
            let mut p = path.as_os_str().to_owned();
            p.push(suffix);
            let p = PathBuf::from(p);
            if p.exists() {
                crate::util::chmod(&p, 0o600)?;
            }
        }
        Ok(Store { db, inbox })
    }

    /// Another connection to the database at `path`, made by `open`, only for reading. In WAL mode a write another
    /// process holds doesn't hold it up, and each read sees every transaction committed before it starts (this daemon's
    /// own writes too, once they return). None for a database in memory, which no other connection sees.
    pub fn reader(path: &Path, inbox: PathBuf) -> Result<Option<Self>> {
        if path == Path::new(":memory:") {
            return Ok(None);
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI;
        let mut db = Connection::open_with_flags(path, flags)?;
        // A read hardly ever waits in WAL (while the log is recovered, say), but then out of the runtime's way too.
        db.busy_handler(Some(wait_for_lock))?;
        Ok(Some(Store { db, inbox }))
    }

    /// Runs `read`, however many queries it makes, on one snapshot of the database: a read transaction, which WAL keeps
    /// fixed from its first query to its end while writes go on. (Each query on its own sees the latest, so a list
    /// picked by one and filled in by the next could mix two.)
    pub fn snapshot<T>(&self, read: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        let tx = self.db.unchecked_transaction()?;
        let out = read(self);
        tx.rollback()?;
        out
    }

    pub fn inbox_dir(&self) -> &Path {
        &self.inbox
    }

    /// Where the bytes of files on their way are kept, by their hash: beside the folders of those that came.
    pub fn blobs(&self) -> PathBuf {
        self.inbox.join(files::BLOBS)
    }

    /// A folder named in the `files` column: only one of the ids made here (a ULID), so always just inside the inbox.
    fn dir(&self, kept: &Kept) -> Option<PathBuf> {
        ulid::Ulid::from_string(&kept.dir)
            .ok()
            .filter(|u| u.to_string() == kept.dir)
            .map(|_| self.inbox.join(&kept.dir))
    }

    fn kept(&self, id: &str) -> Result<Option<Kept>> {
        let col: Option<Option<String>> =
            self.db.query_row("SELECT files FROM messages WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        Ok(col.flatten().and_then(|c| serde_json::from_str(&c).ok()))
    }

    /// Stores a message; false if one with this id is already here (a retried delivery). Unless it is held, its files
    /// are saved in a new folder of their own first, and `m` then lists them by path.
    #[cfg(test)]
    pub fn insert(&self, m: &mut Message, held: bool) -> Result<bool> {
        let context = RecordContext {
            direction: Direction::Incoming,
            team: None,
            sender_machine: None,
            sender_key: None,
            recipient_machine: None,
            requested_recipient: m.to.clone(),
            sender_project: m.from_repo.clone(),
            recipient_project: None,
        };
        self.record(m, held, true, &context)
    }

    /// A durable record with sender-supplied reply links.
    /// Remote outgoing messages keep a manifest, without duplicating payloads held in the outbox.
    pub fn record(&self, m: &mut Message, held: bool, local_delivery: bool, context: &RecordContext) -> Result<bool> {
        let reply_from_sender = m.reply_to.is_some();
        self.record_with_reply_source(m, held, local_delivery, context, reply_from_sender)
    }

    /// Records whether the sender supplied the reply link. A false value preserves historical inferred links.
    pub fn record_with_reply_source(
        &self,
        m: &mut Message,
        held: bool,
        local_delivery: bool,
        context: &RecordContext,
        reply_from_sender: bool,
    ) -> Result<bool> {
        self.record_with_acceptance(m, held, local_delivery, context, reply_from_sender, None)
    }

    /// Sender identity, local acceptance and any remote retry queue commit with the message.
    pub fn record_with_acceptance(
        &self,
        m: &mut Message,
        held: bool,
        local_delivery: bool,
        context: &RecordContext,
        reply_from_sender: bool,
        acceptance: Option<SendAcceptance<'_>>,
    ) -> Result<bool> {
        if self.has(&m.id)? {
            return Ok(false);
        }
        let attachments: Vec<_> =
            m.files.iter().map(|f| RecordedAttachment { name: f.name.clone(), bytes: f.bytes() }).collect();
        // A message to a project here keeps its files whether or not a session took it: it may wait in the inbox.
        let keep = local_delivery || context.recipient_project.is_some();
        let mut kept = (keep && !m.files.is_empty()).then(|| Kept {
            dir: ulid::Ulid::generate().to_string(),
            bytes: files::size(&m.files),
            files: m.files.iter().map(|f| Attachment { path: None, ..f.clone() }).collect(),
        });
        let mut saved = None;
        if let Some(k) = kept.as_mut().filter(|_| !held) {
            let dir = self.inbox.join(&k.dir);
            k.files = files::save(&dir, &k.files, &self.blobs())?;
            saved = Some(dir);
        }
        let mut write = || -> Result<usize> {
            let tx = self.db.unchecked_transaction()?;
            let parent = self.reply_parent(m, context)?;
            let root = parent.as_ref().map(|(r, _)| r.clone()).unwrap_or_else(|| m.id.clone());
            let effective_board_id = m.board_id.clone().or_else(|| parent.and_then(|(_, b)| b));
            let n = tx.execute(
                &format!(
                    "INSERT OR IGNORE INTO messages ({MESSAGE_COLS}, held) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"
                ),
                params![
                    m.id,
                    m.from,
                    m.from_agent,
                    m.from_repo,
                    m.to,
                    m.via,
                    m.reply_to,
                    m.body,
                    m.wake,
                    m.sent_at,
                    m.approval.as_ref().map(|a| serde_json::to_string(a).expect("approvals serialize")),
                    kept.as_ref().map(|k| serde_json::to_string(k).expect("files serialize")),
                    effective_board_id,
                    held
                ],
            )?;
            let (sender_person, sender_session) = party(&m.from);
            let (recipient_person, mut recipient_session) = party(&m.to);
            if context.recipient_project.is_some() {
                recipient_session = None;
            }
            tx.execute(
                "UPDATE messages SET direction = ?2, local_delivery = ?3, sender_team = ?4,
             sender_person = ?5, sender_machine = ?6, sender_project = ?7, sender_session = ?8,
             requested_recipient = ?9, recipient_person = ?10, recipient_machine = ?11,
             recipient_project = ?12, recipient_session = ?13, root_id = ?14, attachments = ?15, sender_key = ?16,
             reply_from_sender = ?17, notify = ?18, summary = ?19, board_id = ?20
             WHERE id = ?1",
                params![
                    m.id,
                    context.direction.as_str(),
                    local_delivery,
                    context.team,
                    sender_person,
                    context.sender_machine,
                    context.sender_project,
                    sender_session,
                    context.requested_recipient,
                    recipient_person,
                    context.recipient_machine,
                    context.recipient_project,
                    recipient_session,
                    root,
                    serde_json::to_string(&attachments)?,
                    context.sender_key,
                    reply_from_sender && m.reply_to.is_some(),
                    m.notify,
                    m.summary,
                    effective_board_id
                ],
            )?;
            if m.board_id.is_none() {
                m.board_id = effective_board_id;
            }
            let (status, evidence) = if held {
                ("held", Why::new("held_for_approval", "inbound policy requires the person's approval"))
            } else if context.direction == Direction::Outgoing {
                ("sending", Why::new("send_accepted", "accepted a local send request"))
            } else {
                ("received", Why::new("recorded", "received and recorded on this machine"))
            };
            transition(&tx, &m.id, status, crate::util::now_ms(), &evidence)?;
            if root != m.id && !held && local_delivery && context.direction == Direction::Incoming {
                transition(
                    &tx,
                    m.reply_to.as_deref().unwrap(),
                    "replied",
                    crate::util::now_ms(),
                    &Why::new("reply_received", format!("reply recorded: {}", m.id)),
                )?;
            }
            if let Some(accepted) = &acceptance {
                self.sent_from_session(&m.id, accepted.sender)?;
                if let Some(host) = accepted.host {
                    self.bind_message_session(&m.id, true, host)?;
                }
                if local_delivery {
                    let why = if context.recipient_project.is_some() {
                        "accepted for a local project"
                    } else {
                        "accepted for a local session"
                    };
                    transition(&tx, &m.id, "received", crate::util::now_ms(), &Why::new("local_accepted", why))?;
                }
                if let Some((target, outgoing)) = accepted.outbox {
                    tx.execute(
                        "INSERT OR IGNORE INTO outbox (id, target, msg, created_at) VALUES (?1, ?2, ?3, ?4)",
                        params![outgoing.id, target, serde_json::to_string(outgoing)?, outgoing.sent_at],
                    )?;
                }
            }
            tx.commit()?;
            Ok(n)
        };
        let n = write();
        match (n, saved, kept) {
            (Ok(n), Some(dir), Some(k)) => {
                m.files = files::located(&dir, &k.files);
                Ok(n == 1)
            }
            (Ok(n), ..) => Ok(n == 1),
            (Err(e), dir, _) => {
                if let Some(dir) = dir {
                    let _ = std::fs::remove_dir_all(dir);
                }
                Err(e)
            }
        }
    }

    pub fn message(&self, id: &str) -> Result<Option<Message>> {
        let sql = format!("SELECT {MESSAGE_COLS}, held FROM messages WHERE id = ?1");
        Ok(self.db.query_row(&sql, [id], |r| self.row(r)).optional()?)
    }

    pub fn has(&self, id: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT 1 FROM messages WHERE id = ?1", [id], |_| Ok(())).optional()?.is_some())
    }

    pub fn reply_from_sender(&self, id: &str) -> Result<bool> {
        Ok(self
            .db
            .query_row("SELECT reply_from_sender FROM messages WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .unwrap_or(false))
    }

    /// Records that messages `ids`, sent from here, were sent from the prompt box: their person typed them.
    pub fn mark_typed(&self, ids: &[String]) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        for id in ids {
            tx.execute("UPDATE messages SET typed = 1 WHERE id = ?1 AND direction = 'outgoing'", [id])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Whether message `id` was sent from the prompt box (`mark_typed`).
    pub fn typed(&self, id: &str) -> Result<bool> {
        Ok(self
            .db
            .query_row("SELECT typed FROM messages WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .unwrap_or(false))
    }

    /// Who sent message `id` from where, as it was recorded here.
    pub fn sender(&self, id: &str) -> Result<Option<Sender>> {
        Ok(self
            .db
            .query_row(
                "SELECT direction, sender_person, sender_machine, sender_key FROM messages WHERE id = ?1",
                [id],
                |r| {
                    Ok(Sender {
                        outgoing: r.get::<_, String>(0)? == "outgoing",
                        person: r.get(1)?,
                        machine: r.get(2)?,
                        key: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// The explicit reply target, if this session or project received it on the named machine and team.
    /// Returns its id and sender.
    pub fn sent_to(
        &self,
        team: Option<&str>,
        to: &[String],
        machine: Option<&str>,
        id: &str,
    ) -> Result<Option<(String, String)>> {
        let (Some(first), second) = (to.first(), to.get(1)) else { return Ok(None) };
        let sql = "SELECT id, sender FROM messages WHERE direction = 'outgoing' AND sender_team IS ?1
                   AND recipient IN (?2, COALESCE(?3, ?2)) AND recipient_machine IS ?4
                   AND status NOT IN ('rejected', 'expired', 'notice') AND id = ?5";
        Ok(self
            .db
            .query_row(sql, params![team, first, second, machine, id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?)
    }

    fn reply_parent(&self, m: &Message, context: &RecordContext) -> Result<Option<(String, Option<String>)>> {
        let Some(id) = &m.reply_to else { return Ok(None) };
        // What it answers may have gone to the answering session's project, which handed it to that session.
        let project = m.from_project.as_ref().map(|p| format!("{}/{p}", party(&m.from).0));
        // A peer cannot attach its message to another teammate's thread or board by guessing an id.
        let parent = match context.direction {
            // The person asked may also answer as themselves (`<person>/terminal`, as the GUI's inbox does), from the
            // machine that was asked: whichever of their projects or sessions it named.
            Direction::Incoming => {
                let person = match party(&m.from) {
                    (person, Some("terminal")) => Some(person),
                    _ => None,
                };
                // Or what was sent to that machine's desk, which a session of its own there took (`daemon::desk`).
                let desk = format!("{}/{}", party(&m.from).0, crate::daemon::LEAD);
                self.db.query_row(
                    "SELECT COALESCE(root_id, id), board_id FROM messages WHERE id = ?1 AND sender_team IS ?2
                     AND direction = 'outgoing' AND sender = ?3 AND recipient_machine IS ?5
                     AND (recipient IN (?4, COALESCE(?6, ?4), ?8) OR recipient_person = ?7)",
                    params![id, context.team, m.to, m.from, context.sender_machine, project, person, desk],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            }
            Direction::Outgoing => self.db.query_row(
                "SELECT COALESCE(root_id, id), board_id FROM messages WHERE id = ?1 AND sender_team IS ?2
                 AND sender = ?4 AND (recipient = ?3 OR delivered_session = ?3 OR recipient = ?6)
                 AND sender_machine IS ?5",
                params![id, context.team, m.from, m.to, context.recipient_machine, project],
                |r| Ok((r.get(0)?, r.get(1)?)),
            ),
        };
        Ok(parent.optional()?)
    }

    /// What sessions here and `person`'s said to each other in `team` since `since` (ms), newest first: each message a
    /// session here wrote to them, or was handed of theirs.
    pub fn exchanges(&self, team: Option<&str>, person: &str, since: i64) -> Result<Vec<Exchange>> {
        let mut st = self.db.prepare_cached(
            "SELECT CASE WHEN direction = 'outgoing' THEN sender ELSE delivered_session END, direction = 'outgoing',
                    sent_at, body
             FROM messages WHERE sender_team IS ?1 AND sent_at >= ?3 AND held = 0
             AND ((direction = 'outgoing' AND recipient_person = ?2 AND status NOT IN ('rejected', 'expired', 'notice'))
                  OR (direction = 'incoming' AND sender_person = ?2 AND delivered_session IS NOT NULL))
             ORDER BY sent_at DESC, id DESC LIMIT 100",
        )?;
        let rows = st.query_map(params![team, person, since], |r| {
            Ok(Exchange { session: r.get(0)?, wrote: r.get(1)?, at: r.get(2)?, body: r.get(3)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn route_message(&self, id: &str, route: &MessageRoute) -> Result<()> {
        route_on(&self.db, id, route)
    }

    /// A reply rejected before queueing isn't an exchange. Called after a send is accepted or held mail is released.
    pub fn note_reply(&self, id: &str) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        note_reply_on(&tx, id, crate::util::now_ms())?;
        tx.commit()?;
        Ok(())
    }

    /// A person replying from the GUI uses their terminal identity rather than a project's session. Only this
    /// explicit local action may join an unassigned inbox message's thread; peer inference stays session-scoped.
    pub fn person_reply(&self, reply: &str, parent: &str, person: &str) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        let root: Option<(String, String, Option<String>)> = tx
            .query_row(
                "SELECT COALESCE(p.root_id, p.id), r.status, p.board_id FROM messages p JOIN messages r ON r.id = ?1
             WHERE p.id = ?2 AND p.status = 'inbox' AND p.delivered_session IS NULL
             AND (p.direction = 'incoming' OR (p.local_delivery = 1 AND p.sender_machine IS p.recipient_machine))
             AND p.recipient_person = ?3
             AND r.direction = 'outgoing' AND r.sender = ?4 AND r.reply_to = p.id
             AND r.sender_team IS p.sender_team AND r.recipient = p.sender
             AND r.recipient_machine IS p.sender_machine
             AND (p.recipient_machine IS NULL OR r.sender_machine IS p.recipient_machine)",
                params![reply, parent, person, format!("{person}/terminal")],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((root, status, parent_board_id)) = root {
            tx.execute(
                "UPDATE messages SET root_id = ?2, board_id = COALESCE(board_id, ?3) WHERE id = ?1",
                params![reply, root, parent_board_id],
            )?;
            if status != "rejected" && status != "held" {
                transition(
                    &tx,
                    parent,
                    "replied",
                    crate::util::now_ms(),
                    &Why::new("person_replied", format!("用户直接回复，已接受发送：{reply}")),
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// How the session the message `id` went to was chosen (`selection`), if it was.
    pub fn selection(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT selection FROM messages WHERE id = ?1", [id], |r| r.get(0)).optional()?.flatten())
    }

    pub fn delivery_method(&self, ids: &[String], method: &str) -> Result<()> {
        for id in ids {
            self.db.execute("UPDATE messages SET delivery_method = ?2 WHERE id = ?1", params![id, method])?;
        }
        Ok(())
    }

    /// The latest `limit` messages a session here sent: by its key (`sent_from_session`), or from any of `senders`
    /// (its addresses, now and before it was renamed). Not the notices sent in its name (`notice`), which it didn't
    /// send.
    pub fn sent_by_session(&self, senders: &[String], key: Option<&str>, limit: u32) -> Result<Vec<MessageRecord>> {
        let list = serde_json::to_string(senders).expect("strings serialize");
        let mut st = self.db.prepare_cached(
            "SELECT id FROM messages WHERE direction = 'outgoing' AND status != 'notice'
             AND (sender IN (SELECT value FROM json_each(?1)) OR (?2 IS NOT NULL AND sender_session_key = ?2))
             ORDER BY sent_at DESC, id DESC LIMIT ?3",
        )?;
        let ids = st.query_map(params![list, key, limit], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        ids.iter().map(|id| self.record_by_id(id)?.ok_or_else(|| anyhow::anyhow!("missing message {id}"))).collect()
    }

    /// What to expect of these messages while they are delivered and not read yet (`progress::EXPECT`).
    pub fn set_expect(&self, ids: &[String], expect: &str) -> Result<()> {
        for id in ids {
            self.db.execute("UPDATE messages SET expect = ?2 WHERE id = ?1", params![id, expect])?;
        }
        Ok(())
    }

    /// What to expect of the message `id`, if known.
    pub fn expect_of(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT expect FROM messages WHERE id = ?1", [id], |r| r.get(0)).optional()?.flatten())
    }

    /// Whether these messages went to a session with no tool to answer with.
    pub fn set_no_reply(&self, ids: &[String], no_reply: bool) -> Result<()> {
        for id in ids {
            self.db.execute("UPDATE messages SET no_reply = ?2 WHERE id = ?1", params![id, no_reply])?;
        }
        Ok(())
    }

    /// Whether the message `id` went to a session with no tool to answer with.
    pub fn no_reply_of(&self, id: &str) -> Result<bool> {
        let got = self.db.query_row("SELECT no_reply FROM messages WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        Ok(got.unwrap_or(false))
    }

    /// The actual session, only as recorded by routing here or reported by the receiving machine.
    pub fn delivered_session_of(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT delivered_session FROM messages WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .flatten())
    }

    /// Progress for the machine that sent each message. Routes are shared only with its recorded key.
    pub fn progress_of(
        &self,
        team: &str,
        person: &str,
        machine: &str,
        peer: &str,
        since: i64,
        limit: u32,
    ) -> Result<Vec<crate::progress::Progress>> {
        // By when each last moved on here, whenever it was sent (it may have waited in its sender's outbox, then been held
        // for days): those with a step in this machine's record since `since`, found by when (`message_status_at`).
        let mut st = self.db.prepare_cached(
            "SELECT id, status, expect, changed, no_reply, why, delivered_session FROM (
               SELECT m.id, m.status, m.expect,
                      MAX(COALESCE((SELECT MAX(at) FROM message_status s WHERE s.message_id = m.id), 0), m.session_at) AS changed,
                      m.no_reply, CASE WHEN m.sender_key = ?6 THEN m.delivered_session END AS delivered_session,
                      CASE WHEN m.status = 'inbox' AND EXISTS (
                          SELECT 1 FROM kv WHERE key = 'notification_channel:' || m.id
                          AND json_extract(CASE WHEN json_valid(value) THEN value ELSE '{}' END, '$.channel') = 'feishu'
                      ) THEN 'feishu_notified' ELSE
                      (SELECT evidence_kind FROM message_status s WHERE s.message_id = m.id AND s.status = m.status
                       AND (m.status != 'ignored' OR s.evidence_kind IN ('ignored_by_person', 'lead_no_action'))
                       AND (s.evidence_kind IS NULL OR s.evidence_kind NOT IN ('feishu_notified', 'feishu_failed', 'notification_peerly'))
                       ORDER BY seq DESC LIMIT 1) END AS why
               FROM messages m
               WHERE (m.id IN (SELECT DISTINCT message_id FROM message_status WHERE at >= ?4) OR m.session_at >= ?4)
               AND m.direction = 'incoming' AND m.sender_team = ?1 AND m.sender_person = ?2 AND m.sender_machine = ?3
               AND (m.sender_key IS NULL OR m.sender_key = ?6)
               AND m.held = 0 AND m.status != 'notice'
             ) WHERE changed >= ?4 ORDER BY changed DESC LIMIT ?5",
        )?;
        let rows = st.query_map(params![team, person, machine, since, limit, peer], |r| {
            let status: String = r.get(1)?;
            // Why it waits, or was ignored: only a safe code, never the receiver's private words.
            let why = r.get::<_, Option<String>>(5)?.filter(|w| {
                matches!(status.as_str(), "inbox" | "ignored") && crate::progress::WHY.contains(&w.as_str())
            });
            Ok(crate::progress::Progress {
                id: r.get(0)?,
                stage: crate::progress::told(&status).into(),
                expect: r.get(2)?,
                at: r.get(3)?,
                delivered_session: r.get(6)?,
                no_reply: r.get(4)?,
                why,
                to: None,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Takes a step the machine `machine` of `person` told of, for a message this one sent it in `team`: the record
    /// moves on to it (never back), with what to expect. True if it did. Any other message's is ignored.
    pub fn take_progress(
        &self,
        team: &str,
        person: &str,
        machine: &str,
        p: &crate::progress::Progress,
    ) -> Result<bool> {
        use crate::progress::{rank, status_for};
        let tx = self.db.unchecked_transaction()?;
        let current: Option<String> = tx
            .query_row(
                "SELECT status FROM messages WHERE id = ?1 AND direction = 'outgoing' AND sender_team = ?2
                 AND recipient_person = ?3 AND recipient_machine = ?4",
                params![p.id, team, person, machine],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current) = current else { return Ok(false) };
        let ignored = p.stage == "refused" && matches!(p.why.as_deref(), Some("ignored_by_person" | "lead_no_action"));
        // The actual route is independent of the three-step status: an accepted/duplicate step can supply it too.
        // A late acknowledgement only fills a blank; older presence must not undo a newer assignment or rename.
        if let Some(session) = p.delivered_session.as_deref().filter(|a| {
            crate::progress::session_address(a) && a.split_once('/').is_some_and(|(owner, _)| owner == person)
        }) {
            tx.execute(
                "UPDATE messages SET delivered_session = ?2, session_at = ?3 WHERE id = ?1
                 AND ((?3 = 0 AND delivered_session IS NULL AND session_at = 0) OR (?3 > 0 AND ?3 >= session_at))",
                params![p.id, session, p.at.max(0)],
            )?;
        } else if p.delivered_session.is_none()
            && !ignored
            && matches!(p.stage.as_str(), "accepted" | "inbox" | "held" | "refused")
            && p.at > 0
        {
            tx.execute(
                "UPDATE messages SET delivered_session = NULL, session_at = ?2 WHERE id = ?1 AND ?2 >= session_at",
                params![p.id, p.at],
            )?;
        }
        if let Some(expect) = &p.expect {
            tx.execute("UPDATE messages SET expect = ?2 WHERE id = ?1", params![p.id, expect])?;
        }
        if p.no_reply {
            tx.execute("UPDATE messages SET no_reply = 1 WHERE id = ?1", [&p.id])?;
        }
        // Why it waits in the inbox there: kept, whether the inbox is news (it may have said so in its acknowledgement).
        if let Some(why) = p.why.as_deref().filter(|w| p.stage == "inbox" && crate::progress::WHY.contains(w)) {
            tx.execute("UPDATE messages SET peer_why = ?2 WHERE id = ?1", params![p.id, why])?;
        }
        // Taken there once its person approved it (`accepted`): past their approval, whatever comes of it next.
        let approved = p.stage == "accepted" && current == "held";
        let Some(status) =
            ignored.then_some("ignored").or_else(|| status_for(&p.stage)).or(approved.then_some("received"))
        else {
            tx.commit()?;
            return Ok(false);
        };
        let cleared_after_reply = status == "ignored" && current == "replied";
        if !approved
            && !cleared_after_reply
            && (rank(status) < rank(&current)
                || status == current
                || (rank(status) == rank(&current) && rank(status) >= 7))
        {
            tx.commit()?;
            return Ok(false);
        }
        let (code, said) = match status {
            "handed_to_session" => ("peer_handed", "handed to a session there"),
            "seen_by_model" => ("peer_seen", "its model saw it there"),
            "replied" => ("peer_replied", "answered there"),
            "turn_failed" => ("peer_turn_failed", "its turn failed there; handed over again"),
            "expired" => ("peer_expired", "it expired there, unread"),
            "inbox" => ("peer_inbox", "waiting in the person's inbox there"),
            "received" => ("peer_approved", "its person approved it there"),
            "rejected" => ("peer_rejected", "its person rejected it there"),
            "ignored" => ("peer_ignored", "no further handling there; the message record is kept"),
            _ => ("peer_held", "held for the person's approval there"),
        };
        let mut why = Why::new(code, format!("{machine}: {said}")).with("machine", machine);
        if ignored {
            why = why.with("why", p.why.as_deref().unwrap());
        }
        if let Some(expect) = &p.expect {
            why = why.with("expect", expect);
        }
        if let Some((code, words)) =
            p.why.as_deref().filter(|_| status == "inbox").and_then(|w| Some((w, crate::progress::because(w)?)))
        {
            why = Why { text: format!("{} ({words})", why.text), ..why }.with("why", code);
        }
        if cleared_after_reply {
            let noted: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM message_status WHERE message_id = ?1 AND evidence_kind = 'peer_ignored')",
                [&p.id],
                |r| r.get(0),
            )?;
            if noted {
                tx.commit()?;
                return Ok(false);
            }
            note(&tx, &p.id, &why)?;
        } else {
            transition(&tx, &p.id, status, crate::util::now_ms(), &why)?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Something that happened to message `id` that leaves its status as it is: a line in its timeline.
    pub fn event(&self, id: &str, evidence: &Why) -> Result<()> {
        note(&self.db, id, evidence)
    }

    /// Sets `key` (kv) and adds `evidence` to message `id`'s timeline, both or neither.
    pub fn set_with_event(&self, key: &str, value: &str, id: &str, evidence: &Why) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute("INSERT OR REPLACE INTO kv (key, value) VALUES (?1, ?2)", params![key, value])?;
        note(&tx, id, evidence)?;
        tx.commit()?;
        Ok(())
    }

    pub fn status(&self, id: &str, status: &str, at: i64, evidence: &Why) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        transition(&tx, id, status, at, evidence)?;
        tx.commit()?;
        Ok(())
    }

    pub fn messages(&self, filter: &MessageFilter) -> Result<Vec<MessageRecord>> {
        let mut st = self.db.prepare_cached(&format!(
            "SELECT id FROM messages WHERE (?1 IS NULL OR direction = ?1)
             AND (?2 IS NULL OR sender_person = ?2 OR recipient_person = ?2)
             AND (?3 IS NULL OR sender_project = ?3 OR recipient_project = ?3)
             AND (?4 IS NULL OR status = ?4) AND (?5 IS NULL OR sent_at >= ?5) AND (?6 IS NULL OR sent_at <= ?6)
             AND (?9 = 0 OR ({IN_INBOX}))
             ORDER BY sent_at DESC, id DESC LIMIT ?7 OFFSET ?8"
        ))?;
        let ids = st
            .query_map(
                params![
                    filter.direction.map(Direction::as_str),
                    filter.person,
                    filter.project,
                    filter.status,
                    filter.since,
                    filter.until,
                    filter.limit.unwrap_or(100).min(500),
                    filter.offset,
                    filter.inbox
                ],
                |r| r.get(0),
            )?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        ids.iter().map(|id| self.record_by_id(id)?.ok_or_else(|| anyhow::anyhow!("missing message {id}"))).collect()
    }

    /// Candidates for independent external notifications. Read-only: no desktop baseline or viewed flags.
    pub fn notification_messages(&self, team: &str, person: &str, machine: &str) -> Result<Vec<MessageRecord>> {
        let mut st = self.db.prepare_cached("SELECT id FROM messages WHERE sender_team = ?1 AND recipient_person = ?2 AND recipient_machine = ?3 AND notify = 1 AND status NOT IN ('notice', 'ignored', 'rejected', 'expired') ORDER BY sent_at, id")?;
        let ids =
            st.query_map(params![team, person, machine], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        ids.iter()
            .map(|id| self.record_by_id(id)?.ok_or_else(|| anyhow::anyhow!("missing notification record")))
            .collect()
    }

    /// Local items that belong in the desktop island since its first use: pending mail (`inbox`, `held`,
    /// `held_by_host`), explicit `notify` messages, terminal failures (`expired`, `rejected`), and in-progress
    /// offline session handoffs. Ordinary agent-to-agent exchanges stay in history without entering the island.
    /// Uses the writable connection: the first poll records its history boundary in this same transaction.
    pub fn attention_messages(
        &self,
        team: &str,
        person: &str,
        machine: &str,
    ) -> Result<Vec<(MessageRecord, i64, bool)>> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO kv (key, value)
             SELECT 'desktop_attention_baseline', COALESCE(MAX(seq), 0) FROM message_status",
            [],
        )?;
        let ids = {
            let mut st = tx.prepare_cached(
                "WITH scoped AS (
                    SELECT id, status, direction, desktop_seen_seq, notify, selection, route_reason_code,
                           COALESCE((recipient_person = ?2 AND recipient_machine = ?3), 0) AS local,
                           COALESCE((sender_person = ?2 AND sender_machine = ?3), 0) AS sent_here,
                           COALESCE((SELECT MIN(seq) FROM message_status WHERE message_id = m.id
                                     AND (m.status NOT IN ('expired', 'rejected') OR status = m.status)), 0) AS revision,
                           EXISTS (SELECT 1 FROM message_status WHERE message_id = m.id AND status = 'notice') AS notice,
                           COALESCE((recipient_person = ?2 AND recipient_machine = ?3
                                     AND (status IN ('held', 'held_by_host')
                                          OR (status = 'inbox' AND delivered_session IS NULL))), 0) AS sticky,
                           COALESCE((recipient_person = ?2 AND recipient_machine = ?3
                                     AND status IN ('received', 'routing', 'queued', 'assigned')
                                     AND route_reason_code IN ('session_resumed', 'session_instead')), 0) AS in_progress
                    FROM messages m WHERE sender_team = ?1
                      AND ((sender_person = ?2 AND sender_machine = ?3)
                        OR (recipient_person = ?2 AND recipient_machine = ?3))
                 ), updates AS (
                    SELECT id, revision, sticky, in_progress,
                           COALESCE(
                               status NOT IN ('notice', 'ignored') AND NOT notice
                               AND ((local AND (notify = 1 OR COALESCE(selection = 'manual', 0)
                                                OR status IN ('expired', 'rejected')))
                                 OR (sent_here AND direction = 'outgoing' AND NOT local
                                     AND status IN ('expired', 'rejected')))
                               AND revision > desktop_seen_seq
                               AND revision > CAST((SELECT value FROM kv WHERE key = 'desktop_attention_baseline') AS INTEGER),
                               0
                           ) AS unviewed
                    FROM scoped
                 ) SELECT id, revision, unviewed FROM updates
                   WHERE sticky OR unviewed OR in_progress
                   ORDER BY revision DESC, id DESC",
            )?;
            st.query_map(params![team, person, machine], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, bool>(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let records = ids
            .into_iter()
            .map(|(id, revision, unviewed)| {
                self.record_by_id(&id)?
                    .map(|record| (record, revision, unviewed))
                    .ok_or_else(|| anyhow::anyhow!("missing message {id}"))
            })
            .collect::<Result<_>>()?;
        tx.commit()?;
        Ok(records)
    }

    /// Acknowledges exactly the revision the person viewed, leaving newer progress and the delivery timeline alone.
    #[cfg(test)]
    pub fn mark_attention_viewed(&self, id: &str, revision: i64) -> Result<()> {
        self.mark_attention_viewed_batch(&[crate::proto::AttentionRevision { message_id: id.into(), revision }])
    }

    /// All displayed bodies are acknowledged together, or none are if any revision is invalid.
    pub fn mark_attention_viewed_batch(&self, updates: &[crate::proto::AttentionRevision]) -> Result<()> {
        if updates.is_empty() {
            return Ok(());
        }
        let tx = self.db.unchecked_transaction()?;
        for update in updates {
            anyhow::ensure!(update.revision > 0, "attention revision must be positive");
            let changed = tx.execute(
                "UPDATE messages SET desktop_seen_seq = MAX(desktop_seen_seq, ?2)
                 WHERE id = ?1 AND EXISTS (SELECT 1 FROM message_status WHERE message_id = ?1 AND seq = ?2)",
                params![update.message_id, update.revision],
            )?;
            anyhow::ensure!(changed == 1, "attention revision does not belong to this message");
        }
        tx.commit()?;
        Ok(())
    }

    /// Messages whose people took a turn of their own in their sessions after them (`watch::Viewing`): their bodies are
    /// viewed, as a click on the island views them. A failure recorded since (expired, rejected) is a revision of its
    /// own, and stays unviewed.
    pub fn viewed_in_host(&self, ids: &[String]) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        for id in ids {
            tx.execute(
                "UPDATE messages SET desktop_seen_seq = MAX(desktop_seen_seq,
                     COALESCE((SELECT MIN(seq) FROM message_status WHERE message_id = ?1), 0))
                 WHERE id = ?1 AND status NOT IN ('expired', 'rejected')",
                [id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The reasons the desktop reminded its person of message `id` for already (`proto::ReminderKey`): by the island
    /// (`Request::AttentionReminded`), or a banner while it was down.
    pub fn reminded(&self, id: &str) -> Result<HashSet<String>> {
        let mut st = self.db.prepare_cached("SELECT reason FROM desktop_reminders WHERE message_id = ?1")?;
        let reasons = st.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(reasons)
    }

    /// Records that the desktop reminded its person of `keys`, by `via` (`island` or `banner`), at `at`: all of them
    /// together, each once (the first time stands). Nothing else changes: what they viewed stays as it is.
    pub fn mark_reminded(&self, keys: &[crate::proto::ReminderKey], via: &str, at: i64) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let tx = self.db.unchecked_transaction()?;
        for key in keys {
            tx.execute(
                "INSERT OR IGNORE INTO desktop_reminders (message_id, reason, via, at) VALUES (?1, ?2, ?3, ?4)",
                params![key.message_id, key.reason, via, at],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// How and when the desktop reminded its person of message `id` for `reason`, if it did.
    #[cfg(test)]
    pub fn reminded_by(&self, id: &str, reason: &str) -> Result<Option<(String, i64)>> {
        Ok(self
            .db
            .query_row(
                "SELECT via, at FROM desktop_reminders WHERE message_id = ?1 AND reason = ?2",
                params![id, reason],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn thread(&self, id: &str) -> Result<Vec<MessageRecord>> {
        let root: Option<String> = self
            .db
            .query_row("SELECT COALESCE(root_id, id) FROM messages WHERE id = ?1", [id], |r| r.get(0))
            .optional()?;
        let Some(root) = root else { return Ok(Vec::new()) };
        let mut st = self
            .db
            .prepare_cached("SELECT id FROM messages WHERE COALESCE(root_id, id) = ?1 ORDER BY sent_at, rowid")?;
        let ids = st.query_map([root], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        ids.iter().map(|id| self.record_by_id(id)?.ok_or_else(|| anyhow::anyhow!("missing message {id}"))).collect()
    }

    /// The messages to a project here, in `team`, that are kept but not placed yet, oldest first: those a session is
    /// being picked for (`routing`), and those taken just before the daemon stopped.
    pub fn unplaced(&self, team: Option<&str>) -> Result<Vec<String>> {
        let mut st = self.db.prepare_cached(
            "SELECT id FROM messages WHERE held = 0 AND recipient_project IS NOT NULL AND delivered_session IS NULL
             AND (status = 'routing' OR (status = 'received' AND (direction = 'incoming' OR local_delivery = 1)))
             AND sender_team IS ?1 ORDER BY sent_at, rowid",
        )?;
        let ids = st.query_map([team], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(ids)
    }

    pub fn record_by_id(&self, id: &str) -> Result<Option<MessageRecord>> {
        let Some(message) = self.message(id)? else { return Ok(None) };
        let mut record = self.db.query_row(
            "SELECT direction, sender_team, sender_person, sender_machine, sender_project, sender_session,
             requested_recipient, recipient_person, recipient_machine, recipient_project, recipient_session,
             delivered_session, selection, selection_reason, delivery_method, status, read_at, root_id, attachments,
             route_reason_code, route_reason_args, expect, no_reply, peer_why, notify, summary, board_id FROM messages WHERE id = ?1",
            [id],
            |r| {
                let team = r.get::<_, Option<String>>(1)?;
                let board_id: Option<String> = r.get(26)?;
                Ok(MessageRecord {
                    direction: if r.get::<_, String>(0)? == "outgoing" {
                        Direction::Outgoing
                    } else {
                        Direction::Incoming
                    },
                    sender: MessageParty {
                        team: team.clone(),
                        person: r.get::<_, Option<String>>(2)?.unwrap_or_else(|| party(&message.from).0.into()),
                        machine: r.get(3)?,
                        project: r.get(4)?,
                        session: r.get(5)?,
                    },
                    requested_recipient: r.get::<_, Option<String>>(6)?.unwrap_or_else(|| message.to.clone()),
                    recipient: MessageParty {
                        team,
                        person: r.get::<_, Option<String>>(7)?.unwrap_or_else(|| party(&message.to).0.into()),
                        machine: r.get(8)?,
                        project: r.get(9)?,
                        session: r.get(10)?,
                    },
                    delivered_session: r.get(11)?,
                    selection: r.get(12)?,
                    selection_reason: r.get(13)?,
                    route_reason_code: r.get(19)?,
                    route_reason_args: args(r.get(20)?),
                    delivery_method: r.get(14)?,
                    stage: crate::progress::stage(&r.get::<_, String>(15)?).into(),
                    expect: r.get(21)?,
                    no_reply: r.get(22)?,
                    peer_why: r.get(23)?,
                    reports: None,
                    status: r.get(15)?,
                    read_at: r.get(16)?,
                    root_id: r.get::<_, Option<String>>(17)?.unwrap_or_else(|| id.into()),
                    attachments: serde_json::from_str(&r.get::<_, String>(18)?).unwrap_or_default(),
                    message: Message {
                        notify: r.get(24)?,
                        summary: r.get(25)?,
                        board_id: board_id.clone(),
                        ..message.clone()
                    },
                    timeline: Vec::new(),
                    board_id,
                })
            },
        )?;
        let mut st = self.db.prepare_cached(
            "SELECT status, at, evidence, evidence_kind, evidence_args FROM message_status WHERE message_id = ?1
             ORDER BY seq",
        )?;
        record.timeline = st
            .query_map([id], |r| {
                Ok(MessageStatus {
                    status: r.get(0)?,
                    at: r.get(1)?,
                    evidence: r.get(2)?,
                    evidence_kind: r.get(3)?,
                    evidence_args: args(r.get(4)?),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Some(record))
    }

    /// Unread stored history across teams. Runtime mailboxes use `unread_batch` with the daemon's current team.
    #[cfg(test)]
    pub fn unread(&self, recipient: &str) -> Result<Vec<Message>> {
        let mut st = self.db.prepare_cached(&format!(
            "SELECT {MESSAGE_COLS}, held FROM messages WHERE {UNREAD} ORDER BY sent_at, rowid"
        ))?;
        let rows = st.query_map([recipient], |r| self.row(r))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Current-team mail in sent order, excluding messages already claimed by another caller. An absent team matches
    /// only unassigned history; it never includes mail from a team this machine left.
    pub fn unread_batch(
        &self,
        recipient: &str,
        team: Option<&str>,
        limit: Option<usize>,
        excluded: &[String],
    ) -> Result<Vec<Message>> {
        let mut st = self.db.prepare_cached(&format!(
            "SELECT {MESSAGE_COLS}, held FROM messages WHERE {UNREAD} AND sender_team IS ?2
             AND id NOT IN (SELECT value FROM json_each(?3)) ORDER BY sent_at, rowid LIMIT ?4"
        ))?;
        let rows = st.query_map(
            params![
                recipient,
                team,
                serde_json::to_string(excluded)?,
                limit.map_or(-1, |n| i64::try_from(n).unwrap_or(i64::MAX))
            ],
            |r| self.row(r),
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    #[cfg(test)]
    pub fn unread_count(&self, recipient: &str) -> Result<u32> {
        Ok(self.db.query_row(&format!("SELECT COUNT(*) FROM messages WHERE {UNREAD}"), [recipient], |r| r.get(0))?)
    }

    pub fn unread_count_in_team(&self, recipient: &str, team: Option<&str>) -> Result<u32> {
        Ok(self.db.query_row(
            &format!("SELECT COUNT(*) FROM messages WHERE {UNREAD} AND sender_team IS ?2"),
            params![recipient, team],
            |r| r.get(0),
        )?)
    }

    /// Whether wake mail still waits, including mail in flight to a hook but not yet confirmed by it.
    pub fn unread_wakes(&self, recipient: &str, team: Option<&str>) -> Result<bool> {
        Ok(self.db.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM messages WHERE {UNREAD} AND sender_team IS ?2 AND wake != 0)"),
            params![recipient, team],
            |r| r.get(0),
        )?)
    }

    pub fn held(&self) -> Result<Vec<Message>> {
        let mut st = self.db.prepare_cached(&format!(
            "SELECT {MESSAGE_COLS}, held FROM messages WHERE held = 1 ORDER BY sent_at, rowid"
        ))?;
        let rows = st.query_map([], |r| self.row(r))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The bytes of teammates' files this machine keeps: saved, or held for approval.
    pub fn files_kept(&self) -> Result<usize> {
        let sql = "SELECT COALESCE(SUM(json_extract(files, '$.bytes')), 0) FROM messages WHERE files IS NOT NULL";
        Ok(self.db.query_row(sql, [], |r| r.get::<_, i64>(0))?.max(0) as usize)
    }

    /// The same, of files from `person`'s sessions.
    pub fn files_kept_from(&self, person: &str) -> Result<usize> {
        let sql = "SELECT COALESCE(SUM(json_extract(files, '$.bytes')), 0) FROM messages
                   WHERE files IS NOT NULL AND substr(sender, 1, length(?1) + 1) = ?1 || '/'";
        Ok(self.db.query_row(sql, [person], |r| r.get::<_, i64>(0))?.max(0) as usize)
    }

    /// Lets attachment payloads go under the existing quota policy. The message and its manifest always stay.
    pub fn sweep_files(&self, now: i64) -> Result<()> {
        let (keep, named) = {
            let tx = self.db.unchecked_transaction()?;
            let rows: Vec<(String, String, Option<i64>, bool, bool, i64)> = {
                let mut st = tx.prepare(&format!(
                    "SELECT m.id, m.files, m.read_at, m.held, m.status IN ('expired', 'rejected'), {HELD_AT_SQL}
                     FROM messages m WHERE m.files IS NOT NULL",
                ))?;
                st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
                    .collect::<rusqlite::Result<_>>()?
            };
            let mut keep = boards::board_kept_file_dirs_on(&tx, now - files::KEEP_UNREAD_MS)?;
            keep.insert(files::BLOBS.to_string());
            // Bytes a held message still names, one in the outbox, or any board event: kept until settled/unreferenced.
            let mut named = outbox_hashes_on(&tx)?;
            named.extend(boards::board_blob_hashes_on(&tx)?);
            let held_since = held_cutoff(now);
            for (id, col, read_at, held, ended, held_at) in rows {
                let kept: Option<Kept> = serde_json::from_str(&col).ok();
                let came =
                    kept.as_ref().and_then(|k| ulid::Ulid::from_string(&k.dir).ok()).map(|u| u.timestamp_ms() as i64);
                let fresh = came.is_some_and(|t| t > now - files::KEEP_UNREAD_MS);
                if ended {
                    tx.execute("UPDATE messages SET held = 0, files = NULL WHERE id = ?1", [&id])?;
                } else if held {
                    if held_at < held_since {
                        let why =
                            Why::new("held_files_expired", "held attachment payload exceeded its retention period");
                        transition(&tx, &id, "expired", now, &why)?;
                        tx.execute("UPDATE messages SET held = 0, files = NULL WHERE id = ?1", [&id])?;
                    } else if let Some(k) = &kept {
                        named.extend(k.files.iter().filter_map(|f| f.hash.clone()));
                    }
                } else if (read_at.is_none() && fresh) || read_at.is_some_and(|t| t > now - files::KEEP_MS) {
                    if let Some(k) = &kept {
                        keep.insert(k.dir.clone());
                    }
                } else {
                    tx.execute("UPDATE messages SET files = NULL WHERE id = ?1", [&id])?;
                }
            }
            tx.commit()?;
            (keep, named)
        };
        if let Ok(entries) = std::fs::read_dir(&self.inbox) {
            for e in entries.flatten() {
                if !keep.contains(&*e.file_name().to_string_lossy()) {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        // What nothing names any more goes after a while: a send may be on its way to the daemon, and one fetched in
        // part may yet be asked for again.
        if let Ok(entries) = std::fs::read_dir(self.blobs()) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let age = e.metadata().and_then(|m| m.modified()).ok().map(|at| {
                    let at = at.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
                    now - at
                });
                let whole = !name.contains(['.', '-']);
                let keep_for = if whole { files::KEEP_BLOB_MS } else { files::KEEP_UNREAD_MS };
                if !named.contains(&name) && age.is_none_or(|age| age > keep_for) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        Ok(())
    }

    /// Whether a message waiting in the outbox for the machine `target` names a file by `hash`: its machine may fetch
    /// those bytes, and no others.
    pub fn outbox_names(&self, target: &str, hash: &str) -> Result<bool> {
        let mut st = self.db.prepare_cached("SELECT msg FROM outbox WHERE target = ?1")?;
        let rows = st.query_map([target], |r| r.get::<_, String>(0))?;
        let mut msgs = rows.filter_map(|r| r.ok().and_then(|s| serde_json::from_str::<Message>(&s).ok()));
        Ok(msgs.any(|m| m.files.iter().any(|f| f.hash.as_deref() == Some(hash))))
    }

    /// Lets held messages without files go as those with files do (`sweep_files`): one held for its person's approval
    /// longer than `files::KEEP_HELD_MS`, counted from when it was held here, expires. Returns how many.
    pub fn sweep_held(&self, now: i64) -> Result<usize> {
        let tx = self.db.unchecked_transaction()?;
        let since = held_cutoff(now);
        let ids: Vec<String> = {
            let mut st = tx.prepare(&format!(
                "SELECT m.id FROM messages m WHERE m.held = 1 AND m.files IS NULL AND m.status = 'held'
                 AND {HELD_AT_SQL} < ?1",
            ))?;
            st.query_map([since], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        let hours = files::KEEP_HELD_MS / 3_600_000;
        for id in &ids {
            let why = Why::new("held_expired", format!("held for its person's approval more than {hours} hours"));
            transition(&tx, id, "expired", now, &why)?;
            tx.execute("UPDATE messages SET held = 0 WHERE id = ?1", [id])?;
        }
        tx.commit()?;
        Ok(ids.len())
    }

    /// Approves (`release`) or drops held messages; returns the ones affected, and those whose files couldn't be saved
    /// (which stay held). An approved message's files are saved now; a dropped one's never are.
    pub fn settle_held(&self, ids: &[String], release: bool) -> Result<(Vec<Message>, Vec<Unsaved>)> {
        let tx = self.db.unchecked_transaction()?;
        let held = {
            let mut st = tx.prepare_cached(&format!(
                "SELECT {MESSAGE_COLS}, held FROM messages WHERE held = 1 ORDER BY sent_at, rowid"
            ))?;
            st.query_map([], |r| self.row(r))?.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let picked: Vec<Message> = held.into_iter().filter(|m| ids.is_empty() || ids.contains(&m.id)).collect();
        let (mut done, mut unsaved) = (Vec::new(), Vec::new());
        let mut saved_dirs: Vec<PathBuf> = Vec::new();
        let result: Result<()> = (|| {
            for mut m in picked {
                let now = crate::util::now_ms();
                if !release {
                    let why = Why::new("person_rejected", "person rejected the held message");
                    transition(&tx, &m.id, "rejected", now, &why)?;
                    tx.execute("UPDATE messages SET held = 0, files = NULL WHERE id = ?1", [&m.id])?;
                    done.push(m);
                    continue;
                }
                let mut col = None;
                let kept: Option<Kept> = tx
                    .query_row("SELECT files FROM messages WHERE id = ?1", [&m.id], |r| r.get::<_, Option<String>>(0))
                    .optional()?
                    .flatten()
                    .and_then(|c| serde_json::from_str(&c).ok());
                if let Some(mut k) = kept {
                    let Some(dir) = self.dir(&k) else {
                        unsaved.push((m.id.clone(), "its files' record is damaged".into()));
                        continue;
                    };
                    match files::save(&dir, &k.files, &self.blobs()) {
                        Ok(names) => k.files = names,
                        Err(e) => {
                            unsaved.push((m.id.clone(), format!("{e:#}")));
                            continue;
                        }
                    }
                    m.files = files::located(&dir, &k.files);
                    col = Some(serde_json::to_string(&k).expect("files serialize"));
                    saved_dirs.push(dir);
                }
                tx.execute("UPDATE messages SET held = 0, files = ?2 WHERE id = ?1", params![m.id, col])?;
                let why = Why::new("approved", "person approved the held message");
                transition(&tx, &m.id, "received", now, &why)?;
                note_reply_on(&tx, &m.id, now)?;
                let _ = count_on(&tx, now, Counted::Received);
                done.push(m);
            }
            tx.commit()?;
            Ok(())
        })();
        if let Err(e) = result {
            for dir in saved_dirs {
                let _ = std::fs::remove_dir_all(dir);
            }
            return Err(e);
        }
        Ok((done, unsaved))
    }

    pub fn outbox_add(&self, target: &str, m: &Message) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO outbox (id, target, msg, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![m.id, target, serde_json::to_string(m)?, m.sent_at],
        )?;
        Ok(())
    }

    /// Locally sent messages still awaiting the receiving machine's acknowledgement. A short quiet period keeps
    /// successful sends out of the desktop list; persisted waiting also handles a wall clock that moved backwards.
    pub fn attention_outbox(&self, team: &str, person: &str, machine: &str, now: i64) -> Result<Vec<MessageRecord>> {
        let mut st = self.db.prepare_cached(
            "SELECT m.id FROM outbox o JOIN messages m ON m.id = o.id
             WHERE m.sender_team = ?1 AND m.sender_person = ?2 AND m.sender_machine = ?3
               AND m.direction = 'outgoing' AND m.status NOT IN ('notice', 'ignored', 'expired', 'rejected')
               AND NOT EXISTS (SELECT 1 FROM message_status WHERE message_id = m.id AND status = 'notice')
               AND (o.waited >= 5000 OR o.created_at <= ?4)
             ORDER BY o.created_at DESC, m.id DESC",
        )?;
        let ids = st
            .query_map(params![team, person, machine, now.saturating_sub(5_000)], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        ids.into_iter()
            .map(|id| self.record_by_id(&id)?.ok_or_else(|| anyhow::anyhow!("missing message {id}")))
            .collect()
    }

    /// Undelivered messages for a machine that have waited at least `waited` ms; those that waited a week are given up
    /// on. Waiting is counted by `outbox_waited`, not the wall clock: a clock set a week ahead, or one that sent them
    /// while it ran ahead, neither gives them up nor holds them back.
    pub fn outbox_for(&self, target: &str, waited: i64, now: i64) -> Result<Vec<Message>> {
        let tx = self.db.unchecked_transaction()?;
        let expired: Vec<String> = tx
            .prepare("SELECT id FROM outbox WHERE waited >= ?1")?
            .query_map([OUTBOX_WEEK], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for id in expired {
            let why = Why::new("send_gave_up", "sending queue gave up after a week without acknowledgement");
            transition(&tx, &id, "expired", now, &why)?;
        }
        tx.execute("DELETE FROM outbox WHERE waited >= ?1", [OUTBOX_WEEK])?;
        tx.commit()?;
        let mut st = self
            .db
            .prepare_cached("SELECT msg FROM outbox WHERE target = ?1 AND waited >= ?2 ORDER BY created_at, rowid")?;
        let rows = st.query_map(params![target, waited], |r| r.get::<_, String>(0))?;
        Ok(rows.filter_map(|r| r.ok().and_then(|s| serde_json::from_str(&s).ok())).collect())
    }

    /// How long writes on this thread wait for the database while another process holds it. (Per thread, not per
    /// connection: `inner` is held on one thread, and so is what is set while it is.)
    pub fn wait_for_locks(&self, wait: Duration) -> Result<()> {
        LOCK_WAIT_HERE.set(wait);
        Ok(())
    }

    #[cfg(test)]
    pub fn lock_wait(&self) -> Duration {
        LOCK_WAIT_HERE.get()
    }

    /// The outbox waited another `ms`, as a clock that doesn't jump measured it while the network ran.
    pub fn outbox_waited(&self, ms: i64) -> Result<()> {
        self.db.execute("UPDATE outbox SET waited = waited + ?1", [ms])?;
        Ok(())
    }

    /// The receiving machine answered for a message: it leaves the outbox, and counts as sent if that machine took it
    /// (once, however many answers come).
    pub fn outbox_done(&self, id: &str, state: &str, note: &str) -> Result<()> {
        if state == "retry" {
            return Ok(());
        }
        let tx = self.db.unchecked_transaction()?;
        if tx.execute("DELETE FROM outbox WHERE id = ?1", [id])? == 1 {
            let (status, kind) = match state {
                "refused" => ("rejected", "peer_refused"),
                "held" => ("held", "peer_held"),
                "inbox" => ("inbox", "peer_inbox"),
                // The person's own group message, which one of their machines had no one session to give.
                "skipped" => ("skipped", "peer_skipped"),
                _ => ("received", "peer_received"),
            };
            let why = Why::new(kind, format!("peer acknowledgement ({state}): {note}"));
            // Further on already, as the receiving machine's presence told before this acknowledgement came (late, or
            // again for a message sent again): it stays so (`progress::rank`), the acknowledgement only on its
            // timeline, and still counts as taken.
            let current: Option<String> =
                tx.query_row("SELECT status FROM messages WHERE id = ?1", [id], |r| r.get(0)).optional()?;
            if current.as_deref().is_none_or(|c| crate::progress::rank(c) <= crate::progress::rank(status)) {
                transition(&tx, id, status, crate::util::now_ms(), &why)?;
            } else {
                // A notice stays one: its acknowledgement is a line of it.
                let status = if current.as_deref() == Some("notice") { "notice" } else { status };
                event(&tx, id, status, crate::util::now_ms(), &why)?;
            }
            if state != "refused" && state != "skipped" {
                let _ = count_on(&tx, crate::util::now_ms(), Counted::Sent);
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Adds one to today's count (by UTC day). Only numbers are kept, and only for the last few days.
    pub fn count(&self, now: i64, what: Counted) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        count_on(&tx, now, what)?;
        tx.commit()?;
        Ok(())
    }

    /// The days shown that had messages, oldest first.
    pub fn counts(&self, now: i64) -> Result<Vec<DayCount>> {
        let mut st = self.db.prepare_cached(
            "SELECT day, sent, received FROM counts
             WHERE day BETWEEN date(?1 / 1000, 'unixepoch', ?2) AND date(?1 / 1000, 'unixepoch', ?3) ORDER BY day",
        )?;
        // SQLite integers are i64; a count is never negative.
        let count = |r: &rusqlite::Row, i: usize| r.get::<_, i64>(i).map(|n| n.max(0) as u64);
        let rows = st.query_map(params![now, COUNTS_FROM, COUNTS_TO], |r| {
            Ok(DayCount { day: r.get(0)?, sent: count(r, 1)?, received: count(r, 2)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get(&self, key: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT value FROM kv WHERE key = ?1", [key], |r| r.get(0)).optional()?)
    }

    /// An unfinished send keeps its nonce, so a retry derives the same message ID after a restart.
    pub fn begin_send(
        &self,
        key: &str,
        fingerprint: &str,
        now: i64,
    ) -> Result<(String, Option<crate::proto::SendResult>)> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute("DELETE FROM send_keys WHERE created_at < ?1", [now - OUTBOX_WEEK])?;
        tx.execute(
            "INSERT OR IGNORE INTO send_keys (key, fingerprint, nonce, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![key, fingerprint, ulid::Ulid::generate().to_string(), now],
        )?;
        let (old, nonce, receipt): (String, String, Option<String>) =
            tx.query_row("SELECT fingerprint, nonce, receipt FROM send_keys WHERE key = ?1", [key], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
        anyhow::ensure!(
            old == fingerprint,
            "idempotency key already used for a different message; use a new key for a corrected or different message"
        );
        let receipt = receipt.map(|v| serde_json::from_str(&v)).transpose()?;
        tx.commit()?;
        Ok((nonce, receipt))
    }

    pub fn finish_send(&self, key: &str, receipt: &crate::proto::SendResult) -> Result<()> {
        self.db.execute(
            "UPDATE send_keys SET receipt = ?2 WHERE key = ?1",
            params![key, serde_json::to_string(receipt)?],
        )?;
        Ok(())
    }

    pub fn set(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute("INSERT OR REPLACE INTO kv (key, value) VALUES (?1, ?2)", params![key, value])?;
        Ok(())
    }

    /// Whether any key starts with `prefix`.
    pub fn has_prefix(&self, prefix: &str) -> Result<bool> {
        let mut st = self.db.prepare_cached("SELECT 1 FROM kv WHERE key >= ?1 AND key < ?1 || x'ff' LIMIT 1")?;
        Ok(st.exists([prefix])?)
    }

    pub fn prefixed(&self, prefix: &str) -> Result<Vec<(String, String)>> {
        let mut st = self.db.prepare_cached("SELECT key, value FROM kv WHERE key >= ?1 AND key < ?1 || x'ff'")?;
        let rows = st.query_map([prefix], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Writes everything in the log into the database and empties the log, so what was deleted (with `secure_delete`,
    /// overwritten) isn't still in it.
    pub fn scrub(&self) -> Result<()> {
        self.db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }

    pub fn delete_prefix(&self, prefix: &str) -> Result<()> {
        self.db.execute("DELETE FROM kv WHERE key >= ?1 AND key < ?1 || x'ff'", [prefix])?;
        Ok(())
    }

    #[cfg(test)]
    pub fn mark_read(&self, ids: &[String], now: i64) -> Result<()> {
        let why = Why::new("handed_by_client", "existing client confirmed delivery into its conversation");
        self.mark_read_with(ids, now, &why)
    }

    /// Back in its session's mailbox, unread: handed over again.
    pub fn unread_again(&self, id: &str) -> Result<()> {
        self.db.execute("UPDATE messages SET read_at = NULL WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Taken back from the session it was handed to, to be placed anew: no session, unread, addressed as it was asked;
    /// or, to wait in the inbox of `person`, to them: no session's mail then, whatever they do with it there (ignore it,
    /// answer it themselves), until they hand it to one. Who it was sent to stays as it was (`requested_recipient`).
    pub fn unroute(&self, id: &str, person: Option<&str>) -> Result<()> {
        self.db.execute(
            "UPDATE messages SET delivered_session = NULL, read_at = NULL,
             recipient = COALESCE(?2, requested_recipient, recipient) WHERE id = ?1",
            params![id, person],
        )?;
        Ok(())
    }

    pub fn mark_read_with(&self, ids: &[String], now: i64, evidence: &Why) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        for id in ids {
            if tx.execute(
                "UPDATE messages SET read_at = ?2 WHERE id = ?1 AND read_at IS NULL AND local_delivery = 1
                           AND status NOT IN ('expired', 'rejected', 'inbox', 'routing', 'ignored')",
                params![id, now],
            )? == 1
            {
                transition(&tx, id, "handed_to_session", now, evidence)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// A message sent from here to the project `name` on a teammate's machine: kept as to that project (not to a
    /// session called so), its session the other machine's to pick. Its files aren't kept again for it (`record`).
    pub fn remote_project(&self, id: &str, name: &str) -> Result<()> {
        self.db.execute(
            "UPDATE messages SET recipient_project = ?2, recipient_session = NULL
             WHERE id = ?1 AND direction = 'outgoing' AND local_delivery = 0",
            params![id, name],
        )?;
        Ok(())
    }

    /// Messages handed over where handing over is reading them (`reason-network listen` prints them): those still
    /// handed to the session (not answered or gone on meanwhile) are read now, with `evidence`.
    pub fn read_when_handed(&self, ids: &[String], now: i64, evidence: &Why) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        for id in ids {
            let status: Option<String> =
                tx.query_row("SELECT status FROM messages WHERE id = ?1", [id], |r| r.get(0)).optional()?;
            if status.as_deref() == Some("handed_to_session") {
                transition(&tx, id, "seen_by_model", now, evidence)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The session `key`, renamed: its unread mail, and what it sent and was handed here, are its by its new name (so
    /// what answers them finds it, and their exchanges go on); and it still answers to the old one (`renamed_from`),
    /// which no other session takes while this machine remembers it.
    pub fn rename(&self, key: &str, old_name: &str, new_name: &str, old_addr: &str, new_addr: &str) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "UPDATE messages SET delivered_session = ?2, session_at = MAX(?3, session_at, COALESCE((SELECT MAX(at) FROM message_status WHERE message_id = messages.id), 0)) + 1 WHERE recipient = ?1 AND read_at IS NULL
             AND local_delivery = 1 AND status NOT IN ('expired', 'rejected', 'inbox', 'routing', 'ignored')",
            params![old_addr, new_addr, crate::util::now_ms()],
        )?;
        tx.execute(
            "UPDATE messages SET recipient = ?2, recipient_session = CASE WHEN recipient_session IS NULL THEN NULL
             ELSE ?3 END WHERE recipient = ?1 AND local_delivery = 1 AND status NOT IN ('inbox', 'routing', 'ignored')",
            params![old_addr, new_addr, new_name],
        )?;
        tx.execute(
            "UPDATE messages SET delivered_session = ?2, session_at = MAX(?3, session_at, COALESCE((SELECT MAX(at) FROM message_status WHERE message_id = messages.id), 0)) + 1 WHERE delivered_session = ?1 AND (direction = 'incoming' OR local_delivery = 1)",
            params![old_addr, new_addr, crate::util::now_ms()],
        )?;
        tx.execute(
            "UPDATE messages SET sender = ?2, sender_session = ?3 WHERE sender = ?1 AND direction = 'outgoing'",
            params![old_addr, new_addr, new_name],
        )?;
        tx.execute("DELETE FROM sessions WHERE name = ?1", [new_name])?;
        tx.execute("UPDATE sessions SET name = ?2 WHERE name = ?1", params![old_name, new_name])?;
        tx.execute("DELETE FROM session_names WHERE name = ?1", [new_name])?;
        tx.execute(
            "INSERT OR REPLACE INTO session_names (name, key, at) VALUES (?1, ?2, ?3)",
            params![old_name, key, crate::util::now_ms()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The message `id` was sent by the session `key` here: what answers it goes to that session, whatever it goes by
    /// then, running or not.
    pub fn sent_from_session(&self, id: &str, key: &str) -> Result<()> {
        self.db.execute("UPDATE messages SET sender_session_key = ?2 WHERE id = ?1", params![id, key])?;
        Ok(())
    }

    /// The session here that sent the message `id`, by its key, when it says (`sent_from_session`).
    pub fn sender_session_key(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT sender_session_key FROM messages WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .flatten())
    }

    /// The original local sender is immutable; the receiver follows only an actual new handoff.
    pub fn bind_message_session(&self, id: &str, outgoing: bool, session: &StoredHostSession) -> Result<()> {
        anyhow::ensure!(
            !session.agent.trim().is_empty() && !session.session_id.trim().is_empty(),
            "host session identity is empty"
        );
        let sql = if outgoing {
            "UPDATE messages SET sender_host_session = COALESCE(sender_host_session, ?2) WHERE id = ?1"
        } else {
            "UPDATE messages SET receiver_host_session = ?2 WHERE id = ?1"
        };
        self.db.execute(sql, params![id, serde_json::to_string(session)?])?;
        Ok(())
    }

    pub fn message_host_session(&self, id: &str, outgoing: bool) -> Result<Option<StoredHostSession>> {
        let sql = if outgoing {
            "SELECT sender_host_session FROM messages WHERE id = ?1"
        } else {
            "SELECT receiver_host_session FROM messages WHERE id = ?1"
        };
        let value = self.db.query_row(sql, [id], |row| row.get::<_, Option<String>>(0)).optional()?.flatten();
        value.map(|value| serde_json::from_str(&value).context("invalid recorded host session")).transpose()
    }

    /// Whether `person`'s session `name` has sent a message this machine keeps: a session's name, not a project's.
    pub fn sent_as(&self, person: &str, name: &str) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached("SELECT 1 FROM messages WHERE sender_person = ?1 AND sender_session = ?2 LIMIT 1")?
            .exists(params![person, name])?)
    }

    /// The session here that went by `name` before it was renamed (`rename`): its key.
    pub fn renamed_from(&self, name: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT key FROM session_names WHERE name = ?1", [name], |r| r.get(0)).optional()?)
    }

    /// The names sessions here went by before they were renamed, each with its session's key, latest first.
    pub fn old_names(&self) -> Result<Vec<(String, String)>> {
        let mut st = self.db.prepare_cached("SELECT name, key FROM session_names ORDER BY at DESC, name")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The conversation `to` goes on from `from` (its agent's, after `/clear`) by its name: by the names it had too, and
    /// what answers what that one sent goes to it.
    #[cfg(test)]
    pub(crate) fn exec_test_sql(&self, sql: &str) -> Result<()> {
        self.db.execute_batch(sql)?;
        Ok(())
    }

    pub fn move_old_names(&self, from: &str, to: &str) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute("UPDATE session_names SET key = ?2 WHERE key = ?1", params![from, to])?;
        tx.execute("UPDATE messages SET sender_session_key = ?2 WHERE sender_session_key = ?1", params![from, to])?;
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_session(&self, s: &Remembered) -> Result<()> {
        self.db.execute(
            &format!(
                "INSERT INTO sessions ({SESSION_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT (name) DO UPDATE SET key = ?2, agent = ?3, cwd = ?4, repo = ?5, branch = ?6,
                 doing = ?7, tier = ?8, last_seen = ?9, dirs = ?10,
                 hooked_at = CASE WHEN key = ?2 THEN hooked_at END, pid = CASE WHEN key = ?2 THEN pid END,
                 busy = CASE WHEN key = ?2 THEN busy END, host = CASE WHEN key = ?2 THEN host END,
                 has_hooks = CASE WHEN key = ?2 THEN has_hooks ELSE 0 END"
            ),
            params![
                s.name,
                s.key,
                s.agent,
                s.cwd,
                s.repo,
                s.branch,
                s.doing,
                s.tier.as_str(),
                s.last_seen,
                serde_json::to_string(&s.dirs).expect("strings serialize")
            ],
        )?;
        Ok(())
    }

    /// The session called `name` left: when, and nothing its hooks said keeps it here any more.
    pub fn touch_session(&self, name: &str, now: i64) -> Result<()> {
        self.db.execute(
            "UPDATE sessions SET last_seen = ?2, hooked_at = NULL, pid = NULL, busy = NULL, host = NULL WHERE name = ?1",
            params![name, now],
        )?;
        Ok(())
    }

    /// Nothing the hooks of the session `key` said keeps it here any more (it ended).
    pub fn unhook(&self, key: &str) -> Result<()> {
        self.db.execute(
            "UPDATE sessions SET hooked_at = NULL, pid = NULL, busy = NULL, host = NULL WHERE key = ?1",
            [key],
        )?;
        Ok(())
    }

    /// What the hooks of the live session called `name` last said (`host`: they were its agent's own).
    pub fn hooked(&self, name: &str, pid: Option<u32>, at: i64, busy: bool, host: bool) -> Result<()> {
        self.db.execute(
            "UPDATE sessions SET pid = ?2, hooked_at = ?3, busy = ?4, host = ?5,
             has_hooks = has_hooks OR (?5 AND agent = 'codex') WHERE name = ?1",
            params![name, pid, at, busy, host],
        )?;
        Ok(())
    }

    /// This thread had real host hooks before it ended; this says nothing about whether it is still running.
    pub fn had_codex_hooks(&self, key: &str) -> Result<bool> {
        Ok(self
            .db
            .query_row("SELECT has_hooks FROM sessions WHERE key = ?1 AND agent = 'codex'", [key], |r| r.get(0))
            .optional()?
            .unwrap_or(false))
    }

    /// The sessions known through hooks that hadn't left when the last daemon stopped: each as remembered, with what
    /// its hooks last said. Those with a process of their own, and the person's mailboxes (`listen`, `cli`), which have
    /// none; not their plain terminal.
    pub fn hooked_sessions(&self) -> Result<Vec<(Remembered, Hooked)>> {
        let mut st = self.db.prepare_cached(&format!(
            "SELECT {SESSION_COLS}, pid, hooked_at, busy, host FROM sessions
             WHERE hooked_at IS NOT NULL AND (pid IS NOT NULL OR (agent = 'cli' AND key != 'cli:terminal'))
             ORDER BY hooked_at"
        ))?;
        let rows = st.query_map([], |r| {
            let hooked = Hooked {
                pid: r.get(10)?,
                at: r.get(11)?,
                busy: r.get::<_, Option<bool>>(12)?.unwrap_or(false),
                host: r.get::<_, Option<bool>>(13)?.unwrap_or(false),
            };
            Ok((remembered(r)?, hooked))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Forgets the sessions not seen since `before`, other than `live` ones and the person's own mailboxes (`cli`). The
    /// current-team mail they never read goes to the person's inbox, in the project each was in (`project_of` its folder), so a
    /// session that takes the name later doesn't get it and the person decides where it goes (`unread_to_inbox`);
    /// Reason Network's notices to them expire. Mail held for the person stays theirs to settle. Returns what went to the
    /// inbox.
    pub fn forget_sessions(
        &self,
        before: i64,
        live: &HashSet<&str>,
        person: &str,
        team: Option<&str>,
        project_of: impl Fn(&str, &[String]) -> Option<String>,
    ) -> Result<Vec<String>> {
        let mut st =
            self.db.prepare_cached("SELECT name, cwd, dirs FROM sessions WHERE last_seen < ?1 AND agent != 'cli'")?;
        let gone: Vec<(String, String, Vec<String>)> = st
            .query_map([before], |r| {
                Ok((r.get(0)?, r.get(1)?, serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default()))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut moved = Vec::new();
        for (name, cwd, dirs) in gone.iter().filter(|(n, ..)| !live.contains(n.as_str())) {
            let to = format!("{person}/{name}");
            let why = Why::new("session_offline", "the session it was sent to was offline for at least 24 hours");
            moved.extend(self.unread_to_inbox(&to, team, project_of(cwd, dirs).as_deref(), &why)?);
            let mut ids =
                self.db.prepare_cached(&format!("SELECT id FROM messages WHERE {UNREAD} AND sender_team IS ?2"))?;
            let ids = ids.query_map(params![&to, team], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
            for id in ids {
                let kept = self.kept(&id)?;
                let tx = self.db.unchecked_transaction()?;
                let why = Why::new("session_gone", "recipient session was offline for at least 24 hours");
                transition(&tx, &id, "expired", crate::util::now_ms(), &why)?;
                tx.execute("UPDATE messages SET files = NULL WHERE id = ?1", [&id])?;
                tx.commit()?;
                if let Some(dir) = kept.as_ref().and_then(|k| self.dir(k)) {
                    let _ = std::fs::remove_dir_all(dir);
                }
            }
            self.db.execute("DELETE FROM sessions WHERE name = ?1", [name])?;
        }
        // And the names they had before.
        self.db.execute("DELETE FROM session_names WHERE key NOT IN (SELECT key FROM sessions)", [])?;
        Ok(moved)
    }

    /// Puts current-team mail session `to` (its address) never read in its person's inbox, in `project` (the session's), as
    /// `why` says its session won't take it: no longer that session's, for the person to hand to one, answer or ignore,
    /// files and all. Reason Network's notices to it stay: they are no one's to hand out. Returns what went there.
    pub fn unread_to_inbox(
        &self,
        to: &str,
        team: Option<&str>,
        project: Option<&str>,
        why: &Why,
    ) -> Result<Vec<String>> {
        let mut ids = self.db.prepare_cached(&format!(
            "SELECT id FROM messages WHERE {UNREAD} AND sender_team IS ?2 AND status != 'notice'"
        ))?;
        let ids = ids.query_map(params![to, team], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        let route = MessageRoute {
            recipient_project: project.map(String::from),
            delivered_session: None,
            selection: Some("inbox".into()),
            reason: Some(why.clone()),
        };
        for id in &ids {
            let tx = self.db.unchecked_transaction()?;
            self.keep_inbox_agent(id, to)?;
            route_on(&tx, id, &route)?;
            transition(&tx, id, "inbox", crate::util::now_ms(), why)?;
            tx.execute("UPDATE messages SET expect = 'person' WHERE id = ?1", [id])?;
            tx.commit()?;
        }
        Ok(ids)
    }

    /// Keeps the original recipient's agent before its message is left in the person's inbox.
    pub fn keep_inbox_agent(&self, id: &str, to: &str) -> Result<()> {
        self.db.execute(
            "UPDATE messages SET inbox_agent = COALESCE(inbox_agent,
             (SELECT agent FROM sessions WHERE name = ?2),
             (SELECT parent.sender_agent FROM messages parent WHERE parent.id = messages.reply_to
              AND parent.direction = 'outgoing' AND parent.sender = messages.recipient
              AND parent.sender_team IS messages.sender_team)) WHERE id = ?1",
            params![id, party(to).1],
        )?;
        Ok(())
    }

    /// The original target's agent, saved before its session's unread mail moved to the person's inbox.
    /// This is independent of actual handoff evidence (`message_host_session`) and survives forgetting the session.
    pub fn inbox_agent(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT inbox_agent FROM messages WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .flatten())
    }

    pub fn session_by_key(&self, key: &str) -> Result<Option<Remembered>> {
        let sql = format!("SELECT {SESSION_COLS} FROM sessions WHERE key = ?1 ORDER BY last_seen DESC LIMIT 1");
        Ok(self.db.query_row(&sql, [key], remembered).optional()?)
    }

    pub fn session_by_name(&self, name: &str) -> Result<Option<Remembered>> {
        let sql = format!("SELECT {SESSION_COLS} FROM sessions WHERE name = ?1");
        Ok(self.db.query_row(&sql, [name], remembered).optional()?)
    }

    pub fn sessions(&self) -> Result<Vec<Remembered>> {
        let mut st = self.db.prepare_cached(&format!("SELECT {SESSION_COLS} FROM sessions ORDER BY name"))?;
        let rows = st.query_map([], remembered)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

impl Store {
    fn row(&self, r: &Row) -> rusqlite::Result<Message> {
        let kept: Option<Kept> = r.get::<_, Option<String>>(11)?.and_then(|f| serde_json::from_str(&f).ok());
        // A held message's files aren't saved yet: their text is here. Once released, they are in their folder.
        let files = match kept {
            Some(k) if r.get::<_, bool>(13)? => k.files,
            Some(k) => self.dir(&k).map(|dir| files::located(&dir, &k.files)).unwrap_or_default(),
            None => Vec::new(),
        };
        message(r).map(|m| Message { files, ..m })
    }
}

fn message(r: &Row) -> rusqlite::Result<Message> {
    Ok(Message {
        id: r.get(0)?,
        from: r.get(1)?,
        from_agent: r.get(2)?,
        from_repo: r.get(3)?,
        from_project: None,
        to: r.get(4)?,
        via: r.get(5)?,
        reply_to: r.get(6)?,
        body: r.get(7)?,
        summary: None,
        wake: r.get(8)?,
        notify: false,
        sent_at: r.get(9)?,
        approval: r.get::<_, Option<String>>(10)?.and_then(|a| serde_json::from_str(&a).ok()),
        files: Vec::new(),
        from_started: false,
        desk: None,
        board_id: r.get(12)?,
    })
}

fn remembered(r: &Row) -> rusqlite::Result<Remembered> {
    Ok(Remembered {
        name: r.get(0)?,
        key: r.get(1)?,
        agent: r.get(2)?,
        cwd: r.get(3)?,
        repo: r.get(4)?,
        branch: r.get(5)?,
        doing: r.get(6)?,
        tier: Tier::parse(&r.get::<_, String>(7)?),
        last_seen: r.get(8)?,
        dirs: serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default(),
    })
}

fn party(address: &str) -> (&str, Option<&str>) {
    let (person, session) = address.split_once('/').map_or((address, None), |(p, s)| (p, Some(s)));
    (person.split_once('@').map_or(person, |(p, _)| p), session)
}

/// What a code's arguments column holds: none on older records.
fn args(col: Option<String>) -> BTreeMap<String, String> {
    col.and_then(|c| serde_json::from_str(&c).ok()).unwrap_or_default()
}

/// The hashes of the files the outbox's messages name.
fn outbox_hashes_on(db: &Connection) -> Result<HashSet<String>> {
    let mut st = db.prepare("SELECT msg FROM outbox")?;
    let rows = st.query_map([], |r| r.get::<_, String>(0))?;
    let msgs = rows.filter_map(|r| r.ok().and_then(|s| serde_json::from_str::<Message>(&s).ok()));
    Ok(msgs.flat_map(|m| m.files.into_iter().filter_map(|f| f.hash)).collect())
}

fn note_reply_on(db: &Connection, id: &str, now: i64) -> Result<()> {
    let row: Option<(Option<String>, Option<String>)> = db
        .query_row("SELECT root_id, reply_to FROM messages WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some((root_id, Some(parent))) = row
        && root_id.as_deref().unwrap_or(id) != id
    {
        let why = Why::new("reply_sent", format!("reply accepted for delivery: {id}"));
        transition(db, &parent, "replied", now, &why)?;
    }
    Ok(())
}

fn count_on(db: &Connection, now: i64, what: Counted) -> Result<()> {
    let col = match what {
        Counted::Sent => "sent",
        Counted::Received => "received",
    };
    db.execute(
        &format!(
            "INSERT INTO counts (day, {col}) VALUES (date(?1 / 1000, 'unixepoch'), 1)
             ON CONFLICT (day) DO UPDATE SET {col} = {col} + 1"
        ),
        [now],
    )?;
    db.execute(
        "DELETE FROM counts WHERE rowid NOT IN (SELECT rowid FROM counts ORDER BY rowid DESC LIMIT ?1)",
        [COUNTS_KEPT],
    )?;
    Ok(())
}

/// A step on the message `id`'s timeline now, at the status it has.
fn note(db: &Connection, id: &str, evidence: &Why) -> Result<()> {
    db.execute(
        "INSERT INTO message_status (message_id, status, at, evidence, evidence_kind, evidence_args)
         SELECT id, status, ?2, ?3, ?4, ?5 FROM messages WHERE id = ?1",
        params![id, crate::util::now_ms(), evidence.text, evidence.code, evidence.args_json()],
    )?;
    Ok(())
}

/// Where message `id` goes, on `db` (`Store::route_message`): also within a transaction of its own (`reception_bind`).
fn route_on(db: &Connection, id: &str, route: &MessageRoute) -> Result<()> {
    db.execute(
        "UPDATE messages SET recipient_project = COALESCE(?2, recipient_project), delivered_session = ?3,
         recipient_session = CASE WHEN ?2 IS NOT NULL THEN NULL ELSE recipient_session END,
         recipient = CASE WHEN local_delivery = 1 OR direction = 'incoming' THEN COALESCE(?3, recipient) ELSE recipient END,
         local_delivery = CASE WHEN direction = 'incoming' THEN (?3 IS NOT NULL) ELSE local_delivery END,
         selection = ?4, selection_reason = ?5, route_reason_code = ?6, route_reason_args = ?7,
         session_at = MAX(?8, session_at, COALESCE((SELECT MAX(at) FROM message_status WHERE message_id = ?1), 0)) + 1 WHERE id = ?1",
        params![
            id,
            route.recipient_project,
            route.delivered_session,
            route.selection,
            route.reason.as_ref().map(|r| &r.text),
            route.reason.as_ref().map(|r| r.code),
            route.reason.as_ref().and_then(Why::args_json),
            crate::util::now_ms()
        ],
    )?;
    Ok(())
}

fn transition(db: &Connection, id: &str, status: &str, at: i64, evidence: &Why) -> Result<()> {
    let previous: Option<String> =
        db.query_row("SELECT status FROM messages WHERE id = ?1", [id], |r| r.get(0)).optional()?;
    let Some(previous) = previous else { return Ok(()) };
    let has_event = db.prepare("SELECT 1 FROM message_status WHERE message_id = ?1")?.exists([id])?;
    if previous == status && has_event {
        // Placed anew while still being placed (a model's pick that leads to a new session, a queued start that can go
        // now): a line of its own, so its timeline says what is under way now. The same reason again adds none.
        if status == "routing" && !last_said(db, id, evidence)? {
            event(db, id, status, at, evidence)?;
        }
        return Ok(());
    }
    // A late acknowledgement, delivery confirmation or sighting doesn't undo an already recorded reply.
    if previous != "replied" || !matches!(status, "received" | "handed_to_session" | "held_by_host" | "seen_by_model") {
        db.execute("UPDATE messages SET status = ?2 WHERE id = ?1", params![id, status])?;
    }
    event(db, id, status, at, evidence)
}

/// Whether the last line of message `id`'s timeline gives `evidence`'s reason, the same code with the same arguments.
fn last_said(db: &Connection, id: &str, evidence: &Why) -> Result<bool> {
    let last: Option<(Option<String>, Option<String>)> = db
        .query_row(
            "SELECT evidence_kind, evidence_args FROM message_status WHERE message_id = ?1 ORDER BY seq DESC LIMIT 1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(last == Some((Some(evidence.code.to_string()), evidence.args_json())))
}

/// A step on the message `id`'s timeline, its status left as it is.
fn event(db: &Connection, id: &str, status: &str, at: i64, evidence: &Why) -> Result<()> {
    db.execute(
        "INSERT INTO message_status (message_id, status, at, evidence, evidence_kind, evidence_args)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, status, at, evidence.text, evidence.code, evidence.args_json()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_keys_keep_pending_generations_and_roll_back_failed_receipt_lookups() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let now = crate::util::now_ms();
        let (nonce, receipt) = store.begin_send("job", "fingerprint", now).unwrap();
        assert!(receipt.is_none());
        assert_eq!(store.begin_send("job", "fingerprint", now + 1).unwrap().0, nonce);
        assert!(store.begin_send("job", "changed", now + 1).is_err());
        let saved = crate::proto::SendResult { ids: vec!["first".into()], recipients: vec![] };
        store.finish_send("job", &saved).unwrap();
        assert_eq!(store.begin_send("job", "fingerprint", now + 1).unwrap().1.unwrap().ids, saved.ids);
        assert_ne!(store.begin_send("job", "new request", now + OUTBOX_WEEK + 1).unwrap().0, nonce);

        store
            .db
            .execute_batch(
                "CREATE TRIGGER corrupt_send_receipt AFTER INSERT ON send_keys
                 BEGIN UPDATE send_keys SET receipt = 'invalid JSON' WHERE key = NEW.key; END;",
            )
            .unwrap();
        assert!(store.begin_send("broken", "fingerprint", now).is_err());
        assert!(!store.db.prepare("SELECT 1 FROM send_keys WHERE key = 'broken'").unwrap().exists([]).unwrap());
        store.db.execute_batch("DROP TRIGGER corrupt_send_receipt").unwrap();
        assert!(store.begin_send("broken", "corrected", now).is_ok());
    }

    #[test]
    fn outgoing_message_and_retry_queue_commit_together() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let mut message = attention_body("outgoing", Direction::Outgoing);
        let outgoing = Message { body: "serialized for the peer".into(), ..message.clone() };
        let host = StoredHostSession { agent: "grok".into(), session_id: "original-thread".into() };
        store
            .db
            .execute_batch(
                "CREATE TRIGGER fail_send_queue AFTER INSERT ON outbox
                 BEGIN SELECT RAISE(FAIL, 'queue persistence failed'); END;",
            )
            .unwrap();
        let record = |message: &mut Message| {
            store.record_with_acceptance(
                message,
                false,
                false,
                &context(Direction::Outgoing),
                true,
                Some(SendAcceptance { sender: "source", host: Some(&host), outbox: Some(("peer", &outgoing)) }),
            )
        };
        assert!(record(&mut message).is_err());
        assert!(!store.has(&message.id).unwrap(), "a failed queue insert must roll back the message too");
        assert_eq!(store.db.query_row("SELECT count(*) FROM outbox", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        store.db.execute_batch("DROP TRIGGER fail_send_queue").unwrap();
        assert!(record(&mut message).unwrap());
        let queued: String = store.db.query_row("SELECT msg FROM outbox", [], |r| r.get(0)).unwrap();
        let queued: Message = serde_json::from_str(&queued).unwrap();
        assert_eq!(queued.id, message.id);
        assert_eq!(queued.body, outgoing.body);
        assert_eq!(store.sender_session_key(&message.id).unwrap().as_deref(), Some("source"));
        assert_eq!(store.message_host_session(&message.id, true).unwrap(), Some(host));
    }
    use crate::util;
    use std::collections::HashMap;

    fn attention_body(id: &str, direction: Direction) -> Message {
        let (from, to) =
            if direction == Direction::Incoming { ("bob/web", "alex/api") } else { ("alex/api", "bob/web") };
        Message { from: from.into(), from_agent: Some("codex".into()), files: Vec::new(), ..with_files(id, to) }
    }

    #[test]
    fn desktop_attention_keeps_its_baseline_pending_mail_and_every_new_body_across_restarts() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("attention.db");
        let store = Store::open(&path, dir.join("inbox")).unwrap();
        let seed = |store: &Store, id: &str, status: &str, team: &str, machine: &str, notify: bool| {
            let mut msg = Message { notify, ..attention_body(id, Direction::Incoming) };
            let ctx = RecordContext {
                team: Some(team.into()),
                recipient_machine: Some(machine.into()),
                ..context(Direction::Incoming)
            };
            store.record(&mut msg, status == "held", true, &ctx).unwrap();
            store.status(id, status, 1, &Why::new("recorded", "test state")).unwrap();
        };
        for (id, status) in [
            ("old-inbox", "inbox"),
            ("old-held", "held"),
            ("old-cc-held", "held_by_host"),
            ("old-read", "seen_by_model"),
        ] {
            seed(&store, id, status, "acme-id", "mbp", false);
        }
        for id in ["old-held", "old-cc-held"] {
            store
                .route_message(id, &MessageRoute { delivered_session: Some("alex/api".into()), ..Default::default() })
                .unwrap();
        }
        seed(&store, "old-team", "inbox", "old-team", "mbp", false);
        seed(&store, "other-machine", "inbox", "acme-id", "other", false);
        let items = store.attention_messages("acme-id", "alex", "mbp").unwrap();
        let mut ids: Vec<_> = items.iter().map(|(r, _, _)| r.message.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["old-cc-held", "old-held", "old-inbox"]);
        assert!(items.iter().all(|(_, _, unviewed)| !unviewed), "old pending mail is not a new body");
        let baseline = store.get("desktop_attention_baseline").unwrap().unwrap();
        for (r, revision, _) in items {
            store.mark_attention_viewed(&r.message.id, revision).unwrap();
        }
        for i in 0..55 {
            seed(&store, &format!("new-{i}"), "received", "acme-id", "mbp", true);
        }
        seed(&store, "ordinary-agent-mail", "received", "acme-id", "mbp", false);
        seed(&store, "new-team", "received", "other-team", "mbp", true);
        seed(&store, "new-machine", "received", "acme-id", "other", true);
        store.status("old-read", "replied", -1, &Why::new("peer_replied", "only old progress changed")).unwrap();
        let items = store.attention_messages("acme-id", "alex", "mbp").unwrap();
        assert_eq!(items.len(), 58, "no age or fifty-record limit removes notify bodies; ordinary mail stays out");
        assert!(!items.iter().any(|(r, _, _)| r.message.id == "ordinary-agent-mail"));
        assert_eq!(items.iter().filter(|(_, _, unviewed)| *unviewed).count(), 55);
        assert_eq!(store.get("desktop_attention_baseline").unwrap().as_deref(), Some(baseline.as_str()));
        let expected: Vec<_> = items.iter().map(|(r, revision, new)| (r.message.id.clone(), *revision, *new)).collect();
        drop(store);
        let store = Store::open(&path, dir.join("inbox")).unwrap();
        let actual: Vec<_> = store
            .attention_messages("acme-id", "alex", "mbp")
            .unwrap()
            .into_iter()
            .map(|(r, revision, new)| (r.message.id, revision, new))
            .collect();
        assert_eq!(actual, expected);
        for (id, revision, _) in actual {
            store.mark_attention_viewed(&id, revision).unwrap();
        }
        assert_eq!(store.attention_messages("acme-id", "alex", "mbp").unwrap().len(), 3);
        store.status("old-inbox", "ignored", 2, &Why::new("ignored_by_person", "settled")).unwrap();
        store
            .status("old-cc-held", "seen_by_model", 2, &Why::new("seen_in_transcript", "approved in the host"))
            .unwrap();
        let remaining = store.attention_messages("acme-id", "alex", "mbp").unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].0.message.id, "old-held");
        assert!(!remaining[0].2);
        assert_eq!(store.messages(&MessageFilter::default()).unwrap().len(), 64, "history is never cleared");
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A database from before the desktop's reminders were kept gets their table, and that is all: what the desktop
    /// counted from (its baseline) and what was viewed stay as they were. What is recorded in it stays, each once.
    #[test]
    fn the_reminders_table_comes_without_resetting_what_the_desktop_counts_from() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("reminders.db");
        let store = Store::open(&path, dir.join("inbox")).unwrap();
        let mut msg = attention_body("old", Direction::Incoming);
        let ctx = RecordContext {
            team: Some("acme-id".into()),
            recipient_machine: Some("mbp".into()),
            ..context(Direction::Incoming)
        };
        store.record(&mut msg, false, true, &ctx).unwrap();
        store.status("old", "inbox", 1, &Why::new("no_session", "test state")).unwrap();
        let before = store.attention_messages("acme-id", "alex", "mbp").unwrap();
        let baseline = store.get("desktop_attention_baseline").unwrap();
        store.db.execute_batch("DROP TABLE desktop_reminders").unwrap();
        drop(store);
        let key = crate::proto::ReminderKey { message_id: "old".into(), reason: "inbox".into() };
        for n in 0..2 {
            let store = Store::open(&path, dir.join("inbox")).unwrap();
            assert_eq!(store.get("desktop_attention_baseline").unwrap(), baseline);
            let now = store.attention_messages("acme-id", "alex", "mbp").unwrap();
            let shape = |items: &[(MessageRecord, i64, bool)]| {
                items.iter().map(|(r, revision, new)| (r.message.id.clone(), *revision, *new)).collect::<Vec<_>>()
            };
            assert_eq!(shape(&now), shape(&before));
            store.mark_reminded(std::slice::from_ref(&key), "banner", 10 + n).unwrap();
            assert_eq!(store.reminded("old").unwrap(), HashSet::from(["inbox".to_string()]));
            assert_eq!(store.reminded_by("old", "inbox").unwrap(), Some(("banner".into(), 10)), "the first stands");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn desktop_attention_does_not_reopen_viewed_bodies_for_progress_but_new_replies_are_new_content() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        assert!(store.attention_messages("acme-id", "alex", "mbp").unwrap().is_empty());
        let mut msg = Message { notify: true, ..attention_body("body", Direction::Incoming) };
        store.record(&mut msg, false, true, &context(Direction::Incoming)).unwrap();
        let revision = store.attention_messages("acme-id", "alex", "mbp").unwrap()[0].1;
        store.mark_attention_viewed(&msg.id, revision).unwrap();
        for status in ["handed_to_session", "seen_by_model", "replied", "seen_by_model"] {
            store.status(&msg.id, status, -1, &Why::new("peer_seen", "delivery or model progress")).unwrap();
        }
        store.event(&msg.id, &Why::new("stop_reminder", "an internal reminder")).unwrap();
        store
            .set_with_event("test:reply", "saved", &msg.id, &Why::new("sent_from_output", "internal reply bookkeeping"))
            .unwrap();
        assert!(store.attention_messages("acme-id", "alex", "mbp").unwrap().is_empty());
        let mut question = attention_body("question", Direction::Outgoing);
        store.record(&mut question, false, false, &context(Direction::Outgoing)).unwrap();
        let mut quiet_reply =
            Message { reply_to: Some(question.id.clone()), ..attention_body("quiet-reply", Direction::Incoming) };
        store.record(&mut quiet_reply, false, true, &context(Direction::Incoming)).unwrap();
        assert!(
            store.attention_messages("acme-id", "alex", "mbp").unwrap().is_empty(),
            "ordinary replies without notify do not enter the island"
        );
        let mut reply = Message {
            reply_to: Some(question.id.clone()),
            notify: true,
            ..attention_body("reply", Direction::Incoming)
        };
        store.record(&mut reply, false, true, &context(Direction::Incoming)).unwrap();
        let items = store.attention_messages("acme-id", "alex", "mbp").unwrap();
        assert_eq!(items.len(), 1, "a notify reply is one new body, not a second outgoing receipt");
        assert_eq!(items[0].0.message.id, reply.id);
        assert_eq!(items[0].0.root_id, question.id);
        assert!(items[0].2);
        assert_eq!(store.record_by_id(&question.id).unwrap().unwrap().status, "replied");
    }

    #[test]
    fn desktop_attention_distinguishes_local_recipients_from_own_cli_sends_and_remote_waiting() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        store.attention_messages("acme-id", "alex", "mbp").unwrap();
        let local = || RecordContext { recipient_machine: Some("mbp".into()), ..context(Direction::Outgoing) };
        for (id, from, agent) in [
            ("own-cli", "alex/custom", Some("cli")),
            ("old-terminal", "alex/terminal", None),
            ("cli-key", "alex/custom", None),
        ] {
            let mut msg = Message {
                from: from.into(),
                to: "alex/api".into(),
                from_agent: agent.map(String::from),
                ..attention_body(id, Direction::Outgoing)
            };
            store.record(&mut msg, false, true, &local()).unwrap();
            if id == "cli-key" {
                store.sent_from_session(id, "cli:custom").unwrap();
            }
        }
        let mut agent =
            Message { to: "alex/terminal".into(), notify: true, ..attention_body("local-agent", Direction::Outgoing) };
        store.record(&mut agent, false, true, &local()).unwrap();
        let mut peer_cli = Message {
            from: "bob/terminal".into(),
            from_agent: Some("cli".into()),
            notify: true,
            ..attention_body("peer-cli", Direction::Incoming)
        };
        store.record(&mut peer_cli, false, true, &context(Direction::Incoming)).unwrap();
        let mut ordinary = attention_body("ordinary-incoming", Direction::Incoming);
        store.record(&mut ordinary, false, true, &context(Direction::Incoming)).unwrap();
        let mut resuming = attention_body("resuming-offline", Direction::Incoming);
        store.record(&mut resuming, false, true, &context(Direction::Incoming)).unwrap();
        store
            .route_message(
                "resuming-offline",
                &MessageRoute {
                    delivered_session: Some("alex/api".into()),
                    reason: Some(Why::new("session_resumed", "offline session is being resumed")),
                    ..Default::default()
                },
            )
            .unwrap();
        for (id, status) in [
            ("remote-inbox", "inbox"),
            ("remote-held", "held"),
            ("remote-cc-held", "held_by_host"),
            ("retrying", "turn_failed"),
        ] {
            let mut msg = attention_body(id, Direction::Outgoing);
            store.record(&mut msg, false, false, &context(Direction::Outgoing)).unwrap();
            store.status(id, status, 1, &Why::new("peer_received", "waiting on their machine")).unwrap();
        }
        for (id, status) in [("ignored", "ignored"), ("notice", "notice")] {
            let mut msg = Message { notify: true, ..attention_body(id, Direction::Incoming) };
            store.record(&mut msg, false, true, &context(Direction::Incoming)).unwrap();
            store.status(id, status, 1, &Why::new("system_notice", "not a new body for the person")).unwrap();
        }
        let mut own_held = Message {
            from_agent: Some("cli".into()),
            to: "alex/api".into(),
            ..attention_body("own-held", Direction::Outgoing)
        };
        store.record(&mut own_held, true, true, &local()).unwrap();
        let items = store.attention_messages("acme-id", "alex", "mbp").unwrap();
        let mut ids: Vec<_> = items.iter().map(|(r, _, _)| r.message.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["local-agent", "own-held", "peer-cli", "resuming-offline"]);
        assert!(
            !items.iter().find(|(r, _, _)| r.message.id == "own-held").unwrap().2,
            "sticky is independent of new content"
        );
        assert!(
            !items.iter().find(|(r, _, _)| r.message.id == "resuming-offline").unwrap().2,
            "in-progress offline resume is passive and never counted as unviewed"
        );
        assert!(
            items
                .iter()
                .filter(|(r, _, _)| !matches!(r.message.id.as_str(), "own-held" | "resuming-offline"))
                .all(|(_, _, new)| *new)
        );
        // Once the offline resume finishes handing off, it leaves the island cleanly.
        store.status("resuming-offline", "handed_to_session", 2, &Why::new("handed_queue", "queued")).unwrap();
        let after = store.attention_messages("acme-id", "alex", "mbp").unwrap();
        assert!(!after.iter().any(|(r, _, _)| r.message.id == "resuming-offline"));
    }

    #[test]
    fn desktop_attention_surfaces_each_terminal_failure_once_without_reviving_notices() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let mut old = attention_body("old-failure", Direction::Outgoing);
        store.record(&mut old, false, false, &context(Direction::Outgoing)).unwrap();
        store.status(&old.id, "expired", 1, &Why::new("peer_expired", "already ended before desktop started")).unwrap();
        assert!(store.attention_messages("acme-id", "alex", "mbp").unwrap().is_empty());
        let mut msg = Message { from_agent: Some("cli".into()), ..attention_body("failure", Direction::Outgoing) };
        store.record(&mut msg, false, false, &context(Direction::Outgoing)).unwrap();
        assert!(store.attention_messages("acme-id", "alex", "mbp").unwrap().is_empty());
        for status in ["expired", "rejected"] {
            store.status(&msg.id, status, -1, &Why::new("peer_expired", "a terminal result")).unwrap();
            let items = store.attention_messages("acme-id", "alex", "mbp").unwrap();
            assert_eq!(items.len(), 1);
            let revision = items[0].1;
            assert!(items[0].2);
            store.event(&msg.id, &Why::new("peer_notice", "same result with more evidence")).unwrap();
            assert_eq!(store.attention_messages("acme-id", "alex", "mbp").unwrap()[0].1, revision);
            store.mark_attention_viewed(&msg.id, revision).unwrap();
            store.event(&msg.id, &Why::new("sent_from_output", "later technical bookkeeping")).unwrap();
            assert!(store.attention_messages("acme-id", "alex", "mbp").unwrap().is_empty());
        }
        store.status(&msg.id, "expired", 2, &Why::new("peer_expired", "same outcome recorded again")).unwrap();
        assert!(store.attention_messages("acme-id", "alex", "mbp").unwrap().is_empty());
        for direction in [Direction::Incoming, Direction::Outgoing] {
            let id = if direction == Direction::Incoming { "incoming-notice" } else { "outgoing-notice" };
            let mut notice = attention_body(id, direction);
            store.record(&mut notice, false, direction == Direction::Incoming, &context(direction)).unwrap();
            store.status(id, "notice", 1, &Why::new("system_notice", "a notice about another message")).unwrap();
            store.status(id, "expired", 2, &Why::new("peer_expired", "notice delivery expired")).unwrap();
        }
        assert!(store.attention_messages("acme-id", "alex", "mbp").unwrap().is_empty());
    }

    #[test]
    fn desktop_attention_batch_is_atomic_and_stale_clicks_do_not_consume_new_content_or_failures() {
        use crate::proto::AttentionRevision;
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("attention.db");
        let store = Store::open(&path, dir.join("inbox")).unwrap();
        store.attention_messages("acme-id", "alex", "mbp").unwrap();
        for id in ["first", "second"] {
            let mut msg = Message { notify: true, ..attention_body(id, Direction::Incoming) };
            store.record(&mut msg, false, true, &context(Direction::Incoming)).unwrap();
        }
        let displayed = store.attention_messages("acme-id", "alex", "mbp").unwrap();
        let revision = |id: &str| displayed.iter().find(|(r, _, _)| r.message.id == id).unwrap().1;
        let old = revision("first");
        assert!(store.mark_attention_viewed_batch(&[]).is_ok());
        let invalid = [
            AttentionRevision { message_id: "first".into(), revision: old },
            AttentionRevision { message_id: "second".into(), revision: old },
        ];
        assert!(store.mark_attention_viewed_batch(&invalid).is_err());
        assert_eq!(
            store.attention_messages("acme-id", "alex", "mbp").unwrap().len(),
            2,
            "a bad later item rolls back the earlier acknowledgement"
        );
        for bad in [0, -1, i64::MAX] {
            assert!(store.mark_attention_viewed("first", bad).is_err());
        }
        assert!(store.mark_attention_viewed("missing", old).is_err());
        let other = Store::open(&path, dir.join("inbox")).unwrap();
        other.status("first", "expired", -1, &Why::new("peer_expired", "failed after the displayed body")).unwrap();
        let mut question = attention_body("question", Direction::Outgoing);
        store.record(&mut question, false, false, &context(Direction::Outgoing)).unwrap();
        let mut reply = Message {
            reply_to: Some(question.id.clone()),
            notify: true,
            ..attention_body("reply", Direction::Incoming)
        };
        store.record(&mut reply, false, true, &context(Direction::Incoming)).unwrap();
        let before = serde_json::to_value(store.record_by_id("first").unwrap()).unwrap();
        let updates: Vec<_> = displayed
            .iter()
            .map(|(r, revision, _)| AttentionRevision { message_id: r.message.id.clone(), revision: *revision })
            .collect();
        store.mark_attention_viewed_batch(&updates).unwrap();
        let items = store.attention_messages("acme-id", "alex", "mbp").unwrap();
        assert_eq!(items.len(), 2, "the new reply and terminal failure survive an old body click");
        let current = items.iter().find(|(r, _, _)| r.message.id == "first").unwrap().1;
        assert!(current > old && items.iter().all(|(_, _, new)| *new));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let ready = barrier.clone();
        let stale = std::thread::spawn(move || {
            ready.wait();
            other.mark_attention_viewed("first", old).unwrap();
        });
        barrier.wait();
        store.mark_attention_viewed("first", current).unwrap();
        stale.join().unwrap();
        let after = store.attention_messages("acme-id", "alex", "mbp").unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].0.message.id, reply.id);
        assert_eq!(
            serde_json::to_value(store.record_by_id("first").unwrap()).unwrap(),
            before,
            "viewing changes no delivery state or timeline"
        );
        assert_eq!(
            store
                .db
                .query_row("SELECT desktop_seen_seq FROM messages WHERE id = 'first'", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            current
        );
        store.mark_attention_viewed_batch(&[AttentionRevision { message_id: reply.id, revision: after[0].1 }]).unwrap();
        drop(store);
        let store = Store::open(&path, dir.join("inbox")).unwrap();
        assert!(store.attention_messages("acme-id", "alex", "mbp").unwrap().is_empty());
        assert_eq!(store.get("desktop_attention_baseline").unwrap().as_deref(), Some("0"));
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_write_check_preserves_the_header_and_stored_contents() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE kept (body TEXT); INSERT INTO kept VALUES ('permanent'); PRAGMA user_version = 17;",
        )
        .unwrap();
        write_check(&mut db).unwrap();
        assert_eq!(db.pragma_query_value::<i64, _>(None, "user_version", |r| r.get(0)).unwrap(), 17);
        assert_eq!(db.query_row::<String, _, _>("SELECT body FROM kept", [], |r| r.get(0)).unwrap(), "permanent");
        assert!(db.is_autocommit());
        db.pragma_update(None, "query_only", true).unwrap();
        assert_eq!(write_check(&mut db).unwrap_err().sqlite_error_code(), Some(rusqlite::ErrorCode::ReadOnly));
        assert!(db.is_autocommit());
        db.pragma_update(None, "query_only", false).unwrap();
        write_check(&mut db).unwrap();
    }

    #[test]
    fn a_write_check_detects_a_read_only_connection_and_a_locked_writer_and_recovers() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("network.db");
        let mut first = Connection::open(&path).unwrap();
        write_check(&mut first).unwrap();
        let mut readonly = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(write_check(&mut readonly).unwrap_err().sqlite_error_code(), Some(rusqlite::ErrorCode::ReadOnly));
        let mut second = Connection::open(&path).unwrap();
        second.busy_timeout(std::time::Duration::from_millis(25)).unwrap();
        let tx = first.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        assert_eq!(write_check(&mut second).unwrap_err().sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy));
        assert!(second.is_autocommit());
        tx.rollback().unwrap();
        write_check(&mut second).unwrap();
        drop((first, second, readonly));
        Store::check_writable(&path).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn checking_a_missing_database_does_not_create_one() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("network.db");
        let error = Store::check_writable(&path).unwrap_err();
        assert!(format!("{error:#}").contains("is not writable"));
        assert!(!path.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn startup_and_doctor_write_checks_preserve_the_migrated_header_and_hooked_sessions() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("network.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(SCHEMA).unwrap();
        db.pragma_update(None, "user_version", 17).unwrap();
        db.execute("INSERT INTO sessions (name, key, agent, cwd, tier, last_seen) VALUES ('kept', 'cursor:c1', 'cursor', '/work/api', 'pull', 1)", []).unwrap();
        drop(db);

        let store = Store::open(&path, dir.join("inbox")).unwrap();
        assert_eq!(store.db.pragma_query_value::<i64, _>(None, "user_version", |r| r.get(0)).unwrap(), 17);
        for name in ["pid", "hooked_at", "busy", "host"] {
            assert!(
                store
                    .db
                    .prepare("SELECT 1 FROM pragma_table_info('sessions') WHERE name = ?1")
                    .unwrap()
                    .exists([name])
                    .unwrap()
            );
        }
        store.hooked("kept", Some(7), 10, true, true).unwrap();
        store.db.pragma_update(None, "user_version", 23).unwrap();
        drop(store);

        Store::check_writable(&path).unwrap();
        let store = Store::open(&path, dir.join("inbox")).unwrap();
        assert_eq!(store.db.pragma_query_value::<i64, _>(None, "user_version", |r| r.get(0)).unwrap(), 23);
        let hooked = store.hooked_sessions().unwrap();
        assert_eq!(hooked.len(), 1);
        assert_eq!(hooked[0].0.key, "cursor:c1");
        assert_eq!(hooked[0].1, Hooked { pid: Some(7), at: 10, busy: true, host: true });
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn context(direction: Direction) -> RecordContext {
        let (sender, recipient) = if direction == Direction::Outgoing { ("mbp", "xps") } else { ("xps", "mbp") };
        RecordContext {
            direction,
            team: Some("acme-id".into()),
            sender_machine: Some(sender.into()),
            sender_key: None,
            recipient_machine: Some(recipient.into()),
            requested_recipient: "lars/api@xps".into(),
            sender_project: Some("api".into()),
            recipient_project: Some("web".into()),
        }
    }

    #[test]
    fn notification_channels_leave_delivery_approval_and_read_state_unchanged() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        for (id, status, held) in
            [("pending", "inbox", false), ("approval", "held", true), ("answer", "replied", false)]
        {
            let mut msg = Message { id: id.into(), ..Message::plain("sven/claude", "lars/api", "FYI") };
            store.record(&mut msg, held, false, &context(Direction::Incoming)).unwrap();
            store.status(id, status, 2, &Why::new("recorded", "initial state")).unwrap();
            store.db.execute("UPDATE messages SET read_at = 42 WHERE id = ?1", [id]).unwrap();
            let state = || {
                store
                    .db
                    .query_row("SELECT status, held, read_at FROM messages WHERE id = ?1", [id], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, Option<i64>>(2)?))
                    })
                    .unwrap()
            };
            let before = state();
            let events = store.record_by_id(id).unwrap().unwrap().timeline.len();
            let feishu = NotificationChannel::Feishu { binding: "binding-fingerprint".into() };
            let evidence = Why::new("feishu_notified", "Feishu confirmed delivery");
            assert_eq!(store.notification_channel(id).unwrap(), None);
            assert!(store.record_notification_channel(id, &feishu, Some(&evidence)).unwrap());
            assert_eq!(store.notification_channel(id).unwrap(), Some(feishu.clone()));
            assert!(!store.record_notification_channel(id, &feishu, Some(&evidence)).unwrap());
            assert_eq!(store.record_by_id(id).unwrap().unwrap().timeline.len(), events + 1);
            assert!(store.record_notification_channel(id, &NotificationChannel::Peerly, None).unwrap());
            assert_eq!(store.notification_channel(id).unwrap(), Some(NotificationChannel::Peerly));
            assert_eq!(store.record_by_id(id).unwrap().unwrap().timeline.len(), events + 1);
            assert_eq!(state(), before);
        }
    }

    #[test]
    fn notification_channel_and_evidence_commit_together_and_survive_restart() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notifications.db");
        let feishu = NotificationChannel::Feishu { binding: "binding-fingerprint".into() };
        {
            let store = Store::open(&path, dir.join("inbox")).unwrap();
            assert!(store.record_notification_channel("missing", &feishu, None).is_err());
            assert_eq!(store.notification_channel("missing").unwrap(), None);
            let mut msg = Message { id: "notification".into(), ..Message::plain("sven/claude", "lars/api", "FYI") };
            store.record(&mut msg, false, false, &context(Direction::Incoming)).unwrap();
            let evidence = Why::new("feishu_notified", "Feishu confirmed delivery");
            assert!(store.record_notification_channel(&msg.id, &feishu, Some(&evidence)).unwrap());
            let events = store.record_by_id(&msg.id).unwrap().unwrap().timeline.len();
            store
                .db
                .execute_batch(
                    "CREATE TEMP TRIGGER fail_notification_evidence BEFORE INSERT ON message_status
                 WHEN NEW.evidence_kind = 'feishu_failed'
                 BEGIN SELECT RAISE(ABORT, 'test evidence failure'); END;",
                )
                .unwrap();
            let failed = Why::new("feishu_failed", "Feishu failed; use Peerly");
            assert!(store.record_notification_channel(&msg.id, &NotificationChannel::Peerly, Some(&failed)).is_err());
            assert_eq!(store.notification_channel(&msg.id).unwrap(), Some(feishu.clone()));
            assert_eq!(store.record_by_id(&msg.id).unwrap().unwrap().timeline.len(), events);
        }
        let store = Store::open(&path, dir.join("inbox")).unwrap();
        assert_eq!(store.notification_channel("notification").unwrap(), Some(feishu.clone()));
        assert!(!store.record_notification_channel("notification", &feishu, None).unwrap());
        assert!(
            store
                .record_notification_channel(
                    "notification",
                    &NotificationChannel::Peerly,
                    Some(&Why::new("notification_peerly", "use Peerly after disconnect")),
                )
                .unwrap()
        );
        assert_eq!(store.notification_channel("notification").unwrap(), Some(NotificationChannel::Peerly));
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn notification_metadata_keeps_task_reasons_separate_from_feishu_inbox_receipts() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        for (status, reason) in [("inbox", "no_session"), ("ignored", "ignored_by_person")] {
            for metadata in ["feishu_notified", "feishu_failed", "notification_peerly"] {
                let id = format!("{status}-{metadata}");
                let mut msg = Message { id: id.clone(), ..Message::plain("sven/claude", "lars/api", "FYI") };
                store.record(&mut msg, false, false, &context(Direction::Incoming)).unwrap();
                store.status(&id, status, 2, &Why::new(reason, "original reason")).unwrap();
                let channel = if metadata == "feishu_notified" {
                    NotificationChannel::Feishu { binding: "binding-fingerprint".into() }
                } else {
                    NotificationChannel::Peerly
                };
                store
                    .record_notification_channel(&id, &channel, Some(&Why::new(metadata, "notification metadata")))
                    .unwrap();
                let steps = store.progress_of("acme-id", "sven", "xps", "peer", 0, 100).unwrap();
                let step = steps.iter().find(|p| p.id == id).unwrap();
                let reported =
                    if status == "inbox" && metadata == "feishu_notified" { "feishu_notified" } else { reason };
                assert_eq!(step.why.as_deref(), Some(reported));
                assert_eq!(step.stage, crate::progress::told(status));
            }
        }
    }

    #[test]
    fn a_feishu_receipt_updates_the_senders_explanation_without_advancing_the_message() {
        let sender = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let receiver = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let mut msg = Message { id: "channel-explanation".into(), ..Message::plain("sven/claude", "lars/api", "FYI") };
        let outgoing = context(Direction::Outgoing);
        sender.record(&mut msg, false, false, &outgoing).unwrap();
        let incoming = RecordContext { direction: Direction::Incoming, ..outgoing };
        receiver.record(&mut msg, false, false, &incoming).unwrap();
        receiver.status(&msg.id, "inbox", 2, &Why::new("no_session", "waiting for the person")).unwrap();
        let progress = || {
            let steps = receiver.progress_of("acme-id", "sven", "mbp", "peer", 0, 10).unwrap();
            crate::progress::tidy(steps).pop().unwrap()
        };
        let first = progress();
        assert_eq!(first.why.as_deref(), Some("no_session"));
        assert!(sender.take_progress("acme-id", "lars", "xps", &first).unwrap());
        receiver
            .record_notification_channel(
                &msg.id,
                &NotificationChannel::Feishu { binding: "private-binding-fingerprint".into() },
                Some(&Why::new("feishu_notified", "Feishu confirmed delivery")),
            )
            .unwrap();
        let notified = progress();
        assert_eq!((notified.stage.as_str(), notified.why.as_deref()), ("inbox", Some("feishu_notified")));
        assert!(!serde_json::to_string(&notified).unwrap().contains("private-binding-fingerprint"));
        assert!(!sender.take_progress("acme-id", "lars", "xps", &notified).unwrap(), "only the explanation changes");
        let record = sender.record_by_id(&msg.id).unwrap().unwrap();
        assert_eq!((record.status.as_str(), record.stage.as_str(), record.read_at), ("inbox", "inbox", None));
        assert_eq!(record.peer_why.as_deref(), Some("feishu_notified"));
        let text = crate::render::sent(&[record], util::now_ms());
        assert!(text.contains("notified via Feishu; awaiting the person's handling"), "{text}");
        assert!(!text.contains("person's inbox") && !text.contains("lars's inbox"), "{text}");
        let received = receiver.record_by_id(&msg.id).unwrap().unwrap();
        assert_eq!((received.status.as_str(), received.read_at), ("inbox", None));
        assert!(
            !receiver
                .db
                .query_row("SELECT held FROM messages WHERE id = ?1", [&msg.id], |r| r.get::<_, bool>(0))
                .unwrap()
        );
        receiver
            .record_notification_channel(
                &msg.id,
                &NotificationChannel::Peerly,
                Some(&Why::new("notification_peerly", "use Peerly after disconnect")),
            )
            .unwrap();
        let fallback = progress();
        assert_eq!(fallback.why.as_deref(), Some("no_session"));
        assert!(!sender.take_progress("acme-id", "lars", "xps", &fallback).unwrap());
        let record = sender.record_by_id(&msg.id).unwrap().unwrap();
        assert_eq!(record.peer_why.as_deref(), Some("no_session"));
        assert!(crate::render::sent(&[record], util::now_ms()).contains("lars's inbox"));
        sender.status(&msg.id, "replied", 3, &Why::new("reply_received", "a real reply arrived")).unwrap();
        assert!(!sender.take_progress("acme-id", "lars", "xps", &notified).unwrap());
        let record = sender.record_by_id(&msg.id).unwrap().unwrap();
        assert_eq!(record.status, "replied");
        assert!(crate::render::sent(&[record], util::now_ms()).ends_with(": replied\n"));
    }

    #[test]
    fn clearing_a_reminder_reports_ignored_without_overwriting_a_reply() {
        let sender = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let receiver = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        for (id, replied, reason) in [
            ("01IGNORED", false, "ignored_by_person"),
            ("01ANSWERED", true, "ignored_by_person"),
            ("01NOACTION", false, "lead_no_action"),
            ("01LEGACY", false, "ignored_by_person"),
        ] {
            let mut msg = Message { id: id.into(), ..Message::plain("sven/claude", "lars/api", "FYI") };
            let outgoing = context(Direction::Outgoing);
            sender.record(&mut msg, false, false, &outgoing).unwrap();
            sender.outbox_add("peer", &msg).unwrap();
            let incoming = RecordContext { direction: Direction::Incoming, ..outgoing };
            receiver.record(&mut msg, false, false, &incoming).unwrap();
            receiver.status(id, "inbox", 2, &Why::new("no_session", "waiting for the person")).unwrap();
            receiver.status(id, "ignored", 3, &Why::new(reason, "no further handling")).unwrap();
            receiver.event(id, &Why::new("peer_received", "an unrelated later event")).unwrap();
            if replied {
                sender.status(id, "replied", 2, &Why::new("reply_received", "a reply already arrived")).unwrap();
            } else if id == "01LEGACY" {
                sender.status(id, "rejected", 2, &Why::new("peer_rejected", "old ambiguous refusal")).unwrap();
            }
            let steps = receiver.progress_of("acme-id", "sven", "mbp", "peer", 0, 10).unwrap();
            let step = crate::progress::tidy(steps).into_iter().find(|p| p.id == id).unwrap();
            assert_eq!(step.stage, "refused", "the wire stage stays compatible with old peers");
            assert_eq!(step.why.as_deref(), Some(reason), "the receiver must distinguish clearing from rejection");
            assert!(!sender.take_progress("acme-id", "stranger", "xps", &step).unwrap());
            assert!(sender.take_progress("acme-id", "lars", "xps", &step).unwrap());
            let record = sender.record_by_id(id).unwrap().unwrap();
            assert_eq!(record.status, if replied { "replied" } else { "ignored" });
            assert_eq!(record.stage, if replied { "replied" } else { "ignored" });
            let event = record.timeline.last().unwrap();
            assert_eq!(event.evidence_kind.as_deref(), Some("peer_ignored"));
            assert_eq!(event.evidence_args.get("why").map(String::as_str), Some(reason));
            let ambiguous = crate::progress::Progress { why: None, ..step.clone() };
            assert!(!sender.take_progress("acme-id", "lars", "xps", &ambiguous).unwrap());
            assert!(!sender.take_progress("acme-id", "lars", "xps", &step).unwrap(), "a replay adds no event");
            assert_eq!(sender.record_by_id(id).unwrap().unwrap().timeline.len(), record.timeline.len());
            // A delayed acknowledgement cannot turn a cleared reminder or a reply into a failure.
            sender.outbox_done(id, "refused", "late acknowledgement").unwrap();
            assert_eq!(sender.record_by_id(id).unwrap().unwrap().status, record.status);
            // A real reply can still follow an ignored reminder.
            let reply = crate::progress::Progress { stage: "replied".into(), why: None, ..step };
            sender.take_progress("acme-id", "lars", "xps", &reply).unwrap();
            assert_eq!(sender.record_by_id(id).unwrap().unwrap().status, "replied");
        }
    }

    #[test]
    fn an_ignore_reason_only_qualifies_a_refused_step() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let mut msg = Message { id: "01NOTIGNORED".into(), ..Message::plain("sven/claude", "lars/api", "FYI") };
        store.record(&mut msg, false, false, &context(Direction::Outgoing)).unwrap();
        let step = crate::progress::Progress {
            id: msg.id.clone(),
            stage: "inbox".into(),
            at: 2,
            delivered_session: None,
            expect: None,
            no_reply: false,
            why: Some("ignored_by_person".into()),
            to: None,
        };
        store.take_progress("acme-id", "lars", "xps", &step).unwrap();
        assert_eq!(store.record_by_id(&msg.id).unwrap().unwrap().status, "inbox");
        let refused = crate::progress::Progress { stage: "refused".into(), why: None, ..step };
        store.take_progress("acme-id", "lars", "xps", &refused).unwrap();
        assert_eq!(store.record_by_id(&msg.id).unwrap().unwrap().status, "rejected");
        store.status(&msg.id, "notice", 3, &Why::new("system_notice", "a system notice")).unwrap();
        let reply = crate::progress::Progress { stage: "replied".into(), ..refused };
        assert!(!store.take_progress("acme-id", "lars", "xps", &reply).unwrap());
        assert_eq!(store.record_by_id(&msg.id).unwrap().unwrap().status, "notice");
    }

    #[test]
    fn host_session_bindings_survive_restart_and_clear_without_changing_reply_routing() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("host-sessions.db");
        let source = StoredHostSession { agent: "codex".into(), session_id: "source-native-uuid".into() };
        let receiver = StoredHostSession { agent: "claude-code".into(), session_id: "receiver-native-uuid".into() };
        let next = StoredHostSession { session_id: "next-native-uuid".into(), ..receiver.clone() };
        {
            let store = Store::open(&db, dir.join("inbox")).unwrap();
            let mut msg = Message { files: Vec::new(), ..with_files("native-bindings", "lars/api") };
            store.record(&mut msg, false, false, &context(Direction::Outgoing)).unwrap();
            assert_eq!(store.message_host_session(&msg.id, true).unwrap(), None);
            assert_eq!(store.message_host_session(&msg.id, false).unwrap(), None);
            store.sent_from_session(&msg.id, "codex:original").unwrap();
            store.bind_message_session(&msg.id, true, &source).unwrap();
            store.bind_message_session(&msg.id, false, &receiver).unwrap();
            store.move_old_names("codex:original", "codex:after-clear").unwrap();
            store.bind_message_session(&msg.id, true, &next).unwrap();
            store.bind_message_session(&msg.id, false, &next).unwrap();
            assert_eq!(store.sender_session_key(&msg.id).unwrap().as_deref(), Some("codex:after-clear"));
            assert_eq!(store.message_host_session(&msg.id, true).unwrap(), Some(source.clone()));
            assert_eq!(store.message_host_session(&msg.id, false).unwrap(), Some(next.clone()));
            let public = serde_json::to_string(&store.record_by_id(&msg.id).unwrap().unwrap()).unwrap();
            assert!(!public.contains("source-native-uuid") && !public.contains("next-native-uuid"));
            assert!(!serde_json::to_string(&msg).unwrap().contains("native-uuid"));
            let empty = StoredHostSession { agent: "codex".into(), session_id: String::new() };
            assert!(store.bind_message_session(&msg.id, false, &empty).is_err());
        }
        let store = Store::open(&db, dir.join("inbox")).unwrap();
        assert_eq!(store.message_host_session("native-bindings", true).unwrap(), Some(source));
        assert_eq!(store.message_host_session("native-bindings", false).unwrap(), Some(next));
        assert_eq!(store.message_host_session("missing", true).unwrap(), None);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_session_rename_reports_its_new_route_even_without_a_status_change() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let incoming = RecordContext { sender_key: Some("peer".into()), ..context(Direction::Incoming) };
        let mut m = Message { files: Vec::new(), ..with_files("rename-route", "alex/old") };
        store.record(&mut m, false, true, &incoming).unwrap();
        store
            .route_message(&m.id, &MessageRoute { delivered_session: Some(m.to.clone()), ..Default::default() })
            .unwrap();
        let routed = store.progress_of("acme-id", "sven", "xps", "peer", 0, 10).unwrap().remove(0);
        // A route change must follow the latest status too, even within one clock tick or after a clock adjustment.
        store.status(&m.id, "seen_by_model", routed.at + 100, &Why::new("seen_in_transcript", "read")).unwrap();
        let before = store.progress_of("acme-id", "sven", "xps", "peer", 0, 10).unwrap().remove(0);
        // The same person/session on another machine is not this machine's conversation to rename.
        let mut remote = Message { id: "remote-route".into(), ..m.clone() };
        store.record(&mut remote, false, false, &context(Direction::Outgoing)).unwrap();
        let step = crate::progress::Progress {
            id: remote.id.clone(),
            stage: "accepted".into(),
            at: 10,
            delivered_session: Some("alex/old".into()),
            expect: None,
            no_reply: false,
            why: None,
            to: None,
        };
        store.take_progress("acme-id", "alex", "xps", &step).unwrap();
        store.rename("codex:1", "old", "new", "alex/old", "alex/new").unwrap();
        let after = store.progress_of("acme-id", "sven", "xps", "peer", before.at + 1, 10).unwrap().remove(0);
        assert_eq!(after.stage, before.stage);
        assert!(after.at > before.at);
        assert_eq!(after.delivered_session.as_deref(), Some("alex/new"));
        assert_eq!(store.delivered_session_of(&remote.id).unwrap().as_deref(), Some("alex/old"));
        assert_eq!(store.record_by_id(&m.id).unwrap().unwrap().requested_recipient, incoming.requested_recipient);
    }

    /// A message sent to a teammate's project is kept as to that project, not to a session so called, and nothing here
    /// places it: that machine picks its session.
    #[test]
    fn a_message_to_a_teammates_project_is_kept_as_to_it_and_left_to_its_machine() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let outgoing = RecordContext { recipient_project: None, ..context(Direction::Outgoing) };
        let mut m = Message { files: Vec::new(), ..with_files("a", "lars/api") };
        store.record(&mut m, false, false, &outgoing).unwrap();
        store.remote_project("a", "api").unwrap();
        let r = store.record_by_id("a").unwrap().unwrap();
        assert_eq!((r.recipient.project.as_deref(), r.recipient.session.as_deref()), (Some("api"), None));
        store.status("a", "received", 20, &Why::new("peer_received", "taken there")).unwrap();
        assert!(store.unplaced(Some("acme-id")).unwrap().is_empty());
        // One kept here stays as it is.
        let mut here = Message { files: Vec::new(), ..with_files("b", "alex/web") };
        store.record(&mut here, false, true, &context(Direction::Incoming)).unwrap();
        store.remote_project("b", "other").unwrap();
        assert_eq!(store.record_by_id("b").unwrap().unwrap().recipient.project.as_deref(), Some("web"));
    }

    #[test]
    fn what_a_person_and_the_sessions_here_said_to_each_other_is_theirs_handed_and_what_the_sessions_wrote() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let (incoming, outgoing) = (context(Direction::Incoming), context(Direction::Outgoing));
        let keep = |id: &str, from: &str, to: &str, at: i64, context: &RecordContext| {
            let mut m = Message {
                from: from.into(),
                body: format!("about {id}"),
                sent_at: at,
                files: Vec::new(),
                ..with_files(id, to)
            };
            store.record(&mut m, false, false, context).unwrap();
        };
        // Theirs, handed to a session here, and one not handed yet (being picked for).
        keep("handed", "lars/web-codex", "alex/api", 10, &incoming);
        let to = MessageRoute { delivered_session: Some("alex/api-claude".into()), ..Default::default() };
        store.route_message("handed", &to).unwrap();
        keep("waiting", "lars/web-codex", "alex/api", 20, &incoming);
        // What sessions here wrote them, to someone else, and too long ago.
        keep("wrote", "alex/api-claude-2", "lars/web-codex", 30, &outgoing);
        keep("other", "alex/api-claude", "sven/x", 40, &outgoing);
        keep("old", "alex/api-claude", "lars/web", 1, &outgoing);
        let exchange = |session: &str, wrote, at, id: &str| Exchange {
            session: session.into(),
            wrote,
            at,
            body: format!("about {id}"),
        };
        assert_eq!(
            store.exchanges(Some("acme-id"), "lars", 5).unwrap(),
            [exchange("alex/api-claude-2", true, 30, "wrote"), exchange("alex/api-claude", false, 10, "handed")]
        );
        assert!(store.exchanges(Some("other-team"), "lars", 0).unwrap().is_empty());
    }

    #[test]
    fn each_why_code_is_unique() {
        let mut codes = WHY_CODES.to_vec();
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), WHY_CODES.len());
    }

    #[test]
    fn explicit_person_replies_cannot_join_another_team_or_machine() {
        let store = Store::open(std::path::Path::new(":memory:"), temp_inbox()).unwrap();
        let mut parent = Message {
            id: "inbox".into(),
            from: "bob/source".into(),
            to: "alice/api".into(),
            files: vec![],
            ..with_files("base", "alice/api")
        };
        let incoming = context(Direction::Incoming);
        store.record(&mut parent, false, false, &incoming).unwrap();
        store
            .route_message(&parent.id, &MessageRoute { recipient_project: Some("api".into()), ..Default::default() })
            .unwrap();
        store.status(&parent.id, "inbox", 1, &Why::new("no_session", "waiting")).unwrap();
        for (id, team, machine) in
            [("other-team", "other", "xps"), ("other-machine", "acme-id", "other"), ("correct", "acme-id", "xps")]
        {
            let mut reply = Message {
                id: id.into(),
                from: "alice/terminal".into(),
                to: "bob/source".into(),
                reply_to: Some(parent.id.clone()),
                ..parent.clone()
            };
            let outgoing = RecordContext {
                team: Some(team.into()),
                recipient_machine: Some(machine.into()),
                ..context(Direction::Outgoing)
            };
            store.record(&mut reply, false, false, &outgoing).unwrap();
            store.person_reply(id, &parent.id, "alice").unwrap();
            assert_eq!(store.record_by_id(id).unwrap().unwrap().root_id, if id == "correct" { "inbox" } else { id });
        }
        assert_eq!(store.record_by_id("inbox").unwrap().unwrap().status, "replied");
        assert_eq!(store.thread("inbox").unwrap().len(), 2);
    }

    #[test]
    fn outgoing_history_survives_ack_expiry_and_restart_with_all_fields() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("history.db");
        let store = Store::open(&db, dir.join("inbox")).unwrap();
        let mut first = with_files("a", "lars/api");
        first.sent_at = 10;
        let mut second = Message { id: "b".into(), sent_at: 20, ..first.clone() };
        let outgoing = context(Direction::Outgoing);
        for m in [&mut first, &mut second] {
            store.record(m, false, false, &outgoing).unwrap();
            store.outbox_add("peer", m).unwrap();
        }
        assert_eq!(store.unread_count("lars/api").unwrap(), 0, "remote outgoing mail is never in a local inbox");
        store.outbox_done("a", "retry", "busy").unwrap();
        assert_eq!(store.outbox_for("peer", 0, 30).unwrap().len(), 2);
        store.outbox_done("a", "queued", "saved by peer").unwrap();
        store.outbox_done("a", "queued", "duplicate ack").unwrap();
        let records = store
            .messages(&MessageFilter {
                direction: Some(Direction::Outgoing),
                person: Some("lars".into()),
                project: Some("web".into()),
                status: Some("received".into()),
                since: Some(10),
                until: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(records.len(), 1);
        let r = &records[0];
        assert_eq!(
            (
                &r.sender.person,
                r.sender.team.as_deref(),
                r.sender.machine.as_deref(),
                r.sender.project.as_deref(),
                r.sender.session.as_deref()
            ),
            (&"sven".to_string(), Some("acme-id"), Some("mbp"), Some("api"), Some("claude"))
        );
        assert_eq!(
            (
                &r.requested_recipient,
                &r.recipient.person,
                r.recipient.machine.as_deref(),
                r.recipient.project.as_deref(),
                r.recipient.session.as_deref()
            ),
            (&"lars/api@xps".to_string(), &"lars".to_string(), Some("xps"), Some("web"), None)
        );
        assert!(r.delivered_session.is_none() && r.selection.is_none() && r.delivery_method.is_none());
        assert_eq!((r.root_id.as_str(), r.message.body.as_str(), r.attachments.len()), ("a", "see the files", 2));
        assert_eq!(r.attachments[0].bytes, "# notes\n".len());
        assert_eq!(r.timeline.iter().map(|e| e.status.as_str()).collect::<Vec<_>>(), ["sending", "received"]);
        assert!(r.timeline[1].evidence.contains("saved by peer"));
        store.outbox_waited(OUTBOX_WEEK).unwrap();
        store.outbox_for("peer", 0, 40).unwrap();
        assert_eq!(store.record_by_id("b").unwrap().unwrap().status, "expired");
        drop(store);
        let store = Store::open(&db, dir.join("inbox")).unwrap();
        assert_eq!(store.messages(&MessageFilter::default()).unwrap().len(), 2);
        assert_eq!(store.record_by_id("a").unwrap().unwrap().timeline.len(), 2);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn explicit_replies_are_scoped_to_the_peer_machine_and_team() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let outgoing = context(Direction::Outgoing);
        let incoming = context(Direction::Incoming);
        let mut a = Message { files: Vec::new(), ..with_files("a", "lars/api") };
        store.record(&mut a, false, false, &outgoing).unwrap();
        let to = [a.to.clone()];
        assert!(store.sent_to(incoming.team.as_deref(), &to, Some("other"), "a").unwrap().is_none());
        assert!(store.sent_to(Some("other"), &to, incoming.sender_machine.as_deref(), "a").unwrap().is_none());
        assert!(
            store
                .sent_to(incoming.team.as_deref(), &to, incoming.sender_machine.as_deref(), "missing")
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store.sent_to(incoming.team.as_deref(), &to, incoming.sender_machine.as_deref(), "a").unwrap(),
            Some(("a".into(), a.from.clone()))
        );
        let mut b = Message {
            id: "b".into(),
            from: a.to.clone(),
            to: a.from.clone(),
            reply_to: Some(a.id.clone()),
            sent_at: 1,
            ..a.clone()
        };
        store.record(&mut b, false, true, &incoming).unwrap();
        let mut c = Message { id: "c".into(), reply_to: Some(b.id.clone()), sent_at: 2, ..a.clone() };
        store.record(&mut c, false, false, &outgoing).unwrap();
        assert_eq!(
            store.thread("b").unwrap().iter().map(|r| r.message.id.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        assert_eq!(store.record_by_id("a").unwrap().unwrap().status, "replied");
        // A new message from the same peer stays in its own thread.
        let mut d = Message { id: "d".into(), reply_to: None, sent_at: 3, ..b.clone() };
        store.record(&mut d, false, true, &incoming).unwrap();
        assert_eq!(store.record_by_id("d").unwrap().unwrap().root_id, "d");
        assert!(store.thread("missing").unwrap().is_empty());
        // An explicit id cannot pull another person's conversation into this thread.
        let mut stranger = Message { id: "e".into(), from: "stranger/api".into(), reply_to: Some("a".into()), ..b };
        store.record(&mut stranger, false, true, &incoming).unwrap();
        assert_eq!(store.record_by_id("e").unwrap().unwrap().root_id, "e");
    }

    #[test]
    fn reply_link_sources_survive_restart_and_duplicate_receipts() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("links.db");
        let mut supplied = with_files("supplied", "lars/api");
        supplied.files.clear();
        supplied.reply_to = Some("parent".into());
        let mut inferred = Message { id: "inferred".into(), ..supplied.clone() };
        let mut outgoing = Message { id: "outgoing".into(), ..supplied.clone() };
        {
            let store = Store::open(&db, dir.join("inbox")).unwrap();
            store.record(&mut supplied, false, false, &context(Direction::Incoming)).unwrap();
            store.record_with_reply_source(&mut inferred, false, false, &context(Direction::Incoming), false).unwrap();
            store.record(&mut outgoing, false, false, &context(Direction::Outgoing)).unwrap();
        }
        let store = Store::open(&db, dir.join("inbox")).unwrap();
        assert!(store.reply_from_sender(&supplied.id).unwrap());
        assert!(store.reply_from_sender(&outgoing.id).unwrap());
        assert!(!store.reply_from_sender(&inferred.id).unwrap());
        assert!(!store.record(&mut inferred, false, false, &context(Direction::Incoming)).unwrap());
        assert!(!store.reply_from_sender(&inferred.id).unwrap());
        assert!(!store.reply_from_sender("missing").unwrap());
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reopening_the_reply_source_migration_preserves_data_and_accepts_older_inserts() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("links.db");
        let store = Store::open(&db, dir.join("inbox")).unwrap();
        let mut supplied =
            Message { files: Vec::new(), reply_to: Some("parent".into()), ..with_files("supplied", "lars/api") };
        let mut inferred = Message { id: "inferred".into(), ..supplied.clone() };
        store.record(&mut supplied, false, false, &context(Direction::Incoming)).unwrap();
        store.record_with_reply_source(&mut inferred, false, false, &context(Direction::Incoming), false).unwrap();
        store.status("inferred", "handed", 2, &Why::new("stop_reminder", "already reminded")).unwrap();
        // Older engines name their columns and omit this one. Their rows must get the conservative default.
        store.db.execute("INSERT INTO messages (id, sender, recipient, reply_to, body, wake, sent_at) VALUES ('older-engine', 'alex/api', 'bob/web', 'parent', 'kept', 1, 3)", []).unwrap();
        store.db.pragma_update(None, "user_version", 17).unwrap();
        let schema: i64 = store.db.pragma_query_value(None, "schema_version", |r| r.get(0)).unwrap();
        let records = serde_json::to_value(store.messages(&MessageFilter::default()).unwrap()).unwrap();
        drop(store);

        for _ in 0..3 {
            let store = Store::open(&db, dir.join("inbox")).unwrap();
            assert_eq!(store.db.pragma_query_value::<i64, _>(None, "schema_version", |r| r.get(0)).unwrap(), schema);
            assert_eq!(store.db.pragma_query_value::<i64, _>(None, "user_version", |r| r.get(0)).unwrap(), 17);
            assert_eq!(serde_json::to_value(store.messages(&MessageFilter::default()).unwrap()).unwrap(), records);
            assert!(store.reply_from_sender("supplied").unwrap());
            assert!(!store.reply_from_sender("inferred").unwrap());
            assert!(!store.reply_from_sender("older-engine").unwrap());
            let column: (String, i64, String) = store.db.query_row(
                "SELECT type, \"notnull\", dflt_value FROM pragma_table_info('messages') WHERE name = 'reply_from_sender'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ).unwrap();
            assert_eq!(column, ("INTEGER".into(), 1, "0".into()));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_schema_is_upgraded_idempotently_without_rewriting_old_messages() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("old.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute("INSERT INTO messages (id, sender, recipient, body, wake, sent_at) VALUES ('old', 'alex/api', 'bob/web', 'kept', 0, 1)", []).unwrap();
        conn.execute("UPDATE messages SET reply_to = 'unknown-parent' WHERE id = 'old'", []).unwrap();
        conn.execute("INSERT INTO message_status (message_id, status, at, evidence) VALUES ('older', 'received', 1, 'as it was')", []).unwrap();
        drop(conn);
        for _ in 0..2 {
            let store = Store::open(&db, dir.join("inbox")).unwrap();
            let r = store.record_by_id("old").unwrap().unwrap();
            assert_eq!((r.message.body.as_str(), r.root_id.as_str()), ("kept", "old"));
            assert!(r.sender.project.is_none() && r.timeline.is_empty());
            assert!(r.route_reason_code.is_none() && r.route_reason_args.is_empty());
            assert!(!store.reply_from_sender("old").unwrap());
            assert_eq!(store.message_host_session("old", true).unwrap(), None);
            assert_eq!(store.message_host_session("old", false).unwrap(), None);
            assert_eq!(
                store
                    .db
                    .query_row("SELECT desktop_seen_seq FROM messages WHERE id = 'old'", [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                0
            );
            let columns = |table: &str, name: &str| {
                let sql = format!("SELECT name FROM pragma_table_info('{table}') WHERE name = ?1");
                store.db.prepare(&sql).unwrap().query_map([name], |_| Ok(())).unwrap().count()
            };
            assert_eq!(columns("messages", "direction"), 1);
            assert_eq!(columns("messages", "route_reason_code"), 1);
            assert_eq!(columns("messages", "reply_from_sender"), 1);
            assert_eq!(columns("messages", "desktop_seen_seq"), 1);
            assert_eq!(columns("message_status", "evidence_kind"), 1);
        }
        // An entry from before codes keeps only its text (the GUI shows it as it is); new ones have their code.
        let store = Store::open(&db, dir.join("inbox")).unwrap();
        store.db.execute("INSERT INTO messages (id, sender, recipient, body, wake, sent_at) VALUES ('older', 'alex/api', 'bob/web', 'x', 0, 1)", []).unwrap();
        store
            .status("older", "inbox", 2, &Why::new("no_session", "no session of web is online").with("project", "web"))
            .unwrap();
        let t = store.record_by_id("older").unwrap().unwrap().timeline;
        assert_eq!((t[0].evidence.as_str(), t[0].evidence_kind.as_deref()), ("as it was", None));
        assert!(t[0].evidence_args.is_empty());
        assert_eq!(
            (t[1].evidence.as_str(), t[1].evidence_kind.as_deref()),
            ("no session of web is online", Some("no_session"))
        );
        assert_eq!(t[1].evidence_args.get("project").map(String::as_str), Some("web"));
        // Windows deletes no open database.
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_message_placed_anew_while_still_being_placed_gets_a_line_for_its_new_reason() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        store.db.execute("INSERT INTO messages (id, sender, recipient, body, wake, sent_at) VALUES ('m', 'bob/web', 'alex/api', 'x', 0, 1)", []).unwrap();
        let queued = Why::new("new_session_busy", "queued").with("waiting", "slot").with("started_key", "codex:1");
        store.status("m", "received", 1, &Why::new("recorded", "here")).unwrap();
        store.status("m", "routing", 2, &Why::new("picking", "the model picks").with("n", 2)).unwrap();
        store
            .status("m", "routing", 3, &Why::new("new_session", "none fits: a new session").with("agent", "codex"))
            .unwrap();
        store.status("m", "routing", 4, &queued).unwrap();
        // Queued again, the same: no line.
        store.status("m", "routing", 5, &queued).unwrap();
        store
            .status("m", "routing", 6, &Why::new("new_session_thread", "resumed").with("started_key", "codex:1"))
            .unwrap();
        let t = store.record_by_id("m").unwrap().unwrap().timeline;
        let said: Vec<_> = t.iter().map(|t| (t.status.as_str(), t.evidence_kind.as_deref().unwrap_or(""))).collect();
        assert_eq!(
            said,
            [
                ("received", "recorded"),
                ("routing", "picking"),
                ("routing", "new_session"),
                ("routing", "new_session_busy"),
                ("routing", "new_session_thread"),
            ]
        );
        assert!(!t[4].evidence_args.contains_key("waiting"));
        // Another status said twice stays one line, as before.
        store.status("m", "handed_to_session", 7, &Why::new("handed_resumed_session", "resumed")).unwrap();
        store.status("m", "handed_to_session", 8, &Why::new("handed_socket", "again")).unwrap();
        assert_eq!(store.record_by_id("m").unwrap().unwrap().timeline.len(), 6);
    }

    #[test]
    fn what_hooks_said_of_a_session_goes_when_it_leaves_or_another_takes_its_name() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let session = |key: &str| Remembered {
            name: "api-cursor".into(),
            key: key.into(),
            agent: "cursor".into(),
            cwd: "/work/api".into(),
            repo: None,
            branch: None,
            doing: None,
            tier: Tier::Turn,
            last_seen: 1,
            dirs: Vec::new(),
        };
        let hooked = |store: &Store| -> Vec<(String, Hooked)> {
            store.hooked_sessions().unwrap().into_iter().map(|(r, h)| (r.key, h)).collect()
        };
        store.upsert_session(&session("cursor:c1")).unwrap();
        store.hooked("api-cursor", Some(7), 10, true, true).unwrap();
        // Kept as it was when the session is saved again.
        store.upsert_session(&session("cursor:c1")).unwrap();
        assert_eq!(hooked(&store), [("cursor:c1".into(), Hooked { pid: Some(7), at: 10, busy: true, host: true })]);
        // Never handed to a session that takes the name later.
        store.upsert_session(&session("cursor:c2")).unwrap();
        assert!(hooked(&store).is_empty());
        store.hooked("api-cursor", Some(8), 20, false, false).unwrap();
        assert_eq!(hooked(&store), [("cursor:c2".into(), Hooked { pid: Some(8), at: 20, busy: false, host: false })]);
        // Gone once it leaves.
        store.touch_session("api-cursor", 30).unwrap();
        assert!(hooked(&store).is_empty());
        assert_eq!(store.session_by_name("api-cursor").unwrap().unwrap().last_seen, 30);
    }

    #[test]
    fn codex_hooks_are_remembered_for_the_same_thread_without_preserving_liveness_or_a_reused_name() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let mut session = Remembered {
            name: "api-codex".into(),
            key: "codex:one".into(),
            agent: "codex".into(),
            cwd: "/work/api".into(),
            repo: None,
            branch: None,
            doing: None,
            tier: Tier::Push,
            last_seen: 1,
            dirs: Vec::new(),
        };
        store.upsert_session(&session).unwrap();
        assert!(!store.had_codex_hooks(&session.key).unwrap());
        store.hooked(&session.name, Some(7), 10, false, true).unwrap();
        store.unhook(&session.key).unwrap();
        assert!(store.hooked_sessions().unwrap().is_empty(), "ended hooks must not restore a dead session");
        store.upsert_session(&session).unwrap();
        assert!(store.had_codex_hooks(&session.key).unwrap());
        store.hooked(&session.name, Some(8), 20, false, false).unwrap();
        assert!(store.had_codex_hooks(&session.key).unwrap(), "a CLI registration cannot erase the host's history");
        store.touch_session(&session.name, 30).unwrap();
        assert!(store.hooked_sessions().unwrap().is_empty());
        assert!(store.had_codex_hooks(&session.key).unwrap());
        session.key = "codex:two".into();
        store.upsert_session(&session).unwrap();
        assert!(!store.had_codex_hooks(&session.key).unwrap(), "a different thread taking the name inherits no tools");
    }

    #[test]
    fn a_session_from_before_projects_has_no_other_folders_and_one_after_keeps_them() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("old.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute(
            "INSERT INTO sessions (name, key, agent, cwd, tier, last_seen) VALUES ('a-cursor', 'cursor:w', 'cursor', '/work/a', 'turn', 1)",
            [],
        )
        .unwrap();
        drop(conn);
        for _ in 0..2 {
            let store = Store::open(&db, dir.join("inbox")).unwrap();
            let mut s = store.session_by_key("cursor:w").unwrap().unwrap();
            assert_eq!((s.cwd.as_str(), s.dirs.len()), ("/work/a", 0));
            s.dirs = vec!["/work/b".into()];
            store.upsert_session(&s).unwrap();
            assert_eq!(store.sessions().unwrap()[0].dirs, ["/work/b"]);
            s.dirs.clear();
            store.upsert_session(&s).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn history_filters_and_delivery_timeline_report_evidence_without_claiming_model_visibility() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        for (id, at) in [("a", 10), ("b", 20), ("c", 20)] {
            let mut m = Message { files: Vec::new(), sent_at: at, ..with_files(id, "lars/api") };
            store.record(&mut m, false, true, &context(Direction::Incoming)).unwrap();
        }
        let ids = |filter| store.messages(&filter).unwrap().into_iter().map(|r| r.message.id).collect::<Vec<_>>();
        assert_eq!(ids(MessageFilter { limit: Some(1), offset: 1, ..Default::default() }), ["b"]);
        assert_eq!(ids(MessageFilter { since: Some(20), until: Some(20), ..Default::default() }), ["c", "b"]);
        assert!(ids(MessageFilter { person: Some("lar".into()), ..Default::default() }).is_empty());
        assert!(ids(MessageFilter { project: Some("unknown".into()), ..Default::default() }).is_empty());
        assert!(ids(MessageFilter { direction: Some(Direction::Outgoing), ..Default::default() }).is_empty());
        store.delivery_method(&["a".into()], "daemon_direct").unwrap();
        store
            .mark_read_with(&["a".into()], 30, &Why::new("handed_socket", "wrote into Claude session socket"))
            .unwrap();
        store.mark_read_with(&["a".into()], 40, &Why::new("handed_socket", "duplicate")).unwrap();
        let r = store.record_by_id("a").unwrap().unwrap();
        assert_eq!(
            (r.status.as_str(), r.read_at, r.delivery_method.as_deref()),
            ("handed_to_session", Some(30), Some("daemon_direct"))
        );
        assert_eq!(r.timeline.len(), 2);
        assert_eq!(r.timeline[1].evidence, "wrote into Claude session socket");
        assert!(r.timeline.iter().all(|e| e.status != "seen_by_model"));
    }

    #[test]
    fn routing_updates_the_mailbox_without_losing_the_requested_project() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let mut m = Message { files: Vec::new(), ..with_files("a", "lars/web") };
        store.record(&mut m, false, false, &context(Direction::Incoming)).unwrap();
        store
            .route_message("a", &MessageRoute { recipient_project: Some("web".into()), ..Default::default() })
            .unwrap();
        store.status("a", "inbox", 10, &Why::new("no_session", "project has no active sessions")).unwrap();
        assert_eq!(store.unread_count("lars/web").unwrap(), 0);
        store
            .route_message(
                "a",
                &MessageRoute {
                    recipient_project: Some("web".into()),
                    delivered_session: Some("lars/web-codex".into()),
                    selection: Some("manual".into()),
                    reason: Some(Why::new("manual", "person chose this session")),
                },
            )
            .unwrap();
        store.status("a", "received", 20, &Why::new("assigned_by_person", "assigned from inbox")).unwrap();
        assert_eq!(store.unread("lars/web-codex").unwrap().len(), 1);
        let r = store.record_by_id("a").unwrap().unwrap();
        assert_eq!(r.requested_recipient, "lars/api@xps");
        assert_eq!(r.recipient.project.as_deref(), Some("web"));
        assert!(r.recipient.session.is_none());
        assert_eq!(r.selection.as_deref(), Some("manual"));
    }

    #[test]
    fn a_refused_send_is_not_a_reply() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let incoming = context(Direction::Incoming);
        let outgoing = context(Direction::Outgoing);
        let mut m = Message { files: Vec::new(), from: "lars/api".into(), ..with_files("a", "sven/claude") };
        store.record(&mut m, true, true, &incoming).unwrap();
        store.settle_held(&[m.id.clone()], true).unwrap();
        let mut reply = Message {
            id: "b".into(),
            from: m.to.clone(),
            to: m.from.clone(),
            reply_to: Some(m.id.clone()),
            ..m.clone()
        };
        store.record(&mut reply, false, false, &outgoing).unwrap();
        store.status(&reply.id, "rejected", 1, &Why::new("refused_loop", "local rejection before sending")).unwrap();
        assert_eq!(store.record_by_id("a").unwrap().unwrap().status, "received");
        let mut accepted = Message { id: "c".into(), ..reply };
        store.record(&mut accepted, false, false, &outgoing).unwrap();
        store.note_reply(&accepted.id).unwrap();
        assert_eq!(store.record_by_id("a").unwrap().unwrap().status, "replied");
    }

    #[test]
    fn incoming_replies_match_the_addressed_local_session() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let outgoing = context(Direction::Outgoing);
        let incoming = context(Direction::Incoming);
        let mut question = Message { from: "alex/api".into(), files: Vec::new(), ..with_files("question", "bob/web") };
        store.record(&mut question, false, false, &outgoing).unwrap();
        let mut unrelated = Message {
            id: "unrelated".into(),
            from: "bob/web".into(),
            to: "alex/docs".into(),
            reply_to: None,
            ..question.clone()
        };
        store.record(&mut unrelated, false, true, &incoming).unwrap();
        assert_eq!(store.record_by_id("unrelated").unwrap().unwrap().root_id, "unrelated");
        assert_eq!(store.record_by_id("question").unwrap().unwrap().status, "sending");
        // The root check must reject a parent belonging to another local session, even if an id was provided.
        let mut wrong_parent =
            Message { id: "wrong-parent".into(), reply_to: Some(question.id.clone()), ..unrelated.clone() };
        store.record(&mut wrong_parent, false, true, &incoming).unwrap();
        assert_eq!(store.record_by_id("wrong-parent").unwrap().unwrap().root_id, "wrong-parent");
        assert_eq!(store.record_by_id("question").unwrap().unwrap().status, "sending");
        // A newer question from another local session must not hide the addressed session's original question.
        let mut newer = Message { id: "newer".into(), from: "alex/docs".into(), ..question.clone() };
        store.record(&mut newer, false, false, &outgoing).unwrap();
        let mut reply =
            Message { id: "reply".into(), to: question.from.clone(), reply_to: Some(question.id.clone()), ..unrelated };
        store.record(&mut reply, false, true, &incoming).unwrap();
        assert_eq!(store.record_by_id("reply").unwrap().unwrap().root_id, question.id);
        assert_eq!(store.record_by_id("question").unwrap().unwrap().status, "replied");
        assert_eq!(store.record_by_id("newer").unwrap().unwrap().status, "sending");
        assert_eq!(store.thread("question").unwrap().len(), 2);
    }

    #[test]
    fn the_person_asked_may_answer_as_themselves_only_from_the_machine_asked() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        // alex/api asked lars's project web on xps; lars answers from the GUI's inbox, as lars/terminal.
        let mut question = Message { from: "alex/api".into(), files: Vec::new(), ..with_files("question", "lars/web") };
        store.record(&mut question, false, false, &context(Direction::Outgoing)).unwrap();
        let answer = |id: &str, from: &str, to: &str| Message {
            id: id.into(),
            from: from.into(),
            to: to.into(),
            reply_to: Some(question.id.clone()),
            ..question.clone()
        };
        for (mut forged, peer) in [
            (answer("someone-else", "sven/terminal", "alex/api"), context(Direction::Incoming)),
            (answer("their-session", "lars/claude", "alex/api"), context(Direction::Incoming)),
            (
                answer("other-machine", "lars/terminal", "alex/api"),
                RecordContext { sender_machine: Some("laptop".into()), ..context(Direction::Incoming) },
            ),
            (
                answer("other-team", "lars/terminal", "alex/api"),
                RecordContext { team: Some("other".into()), ..context(Direction::Incoming) },
            ),
            (answer("not-the-asker", "lars/terminal", "alex/docs"), context(Direction::Incoming)),
        ] {
            store.record(&mut forged, false, true, &peer).unwrap();
            assert_eq!(store.record_by_id(&forged.id).unwrap().unwrap().root_id, forged.id);
        }
        assert_eq!(store.record_by_id("question").unwrap().unwrap().status, "sending");
        let mut reply = answer("reply", "lars/terminal", "alex/api");
        store.record(&mut reply, false, true, &context(Direction::Incoming)).unwrap();
        assert_eq!(store.record_by_id("reply").unwrap().unwrap().root_id, "question");
        assert_eq!(store.record_by_id("question").unwrap().unwrap().status, "replied");
        let thread: Vec<String> = store.thread("reply").unwrap().into_iter().map(|r| r.message.id).collect();
        assert_eq!(thread, ["question", "reply"]);
    }

    #[test]
    #[cfg(unix)]
    fn the_database_is_this_users_and_keeps_nothing_it_deleted() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("reason-network-store-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("network.db");
        // A database made before, with the default mode.
        drop(Store::open(&db, temp_inbox()).unwrap());
        util::chmod(&db, 0o644).unwrap();
        let store = Store::open(&db, temp_inbox()).unwrap();
        let secret = "5ec7e75ec7e75ec7e75ec7e75ec7e75e";
        store.set("team", &format!(r#"{{"link":{{"body":{{"secret":"{secret}"}}}}}}"#)).unwrap();
        for f in ["network.db", "network.db-wal", "network.db-shm"] {
            let mode = std::fs::metadata(dir.join(f)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{f}");
        }
        store.delete_prefix("team").unwrap();
        store.scrub().unwrap();
        for f in ["network.db", "network.db-wal"] {
            let bytes = std::fs::read(dir.join(f)).unwrap_or_default();
            assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()), "{f} still holds it");
        }
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn messages_are_counted_by_day_for_a_week_and_kept_across_restarts() {
        let dir = std::env::temp_dir().join(format!("reason-network-counts-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("network.db");
        let day = 86_400_000;
        let oct20 = 1_792_454_400_000; // 2026-10-20T00:00:00Z
        let store = Store::open(&db, temp_inbox()).unwrap();
        assert_eq!(store.counts(oct20).unwrap(), []);
        for (at, what) in [
            (oct20 - 7 * day, Counted::Sent),
            (oct20 - 6 * day, Counted::Received),
            (oct20 - 1, Counted::Sent),
            (oct20, Counted::Sent),
            (oct20 + day - 1, Counted::Sent),
            (oct20 + 5, Counted::Received),
        ] {
            store.count(at, what).unwrap();
        }
        drop(store);
        let store = Store::open(&db, temp_inbox()).unwrap();
        let count = |day: &str, sent, received| DayCount { day: day.into(), sent, received };
        assert_eq!(
            store.counts(oct20 + 1).unwrap(),
            [count("2026-10-14", 0, 1), count("2026-10-19", 1, 0), count("2026-10-20", 2, 1)]
        );
        // The next day, the oldest goes.
        store.count(oct20 + day, Counted::Received).unwrap();
        assert_eq!(
            store.counts(oct20 + day).unwrap(),
            [count("2026-10-19", 1, 0), count("2026-10-20", 2, 1), count("2026-10-21", 0, 1)]
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn counts_are_shown_to_tomorrow_and_a_clock_that_jumps_loses_no_real_days() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let day = 86_400_000;
        let oct20 = 1_792_454_400_000; // 2026-10-20T00:00:00Z
        let count = |day: &str, sent| DayCount { day: day.into(), sent, received: 0 };
        for at in [oct20 - 6 * day, oct20, oct20 + day, oct20 + 2 * day] {
            store.count(at, Counted::Sent).unwrap();
        }
        let week = [count("2026-10-14", 1), count("2026-10-20", 1), count("2026-10-21", 1)];
        assert_eq!(store.counts(oct20).unwrap(), week, "not the day after tomorrow");
        // The clock is a year ahead for a while, then right again.
        store.count(oct20 + 365 * day, Counted::Sent).unwrap();
        assert_eq!(store.counts(oct20).unwrap(), week);
        assert_eq!(store.counts(oct20 + 365 * day).unwrap(), [count("2027-10-20", 1)]);
        // Only the last days begun are kept.
        for i in 3..20 {
            store.count(oct20 + i * day, Counted::Sent).unwrap();
        }
        let kept: i64 = store.db.query_row("SELECT COUNT(*) FROM counts", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, COUNTS_KEPT);
        assert_eq!(store.counts(oct20 + 19 * day).unwrap().len(), 7);
    }

    #[test]
    fn a_message_counts_as_sent_once_taken_and_as_received_once_in_a_mailbox() {
        let inbox = temp_inbox();
        let store = Store::open(Path::new(":memory:"), inbox.clone()).unwrap();
        let totals = |store: &Store| {
            let days = store.counts(util::now_ms()).unwrap();
            (days.iter().map(|d| d.sent).sum::<u64>(), days.iter().map(|d| d.received).sum::<u64>())
        };
        // Sent: once the other machine takes it (answered twice, after a lost answer), not when it refuses it or it
        // expires in the outbox.
        for id in ["01TAKEN", "01REFUSED", "01EXPIRED", "01SKIPPED"] {
            store.outbox_add("peer", &with_files(id, "sven/api")).unwrap();
        }
        store.outbox_done("01TAKEN", "queued", "accepted").unwrap();
        store.outbox_done("01TAKEN", "queued", "accepted").unwrap();
        store.outbox_done("01REFUSED", "refused", "no session").unwrap();
        // The person's own group message, which one of their machines had no one session to give: skipped there.
        let mut skipped = with_files("01SKIPPED", "sven/api");
        store.record(&mut skipped, false, false, &context(Direction::Outgoing)).unwrap();
        store.outbox_done("01SKIPPED", "skipped", "no one session of api").unwrap();
        assert_eq!(store.record_by_id("01SKIPPED").unwrap().unwrap().status, "skipped");
        store.outbox_waited(OUTBOX_WEEK).unwrap();
        assert!(store.outbox_for("peer", 0, util::now_ms()).unwrap().is_empty());
        assert_eq!(totals(&store), (1, 0));
        // Received: rejecting a held message keeps its record and counts nothing; another counts once approved.
        store.insert(&mut with_files("01HELD", "lars/api"), true).unwrap();
        store.settle_held(&["01HELD".into()], false).unwrap();
        store.insert(&mut with_files("01APPROVE", "lars/api"), true).unwrap();
        assert_eq!(totals(&store), (1, 0));
        store.settle_held(&["01APPROVE".into()], true).unwrap();
        assert!(!store.insert(&mut with_files("01APPROVE", "lars/api"), true).unwrap());
        assert_eq!(totals(&store), (1, 1));
        // Storing one that isn't held counts nothing: the caller counts it if it is a message.
        store.insert(&mut with_files("01NEW", "lars/api"), false).unwrap();
        assert_eq!(totals(&store), (1, 1));
        std::fs::remove_dir_all(&inbox).unwrap();
    }

    /// A renamed session answers to the names it had for as long as it is remembered, and they go with it. Each name
    /// is one session's: one it takes back, or that is forgotten, is no old name any more.
    #[test]
    fn a_renamed_session_keeps_its_old_names_until_it_is_forgotten() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let session = |name: &str, key: &str, last_seen: i64| Remembered {
            name: name.into(),
            key: key.into(),
            agent: "claude-code".into(),
            cwd: "~".into(),
            repo: None,
            branch: None,
            doing: None,
            tier: Tier::Push,
            last_seen,
            dirs: Vec::new(),
        };
        store.upsert_session(&session("api-claude", "claude-code:a", 0)).unwrap();
        store.upsert_session(&session("web-claude", "claude-code:b", 0)).unwrap();
        let rename = |key: &str, old: &str, new: &str| {
            store.rename(key, old, new, &format!("lars/{old}"), &format!("lars/{new}")).unwrap();
        };
        rename("claude-code:a", "api-claude", "first-title");
        rename("claude-code:a", "first-title", "second-title");
        assert_eq!(store.renamed_from("api-claude").unwrap().as_deref(), Some("claude-code:a"));
        assert_eq!(store.renamed_from("first-title").unwrap().as_deref(), Some("claude-code:a"));
        assert_eq!(store.renamed_from("second-title").unwrap(), None);
        // Back to a name it had: its name, no old one.
        rename("claude-code:a", "second-title", "first-title");
        assert_eq!(store.renamed_from("first-title").unwrap(), None);
        let mut old: Vec<String> = store.old_names().unwrap().into_iter().map(|(n, _)| n).collect();
        old.sort();
        assert_eq!(old, ["api-claude", "second-title"]);
        // Its conversation going on in another (after `/clear`), by its name: they are that one's.
        store.move_old_names("claude-code:a", "claude-code:c").unwrap();
        store.upsert_session(&session("first-title", "claude-code:c", 0)).unwrap();
        assert_eq!(store.renamed_from("api-claude").unwrap().as_deref(), Some("claude-code:c"));
        // Forgotten (gone a day), its old names go with it; those of one still remembered stay.
        rename("claude-code:b", "web-claude", "web-title");
        store.upsert_session(&session("web-title", "claude-code:b", 10)).unwrap();
        store.forget_sessions(5, &HashSet::new(), "lars", None, |_, _| None).unwrap();
        assert_eq!(store.old_names().unwrap(), [("web-claude".to_string(), "claude-code:b".to_string())]);
    }

    #[test]
    fn a_session_gone_a_day_leaves_the_mail_it_never_read_in_the_inbox() {
        // (Not one that is live, nor the person's own mailbox, nor mail held for the person.)
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let day = 86_400_000;
        let session = |name: &str, agent: &str, last_seen: i64| Remembered {
            name: name.into(),
            key: name.into(),
            agent: agent.into(),
            cwd: "~".into(),
            repo: None,
            branch: None,
            doing: None,
            tier: Tier::Push,
            last_seen,
            dirs: Vec::new(),
        };
        for s in [
            session("gone", "claude-code", 0),
            session("recent", "claude-code", 2 * day),
            session("still-up", "claude-code", 0),
            session("terminal", "cli", 0),
        ] {
            store.upsert_session(&s).unwrap();
        }
        let to = |id: &str, name: &str| Message {
            id: id.into(),
            wake: false,
            ..Message::plain("sven/claude", format!("lars/{name}"), "hi")
        };
        store.insert(&mut to("1", "gone"), false).unwrap();
        store.insert(&mut to("2", "recent"), false).unwrap();
        store.insert(&mut to("3", "terminal"), false).unwrap();
        store.insert(&mut to("4", "gone"), true).unwrap();
        store.insert(&mut to("5", "gone"), false).unwrap();
        store.status("5", "notice", 0, &Why::new("system_notice", "Reason Network's word on another message")).unwrap();
        let old_team = RecordContext { team: Some("former-team".into()), ..context(Direction::Incoming) };
        store.record(&mut to("6", "gone"), false, true, &old_team).unwrap();
        let old_status = store.record_by_id("6").unwrap().unwrap().status;
        store.record(&mut to("7", "gone"), false, true, &old_team).unwrap();
        store.status("7", "notice", 0, &Why::new("system_notice", "a former team's notice")).unwrap();
        let project_of = |cwd: &str, _: &[String]| (cwd == "~").then(|| "home".to_string());
        let moved = store.forget_sessions(day + 1, &HashSet::from(["still-up"]), "lars", None, project_of).unwrap();
        assert_eq!(moved, ["1"]);
        let names: Vec<String> = store.sessions().unwrap().into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["recent", "still-up", "terminal"]);
        assert_eq!(store.unread_count("lars/gone").unwrap(), 2, "former-team mail must remain unchanged");
        assert_eq!(store.unread_count("lars/recent").unwrap(), 1);
        assert_eq!(store.unread_count("lars/terminal").unwrap(), 1);
        assert_eq!(store.held().unwrap().len(), 1);
        // The person's to hand out now, in the project the session was in; a notice to it is no one's: it expires.
        let left = store.record_by_id("1").unwrap().unwrap();
        assert_eq!((left.status.as_str(), left.message.body.as_str()), ("inbox", "hi"));
        assert_eq!((left.delivered_session, left.recipient.project.as_deref()), (None, Some("home")));
        assert_eq!(left.route_reason_code.as_deref(), Some("session_offline"));
        assert_eq!(store.inbox_agent("1").unwrap().as_deref(), Some("claude-code"));
        assert_eq!(store.message_host_session("1", false).unwrap(), None);
        assert_eq!(store.record_by_id("5").unwrap().unwrap().status, "expired");
        assert_eq!(store.record_by_id("6").unwrap().unwrap().status, old_status);
        assert_eq!(store.record_by_id("7").unwrap().unwrap().status, "notice");
        assert_eq!(store.messages(&MessageFilter::default()).unwrap().len(), 7);
    }

    #[test]
    fn inbox_agent_survives_rename_forgetting_and_restart_without_claiming_a_handoff() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("inbox-agent.db");
        let receiver = StoredHostSession { agent: "claude-code".into(), session_id: "original".into() };
        {
            let store = Store::open(&db, dir.join("inbox")).unwrap();
            let session = Remembered {
                name: "old-title".into(),
                key: "claude-code:original".into(),
                agent: "claude-code".into(),
                cwd: "/work/api".into(),
                repo: None,
                branch: None,
                doing: None,
                tier: Tier::Push,
                last_seen: 0,
                dirs: Vec::new(),
            };
            store.upsert_session(&session).unwrap();
            for id in ["queued", "handed"] {
                let mut msg =
                    Message { from_agent: Some("codex".into()), files: Vec::new(), ..with_files(id, "lars/old-title") };
                store.insert(&mut msg, false).unwrap();
                assert_eq!(store.inbox_agent(id).unwrap(), None);
            }
            store.bind_message_session("handed", false, &receiver).unwrap();
            store.rename(&session.key, "old-title", "new-title", "lars/old-title", "lars/new-title").unwrap();
            let why = Why::new("session_archived", "the original Claude session is archived");
            assert_eq!(store.unread_to_inbox("lars/new-title", None, Some("api"), &why).unwrap().len(), 2);
            store.forget_sessions(1, &HashSet::new(), "lars", None, |_, _| Some("api".into())).unwrap();
            assert!(store.sessions().unwrap().is_empty());
            // A later session reusing that name cannot change the saved target's agent.
            store.upsert_session(&Remembered { agent: "codex".into(), key: "codex:other".into(), ..session }).unwrap();
        }
        let store = Store::open(&db, dir.join("inbox")).unwrap();
        for id in ["queued", "handed"] {
            assert_eq!(store.inbox_agent(id).unwrap().as_deref(), Some("claude-code"));
            assert_eq!(store.record_by_id(id).unwrap().unwrap().status, "inbox");
        }
        assert_eq!(store.message_host_session("queued", false).unwrap(), None);
        assert_eq!(store.message_host_session("handed", false).unwrap(), Some(receiver));
        assert_eq!(store.inbox_agent("missing").unwrap(), None);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_outbox_ages_by_the_time_it_waited_not_by_the_clock() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        // Sent while the clock ran an hour ahead.
        let mut m = Message { sent_at: util::now_ms() + 3_600_000, ..with_files("01WAITS", "lars/api") };
        store.record(&mut m, false, false, &context(Direction::Outgoing)).unwrap();
        store.outbox_add("peer", &m).unwrap();
        // Just sent, so not again yet; once it has waited a while it is, wherever the clock says it went.
        assert!(store.outbox_for("peer", 20_000, util::now_ms()).unwrap().is_empty());
        store.outbox_waited(30_000).unwrap();
        assert_eq!(store.outbox_for("peer", 20_000, util::now_ms()).unwrap().len(), 1);
        // A clock more than a week ahead gives up on nothing; a week of waiting does.
        assert_eq!(store.outbox_for("peer", 0, util::now_ms() + 8 * 86_400_000).unwrap().len(), 1);
        store.outbox_waited(OUTBOX_WEEK).unwrap();
        assert!(store.outbox_for("peer", 0, util::now_ms()).unwrap().is_empty());
        assert_eq!(store.record_by_id("01WAITS").unwrap().unwrap().status, "expired");
    }

    #[test]
    fn desktop_outbox_uses_the_durable_queue_until_machine_ack_not_message_progress_or_viewing() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("outbox.db");
        let now = util::now_ms();
        let store = Store::open(&path, dir.join("inbox")).unwrap();
        store.attention_messages("acme-id", "alex", "mbp").unwrap();
        for (id, team, machine) in
            [("waiting", "acme-id", "mbp"), ("other-team", "other", "mbp"), ("other-machine", "acme-id", "other")]
        {
            let mut msg = Message { sent_at: now, ..attention_body(id, Direction::Outgoing) };
            let ctx = RecordContext {
                team: Some(team.into()),
                sender_machine: Some(machine.into()),
                ..context(Direction::Outgoing)
            };
            store.record(&mut msg, false, false, &ctx).unwrap();
            store.outbox_add("peer", &msg).unwrap();
        }
        assert!(store.attention_outbox("acme-id", "alex", "mbp", now + 4_999).unwrap().is_empty());
        let ids = |store: &Store, time| {
            store
                .attention_outbox("acme-id", "alex", "mbp", time)
                .unwrap()
                .into_iter()
                .map(|r| r.message.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&store, now + 5_000), ["waiting"]);
        store
            .status("waiting", "seen_by_model", now, &Why::new("peer_seen", "progress came before acknowledgement"))
            .unwrap();
        store.viewed_in_host(&["waiting".into()]).unwrap();
        assert_eq!(ids(&store, now + 5_000), ["waiting"]);
        store.outbox_waited(5_000).unwrap();
        drop(store);
        let store = Store::open(&path, dir.join("inbox")).unwrap();
        assert_eq!(ids(&store, now - 60_000), ["waiting"], "queue and quiet period survive a restart and clock change");
        store.outbox_done("waiting", "retry", "busy").unwrap();
        assert_eq!(ids(&store, now), ["waiting"]);
        store.outbox_done("waiting", "queued", "accepted by peer").unwrap();
        assert!(ids(&store, now).is_empty());
        assert_eq!(store.record_by_id("waiting").unwrap().unwrap().status, "seen_by_model");
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_older_outbox_starts_waiting_when_opened() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("older.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE outbox (id TEXT PRIMARY KEY, target TEXT NOT NULL, msg TEXT NOT NULL, created_at INTEGER NOT NULL);",
        )
        .unwrap();
        let msg = serde_json::to_string(&with_files("01OLD", "lars/api")).unwrap();
        conn.execute("INSERT INTO outbox (id, target, msg, created_at) VALUES ('01OLD', 'peer', ?1, 0)", [&msg])
            .unwrap();
        drop(conn);
        let store = Store::open(&db, dir.join("inbox")).unwrap();
        // Queued long ago by the clock, it is given its week from now.
        assert_eq!(store.outbox_for("peer", 0, util::now_ms()).unwrap().len(), 1);
        // An older engine still adds to it, naming its columns.
        let older = "INSERT OR REPLACE INTO outbox (id, target, msg, created_at) VALUES ('01NEXT', 'peer', ?1, 1)";
        store.db.execute(older, [&msg]).unwrap();
        assert_eq!(store.outbox_for("peer", 0, util::now_ms()).unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_waits_as_long_as_it_is_told_for_a_database_another_process_holds() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("held.db");
        let store = Store::open(&db, dir.join("inbox")).unwrap();
        assert_eq!(store.lock_wait(), LOCK_WAIT);
        let other = Connection::open(&db).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        store.wait_for_locks(BRIEF_LOCK_WAIT).unwrap();
        let started = std::time::Instant::now();
        let e = store.set("k", "v").unwrap_err();
        let waited = started.elapsed();
        // As long as it was told, by the clock: steps that sleep long don't add up to more.
        assert!(waited >= BRIEF_LOCK_WAIT && waited < BRIEF_LOCK_WAIT + Duration::from_millis(500), "{waited:?}");
        // A teammate's machine is told to try again (`net::not_taken`).
        assert!(e.chain().any(|c| c.is::<rusqlite::Error>()), "{e:#}");
        other.execute_batch("ROLLBACK").unwrap();
        store.set("k", "v").unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_read_only_connection_sees_each_write_once_it_is_committed() {
        assert!(
            Store::reader(Path::new(":memory:"), temp_inbox()).unwrap().is_none(),
            "nothing else sees one in memory"
        );
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("network.db");
        let store = Store::open(&db, dir.join("inbox")).unwrap();
        let reader = Store::reader(&db, dir.join("inbox")).unwrap().unwrap();
        // Written, then read at once on the other connection: there, status and all.
        let mut m = with_files("01SEEN", "lars/api");
        store.record(&mut m, false, false, &context(Direction::Incoming)).unwrap();
        assert_eq!(reader.record_by_id("01SEEN").unwrap().unwrap().status, "received");
        store.status("01SEEN", "inbox", 2, &Why::new("no_session", "waiting")).unwrap();
        assert_eq!(reader.record_by_id("01SEEN").unwrap().unwrap().status, "inbox");
        assert_eq!(reader.messages(&MessageFilter::default()).unwrap().len(), 1);
        // A transaction, once committed.
        store.outbox_add("peer", &m).unwrap();
        store.outbox_done("01SEEN", "refused", "no").unwrap();
        assert_eq!(reader.record_by_id("01SEEN").unwrap().unwrap().status, "rejected");
        assert!(reader.set("k", "v").is_err(), "it only reads");
        // While another process holds the database for a write, it still reads.
        let other = Connection::open(&db).unwrap();
        other.execute_batch("BEGIN IMMEDIATE; INSERT INTO kv (key, value) VALUES ('held', 'x');").unwrap();
        let started = std::time::Instant::now();
        assert_eq!(reader.thread("01SEEN").unwrap().len(), 1);
        assert!(started.elapsed() < std::time::Duration::from_millis(500), "{:?}", started.elapsed());
        assert_eq!(reader.get("held").unwrap(), None, "what isn't committed isn't seen");
        other.execute_batch("COMMIT").unwrap();
        assert_eq!(reader.get("held").unwrap().as_deref(), Some("x"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_read_sees_one_snapshot_however_many_queries_it_makes() {
        let dir = temp_inbox();
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("network.db");
        let store = Store::open(&db, dir.join("inbox")).unwrap();
        let reader = Store::reader(&db, dir.join("inbox")).unwrap().unwrap();
        let mut m = with_files("01PICKED", "lars/api");
        store.record(&mut m, false, false, &context(Direction::Incoming)).unwrap();
        store.status("01PICKED", "inbox", 2, &Why::new("no_session", "waiting")).unwrap();
        // Picked by one query, filled in by the next, with the person's "ignore" committed in between: the record is
        // still the one that was picked, its status and timeline alike.
        let read = reader
            .snapshot(|r| {
                let picked = r.record_by_id("01PICKED")?.unwrap();
                store.status("01PICKED", "ignored", 3, &Why::new("ignored_by_person", "ignored")).unwrap();
                Ok((picked, r.record_by_id("01PICKED")?.unwrap()))
            })
            .unwrap();
        assert_eq!((read.0.status.as_str(), read.1.status.as_str()), ("inbox", "inbox"));
        assert_eq!(read.0.timeline.len(), read.1.timeline.len());
        // The next read sees it.
        let after = reader.snapshot(|r| r.record_by_id("01PICKED")).unwrap().unwrap();
        assert_eq!((after.status.as_str(), after.timeline.len()), ("ignored", read.1.timeline.len() + 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ported from upstream (reason-machines/reason-network 5778cd7, #113).
    #[test]
    fn messages_sent_the_same_millisecond_come_out_in_the_order_they_came_in() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        // Ids within one millisecond are random: here the later message has the smaller one.
        let msg = |id: &str, body: &str| Message {
            body: body.into(),
            sent_at: 1_000,
            files: Vec::new(),
            ..with_files(id, "lars/api")
        };
        for (id, body) in [("01M5Z", "do X"), ("01M5A", "never mind X")] {
            store.insert(&mut msg(id, body), false).unwrap();
            store.insert(&mut msg(&format!("{id}H"), body), true).unwrap();
            store.outbox_add("peer", &msg(id, body)).unwrap();
        }
        let bodies = |ms: Vec<Message>| ms.into_iter().map(|m| m.body).collect::<Vec<_>>();
        assert_eq!(bodies(store.unread("lars/api").unwrap()), ["do X", "never mind X"]);
        assert_eq!(bodies(store.held().unwrap()), ["do X", "never mind X"]);
        assert_eq!(bodies(store.outbox_for("peer", 0, 1_000).unwrap()), ["do X", "never mind X"]);
    }

    fn temp_inbox() -> PathBuf {
        std::env::temp_dir().join(format!("reason-network-inbox-{}", ulid::Ulid::generate()))
    }

    fn file(name: &str, content: &str) -> Attachment {
        Attachment { name: name.into(), content: content.into(), ..Default::default() }
    }

    fn with_files(id: &str, to: &str) -> Message {
        Message {
            id: id.into(),
            files: vec![file("notes.md", "# notes\n"), file("run.log", "ok\n")],
            ..Message::plain("sven/claude", to, "see the files")
        }
    }

    /// The folder a stored message's files are in (from the path it lists).
    fn folder(m: &Message) -> PathBuf {
        PathBuf::from(m.files[0].path.as_ref().expect("saved")).parent().unwrap().to_path_buf()
    }

    /// The files in a folder: name, text, and whether anyone may execute it.
    fn saved(dir: &Path) -> Vec<(String, String, bool)> {
        let mut out: Vec<(String, String, bool)> = std::fs::read_dir(dir)
            .map(|d| {
                d.flatten()
                    .map(|e| {
                        #[cfg(unix)]
                        let exec =
                            std::os::unix::fs::PermissionsExt::mode(&e.metadata().unwrap().permissions()) & 0o111 != 0;
                        #[cfg(not(unix))]
                        let exec = false;
                        (e.file_name().to_string_lossy().into_owned(), std::fs::read_to_string(e.path()).unwrap(), exec)
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.sort();
        out
    }

    fn folders(inbox: &Path) -> HashSet<String> {
        std::fs::read_dir(inbox)
            .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default()
    }

    fn stored_text(store: &Store, id: &str) -> Option<String> {
        store.db.query_row("SELECT files FROM messages WHERE id = ?1", [id], |r| r.get(0)).unwrap()
    }

    #[test]
    fn files_are_saved_in_a_folder_named_here_and_kept_out_of_the_database() {
        let inbox = temp_inbox();
        let store = Store::open(Path::new(":memory:"), inbox.clone()).unwrap();
        let mut m = with_files("01A", "lars/api");
        assert!(store.insert(&mut m, false).unwrap());
        let dir = folder(&m);
        let want =
            vec![("notes.md".to_string(), "# notes\n".to_string(), false), ("run.log".into(), "ok\n".into(), false)];
        assert_eq!(saved(&dir), want);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.join("notes.md")).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        }
        // The message lists them by path, here and when read back; the database keeps only their names.
        assert!(
            m.files
                .iter()
                .all(|f| f.content.is_empty() && f.path.as_deref().unwrap().starts_with(&*dir.display().to_string()))
        );
        assert_eq!(store.unread("lars/api").unwrap()[0].files, m.files);
        assert!(!stored_text(&store, "01A").unwrap().contains("# notes"));
        // A retried delivery changes nothing.
        std::fs::write(dir.join("run.log"), "kept").unwrap();
        assert!(!store.insert(&mut with_files("01A", "lars/api"), false).unwrap());
        assert_eq!(std::fs::read_to_string(dir.join("run.log")).unwrap(), "kept");
        std::fs::remove_dir_all(&inbox).unwrap();
    }

    #[test]
    fn a_teammate_cant_name_another_teammates_folder() {
        let inbox = temp_inbox();
        let store = Store::open(Path::new(":memory:"), inbox.clone()).unwrap();
        let mut alice = with_files("01ALICEMSG", "lars/api");
        store.insert(&mut alice, false).unwrap();
        // The same id in another case (one name on macOS and Windows), and a device name: folders of their own.
        let mut bob = with_files("01alicemsg", "lars/api");
        bob.files = vec![file("notes.md", "bob's")];
        store.insert(&mut bob, false).unwrap();
        store.insert(&mut with_files("CON", "lars/api"), false).unwrap();
        assert_eq!(std::fs::read_to_string(folder(&alice).join("notes.md")).unwrap(), "# notes\n");
        assert_eq!(std::fs::read_to_string(folder(&bob).join("notes.md")).unwrap(), "bob's");
        let names = folders(&inbox);
        assert_eq!(names.len(), 3);
        assert!(names.iter().all(|n| ulid::Ulid::from_string(n).is_ok_and(|u| u.to_string() == *n)), "{names:?}");
        std::fs::remove_dir_all(&inbox).unwrap();
    }

    /// RN31-06: one held without files expires as one with files does, counted from when it was held here (24 hours).
    #[test]
    fn a_held_message_without_files_expires_when_nobody_approves_it() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        store.insert(&mut Message { files: vec![], ..with_files("01PLAIN", "lars/api") }, true).unwrap();
        store.insert(&mut with_files("01FILES", "lars/api"), true).unwrap();
        let ttl = 24 * 3_600_000;
        let held_at = store.record_by_id("01PLAIN").unwrap().unwrap().timeline[0].at;
        assert_eq!(store.sweep_held(held_at + ttl - 1).unwrap(), 0, "not yet");
        assert_eq!(store.sweep_held(held_at + ttl + 1).unwrap(), 1);
        let r = store.record_by_id("01PLAIN").unwrap().unwrap();
        assert_eq!(r.status, "expired");
        let last = r.timeline.last().unwrap();
        assert_eq!(last.evidence_kind.as_deref(), Some("held_expired"));
        assert!(last.evidence.contains("24 hours"), "{}", last.evidence);
        // Its sender's machine hears it expired; one with files is left to `sweep_files`.
        assert_eq!(store.held().unwrap().iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["01FILES"]);
        assert!(store.settle_held(&["01PLAIN".into()], true).unwrap().0.is_empty(), "no longer held");
    }

    #[test]
    fn a_held_messages_files_are_saved_only_once_approved() {
        let inbox = temp_inbox();
        let store = Store::open(Path::new(":memory:"), inbox.clone()).unwrap();
        store.insert(&mut with_files("01H", "lars/api"), true).unwrap();
        store.insert(&mut with_files("01D", "lars/api"), true).unwrap();
        assert!(folders(&inbox).is_empty());
        // Held, the text is kept to save later (and shown to the person by name, with no path).
        let held = store.held().unwrap();
        assert_eq!(held[0].files[0].content, "# notes\n");
        assert_eq!(held[0].files[0].path, None);
        // Dropped: nothing is ever written.
        assert_eq!(store.settle_held(&["01D".into()], false).unwrap().0.len(), 1);
        assert!(folders(&inbox).is_empty());
        assert_eq!(store.record_by_id("01D").unwrap().unwrap().status, "rejected");
        // Approved: saved now, and listed by path.
        let (released, unsaved) = store.settle_held(&["01H".into()], true).unwrap();
        assert!(unsaved.is_empty());
        assert_eq!(saved(&folder(&released[0])).len(), 2);
        assert_eq!(store.unread("lars/api").unwrap()[0].files, released[0].files);
        assert!(!stored_text(&store, "01H").unwrap().contains("# notes"));
        std::fs::remove_dir_all(&inbox).unwrap();
    }

    #[test]
    fn a_held_message_whose_files_cant_be_saved_stays_held_and_the_rest_are_approved() {
        let inbox = temp_inbox();
        let store = Store::open(Path::new(":memory:"), inbox.clone()).unwrap();
        // A name no file system takes (it never passes `check`, but a damaged record could hold one).
        let mut bad = with_files("01BAD", "lars/api");
        bad.files = vec![file("no/such/folder.md", "x")];
        store.insert(&mut bad, true).unwrap();
        store.insert(&mut with_files("01GOOD", "lars/api"), true).unwrap();
        let (released, unsaved) = store.settle_held(&[], true).unwrap();
        assert_eq!(released.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["01GOOD"]);
        assert_eq!(unsaved.len(), 1);
        assert_eq!(unsaved[0].0, "01BAD");
        assert_eq!(store.held().unwrap().iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["01BAD"]);
        std::fs::remove_dir_all(&inbox).unwrap();
    }

    #[test]
    fn files_go_with_their_message_and_none_stay_long() {
        let inbox = temp_inbox();
        let store = Store::open(Path::new(":memory:"), inbox.clone()).unwrap();
        let day = 86_400_000;
        let session = |name: &str| Remembered {
            name: name.into(),
            key: name.into(),
            agent: "claude-code".into(),
            cwd: "~".into(),
            repo: None,
            branch: None,
            doing: None,
            tier: Tier::Push,
            last_seen: 0,
            dirs: Vec::new(),
        };
        store.upsert_session(&session("gone")).unwrap();
        store.upsert_session(&session("api")).unwrap();
        let mut gone = with_files("01GONE", "lars/gone");
        store.insert(&mut gone, false).unwrap();
        let mut stored = HashMap::new();
        for id in ["01UNREAD", "01RECENT", "01OLD"] {
            let mut m = with_files(id, "lars/api");
            store.insert(&mut m, false).unwrap();
            stored.insert(id, folder(&m).file_name().unwrap().to_string_lossy().into_owned());
        }
        store.insert(&mut with_files("01HELD", "lars/api"), true).unwrap();
        std::fs::create_dir_all(inbox.join("01ORPHAN")).unwrap();
        // What they take counts against the quota: saved or held.
        let one = files::size(&with_files("x", "y").files);
        assert_eq!(store.files_kept().unwrap(), 5 * one);
        // Counted per sending person too (`sven/claude` sent them all; `sv` is someone else).
        assert_eq!((store.files_kept_from("sven").unwrap(), store.files_kept_from("sv").unwrap()), (5 * one, 0));
        // Forgetting a session leaves what it never read in the person's inbox, files and all, for them to hand out.
        store.forget_sessions(i64::MAX, &HashSet::from(["api"]), "lars", None, |_, _| None).unwrap();
        assert!(folder(&gone).exists());
        assert_eq!(store.files_kept().unwrap(), 5 * one);
        assert_eq!(store.files_kept_from("sven").unwrap(), 5 * one);
        let left = store.record_by_id("01GONE").unwrap().unwrap();
        assert_eq!((left.status.as_str(), left.message.body.as_str()), ("inbox", gone.body.as_str()));
        assert!(!left.message.files.is_empty());
        assert_eq!(left.attachments.len(), 2);
        // Read files stay a day; unread ones until read; a folder no message names goes.
        let now = util::now_ms();
        store.mark_read(&["01RECENT".into()], now - day / 2).unwrap();
        store.mark_read(&["01OLD".into()], now - day - 1).unwrap();
        store.sweep_files(now).unwrap();
        let unread = [stored["01UNREAD"].clone(), stored["01RECENT"].clone()];
        let gone_folder = folder(&gone).file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(folders(&inbox), HashSet::from([unread[0].clone(), unread[1].clone(), gone_folder.clone()]));
        assert_eq!(store.files_kept().unwrap(), 4 * one);
        // A held message with files stays held until 24 hours, then expires while unread non-held files stay a week.
        let held_at = store.record_by_id("01HELD").unwrap().unwrap().timeline[0].at;
        store.sweep_files(held_at + day - 1).unwrap();
        assert_eq!(store.held().unwrap().iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["01HELD"]);
        assert_eq!(store.record_by_id("01HELD").unwrap().unwrap().status, "held");
        store.sweep_files(held_at + day + 1).unwrap();
        assert!(store.held().unwrap().is_empty());
        let expired_held = store.record_by_id("01HELD").unwrap().unwrap();
        assert_eq!(expired_held.status, "expired");
        assert_eq!(expired_held.timeline.last().unwrap().evidence_kind.as_deref(), Some("held_files_expired"));
        assert_eq!(expired_held.attachments.len(), 2);
        assert_eq!(folders(&inbox), HashSet::from([unread[0].clone(), gone_folder]));
        assert!(store.unread("lars/api").unwrap().iter().all(|m| !m.files.is_empty()));
        assert_eq!(store.files_kept().unwrap(), 2 * one);
        // A week on: unread files go too (the message stays, without them).
        store.sweep_files(now + files::KEEP_UNREAD_MS + 1).unwrap();
        assert!(folders(&inbox).is_empty());
        assert!(store.unread("lars/api").unwrap().iter().all(|m| m.files.is_empty()));
        assert_eq!(store.unread_count("lars/api").unwrap(), 1);
        assert_eq!(store.files_kept().unwrap(), 0);
        std::fs::remove_dir_all(&inbox).unwrap();
    }

    /// Bytes kept by their hash stay while a message in the outbox names them, and are given only to the machine it
    /// waits for; what nothing names goes after an hour, and what was fetched in part after a week.
    #[test]
    fn bytes_on_their_way_stay_while_a_message_names_them_and_go_after() {
        let store = Store::open(Path::new(":memory:"), temp_inbox()).unwrap();
        let blobs = store.blobs();
        std::fs::create_dir_all(&blobs).unwrap();
        let (sent, stray, half) = ("a".repeat(64), "b".repeat(64), format!("{}.part", "c".repeat(64)));
        for name in [&sent, &stray, &half, &"tmp-01HALFTAKEN".to_string()] {
            std::fs::write(blobs.join(name), "bytes").unwrap();
        }
        let file =
            Attachment { name: "plan.pdf".into(), size: Some(5), hash: Some(sent.clone()), ..Default::default() };
        let mut m =
            Message { id: "01SENT".into(), files: vec![file], ..Message::plain("alex/web", "sven/api", "plan") };
        store.outbox_add("peer", &m).unwrap();
        store.record(&mut m, false, false, &context(Direction::Outgoing)).unwrap();
        assert!(store.outbox_names("peer", &sent).unwrap());
        assert!(!store.outbox_names("other", &sent).unwrap());
        assert!(!store.outbox_names("peer", &stray).unwrap());
        let there = |name: &str| blobs.join(name).exists();
        let now = util::now_ms();
        store.sweep_files(now + files::KEEP_BLOB_MS - 60_000).unwrap();
        assert!(there(&sent) && there(&stray) && there(&half));
        store.sweep_files(now + files::KEEP_BLOB_MS + 60_000).unwrap();
        assert!(there(&sent) && !there(&stray) && there(&half) && there("tmp-01HALFTAKEN"));
        store.sweep_files(now + files::KEEP_UNREAD_MS + 60_000).unwrap();
        assert!(there(&sent) && !there(&half) && !there("tmp-01HALFTAKEN"));
        // Taken by its machine: nothing names them any more.
        store.outbox_done("01SENT", "queued", "taken").unwrap();
        assert!(!store.outbox_names("peer", &sent).unwrap());
        store.sweep_files(now + files::KEEP_BLOB_MS + 60_000).unwrap();
        assert!(!there(&sent));
        let _ = std::fs::remove_dir_all(blobs.parent().unwrap());
    }

    #[test]
    fn sweeping_releases_expired_and_rejected_payloads_even_when_fresh() {
        let inbox = temp_inbox();
        let store = Store::open(Path::new(":memory:"), inbox.clone()).unwrap();
        let now = util::now_ms();
        let mut discarded = Vec::new();
        for (id, status, read) in [
            ("expired-unread", "expired", false),
            ("expired-read", "expired", true),
            ("rejected-unread", "rejected", false),
            ("rejected-read", "rejected", true),
        ] {
            let mut m = with_files(id, "lars/api");
            store.insert(&mut m, false).unwrap();
            if read {
                store.mark_read(&[m.id.clone()], now).unwrap();
            }
            store.status(id, status, now, &Why::new("send_gave_up", "delivery ended")).unwrap();
            discarded.push((m, status));
        }
        let mut active = with_files("active", "lars/api");
        store.insert(&mut active, false).unwrap();
        let one = files::size(&with_files("x", "y").files);
        assert_eq!(store.files_kept().unwrap(), 5 * one);
        store.sweep_files(now).unwrap();
        assert_eq!(store.files_kept().unwrap(), one);
        assert_eq!(store.files_kept_from("sven").unwrap(), one);
        assert!(folder(&active).exists());
        for (m, status) in discarded {
            assert!(!folder(&m).exists());
            assert!(store.kept(&m.id).unwrap().is_none());
            let r = store.record_by_id(&m.id).unwrap().unwrap();
            assert_eq!(r.status, status);
            assert_eq!(r.message.body, m.body);
            assert!(r.message.files.is_empty());
            assert_eq!(r.attachments.len(), 2);
            assert_eq!(r.timeline.last().unwrap().status, status);
        }
        std::fs::remove_dir_all(inbox).unwrap();
    }

    /// Every multi-statement store mutation (`move_old_names`, `sweep_held`, `settle_held`, `take_progress`,
    /// `sweep_files`) runs inside a SQLite transaction and rolls back completely when a later statement fails.
    #[test]
    fn transactional_store_mutations_roll_back_atomically_on_failure() {
        // 1. `move_old_names` rolls back `session_names` when `messages` update fails.
        let inbox = temp_inbox();
        let store = Store::open(Path::new(":memory:"), inbox.clone()).unwrap();
        store.rename("codex:old", "old-name", "cur-name", "alex/old-name", "alex/cur-name").unwrap();
        let mut sent = Message::plain("alex/cur-name", "bob/api", "hi");
        store.record(&mut sent, false, false, &context(Direction::Outgoing)).unwrap();
        store.sent_from_session(&sent.id, "codex:old").unwrap();
        store
            .exec_test_sql(
                "CREATE TEMP TRIGGER fail_move_msgs BEFORE UPDATE OF sender_session_key ON messages
                 BEGIN SELECT RAISE(ABORT, 'inject move_old_names'); END;",
            )
            .unwrap();
        assert!(store.move_old_names("codex:old", "codex:new").is_err());
        assert_eq!(store.renamed_from("old-name").unwrap().as_deref(), Some("codex:old"));

        // 2. `sweep_held` rolls back status `'expired'` when `held = 0` update fails.
        let mut h1 = Message::plain("bob/web", "alex/api", "held no files");
        store.insert(&mut h1, true).unwrap();
        store
            .exec_test_sql(
                "CREATE TEMP TRIGGER fail_clear_held BEFORE UPDATE OF held ON messages WHEN NEW.held = 0
                 BEGIN SELECT RAISE(ABORT, 'inject clear held'); END;",
            )
            .unwrap();
        let later = util::now_ms() + files::KEEP_HELD_MS + 60_000;
        assert!(store.sweep_held(later).is_err());
        assert_eq!(store.record_by_id(&h1.id).unwrap().unwrap().status, "held");

        // 3. `settle_held(release = false)` rolls back status `'rejected'` when `held = 0` update fails.
        assert!(store.settle_held(std::slice::from_ref(&h1.id), false).is_err());
        assert_eq!(store.record_by_id(&h1.id).unwrap().unwrap().status, "held");
        store.exec_test_sql("DROP TRIGGER fail_clear_held;").unwrap();

        // 4. `settle_held(release = true)` rolls back `held = 0` and removes saved files when status insert fails.
        let mut h2 = with_files("01HOLDFILE", "alex/api");
        store.insert(&mut h2, true).unwrap();
        store
            .exec_test_sql(
                "CREATE TEMP TRIGGER fail_settle_status BEFORE INSERT ON message_status WHEN NEW.status = 'received'
                 BEGIN SELECT RAISE(ABORT, 'inject settle status'); END;",
            )
            .unwrap();
        assert!(store.settle_held(std::slice::from_ref(&h2.id), true).is_err());
        assert!(store.held().unwrap().iter().any(|m| m.id == h2.id));
        assert_eq!(store.record_by_id(&h2.id).unwrap().unwrap().status, "held");
        // No orphaned saved attachment folder left behind in `inbox` (only `blobs` if created).
        let dirs: Vec<_> = std::fs::read_dir(&inbox)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy() != files::BLOBS)
            .collect();
        assert!(dirs.is_empty(), "rolled-back settle_held must clean up saved dirs: {dirs:?}");
        store.exec_test_sql("DROP TRIGGER fail_settle_status;").unwrap();

        // 5. `take_progress` rolls back `delivered_session` / `expect` when status transition fails.
        let mut out = Message::plain("alex/api", "bob/web", "ping");
        let mut out_ctx = context(Direction::Outgoing);
        out_ctx.team = Some("team1".into());
        out_ctx.recipient_machine = Some("xps".into());
        store.record(&mut out, false, false, &out_ctx).unwrap();
        store
            .exec_test_sql(
                "CREATE TEMP TRIGGER fail_progress_status BEFORE INSERT ON message_status
                 WHEN NEW.status = 'handed_to_session'
                 BEGIN SELECT RAISE(ABORT, 'inject progress status'); END;",
            )
            .unwrap();
        let prog = crate::progress::Progress {
            id: out.id.clone(),
            stage: "delivered".into(),
            expect: Some("next_activity".into()),
            at: util::now_ms(),
            delivered_session: Some("bob/web-codex".into()),
            no_reply: true,
            why: None,
            to: None,
        };
        assert!(store.take_progress("team1", "bob", "xps", &prog).is_err());
        let r = store.record_by_id(&out.id).unwrap().unwrap();
        assert_eq!(r.delivered_session, None);
        assert_eq!(r.expect, None);
        assert!(!r.no_reply);
        store.exec_test_sql("DROP TRIGGER fail_progress_status;").unwrap();

        // 6. `sweep_files` rolls back `'expired'` status when `held = 0, files = NULL` update fails.
        store
            .exec_test_sql(
                "CREATE TEMP TRIGGER fail_sweep_files BEFORE UPDATE OF files ON messages
                 WHEN NEW.held = 0 AND NEW.files IS NULL
                 BEGIN SELECT RAISE(ABORT, 'inject sweep_files'); END;",
            )
            .unwrap();
        assert!(store.sweep_files(later).is_err());
        assert_eq!(store.record_by_id(&h2.id).unwrap().unwrap().status, "held");
        std::fs::remove_dir_all(inbox).unwrap();
    }

    #[test]
    fn ignored_inbox_message_stays_ignored_when_target_session_archives_or_is_forgotten() {
        let inbox = temp_inbox();
        let store = Store::open(Path::new(":memory:"), inbox.clone()).unwrap();
        let session = Remembered {
            name: "api-codex".into(),
            key: "codex:s1".into(),
            agent: "codex".into(),
            cwd: "/work/api".into(),
            repo: None,
            branch: None,
            doing: None,
            tier: Tier::Push,
            last_seen: 100,
            dirs: Vec::new(),
        };
        store.upsert_session(&session).unwrap();

        let mut msg = Message { files: Vec::new(), ..with_files("01IGN", "lars/api-codex") };
        store.insert(&mut msg, false).unwrap();
        store
            .unread_to_inbox("lars/api-codex", None, Some("api"), &Why::new("session_resume_failed", "resume failed"))
            .unwrap();
        store.status("01IGN", "ignored", 200, &Why::new("ignored_by_person", "cleared by person")).unwrap();

        assert_eq!(store.unread_count("lars/api-codex").unwrap(), 0);
        assert!(store.unread("lars/api-codex").unwrap().is_empty());
        assert!(!store.unread_wakes("lars/api-codex", None).unwrap());

        // Archiving or forgetting the target session must never move an already-ignored message back to inbox.
        let archived =
            store.unread_to_inbox("lars/api-codex", None, Some("api"), &Why::new("agy_archived", "archived")).unwrap();
        assert!(archived.is_empty());
        let forgotten = store.forget_sessions(1_000, &HashSet::new(), "lars", None, |_, _| Some("api".into())).unwrap();
        assert!(forgotten.is_empty());

        // Neither `mark_read_with` nor `rename` should reactivate or re-associate an ignored message.
        store.mark_read_with(&["01IGN".into()], 300, &Why::new("handed_socket", "late read")).unwrap();
        store.rename(&session.key, "api-codex", "api-codex-2", "lars/api-codex", "lars/api-codex-2").unwrap();

        let record = store.record_by_id("01IGN").unwrap().unwrap();
        assert_eq!(record.status, "ignored");
        assert_eq!(record.read_at, None);
        assert_eq!(record.delivered_session, None);
        assert_eq!(record.message.to, "lars/api-codex");
        let _ = std::fs::remove_dir_all(inbox);
    }
}
