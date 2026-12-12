//! Collaboration boards stored locally in SQLite (`boards`, `board_events`, `board_tasks`).
//!
//! No redundant `host_session` or `participants` columns are stored here: live session state is resolved at read time
//! in the daemon from `live` sessions, `session_instead`, and `session_names`.

use super::Store;
use crate::proto::{
    Attachment, BoardDecision, BoardDecisionReply, BoardEvent, BoardEventKind, BoardMetaUpdate, BoardState,
    BoardSummary, BoardTask, BoardTaskState, BoardTaskUpdate, MessageRecord,
};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::Value;
use std::collections::HashSet;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS boards (
    board_id TEXT PRIMARY KEY,
    team TEXT NOT NULL,
    orderer_key TEXT NOT NULL,
    title TEXT NOT NULL,
    goal TEXT NOT NULL DEFAULT '',
    state TEXT NOT NULL DEFAULT 'active',
    head_seq INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_boards_team_state ON boards (team, state, updated_at);
CREATE TABLE IF NOT EXISTS board_events (
    board_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    op_id TEXT NOT NULL,
    author_addr TEXT NOT NULL,
    author_key TEXT NOT NULL,
    kind TEXT NOT NULL,
    body TEXT NOT NULL DEFAULT '',
    control TEXT,
    files TEXT,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (board_id, seq),
    UNIQUE (board_id, op_id)
);
CREATE TABLE IF NOT EXISTS board_tasks (
    board_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    title TEXT NOT NULL,
    assignee TEXT NOT NULL,
    state TEXT NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    last_seq INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (board_id, task_id)
);
CREATE INDEX IF NOT EXISTS idx_messages_board_id ON messages (board_id);
";

pub(super) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(SCHEMA)?;
    Ok(())
}

/// Parameters for creating a new collaboration board.
pub struct NewBoard<'a> {
    pub board_id: &'a str,
    pub team: &'a str,
    pub orderer_key: &'a str,
    pub title: &'a str,
    pub goal: &'a str,
    pub author_addr: &'a str,
    pub author_key: &'a str,
    pub op_id: &'a str,
    pub tasks: &'a [BoardTaskUpdate],
    pub files: &'a [Attachment],
    pub now: i64,
}

/// Parameters for appending an event (`post`, `task_upsert`, `board_meta`, `archive`) to a board.
pub struct BoardEventInput<'a> {
    pub board_id: &'a str,
    pub op_id: &'a str,
    pub author_addr: &'a str,
    pub author_key: &'a str,
    /// Additional accepted caller addresses (aliases / stand-in sessions for `author_addr`).
    pub caller_aliases: &'a [String],
    /// True when the caller is the local user/terminal or desktop window owner.
    pub is_local_owner: bool,
    pub kind: BoardEventKind,
    pub body: &'a str,
    pub task: Option<&'a BoardTaskUpdate>,
    pub meta: Option<&'a BoardMetaUpdate>,
    pub decision: Option<&'a BoardDecision>,
    pub decision_reply: Option<&'a BoardDecisionReply>,
    pub archived: Option<bool>,
    pub files: &'a [Attachment],
    pub now: i64,
}

fn matches_caller(addr: &str, author_addr: &str, aliases: &[String]) -> bool {
    addr == author_addr || aliases.iter().any(|a| a == addr)
}

fn apply_task_upsert(
    tx: &Connection,
    input: &BoardEventInput<'_>,
    update: &BoardTaskUpdate,
    is_creator: bool,
    next_seq: i64,
) -> Result<(String, String, String, BoardTaskState, String)> {
    let task_id = update.task_id.trim();
    if task_id.is_empty() {
        bail!("task_id cannot be empty");
    }
    let existing: Option<BoardTask> = tx
        .query_row(
            "SELECT board_id, task_id, title, assignee, state, note, last_seq, updated_at
             FROM board_tasks WHERE board_id = ?1 AND task_id = ?2",
            params![input.board_id, task_id],
            task_from_row,
        )
        .optional()?;

    let (final_title, final_assignee, final_state, final_note) = match existing {
        None => {
            if !is_creator {
                bail!("only the board creator can create task '{task_id}'");
            }
            let title = update
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("creating task '{task_id}' requires a non-empty title"))?;
            let assignee = update.assignee.as_deref().map(str::trim).unwrap_or("");
            let state = update.state.unwrap_or(BoardTaskState::Queued);
            let note = update.note.as_deref().unwrap_or("");
            (title.to_string(), assignee.to_string(), state, note.to_string())
        }
        Some(cur) => {
            let req_title = update.title.as_deref().map(str::trim);
            let req_assignee = update.assignee.as_deref().map(str::trim);
            let title_changed = req_title.is_some_and(|t| !t.is_empty() && t != cur.title);
            let assignee_changed = req_assignee.is_some_and(|a| a != cur.assignee);
            let state_changed = update.state.is_some_and(|s| s != cur.state);
            let note_changed = update.note.as_deref().is_some_and(|n| n != cur.note);
            let is_assignee =
                !cur.assignee.is_empty() && matches_caller(&cur.assignee, input.author_addr, input.caller_aliases);

            if cur.assignee.is_empty() {
                // Unassigned task: any caller may claim it (setting assignee to themselves);
                // only creator may edit title or assign it to someone else.
                if !is_creator {
                    if title_changed {
                        bail!("only the board creator can rename task '{task_id}'");
                    }
                    match req_assignee {
                        Some(a) if !a.is_empty() && matches_caller(a, input.author_addr, input.caller_aliases) => {}
                        Some(_) => {
                            bail!("only the board creator can assign task '{task_id}' to another session");
                        }
                        None => {
                            bail!("unassigned task '{task_id}' must be claimed by setting assignee to yourself");
                        }
                    }
                }
            } else if is_assignee {
                if (assignee_changed || title_changed) && !is_creator {
                    bail!("only the board creator can reassign or rename task '{task_id}'");
                }
            } else if is_creator {
                let is_review_decision = cur.state == BoardTaskState::Review
                    && matches!(update.state, Some(BoardTaskState::Done | BoardTaskState::Active));
                let title_only = title_changed && !state_changed && !note_changed;
                if !assignee_changed && !is_review_decision && !title_only {
                    bail!(
                        "task '{task_id}' is assigned to '{}'; only the assignee can update its execution state and note",
                        cur.assignee
                    );
                }
            } else {
                bail!("task '{task_id}' is assigned to '{}'; only the assignee can update it", cur.assignee);
            }

            let next_title = req_title.filter(|t| !t.is_empty()).unwrap_or(&cur.title).to_string();
            let next_assignee = req_assignee.unwrap_or(&cur.assignee).to_string();
            let next_state = update.state.unwrap_or(cur.state);
            let next_note = update.note.as_deref().unwrap_or(&cur.note).to_string();
            (next_title, next_assignee, next_state, next_note)
        }
    };

    tx.execute(
        "INSERT INTO board_tasks (board_id, task_id, title, assignee, state, note, last_seq, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(board_id, task_id) DO UPDATE SET
            title = excluded.title,
            assignee = excluded.assignee,
            state = excluded.state,
            note = excluded.note,
            last_seq = excluded.last_seq,
            updated_at = excluded.updated_at",
        params![
            input.board_id,
            task_id,
            final_title,
            final_assignee,
            final_state.as_str(),
            final_note,
            next_seq,
            input.now
        ],
    )?;

    Ok((task_id.to_string(), final_title, final_assignee, final_state, final_note))
}

fn event_from_row(r: &Row) -> rusqlite::Result<BoardEvent> {
    let kind_str: String = r.get(5)?;
    let kind = BoardEventKind::parse(&kind_str).unwrap_or(BoardEventKind::Post);
    let control: Option<Value> = r.get::<_, Option<String>>(7)?.and_then(|s| serde_json::from_str(&s).ok());
    let files: Vec<Attachment> =
        r.get::<_, Option<String>>(8)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    Ok(BoardEvent {
        board_id: r.get(0)?,
        seq: r.get(1)?,
        op_id: r.get(2)?,
        author_addr: r.get(3)?,
        author_key: r.get(4)?,
        kind,
        body: r.get(6)?,
        control,
        files,
        created_at: r.get(9)?,
    })
}

fn task_from_row(r: &Row) -> rusqlite::Result<BoardTask> {
    let state_str: String = r.get(4)?;
    let state = BoardTaskState::parse(&state_str).unwrap_or(BoardTaskState::Queued);
    Ok(BoardTask {
        board_id: r.get(0)?,
        task_id: r.get(1)?,
        title: r.get(2)?,
        assignee: r.get(3)?,
        state,
        note: r.get(5)?,
        last_seq: r.get(6)?,
        updated_at: r.get(7)?,
    })
}

fn summary_from_row(r: &Row) -> rusqlite::Result<BoardSummary> {
    let state_str: String = r.get(5)?;
    let state = BoardState::parse(&state_str).unwrap_or(BoardState::Active);
    Ok(BoardSummary {
        board_id: r.get(0)?,
        team: r.get(1)?,
        orderer_key: r.get(2)?,
        title: r.get(3)?,
        goal: r.get(4)?,
        state,
        head_seq: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
        total_tasks: r.get::<_, i64>(9)?.max(0) as u32,
        done_tasks: r.get::<_, i64>(10)?.max(0) as u32,
        inactive: false,
        pending_count: 0,
        has_pending_decision: false,
        stalled: false,
        auth_error: false,
        steps: Vec::new(),
        work_complete: false,
        pending_decision_task_id: None,
        project: None,
        workflow_name: None,
    })
}

const SUMMARY_SELECT: &str = "
SELECT b.board_id, b.team, b.orderer_key, b.title, b.goal, b.state, b.head_seq, b.created_at, b.updated_at,
       (SELECT COUNT(*) FROM board_tasks t WHERE t.board_id = b.board_id),
       (SELECT COUNT(*) FROM board_tasks t WHERE t.board_id = b.board_id AND t.state = 'done')
FROM boards b";

/// Every file blob hash referenced by any `board_events.files` entry, so `Store::sweep_files` never prunes them.
pub(super) fn board_blob_hashes_on(db: &Connection) -> Result<HashSet<String>> {
    let mut st = db.prepare("SELECT files FROM board_events WHERE files IS NOT NULL")?;
    let rows = st.query_map([], |r| r.get::<_, String>(0))?;
    let mut hashes = HashSet::new();
    for raw in rows.flatten() {
        if let Ok(files) = serde_json::from_str::<Vec<Attachment>>(&raw) {
            hashes.extend(files.into_iter().filter_map(|f| f.hash));
        }
    }
    Ok(hashes)
}

pub(super) fn board_kept_file_dirs_on(db: &Connection, cutoff: i64) -> Result<HashSet<String>> {
    let mut st =
        db.prepare("SELECT board_id FROM board_events WHERE seq = 1 AND files IS NOT NULL AND created_at > ?1")?;
    Ok(st.query_map([cutoff], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

impl Store {
    /// Creates a new board, records its initial `board_meta` event at `#1` (identifying the board creator),
    /// and appends any initial tasks as sequential `task_upsert` events.
    pub fn create_board(&self, input: &NewBoard<'_>) -> Result<(BoardSummary, Vec<BoardEvent>)> {
        let title = input.title.trim();
        if title.is_empty() {
            bail!("board title cannot be empty");
        }
        let goal = input.goal.trim();
        let tx = self.db.unchecked_transaction()?;

        tx.execute(
            "INSERT INTO boards (board_id, team, orderer_key, title, goal, state, head_seq, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'active', 0, ?6, ?6)",
            params![input.board_id, input.team, input.orderer_key, title, goal, input.now],
        )
        .with_context(|| format!("creating board {}", input.board_id))?;

        let mut seq = 1_i64;
        let meta_control = serde_json::json!({ "title": title, "goal": goal });
        let meta_control_str = serde_json::to_string(&meta_control)?;
        let files = (!input.files.is_empty()).then(|| serde_json::to_string(input.files)).transpose()?;
        tx.execute(
            "INSERT INTO board_events
                (board_id, seq, op_id, author_addr, author_key, kind, body, control, files, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'board_meta', '', ?6, ?7, ?8)",
            params![
                input.board_id,
                seq,
                input.op_id,
                input.author_addr,
                input.author_key,
                meta_control_str,
                files,
                input.now
            ],
        )?;
        let mut events = vec![BoardEvent {
            board_id: input.board_id.to_string(),
            seq,
            op_id: input.op_id.to_string(),
            author_addr: input.author_addr.to_string(),
            author_key: input.author_key.to_string(),
            kind: BoardEventKind::BoardMeta,
            body: String::new(),
            control: Some(meta_control),
            files: input.files.to_vec(),
            created_at: input.now,
        }];

        for (idx, task) in input.tasks.iter().enumerate() {
            let task_id = task.task_id.trim();
            if task_id.is_empty() {
                bail!("initial task_id cannot be empty");
            }
            let task_title = task
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("initial task '{task_id}' requires a non-empty title"))?;
            let assignee = task.assignee.as_deref().map(str::trim).unwrap_or("");
            let state = task.state.unwrap_or(BoardTaskState::Queued);
            let note = task.note.as_deref().unwrap_or("");

            seq += 1;
            let op_id = format!("{}:task:{idx}", input.op_id);
            let control = serde_json::json!({
                "task_id": task_id,
                "title": task_title,
                "assignee": assignee,
                "state": state.as_str(),
                "note": note,
            });
            let control_str = serde_json::to_string(&control)?;
            tx.execute(
                "INSERT INTO board_events
                    (board_id, seq, op_id, author_addr, author_key, kind, body, control, files, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'task_upsert', '', ?6, NULL, ?7)",
                params![input.board_id, seq, op_id, input.author_addr, input.author_key, control_str, input.now],
            )?;
            tx.execute(
                "INSERT INTO board_tasks (board_id, task_id, title, assignee, state, note, last_seq, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(board_id, task_id) DO UPDATE SET
                    title = excluded.title,
                    assignee = excluded.assignee,
                    state = excluded.state,
                    note = excluded.note,
                    last_seq = excluded.last_seq,
                    updated_at = excluded.updated_at",
                params![input.board_id, task_id, task_title, assignee, state.as_str(), note, seq, input.now],
            )?;
            events.push(BoardEvent {
                board_id: input.board_id.to_string(),
                seq,
                op_id,
                author_addr: input.author_addr.to_string(),
                author_key: input.author_key.to_string(),
                kind: BoardEventKind::TaskUpsert,
                body: String::new(),
                control: Some(control),
                files: Vec::new(),
                created_at: input.now,
            });
        }

        tx.execute(
            "UPDATE boards SET head_seq = ?2, updated_at = ?3 WHERE board_id = ?1",
            params![input.board_id, seq, input.now],
        )?;
        let summary =
            tx.query_row(&format!("{SUMMARY_SELECT} WHERE b.board_id = ?1"), [input.board_id], summary_from_row)?;
        tx.commit()?;
        Ok((summary, events))
    }

    /// Appends one event to a board with idempotent `op_id` deduplication and strict task ownership enforcement.
    pub fn append_board_event(&self, input: &BoardEventInput<'_>) -> Result<BoardEvent> {
        let tx = self.db.unchecked_transaction()?;

        // Idempotent op_id check: return the previously committed event as-is.
        if let Some(existing) = tx
            .query_row(
                "SELECT board_id, seq, op_id, author_addr, author_key, kind, body, control, files, created_at
                 FROM board_events WHERE board_id = ?1 AND op_id = ?2",
                params![input.board_id, input.op_id],
                event_from_row,
            )
            .optional()?
        {
            tx.commit()?;
            return Ok(existing);
        }

        let Some((state_str, head_seq)) = tx
            .query_row("SELECT state, head_seq FROM boards WHERE board_id = ?1", [input.board_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })
            .optional()?
        else {
            bail!("board '{}' not found", input.board_id);
        };
        let board_state = BoardState::parse(&state_str).unwrap_or(BoardState::Active);
        if board_state == BoardState::Archived && input.kind != BoardEventKind::Archive {
            bail!("board '{}' is archived; reopen it before posting", input.board_id);
        }

        let creator_addr: Option<String> = tx
            .query_row(
                "SELECT author_addr FROM board_events WHERE board_id = ?1 ORDER BY seq ASC LIMIT 1",
                [input.board_id],
                |r| r.get(0),
            )
            .optional()?;
        let is_creator = input.is_local_owner
            || creator_addr.as_deref().is_some_and(|c| matches_caller(c, input.author_addr, input.caller_aliases));

        let next_seq = head_seq + 1;
        let control: Option<Value> = match input.kind {
            BoardEventKind::Post => None,
            BoardEventKind::BoardMeta => {
                if !is_creator {
                    bail!("only the board creator can update board metadata");
                }
                let Some(meta) = input.meta else {
                    bail!("board_meta event requires meta payload");
                };
                if let Some(title) = meta.title.as_deref() {
                    let title = title.trim();
                    if title.is_empty() {
                        bail!("board title cannot be empty");
                    }
                    tx.execute("UPDATE boards SET title = ?2 WHERE board_id = ?1", params![input.board_id, title])?;
                }
                if let Some(goal) = meta.goal.as_deref() {
                    tx.execute(
                        "UPDATE boards SET goal = ?2 WHERE board_id = ?1",
                        params![input.board_id, goal.trim()],
                    )?;
                }
                Some(serde_json::to_value(meta)?)
            }
            BoardEventKind::Archive => {
                if !is_creator {
                    bail!("only the board creator can archive or reopen a board");
                }
                let archived = input.archived.unwrap_or(true);
                let next_state = if archived { BoardState::Archived } else { BoardState::Active };
                tx.execute(
                    "UPDATE boards SET state = ?2 WHERE board_id = ?1",
                    params![input.board_id, next_state.as_str()],
                )?;
                if archived {
                    let why = super::Why::new("ignored_by_person", "board was archived");
                    let pending_ids: Vec<String> = {
                        let mut st = tx.prepare(
                            "SELECT id FROM messages
                             WHERE board_id = ?1 AND local_delivery = 1 AND read_at IS NULL AND held = 0
                               AND status NOT IN ('expired', 'rejected', 'ignored', 'notice')",
                        )?;
                        st.query_map([input.board_id], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?
                    };
                    for id in pending_ids {
                        super::transition(&tx, &id, "ignored", input.now, &why)?;
                    }
                }
                Some(serde_json::json!({ "archived": archived }))
            }
            BoardEventKind::TaskUpsert => {
                let Some(update) = input.task else {
                    bail!("task_upsert event requires task payload");
                };
                let (task_id, final_title, final_assignee, final_state, final_note) =
                    apply_task_upsert(&tx, input, update, is_creator, next_seq)?;
                Some(serde_json::json!({
                    "task_id": task_id,
                    "title": final_title,
                    "assignee": final_assignee,
                    "state": final_state.as_str(),
                    "note": final_note,
                }))
            }
            BoardEventKind::Decision => {
                let Some(raw) = input.decision else {
                    bail!("decision event requires decision payload");
                };
                let applied_task_id = if let Some(update) = input.task {
                    if update.state != Some(BoardTaskState::Blocked) {
                        bail!("combining 'task' and 'decision' requires task.state to be 'blocked'");
                    }
                    let req_tid = update.task_id.trim();
                    if let Some(dt) = raw.task_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                        && dt != req_tid
                    {
                        bail!("decision.task_id ('{dt}') must match task.task_id ('{req_tid}')");
                    }
                    let (tid, _, _, _, _) = apply_task_upsert(&tx, input, update, is_creator, next_seq)?;
                    Some(tid)
                } else {
                    None
                };
                let normalize_opts = |opts: &[crate::proto::BoardDecisionOption],
                                      prefix: &str|
                 -> Result<Vec<crate::proto::BoardDecisionOption>> {
                    if opts.is_empty() {
                        bail!("{prefix} must include at least one option");
                    }
                    let mut out = Vec::with_capacity(opts.len());
                    for (idx, opt) in opts.iter().enumerate() {
                        let label = opt.label.trim();
                        if label.is_empty() {
                            bail!("{prefix} option {} requires a non-empty label", idx + 1);
                        }
                        let id = {
                            let trimmed = opt.id.trim();
                            if trimmed.is_empty() { format!("opt-{}", idx + 1) } else { trimmed.to_string() }
                        };
                        out.push(crate::proto::BoardDecisionOption {
                            id,
                            label: label.to_string(),
                            description: opt.description.trim().to_string(),
                            recommended: opt.recommended,
                        });
                    }
                    Ok(out)
                };

                let mut items = Vec::new();
                if !raw.items.is_empty() {
                    for (idx, item) in raw.items.iter().enumerate() {
                        let title = item.title.trim();
                        if title.is_empty() {
                            bail!("decision item {} requires a non-empty title", idx + 1);
                        }
                        let id = {
                            let trimmed = item.id.trim();
                            if trimmed.is_empty() { format!("q-{}", idx + 1) } else { trimmed.to_string() }
                        };
                        let options = normalize_opts(&item.options, &format!("decision item {}", idx + 1))?;
                        items.push(crate::proto::BoardDecisionItem {
                            id,
                            title: title.to_string(),
                            context: item.context.trim().to_string(),
                            options,
                        });
                    }
                } else {
                    let question = raw.question.trim();
                    if question.is_empty() {
                        bail!("decision requires non-empty items or question");
                    }
                    let options = normalize_opts(&raw.options, "decision")?;
                    items.push(crate::proto::BoardDecisionItem {
                        id: "q-1".to_string(),
                        title: question.to_string(),
                        context: String::new(),
                        options,
                    });
                }

                let question = {
                    let q = raw.question.trim();
                    if !q.is_empty() {
                        q.to_string()
                    } else if items.len() == 1 {
                        items[0].title.clone()
                    } else {
                        format!("有 {} 项评审问题需要决定", items.len())
                    }
                };
                let normalized = BoardDecision {
                    question,
                    items,
                    options: Vec::new(),
                    ref_seq: raw.ref_seq.filter(|&s| s > 0),
                    task_id: applied_task_id.or_else(|| {
                        raw.task_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
                    }),
                };
                Some(serde_json::to_value(normalized)?)
            }
            BoardEventKind::DecisionReply => {
                if !input.is_local_owner {
                    bail!("only the local board owner can submit a decision reply");
                }
                let Some(reply) = input.decision_reply else {
                    bail!("decision_reply event requires decision_reply payload");
                };
                let normalized_answers: Vec<crate::proto::BoardDecisionAnswer> = reply
                    .answers
                    .iter()
                    .filter_map(|a| {
                        let option_id =
                            a.option_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
                        let option_label =
                            a.option_label.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
                        let custom_input = a.custom_input.trim().to_string();
                        if option_id.is_none() && option_label.is_none() && custom_input.is_empty() {
                            return None;
                        }
                        Some(crate::proto::BoardDecisionAnswer {
                            item_id: a.item_id.trim().to_string(),
                            item_title: a.item_title.trim().to_string(),
                            option_id,
                            option_label,
                            custom_input,
                        })
                    })
                    .collect();
                let has_top_choice = reply.option_id.as_deref().is_some_and(|s| !s.trim().is_empty())
                    || reply.option_label.as_deref().is_some_and(|s| !s.trim().is_empty())
                    || !reply.custom_input.trim().is_empty();
                if normalized_answers.is_empty() && !has_top_choice {
                    bail!("decision reply requires at least one answered item or custom input");
                }
                if let Some(target_seq) = reply.decision_seq {
                    let target_kind: Option<String> = tx
                        .query_row(
                            "SELECT kind FROM board_events WHERE board_id = ?1 AND seq = ?2",
                            params![input.board_id, target_seq],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if target_kind.as_deref() != Some(BoardEventKind::Decision.as_str()) {
                        bail!("decision event #{target_seq} not found on board '{}'", input.board_id);
                    }
                }
                if let Some(task) = input.task
                    && task.state == Some(BoardTaskState::Active)
                    && !task.task_id.trim().is_empty()
                {
                    // The owner's reply releases the worker's stage without changing its assignment or note.
                    tx.execute(
                        "UPDATE board_tasks SET state = 'active', last_seq = ?3, updated_at = ?4
                         WHERE board_id = ?1 AND task_id = ?2 AND state = 'blocked'",
                        params![input.board_id, task.task_id.trim(), next_seq, input.now],
                    )?;
                }
                let normalized = BoardDecisionReply {
                    decision_seq: reply.decision_seq,
                    ref_seq: reply.ref_seq.filter(|&seq| seq > 0),
                    answers: normalized_answers,
                    option_id: reply.option_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
                    option_label: reply
                        .option_label
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    custom_input: reply.custom_input.trim().to_string(),
                };
                Some(serde_json::to_value(normalized)?)
            }
        };

        let control_str = control.as_ref().map(serde_json::to_string).transpose()?;
        let files_str = (!input.files.is_empty()).then(|| serde_json::to_string(input.files)).transpose()?;
        tx.execute(
            "INSERT INTO board_events
                (board_id, seq, op_id, author_addr, author_key, kind, body, control, files, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                input.board_id,
                next_seq,
                input.op_id,
                input.author_addr,
                input.author_key,
                input.kind.as_str(),
                input.body,
                control_str,
                files_str,
                input.now
            ],
        )?;
        tx.execute(
            "UPDATE boards SET head_seq = ?2, updated_at = ?3 WHERE board_id = ?1",
            params![input.board_id, next_seq, input.now],
        )?;
        tx.commit()?;

        Ok(BoardEvent {
            board_id: input.board_id.to_string(),
            seq: next_seq,
            op_id: input.op_id.to_string(),
            author_addr: input.author_addr.to_string(),
            author_key: input.author_key.to_string(),
            kind: input.kind,
            body: input.body.to_string(),
            control,
            files: input.files.to_vec(),
            created_at: input.now,
        })
    }

    /// Reads one board's summary (including task counts).
    pub fn board_summary(&self, board_id: &str) -> Result<Option<BoardSummary>> {
        Ok(self
            .db
            .query_row(&format!("{SUMMARY_SELECT} WHERE b.board_id = ?1"), [board_id], summary_from_row)
            .optional()?)
    }

    /// Lists boards in `team`, newest-updated first. When `include_archived` is false, only active boards are returned.
    pub fn boards(&self, team: &str, include_archived: bool) -> Result<Vec<BoardSummary>> {
        let sql = if include_archived {
            format!("{SUMMARY_SELECT} WHERE b.team = ?1 ORDER BY b.updated_at DESC, b.board_id ASC")
        } else {
            format!(
                "{SUMMARY_SELECT} WHERE b.team = ?1 AND b.state = 'active' ORDER BY b.updated_at DESC, b.board_id ASC"
            )
        };
        let mut st = self.db.prepare(&sql)?;
        let rows = st.query_map([team], summary_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Reads sequential `#seq` events for a board after `since_seq` (default 0), oldest first.
    pub fn board_events(&self, board_id: &str, since_seq: Option<i64>, limit: Option<u32>) -> Result<Vec<BoardEvent>> {
        let after = since_seq.unwrap_or(0);
        let lim = limit.map_or(-1_i64, i64::from);
        let mut st = self.db.prepare_cached(
            "SELECT board_id, seq, op_id, author_addr, author_key, kind, body, control, files, created_at
             FROM board_events
             WHERE board_id = ?1 AND seq > ?2
             ORDER BY seq ASC
             LIMIT ?3",
        )?;
        let rows = st.query_map(params![board_id, after, lim], event_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Reads all projected tasks on a board in creation order (`rowid ASC, task_id ASC`).
    pub fn board_tasks(&self, board_id: &str) -> Result<Vec<BoardTask>> {
        let mut st = self.db.prepare_cached(
            "SELECT board_id, task_id, title, assignee, state, note, last_seq, updated_at
             FROM board_tasks
             WHERE board_id = ?1
             ORDER BY rowid ASC, task_id ASC",
        )?;
        let rows = st.query_map([board_id], task_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The `author_addr` of the board's first event (`#1`).
    #[cfg(test)]
    pub fn board_creator(&self, board_id: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT author_addr FROM board_events WHERE board_id = ?1 ORDER BY seq ASC LIMIT 1",
                [board_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// All locally recorded messages linked to `board_id`, oldest first.
    pub fn board_messages(&self, board_id: &str) -> Result<Vec<MessageRecord>> {
        let mut st =
            self.db.prepare_cached("SELECT id FROM messages WHERE board_id = ?1 ORDER BY sent_at ASC, rowid ASC")?;
        let ids = st.query_map([board_id], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        ids.iter().map(|id| self.record_by_id(id)?.ok_or_else(|| anyhow::anyhow!("missing message {id}"))).collect()
    }

    /// Whether any board event in `team` references `hash` in its `files` column (used by blob serving auth).
    pub fn board_names_blob(&self, team: &str, hash: &str) -> Result<bool> {
        let mut st = self.db.prepare_cached(
            "SELECT e.files FROM board_events e
             JOIN boards b ON b.board_id = e.board_id
             WHERE b.team = ?1 AND e.files IS NOT NULL",
        )?;
        Ok(find_attachment(st.query([team])?, hash)?.is_some())
    }

    pub fn board_attachment(&self, team: &str, board_id: &str, hash: &str) -> Result<Option<Attachment>> {
        let mut st = self.db.prepare_cached(
            "SELECT e.files FROM board_events e JOIN boards b ON b.board_id = e.board_id
             WHERE b.team = ?1 AND e.board_id = ?2 AND e.files IS NOT NULL",
        )?;
        find_attachment(st.query([team, board_id])?, hash)
    }
}

fn find_attachment(mut rows: rusqlite::Rows<'_>, hash: &str) -> Result<Option<Attachment>> {
    while let Some(row) = rows.next()? {
        if let Ok(files) = serde_json::from_str::<Vec<Attachment>>(&row.get::<_, String>(0)?)
            && let Some(file) = files.into_iter().find(|f| f.hash.as_deref() == Some(hash))
        {
            return Ok(Some(file));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        files,
        proto::{Direction, Message},
        store::RecordContext,
    };
    use std::path::{Path, PathBuf};

    fn temp_inbox() -> PathBuf {
        std::env::temp_dir().join(format!("reason-boards-test-{}", ulid::Ulid::generate()))
    }

    fn open_store() -> (Store, PathBuf) {
        let inbox = temp_inbox();
        let store = Store::open(Path::new(":memory:"), inbox.clone()).unwrap();
        (store, inbox)
    }

    fn post_input<'a>(
        board_id: &'a str,
        op_id: &'a str,
        author_addr: &'a str,
        body: &'a str,
        now: i64,
    ) -> BoardEventInput<'a> {
        BoardEventInput {
            board_id,
            op_id,
            author_addr,
            author_key: "key-a",
            caller_aliases: &[],
            is_local_owner: false,
            kind: BoardEventKind::Post,
            body,
            task: None,
            meta: None,
            decision: None,
            decision_reply: None,
            archived: None,
            files: &[],
            now,
        }
    }

    fn task_input<'a>(
        board_id: &'a str,
        op_id: &'a str,
        author_addr: &'a str,
        task: &'a BoardTaskUpdate,
        now: i64,
    ) -> BoardEventInput<'a> {
        BoardEventInput {
            board_id,
            op_id,
            author_addr,
            author_key: "key-a",
            caller_aliases: &[],
            is_local_owner: false,
            kind: BoardEventKind::TaskUpsert,
            body: "",
            task: Some(task),
            meta: None,
            decision: None,
            decision_reply: None,
            archived: None,
            files: &[],
            now,
        }
    }

    #[test]
    fn create_post_read_and_archive_round_trip() {
        let (store, inbox) = open_store();
        let initial_tasks = vec![BoardTaskUpdate {
            task_id: "t1".into(),
            title: Some("Build storage".into()),
            assignee: Some("bob/api".into()),
            state: Some(BoardTaskState::Queued),
            note: Some("start here".into()),
        }];
        let (summary, created) = store
            .create_board(&NewBoard {
                files: &[],
                board_id: "b1",
                team: "alpha",
                orderer_key: "key-ord",
                title: "Phase 2",
                goal: "Ship local boards",
                author_addr: "alex/lead",
                author_key: "key-alex",
                op_id: "op-create",
                tasks: &initial_tasks,
                now: 100,
            })
            .unwrap();
        assert_eq!(summary.board_id, "b1");
        assert_eq!(summary.head_seq, 2);
        assert_eq!(summary.total_tasks, 1);
        assert_eq!(summary.done_tasks, 0);
        assert_eq!(created.len(), 2);
        assert_eq!(store.board_creator("b1").unwrap().as_deref(), Some("alex/lead"));

        // Any session can post regular messages.
        let ev = store.append_board_event(&post_input("b1", "op-p1", "carol/web", "hello #1", 200)).unwrap();
        assert_eq!(ev.seq, 3);
        assert_eq!(ev.kind, BoardEventKind::Post);

        // Incremental read via since_seq and limit.
        let all = store.board_events("b1", None, None).unwrap();
        assert_eq!(all.len(), 3);
        let since2 = store.board_events("b1", Some(2), None).unwrap();
        assert_eq!(since2.len(), 1);
        assert_eq!(since2[0].seq, 3);
        let limited = store.board_events("b1", None, Some(2)).unwrap();
        assert_eq!(limited.len(), 2);
        assert_eq!(limited[1].seq, 2);

        // Archive and reopen.
        store
            .append_board_event(&BoardEventInput {
                board_id: "b1",
                op_id: "op-arch",
                author_addr: "alex/lead",
                author_key: "key-alex",
                caller_aliases: &[],
                is_local_owner: false,
                kind: BoardEventKind::Archive,
                body: "",
                task: None,
                meta: None,
                decision: None,
                decision_reply: None,
                archived: Some(true),
                files: &[],
                now: 300,
            })
            .unwrap();
        assert!(store.boards("alpha", false).unwrap().is_empty());
        assert_eq!(store.boards("alpha", true).unwrap().len(), 1);
        // Posting to an archived board is rejected.
        assert!(store.append_board_event(&post_input("b1", "op-fail", "bob/api", "nope", 310)).is_err());

        // Reopen via local owner.
        store
            .append_board_event(&BoardEventInput {
                board_id: "b1",
                op_id: "op-reopen",
                author_addr: "alex/terminal",
                author_key: "key-alex",
                caller_aliases: &[],
                is_local_owner: true,
                kind: BoardEventKind::Archive,
                body: "",
                task: None,
                meta: None,
                decision: None,
                decision_reply: None,
                archived: Some(false),
                files: &[],
                now: 400,
            })
            .unwrap();
        assert_eq!(store.boards("alpha", false).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(inbox);
    }

    #[test]
    fn duplicate_op_id_is_idempotent() {
        let (store, inbox) = open_store();
        store
            .create_board(&NewBoard {
                files: &[],
                board_id: "b-idem",
                team: "alpha",
                orderer_key: "key-ord",
                title: "Idem",
                goal: "",
                author_addr: "alex/lead",
                author_key: "key-alex",
                op_id: "op-0",
                tasks: &[],
                now: 100,
            })
            .unwrap();
        let first = store.append_board_event(&post_input("b-idem", "op-dup", "bob/api", "first", 200)).unwrap();
        let second = store.append_board_event(&post_input("b-idem", "op-dup", "bob/api", "changed?", 300)).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.seq, 2);
        assert_eq!(store.board_summary("b-idem").unwrap().unwrap().head_seq, 2);
        assert_eq!(store.board_events("b-idem", None, None).unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(inbox);
    }

    #[test]
    fn task_ownership_rules_are_strictly_enforced() {
        let (store, inbox) = open_store();
        store
            .create_board(&NewBoard {
                files: &[],
                board_id: "b-own",
                team: "alpha",
                orderer_key: "key-ord",
                title: "Ownership",
                goal: "",
                author_addr: "alex/lead",
                author_key: "key-alex",
                op_id: "op-0",
                tasks: &[],
                now: 100,
            })
            .unwrap();

        // Non-creator cannot create a task.
        let new_task = BoardTaskUpdate {
            task_id: "t1".into(),
            title: Some("API".into()),
            assignee: Some("bob/api".into()),
            state: Some(BoardTaskState::Queued),
            note: None,
        };
        assert!(store.append_board_event(&task_input("b-own", "op-1", "bob/api", &new_task, 110)).is_err());

        // Creator can create a task assigned to bob/api.
        store.append_board_event(&task_input("b-own", "op-2", "alex/lead", &new_task, 120)).unwrap();

        // Unrelated session cannot update t1.
        let to_active = BoardTaskUpdate {
            task_id: "t1".into(),
            title: None,
            assignee: None,
            state: Some(BoardTaskState::Active),
            note: Some("taking it".into()),
        };
        assert!(store.append_board_event(&task_input("b-own", "op-3", "carol/web", &to_active, 130)).is_err());

        // Creator (who is not assignee) cannot update execution state while task is not in review and not reassigning.
        assert!(store.append_board_event(&task_input("b-own", "op-4", "alex/lead", &to_active, 140)).is_err());

        // Assignee can update state & note.
        store.append_board_event(&task_input("b-own", "op-5", "bob/api", &to_active, 150)).unwrap();

        // Stand-in / alias matching assignee can move task to review.
        let to_review = BoardTaskUpdate {
            task_id: "t1".into(),
            title: None,
            assignee: None,
            state: Some(BoardTaskState::Review),
            note: Some("PR ready".into()),
        };
        let aliases = vec!["bob/api".to_string()];
        store
            .append_board_event(&BoardEventInput {
                caller_aliases: &aliases,
                ..task_input("b-own", "op-6", "bob/api-standin", &to_review, 160)
            })
            .unwrap();

        // Creator can move a review task back to active, then to done after re-review.
        let back_to_active = BoardTaskUpdate {
            task_id: "t1".into(),
            title: None,
            assignee: None,
            state: Some(BoardTaskState::Active),
            note: Some("please fix edge case".into()),
        };
        store.append_board_event(&task_input("b-own", "op-7", "alex/lead", &back_to_active, 170)).unwrap();
        store.append_board_event(&task_input("b-own", "op-8", "bob/api", &to_review, 180)).unwrap();

        let to_done = BoardTaskUpdate {
            task_id: "t1".into(),
            title: None,
            assignee: None,
            state: Some(BoardTaskState::Done),
            note: Some("approved".into()),
        };
        // Local owner also has creator rights.
        store
            .append_board_event(&BoardEventInput {
                is_local_owner: true,
                ..task_input("b-own", "op-9", "alex/terminal", &to_done, 190)
            })
            .unwrap();
        assert_eq!(store.board_summary("b-own").unwrap().unwrap().done_tasks, 1);

        // Creator can reassign t1 to carol/web.
        let reassign = BoardTaskUpdate {
            task_id: "t1".into(),
            title: None,
            assignee: Some("carol/web".into()),
            state: Some(BoardTaskState::Queued),
            note: Some("reassigned".into()),
        };
        store.append_board_event(&task_input("b-own", "op-10", "alex/lead", &reassign, 200)).unwrap();
        // Former assignee bob/api can no longer update t1.
        assert!(store.append_board_event(&task_input("b-own", "op-11", "bob/api", &to_active, 210)).is_err());

        // Unassigned task can be claimed by any caller setting assignee to themselves.
        let unassigned = BoardTaskUpdate {
            task_id: "t2".into(),
            title: Some("Docs".into()),
            assignee: Some(String::new()),
            state: Some(BoardTaskState::Queued),
            note: None,
        };
        store.append_board_event(&task_input("b-own", "op-12", "alex/lead", &unassigned, 220)).unwrap();

        // Non-creator cannot assign unassigned task to someone else.
        let assign_other = BoardTaskUpdate {
            task_id: "t2".into(),
            title: None,
            assignee: Some("bob/api".into()),
            state: Some(BoardTaskState::Active),
            note: None,
        };
        assert!(store.append_board_event(&task_input("b-own", "op-13", "carol/web", &assign_other, 230)).is_err());

        // Carol claims t2 for herself.
        let claim_self = BoardTaskUpdate {
            task_id: "t2".into(),
            title: None,
            assignee: Some("carol/web".into()),
            state: Some(BoardTaskState::Active),
            note: Some("claimed".into()),
        };
        store.append_board_event(&task_input("b-own", "op-14", "carol/web", &claim_self, 240)).unwrap();
        let tasks = store.board_tasks("b-own").unwrap();
        let t2 = tasks.iter().find(|t| t.task_id == "t2").unwrap();
        assert_eq!(t2.assignee, "carol/web");
        assert_eq!(t2.state, BoardTaskState::Active);

        // Regular post is still allowed by any session.
        store.append_board_event(&post_input("b-own", "op-15", "dave/ops", "FYI", 250)).unwrap();
        let _ = std::fs::remove_dir_all(inbox);
    }

    #[test]
    fn reply_to_inherits_parent_board_id_when_omitted() {
        let (store, inbox) = open_store();
        let mut parent = Message {
            id: "m1".into(),
            board_id: Some("b-thread".into()),
            sent_at: 100,
            ..Message::plain("alex/lead", "bob/api", "please take t1")
        };
        let out_ctx = RecordContext {
            direction: Direction::Outgoing,
            team: Some("alpha".into()),
            sender_machine: Some("m-alex".into()),
            sender_key: Some("k-alex".into()),
            recipient_machine: Some("m-bob".into()),
            requested_recipient: "bob/api".into(),
            sender_project: None,
            recipient_project: None,
        };
        store.record(&mut parent, false, false, &out_ctx).unwrap();
        assert_eq!(store.record_by_id("m1").unwrap().unwrap().board_id.as_deref(), Some("b-thread"));

        // Incoming reply from bob/api to alex/lead with board_id: None inherits "b-thread".
        let mut reply = Message {
            id: "m2".into(),
            reply_to: Some("m1".into()),
            sent_at: 200,
            ..Message::plain("bob/api", "alex/lead", "on it")
        };
        let in_ctx = RecordContext {
            direction: Direction::Incoming,
            team: Some("alpha".into()),
            sender_machine: Some("m-bob".into()),
            sender_key: Some("k-bob".into()),
            recipient_machine: Some("m-alex".into()),
            requested_recipient: "alex/lead".into(),
            sender_project: None,
            recipient_project: None,
        };
        store.record(&mut reply, false, true, &in_ctx).unwrap();
        assert_eq!(reply.board_id.as_deref(), Some("b-thread"));
        let rec2 = store.record_by_id("m2").unwrap().unwrap();
        assert_eq!(rec2.board_id.as_deref(), Some("b-thread"));
        assert_eq!(rec2.message.board_id.as_deref(), Some("b-thread"));

        // Unrelated stranger cannot inherit board_id by guessing reply_to.
        let mut forged = Message {
            id: "m3".into(),
            reply_to: Some("m1".into()),
            sent_at: 300,
            ..Message::plain("eve/rogue", "alex/lead", "spoof")
        };
        store.record(&mut forged, false, true, &in_ctx).unwrap();
        assert_eq!(store.record_by_id("m3").unwrap().unwrap().board_id, None);

        // board_messages returns only messages linked to b-thread in chronological order.
        let msgs = store.board_messages("b-thread").unwrap();
        assert_eq!(msgs.iter().map(|m| m.message.id.as_str()).collect::<Vec<_>>(), vec!["m1", "m2"]);
        let _ = std::fs::remove_dir_all(inbox);
    }

    #[test]
    fn blob_cleanup_preserves_board_referenced_hashes() {
        let (store, inbox) = open_store();
        let blobs = store.blobs();
        std::fs::create_dir_all(&blobs).unwrap();
        let board_hash = "d".repeat(64);
        let stray_hash = "e".repeat(64);
        std::fs::write(blobs.join(&board_hash), "board-attachment").unwrap();
        std::fs::write(blobs.join(&stray_hash), "stray-attachment").unwrap();

        store
            .create_board(&NewBoard {
                files: &[],
                board_id: "b-blob",
                team: "alpha",
                orderer_key: "key-ord",
                title: "Blobs",
                goal: "",
                author_addr: "alex/lead",
                author_key: "key-alex",
                op_id: "op-0",
                tasks: &[],
                now: 100,
            })
            .unwrap();
        let att =
            Attachment { name: "spec.md".into(), size: Some(16), hash: Some(board_hash.clone()), ..Default::default() };
        store
            .append_board_event(&BoardEventInput {
                files: &[att],
                ..post_input("b-blob", "op-1", "alex/lead", "attached spec", 200)
            })
            .unwrap();

        assert!(store.board_names_blob("alpha", &board_hash).unwrap());
        assert_eq!(store.board_attachment("alpha", "b-blob", &board_hash).unwrap().unwrap().name, "spec.md");
        assert!(store.board_attachment("other-team", "b-blob", &board_hash).unwrap().is_none());
        assert!(store.board_attachment("alpha", "another-board", &board_hash).unwrap().is_none());
        assert!(store.board_attachment("alpha", "b-blob", &stray_hash).unwrap().is_none());
        assert!(!store.board_names_blob("other-team", &board_hash).unwrap());
        assert!(!store.board_names_blob("alpha", &stray_hash).unwrap());

        // Even far past KEEP_UNREAD_MS, the board-referenced blob stays while the stray blob is pruned.
        let future = crate::util::now_ms() + files::KEEP_UNREAD_MS + 60_000;
        store.sweep_files(future).unwrap();
        assert!(blobs.join(&board_hash).exists(), "board-referenced blob must never be pruned");
        assert!(!blobs.join(&stray_hash).exists(), "unreferenced blob should be pruned");
        let _ = std::fs::remove_dir_all(inbox);
    }

    #[test]
    fn archiving_board_ignores_unconsumed_board_messages_so_they_never_spill_to_inbox() {
        let (store, inbox) = open_store();
        store
            .create_board(&NewBoard {
                files: &[],
                board_id: "b-arch",
                team: "alpha",
                orderer_key: "key-ord",
                title: "Archive cleanup",
                goal: "",
                author_addr: "alex/lead",
                author_key: "key-alex",
                op_id: "op-0",
                tasks: &[],
                now: 100,
            })
            .unwrap();

        let session = crate::store::Remembered {
            name: "worker-agy".into(),
            key: "agy:s-arch".into(),
            agent: "agy".into(),
            cwd: "/work/api".into(),
            repo: None,
            branch: None,
            doing: None,
            tier: crate::proto::Tier::Pull,
            last_seen: 100,
            dirs: Vec::new(),
        };
        store.upsert_session(&session).unwrap();

        let ctx = RecordContext {
            direction: Direction::Outgoing,
            team: Some("alpha".into()),
            sender_machine: Some("mbp".into()),
            sender_key: None,
            recipient_machine: Some("mbp".into()),
            requested_recipient: "alex/worker-agy".into(),
            sender_project: Some("api".into()),
            recipient_project: Some("api".into()),
        };

        for id in ["01UNREAD", "01INBOX", "01READ"] {
            let mut m = Message {
                id: id.into(),
                board_id: Some("b-arch".into()),
                ..Message::plain("alex/terminal", "alex/worker-agy", "stage work")
            };
            store.record(&mut m, false, true, &ctx).unwrap();
        }
        store.status("01INBOX", "inbox", 150, &crate::store::Why::new("no_session", "waiting")).unwrap();
        store.mark_read_with(&["01READ".into()], 160, &crate::store::Why::new("handed_socket", "taken")).unwrap();

        store
            .append_board_event(&BoardEventInput {
                board_id: "b-arch",
                op_id: "op-archive",
                author_addr: "alex/terminal",
                author_key: "key-alex",
                caller_aliases: &[],
                is_local_owner: true,
                kind: BoardEventKind::Archive,
                body: "",
                task: None,
                meta: None,
                decision: None,
                decision_reply: None,
                archived: Some(true),
                files: &[],
                now: 200,
            })
            .unwrap();

        assert_eq!(store.record_by_id("01UNREAD").unwrap().unwrap().status, "ignored");
        assert_eq!(store.record_by_id("01INBOX").unwrap().unwrap().status, "ignored");
        assert_eq!(store.record_by_id("01READ").unwrap().unwrap().status, "handed_to_session");

        // Subsequent session archival or 24h expiry must not resurrect archived board mail into inbox.
        let archived = store
            .unread_to_inbox(
                "alex/worker-agy",
                Some("alpha"),
                Some("api"),
                &crate::store::Why::new("agy_archived", "archived"),
            )
            .unwrap();
        assert!(archived.is_empty());
        let forgotten =
            store.forget_sessions(1_000, &HashSet::new(), "alex", Some("alpha"), |_, _| Some("api".into())).unwrap();
        assert!(forgotten.is_empty());
        assert_eq!(store.record_by_id("01UNREAD").unwrap().unwrap().status, "ignored");
        let _ = std::fs::remove_dir_all(inbox);
    }

    #[test]
    fn decision_with_blocked_task_updates_task_atomically_and_enforces_ownership() {
        let (store, inbox) = open_store();
        let initial_tasks = vec![BoardTaskUpdate {
            task_id: "stage-2".into(),
            title: Some("Review".into()),
            assignee: Some("bob/reviewer".into()),
            state: Some(BoardTaskState::Active),
            note: None,
        }];
        store
            .create_board(&NewBoard {
                files: &[],
                board_id: "b-rev-dec",
                team: "alpha",
                orderer_key: "key-ord",
                title: "Review convergence",
                goal: "",
                author_addr: "alex/lead",
                author_key: "key-alex",
                op_id: "op-init",
                tasks: &initial_tasks,
                now: 100,
            })
            .unwrap();

        let sample_decision = BoardDecision {
            question: String::new(),
            items: vec![crate::proto::BoardDecisionItem {
                id: "q-1".into(),
                title: "Route ambiguity".into(),
                context: "Two valid paths exist in board.rs".into(),
                options: vec![
                    crate::proto::BoardDecisionOption {
                        id: "opt-1".into(),
                        label: "Path A".into(),
                        description: "Reuse existing helper".into(),
                        recommended: true,
                    },
                    crate::proto::BoardDecisionOption {
                        id: "opt-2".into(),
                        label: "Path B".into(),
                        description: "Direct dispatch".into(),
                        recommended: false,
                    },
                ],
            }],
            options: Vec::new(),
            ref_seq: None,
            task_id: None,
        };

        // Non-blocked state combined with decision is rejected.
        let done_task = BoardTaskUpdate {
            task_id: "stage-2".into(),
            title: None,
            assignee: None,
            state: Some(BoardTaskState::Done),
            note: None,
        };
        assert!(
            store
                .append_board_event(&BoardEventInput {
                    board_id: "b-rev-dec",
                    op_id: "op-bad-state",
                    author_addr: "bob/reviewer",
                    author_key: "key-bob",
                    caller_aliases: &[],
                    is_local_owner: false,
                    kind: BoardEventKind::Decision,
                    body: "cannot mark done while asking owner",
                    task: Some(&done_task),
                    meta: None,
                    decision: Some(&sample_decision),
                    decision_reply: None,
                    archived: None,
                    files: &[],
                    now: 110,
                })
                .is_err()
        );

        // Unrelated session cannot block another session's assigned task via a combined decision post.
        let blocked_task = BoardTaskUpdate {
            task_id: "stage-2".into(),
            title: None,
            assignee: None,
            state: Some(BoardTaskState::Blocked),
            note: Some("awaiting owner choice".into()),
        };
        assert!(
            store
                .append_board_event(&BoardEventInput {
                    board_id: "b-rev-dec",
                    op_id: "op-wrong-caller",
                    author_addr: "carol/other",
                    author_key: "key-carol",
                    caller_aliases: &[],
                    is_local_owner: false,
                    kind: BoardEventKind::Decision,
                    body: "spoof block",
                    task: Some(&blocked_task),
                    meta: None,
                    decision: Some(&sample_decision),
                    decision_reply: None,
                    archived: None,
                    files: &[],
                    now: 120,
                })
                .is_err()
        );
        assert_eq!(store.board_tasks("b-rev-dec").unwrap()[0].state, BoardTaskState::Active);

        // Assigned reviewer atomically marks task Blocked and posts the Decision in one #seq floor.
        let ev = store
            .append_board_event(&BoardEventInput {
                board_id: "b-rev-dec",
                op_id: "op-atomic-dec",
                author_addr: "bob/reviewer",
                author_key: "key-bob",
                caller_aliases: &[],
                is_local_owner: false,
                kind: BoardEventKind::Decision,
                body: " Core summary\n---\nDetailed source references",
                task: Some(&blocked_task),
                meta: None,
                decision: Some(&sample_decision),
                decision_reply: None,
                archived: None,
                files: &[],
                now: 130,
            })
            .unwrap();
        assert_eq!(ev.kind, BoardEventKind::Decision);
        let stored_dec: BoardDecision = serde_json::from_value(ev.control.unwrap()).unwrap();
        assert_eq!(stored_dec.task_id.as_deref(), Some("stage-2"));

        let tasks = store.board_tasks("b-rev-dec").unwrap();
        assert_eq!(tasks[0].state, BoardTaskState::Blocked);
        assert_eq!(tasks[0].note, "awaiting owner choice");
        assert_eq!(tasks[0].last_seq, ev.seq);

        let resume_task = BoardTaskUpdate { state: Some(BoardTaskState::Active), ..done_task.clone() };
        let answer = serde_json::from_value(serde_json::json!({"decision_seq": ev.seq, "option_id": "opt-1"})).unwrap();
        let mut reply = BoardEventInput {
            kind: BoardEventKind::DecisionReply,
            decision_reply: Some(&answer),
            task: Some(&resume_task),
            ..post_input("b-rev-dec", "reply", "alex/terminal", "", 150)
        };
        assert!(store.append_board_event(&reply).is_err());
        assert_eq!(store.board_tasks("b-rev-dec").unwrap(), tasks);

        // The worker can finish while a decision is pending. The owner's reply still posts.
        store.append_board_event(&task_input("b-rev-dec", "done", "bob/reviewer", &done_task, 140)).unwrap();
        let finished = store.board_tasks("b-rev-dec").unwrap();
        reply.is_local_owner = true;
        assert_eq!(store.append_board_event(&reply).unwrap().kind, BoardEventKind::DecisionReply);
        assert_eq!(store.board_tasks("b-rev-dec").unwrap(), finished);
        let _ = std::fs::remove_dir_all(inbox);
    }
}
