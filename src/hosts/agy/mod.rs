//! Live Antigravity (`agy` CLI and desktop app) conversations, including ones opened before setup: only DB/lock
//! files an Antigravity process holds open read-write, never closed history files. Metadata (`title`, `workspace_uris`,
//! `archived`, subagent links) is read strictly read-only from `conversation_summaries.db`.

pub(crate) mod host;
pub(crate) use host::AgyHost;

use crate::hosts::codex::{Session, uuid};
use anyhow::Result;
use rusqlite::{Connection, OpenFlags};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const EVERY: Duration = Duration::from_secs(5);
const DB_NAME: &str = "conversation_summaries.db";

#[cfg(test)]
thread_local! {
    static TEST_DIRS: std::cell::RefCell<Option<Vec<PathBuf>>> = const { std::cell::RefCell::new(None) };
}

/// Runs `f` with `data_dirs()` returning `dirs` on the current thread so unit tests never inspect `~/.gemini`.
#[cfg(test)]
pub(crate) fn with_data_dirs<T>(dirs: &[PathBuf], f: impl FnOnce() -> T) -> T {
    let _guard = set_test_data_dirs(dirs);
    f()
}

/// Holds `data_dirs()` override on the current thread until dropped (useful in single-threaded `#[tokio::test]`).
#[cfg(test)]
pub(crate) fn set_test_data_dirs(dirs: &[PathBuf]) -> DataDirsGuard {
    TEST_DIRS.with(|slot| DataDirsGuard(slot.replace(Some(dirs.to_vec()))))
}

#[cfg(test)]
pub(crate) struct DataDirsGuard(Option<Vec<PathBuf>>);

#[cfg(test)]
impl Drop for DataDirsGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        TEST_DIRS.with(|slot| {
            *slot.borrow_mut() = prev;
        });
    }
}

/// Antigravity state roots, Desktop App first then CLI (`~/.gemini/antigravity`, `~/.gemini/antigravity-cli`).
/// In unit tests, returns only the thread-local override (or empty) unless explicitly configured.
pub fn data_dirs() -> Vec<PathBuf> {
    #[cfg(test)]
    return TEST_DIRS.with(|slot| slot.borrow().clone()).unwrap_or_default();
    #[cfg(not(test))]
    crate::paths::agy_data_dirs().to_vec()
}

/// Opens `<dir>/conversation_summaries.db` strictly read-only. Never creates DB or sidecar files.
fn open_db(dir: &Path) -> Option<Connection> {
    let db = dir.join(DB_NAME);
    if !db.is_file() {
        return None;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(&db, flags).ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(200));
    Some(conn)
}

#[derive(Debug, Default)]
struct Summary {
    title: String,
    workspace_uris: String,
    parent_id: String,
    nesting_depth: i64,
    killed: bool,
    is_child: bool,
    archived: bool,
}

fn read_summary(dir: &Path, id: &str) -> Option<Summary> {
    let conn = open_db(dir)?;
    let (title, workspace_uris, parent_id, nesting_depth, killed): (String, String, String, i64, i64) = conn
        .query_row(
            "SELECT COALESCE(title, ''), COALESCE(workspace_uris, ''), COALESCE(parent_conversation_id, ''),
                    COALESCE(nesting_depth, 0), COALESCE(killed, 0)
             FROM conversation_summaries
             WHERE conversation_id = ?1
             LIMIT 1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .ok()?;
    let is_child: bool = conn
        .query_row("SELECT EXISTS(SELECT 1 FROM conversation_parents WHERE conversation_id = ?1)", [id], |r| r.get(0))
        .unwrap_or(false);
    let archived: bool = conn
        .query_row(
            "SELECT COALESCE(MAX(archived), 0) != 0 FROM conversations_fts WHERE conversation_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap_or(false);
    Some(Summary { title, workspace_uris, parent_id, nesting_depth, killed: killed != 0, is_child, archived })
}

fn is_subagent(s: &Summary) -> bool {
    !s.parent_id.trim().is_empty() || s.nesting_depth > 0 || s.is_child
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HistorySummary {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub parent: Option<String>,
}

fn parse_workspaces(raw: &str) -> Vec<String> {
    parse_workspace_uris(raw, true)
}

fn parse_workspace_uris(raw: &str, existing_only: bool) -> Vec<String> {
    let items: Vec<String> = if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) {
        v.as_array().into_iter().flatten().filter_map(|u| u.as_str().map(str::to_string)).collect()
    } else {
        Vec::new()
    };
    let mut dirs = Vec::new();
    for item in items {
        let path = crate::projects::file_path(&item).unwrap_or(item);
        if Path::new(&path).is_absolute() && (!existing_only || Path::new(&path).is_dir()) && !dirs.contains(&path) {
            dirs.push(path);
        }
    }
    dirs
}

fn has_state_files(dir: &Path, id: &str) -> bool {
    dir.join("brain").join(id).is_dir()
        || dir.join("conversations").join(format!("{id}.db")).is_file()
        || dir.join("presence").join(format!("{id}.lock")).is_file()
}

/// Whether `id`'s local state files live in a non-desktop AGY root (such as `antigravity-cli`) rather than the desktop
/// app root (`dirs[0]`). Antigravity Desktop mirrors CLI conversation summaries into its own `conversation_summaries.db`,
/// so DB presence alone cannot distinguish desktop-owned sessions from CLI sessions.
fn owned_by_non_desktop(dirs: &[PathBuf], id: &str) -> bool {
    let Some(desktop_dir) = dirs.first() else { return false };
    !has_state_files(desktop_dir, id) && dirs.iter().skip(1).any(|d| has_state_files(d, id))
}

/// Orders `dirs` so roots that hold local state files for `id` are queried before mirrored summary DBs.
fn preferred_dirs<'a>(dirs: &'a [PathBuf], id: &str) -> Vec<&'a PathBuf> {
    let mut owned = Vec::with_capacity(dirs.len());
    let mut rest = Vec::with_capacity(dirs.len());
    for d in dirs {
        if has_state_files(d, id) {
            owned.push(d);
        } else {
            rest.push(d);
        }
    }
    owned.extend(rest);
    owned
}

/// First workspace folder recorded for conversation `id` (existing or since-removed worktree).
pub(crate) fn folder_in(dirs: &[PathBuf], id: &str) -> Option<String> {
    if !uuid(id) {
        return None;
    }
    preferred_dirs(dirs, id).into_iter().find_map(|d| {
        let s = read_summary(d, id)?;
        parse_workspace_uris(&s.workspace_uris, false).into_iter().next()
    })
}

/// All non-killed conversations in `dir`'s `conversation_summaries.db` for history indexing.
pub(crate) fn history_summaries(dir: &Path) -> Result<Vec<HistorySummary>, String> {
    let db = dir.join(DB_NAME);
    if !db.is_file() {
        return Ok(Vec::new());
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(&db, flags).map_err(|e| e.to_string())?;
    let _ = conn.busy_timeout(Duration::from_millis(200));
    let mut parents: HashMap<String, String> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT conversation_id, parent_id FROM conversation_parents")
        && let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
    {
        for (c, p) in rows.flatten() {
            if !p.trim().is_empty() {
                parents.insert(c, p);
            }
        }
    }
    let mut stmt = conn
        .prepare(
            "SELECT conversation_id, COALESCE(title, ''), COALESCE(workspace_uris, ''),
                    COALESCE(parent_conversation_id, '')
             FROM conversation_summaries
             WHERE COALESCE(killed, 0) = 0",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        let (id, title, uris, direct_parent) = row.map_err(|e| e.to_string())?;
        if !uuid(&id) {
            continue;
        }
        let Some(cwd) = parse_workspace_uris(&uris, false).into_iter().next() else { continue };
        let parent = Some(direct_parent).filter(|p| !p.trim().is_empty()).or_else(|| parents.get(&id).cloned());
        out.push(HistorySummary { id, title, cwd, parent });
    }
    Ok(out)
}

/// Conversation title from `conversation_summaries.db`.
pub fn title(id: &str) -> Option<String> {
    title_in(&data_dirs(), id)
}

pub(crate) fn title_in(dirs: &[PathBuf], id: &str) -> Option<String> {
    if !uuid(id) {
        return None;
    }
    preferred_dirs(dirs, id).into_iter().find_map(|d| {
        let s = read_summary(d, id)?;
        let t = s.title.split_whitespace().collect::<Vec<_>>().join(" ");
        (!t.is_empty()).then_some(t)
    })
}

/// Whether Antigravity records conversation `id` as a child subagent (shared by Scanner and hooks).
pub(crate) fn is_subagent_id(id: &str) -> bool {
    is_subagent_in(&data_dirs(), id)
}

pub(crate) fn is_subagent_in(dirs: &[PathBuf], id: &str) -> bool {
    uuid(id) && dirs.iter().any(|d| read_summary(d, id).is_some_and(|s| is_subagent(&s)))
}

/// Whether Antigravity has archived conversation `id` (`conversations_fts.archived`).
pub fn archived(id: &str) -> bool {
    archived_in(&data_dirs(), id)
}

pub(crate) fn archived_in(dirs: &[PathBuf], id: &str) -> bool {
    uuid(id) && dirs.iter().any(|d| read_summary(d, id).is_some_and(|s| s.archived))
}

/// Whether Antigravity marks conversation `id` as killed (`conversation_summaries.killed`).
pub(crate) fn killed_in(dirs: &[PathBuf], id: &str) -> bool {
    uuid(id) && preferred_dirs(dirs, id).into_iter().find_map(|d| read_summary(d, id)).is_some_and(|s| s.killed)
}

/// Whether `id` is owned by `agy-cli` (local state files live in a non-desktop AGY root such as `antigravity-cli`
/// rather than the desktop app root), so it can be resumed via `agy --conversation <id>` when offline.
pub(crate) fn owned_by_cli(id: &str) -> bool {
    owned_by_cli_in(&data_dirs(), id)
}

pub(crate) fn owned_by_cli_in(dirs: &[PathBuf], id: &str) -> bool {
    uuid(id) && owned_by_non_desktop(dirs, id)
}

/// Whether `id`'s local state files live in the Antigravity desktop app root (`dirs[0]`, `~/.gemini/antigravity`),
/// meaning `agy` CLI (`~/.gemini/antigravity-cli`) cannot resume it via `--conversation <id>`.
pub(crate) fn owned_by_desktop(id: &str) -> bool {
    owned_by_desktop_in(&data_dirs(), id)
}

pub(crate) fn owned_by_desktop_in(dirs: &[PathBuf], id: &str) -> bool {
    uuid(id) && dirs.first().is_some_and(|desktop_dir| has_state_files(desktop_dir, id))
}

/// Path to Antigravity's transcript for conversation `id` (`transcript_full.jsonl`, else `transcript.jsonl`).
pub fn transcript(id: &str) -> Option<PathBuf> {
    transcript_in(&data_dirs(), id)
}

pub(crate) fn transcript_in(dirs: &[PathBuf], id: &str) -> Option<PathBuf> {
    if !uuid(id) {
        return None;
    }
    dirs.iter().find_map(|d| {
        let logs = d.join("brain").join(id).join(".system_generated").join("logs");
        ["transcript_full.jsonl", "transcript.jsonl"].into_iter().map(|f| logs.join(f)).find(|p| p.is_file())
    })
}

/// Whether `id` is an active (non-killed, non-archived) conversation owned by the Antigravity desktop app state
/// directory (`dirs[0]`), excluding `agy-cli` conversations whose summaries Desktop mirrors in its DB.
fn desktop_active_in(dirs: &[PathBuf], id: &str) -> bool {
    let Some(desktop_dir) = dirs.first() else { return false };
    if !uuid(id) || owned_by_non_desktop(dirs, id) || archived_in(dirs, id) {
        return false;
    }
    match read_summary(desktop_dir, id) {
        Some(s) => !s.killed && !s.archived,
        None => has_state_files(desktop_dir, id),
    }
}

/// Whether `id` belongs to the Antigravity desktop app state directory (`~/.gemini/antigravity`).
pub fn in_desktop_app(id: &str) -> bool {
    in_desktop_app_in(&data_dirs(), id)
}

pub(crate) fn in_desktop_app_in(dirs: &[PathBuf], id: &str) -> bool {
    desktop_active_in(dirs, id)
}

/// Whether a transcript `ERROR_MESSAGE` step is Peerly's own `@` direct-send receipt.
pub(crate) fn is_rn_receipt_error(v: &serde_json::Value) -> bool {
    v.get("type").and_then(serde_json::Value::as_str) == Some("ERROR_MESSAGE")
        && v.get("source").and_then(serde_json::Value::as_str) == Some("SYSTEM_SDK")
        && v.get("error")
            .or_else(|| v.get("content"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| s.starts_with("✅ 已发出：") || crate::brand::is_receipt_prefix(s))
}

/// Whether `id` is an active (non-killed, non-archived) Antigravity desktop conversation pushable via `agentapi`.
pub(crate) fn pushable_in_desktop(id: &str) -> bool {
    pushable_in_desktop_in(&data_dirs(), id)
}

pub(crate) fn pushable_in_desktop_in(dirs: &[PathBuf], id: &str) -> bool {
    desktop_active_in(dirs, id)
}

/// Extracts `(data_dir, conversation_id)` from an open AGY lock/DB path:
/// `<data_dir>/presence/<uuid>.lock` or `<data_dir>/conversations/<uuid>.db{,-wal}`.
fn session_file_parts<'a>(roots: &'a [PathBuf], path: &Path) -> Option<(&'a PathBuf, String)> {
    let root = roots.iter().find(|r| path.starts_with(r))?;
    let parent = path.parent()?.file_name()?.to_str()?;
    let name = path.file_name()?.to_str()?;
    let id = match parent {
        "presence" => name.strip_suffix(".lock")?,
        "conversations" => name.strip_suffix(".db").or_else(|| name.strip_suffix(".db-wal"))?,
        _ => return None,
    };
    uuid(id).then(|| (root, id.to_string()))
}

#[derive(Default)]
pub struct Scanner {
    at: Option<Instant>,
    sessions: Vec<Session>,
}

impl Scanner {
    pub async fn scan(&mut self) -> Result<Vec<Session>> {
        if self.at.is_some_and(|t| t.elapsed() < EVERY) {
            self.sessions.retain(|s| crate::util::pid_alive(s.pid));
            return Ok(self.sessions.clone());
        }
        self.at = Some(Instant::now());
        let dirs = data_dirs();
        if dirs.is_empty() {
            self.sessions.clear();
            return Ok(Vec::new());
        }
        let files = match open_session_files(&dirs).await {
            Ok(files) => files,
            Err(e) => {
                self.sessions.clear();
                return Err(e);
            }
        };
        let mut state = std::mem::take(self);
        *self = tokio::task::spawn_blocking(move || {
            state.collect(&dirs, files);
            state
        })
        .await?;
        self.sessions.retain(|s| crate::util::pid_alive(s.pid));
        Ok(self.sessions.clone())
    }

    fn collect(&mut self, dirs: &[PathBuf], files: Vec<(u32, PathBuf)>) {
        let roots: Vec<PathBuf> = dirs.iter().map(|d| d.canonicalize().unwrap_or_else(|_| d.clone())).collect();
        let mut seen: HashMap<String, (u32, PathBuf)> = HashMap::new();
        for (pid, raw_path) in files {
            let path = raw_path.canonicalize().unwrap_or_else(|_| {
                match (raw_path.parent().and_then(|p| p.canonicalize().ok()), raw_path.file_name()) {
                    (Some(parent), Some(name)) => parent.join(name),
                    _ => raw_path,
                }
            });
            let Some((root, id)) = session_file_parts(&roots, &path) else { continue };
            // Presence locks take priority over WAL/DB descriptors if both appear.
            let is_lock = path.extension().is_some_and(|e| e == "lock");
            seen.entry(id)
                .and_modify(|existing| {
                    if is_lock {
                        *existing = (pid, root.clone());
                    }
                })
                .or_insert((pid, root.clone()));
        }
        self.sessions.clear();
        let mut ids = HashSet::new();
        for (id, (pid, root)) in seen {
            let Some(summary) = read_summary(&root, &id) else { continue };
            if summary.killed || summary.archived || is_subagent(&summary) {
                continue;
            }
            let dirs = parse_workspaces(&summary.workspace_uris);
            let Some(cwd) = dirs.first().cloned() else { continue };
            if !ids.insert(id.clone()) {
                continue;
            }
            let transcript = transcript_in(std::slice::from_ref(&root), &id).unwrap_or_default();
            self.sessions.push(Session {
                id,
                cwd,
                dirs: dirs.into_iter().skip(1).collect(),
                pid,
                transcript,
                exec: false,
            });
        }
    }
}

#[cfg(target_os = "macos")]
async fn open_session_files(_dirs: &[PathBuf]) -> Result<Vec<(u32, PathBuf)>> {
    let mut command = tokio::process::Command::new("/usr/sbin/lsof");
    command.args([
        "-nP",
        "-a",
        "-u",
        &unsafe { libc::geteuid() }.to_string(),
        "-c",
        "language_s",
        "-c",
        "agy",
        "-F0pfacn",
    ]);
    command.kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(3), command.output()).await??;
    // lsof exits 1 when no process matched.
    anyhow::ensure!(output.status.success() || output.status.code() == Some(1), "lsof: {}", output.status);
    Ok(lsof(&output.stdout))
}

#[cfg(any(target_os = "macos", test))]
fn lsof(bytes: &[u8]) -> Vec<(u32, PathBuf)> {
    let (mut pid, mut agy_proc, mut writable) = (None, false, false);
    let mut files = Vec::new();
    for field in bytes.split(|&b| b == 0) {
        let field = field.strip_prefix(b"\n").unwrap_or(field);
        let Some((&kind, value)) = field.split_first() else { continue };
        let Ok(value) = std::str::from_utf8(value) else { continue };
        match kind {
            b'p' => {
                pid = value.parse().ok();
                agy_proc = false;
                writable = false;
            }
            b'c' => agy_proc = value == "agy" || value.starts_with("language_s"),
            b'f' => writable = false,
            b'a' => writable = matches!(value, "w" | "u"),
            b'n' if agy_proc && writable => {
                if let Some(pid) = pid {
                    files.push((pid, PathBuf::from(value)));
                }
            }
            _ => {}
        }
    }
    files
}

#[cfg(target_os = "linux")]
async fn open_session_files(_dirs: &[PathBuf]) -> Result<Vec<(u32, PathBuf)>> {
    Ok(tokio::task::spawn_blocking(|| {
        let mut files = Vec::new();
        let Ok(processes) = std::fs::read_dir("/proc") else { return files };
        for p in processes.flatten() {
            let Some(pid) = p.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            let comm = std::fs::read_to_string(p.path().join("comm")).unwrap_or_default();
            let name = comm.trim();
            if !(name == "agy" || name.starts_with("language_s")) {
                continue;
            }
            let Ok(fds) = std::fs::read_dir(p.path().join("fd")) else { continue };
            files.extend(fds.flatten().filter_map(|f| {
                let path = std::fs::read_link(f.path()).ok()?;
                let flags = std::fs::read_to_string(p.path().join("fdinfo").join(f.file_name())).ok()?;
                let flags = flags.lines().find_map(|l| l.strip_prefix("flags:"))?.trim();
                let writable = u32::from_str_radix(flags, 8).ok()? & libc::O_ACCMODE as u32 != libc::O_RDONLY as u32;
                writable.then_some((pid, path))
            }));
        }
        files
    })
    .await?)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
async fn open_session_files(_dirs: &[PathBuf]) -> Result<Vec<(u32, PathBuf)>> {
    Ok(Vec::new())
}

#[cfg(test)]
pub(crate) fn init_test_db(dir: &Path, rows: &[(&str, &str, &str, &str, i64, i64, bool)]) {
    let conn = Connection::open(dir.join(DB_NAME)).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            title TEXT,
            workspace_uris TEXT,
            parent_conversation_id TEXT,
            nesting_depth INTEGER DEFAULT 0,
            killed INTEGER DEFAULT 0
        );
        CREATE TABLE conversation_parents (
            conversation_id TEXT PRIMARY KEY,
            parent_id TEXT NOT NULL
        );
        CREATE TABLE conversations_fts (
            conversation_id TEXT,
            archived INTEGER DEFAULT 0
        );",
    )
    .unwrap();
    for (id, title, uris, parent, depth, killed, arch) in rows {
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![id, title, uris, parent, depth, killed],
        )
        .unwrap();
        conn.execute("INSERT INTO conversations_fts VALUES (?1, ?2)", rusqlite::params![id, i64::from(*arch)]).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_db(dir: &Path, rows: &[(&str, &str, &str, &str, i64, i64, bool)]) {
        init_test_db(dir, rows);
    }

    #[test]
    fn scanner_and_queries_skip_subagents_killed_archived_and_readonly() {
        let d = std::env::temp_dir().join(format!("rn-hosts-agy-{}", ulid::Ulid::generate()));
        let desktop = d.join("antigravity");
        let repo = d.join("repo");
        let extra = d.join("extra");
        for p in [&desktop, &desktop.join("presence"), &desktop.join("conversations"), &repo, &extra] {
            std::fs::create_dir_all(p).unwrap();
        }
        let live_id = "11111111-1111-1111-1111-111111111111";
        let sub_id = "22222222-2222-2222-2222-222222222222";
        let arch_id = "33333333-3333-3333-3333-333333333333";
        let killed_id = "44444444-4444-4444-4444-444444444444";
        let uris = serde_json::json!([crate::projects::file_uri(&repo), crate::projects::file_uri(&extra)]).to_string();
        init_db(
            &desktop,
            &[
                (live_id, "Refactor auth", &uris, "", 0, 0, false),
                (sub_id, "Subagent task", &uris, live_id, 1, 0, false),
                (arch_id, "Archived chat", &uris, "", 0, 0, true),
                (killed_id, "Killed chat", &uris, "", 0, 1, false),
            ],
        );

        let logs = desktop.join("brain").join(live_id).join(".system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let tx = logs.join("transcript_full.jsonl");
        std::fs::write(&tx, "{}\n").unwrap();
        let unknown_id = "55555555-5555-4555-8555-555555555555";
        for id in [arch_id, killed_id, unknown_id] {
            std::fs::create_dir_all(desktop.join("brain").join(id)).unwrap();
        }

        with_data_dirs(std::slice::from_ref(&desktop), || {
            assert_eq!(title(live_id).as_deref(), Some("Refactor auth"));
            assert!(!archived(live_id));
            assert!(archived(arch_id));
            assert_eq!(transcript(live_id), Some(tx.clone()));
            assert!(in_desktop_app(live_id));
            assert!(!in_desktop_app(arch_id));
            assert!(!in_desktop_app(killed_id));
            assert!(in_desktop_app(unknown_id));
        });

        let mut scanner = Scanner::default();
        let rw = desktop.join("presence").join(format!("{live_id}.lock"));
        let rw_sub = desktop.join("conversations").join(format!("{sub_id}.db-wal"));
        let rw_arch = desktop.join("conversations").join(format!("{arch_id}.db"));
        let rw_killed = desktop.join("presence").join(format!("{killed_id}.lock"));
        let lsof_bytes = format!(
            "p42\0clanguage_server\0\
             f75\0au\0n{}\0\
             f76\0au\0n{}\0\
             f77\0au\0n{}\0\
             f78\0au\0n{}\0\
             f79\0ar\0n{}\0",
            rw.display(),
            rw_sub.display(),
            rw_arch.display(),
            rw_killed.display(),
            desktop.join("conversations").join(format!("{arch_id}.db")).display(),
        );
        let open = lsof(lsof_bytes.as_bytes());
        scanner.collect(std::slice::from_ref(&desktop), open);
        assert_eq!(scanner.sessions.len(), 1);
        assert_eq!(scanner.sessions[0].id, live_id);
        assert_eq!(Path::new(&scanner.sessions[0].cwd), repo.as_path());
        assert_eq!(scanner.sessions[0].dirs.len(), 1);
        assert_eq!(scanner.sessions[0].pid, 42);

        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rn_receipt_error_matches_only_direct_send_receipts() {
        use serde_json::json;

        assert!(is_rn_receipt_error(&json!({
            "type": "ERROR_MESSAGE",
            "source": "SYSTEM_SDK",
            "error": "✅ 已发出：bob/web · limit"
        })));
        for brand in ["Peerly", "Reason Network"] {
            assert!(is_rn_receipt_error(&json!({
                "type": "ERROR_MESSAGE",
                "source": "SYSTEM_SDK",
                "content": format!("{brand}：未发出（quota）")
            })));
        }
        assert!(!is_rn_receipt_error(&json!({
            "type": "ERROR_MESSAGE",
            "source": "SYSTEM_SDK",
            "error": "quota exceeded"
        })));
        assert!(!is_rn_receipt_error(&json!({
            "type": "ERROR_MESSAGE",
            "source": "MODEL",
            "error": "✅ 已发出：bob/web"
        })));
        assert!(!is_rn_receipt_error(&json!({
            "type": "SYSTEM_MESSAGE",
            "source": "SYSTEM_SDK",
            "content": "✅ 已发出：bob/web"
        })));
    }

    #[test]
    fn cli_conversations_mirrored_in_desktop_db_are_not_desktop_owned_or_pushable() {
        let d = std::env::temp_dir().join(format!("rn-hosts-agy-cli-mirror-{}", ulid::Ulid::generate()));
        let desktop = d.join("antigravity");
        let cli = d.join("antigravity-cli");
        let cli_repo = d.join("cli-repo");
        let stale_repo = d.join("stale-repo");
        for p in
            [desktop.join("brain"), cli.join("brain"), cli.join("conversations"), cli_repo.clone(), stale_repo.clone()]
        {
            std::fs::create_dir_all(p).unwrap();
        }
        let cli_id = "66666666-6666-4666-8666-666666666666";
        let desk_id = "77777777-7777-4777-8777-777777777777";
        let sub_id = "88888888-8888-4888-8888-888888888888";
        let cli_uris = serde_json::json!([crate::projects::file_uri(&cli_repo)]).to_string();
        let stale_uris = serde_json::json!([crate::projects::file_uri(&stale_repo)]).to_string();

        // Antigravity Desktop mirrors CLI conversations in its DB without owning their local state files.
        init_db(
            &desktop,
            &[(cli_id, "", &stale_uris, "", 0, 0, false), (desk_id, "Desktop work", &stale_uris, "", 0, 0, false)],
        );
        init_db(
            &cli,
            &[
                (cli_id, "CLI work", &cli_uris, "", 0, 0, false),
                (sub_id, "Swarm helper", &cli_uris, cli_id, 1, 0, false),
            ],
        );
        std::fs::write(cli.join("conversations").join(format!("{cli_id}.db")), "").unwrap();
        std::fs::create_dir_all(desktop.join("brain").join(desk_id)).unwrap();

        let dirs = vec![desktop, cli];
        assert!(!in_desktop_app_in(&dirs, cli_id));
        assert!(!pushable_in_desktop_in(&dirs, cli_id));
        assert!(owned_by_cli_in(&dirs, cli_id));
        assert!(!owned_by_desktop_in(&dirs, cli_id));
        assert!(!killed_in(&dirs, cli_id));
        assert_eq!(title_in(&dirs, cli_id).as_deref(), Some("CLI work"));
        assert_eq!(folder_in(&dirs, cli_id).as_deref().map(Path::new), Some(cli_repo.as_path()));

        assert!(in_desktop_app_in(&dirs, desk_id));
        assert!(pushable_in_desktop_in(&dirs, desk_id));
        assert!(!owned_by_cli_in(&dirs, desk_id));
        assert!(owned_by_desktop_in(&dirs, desk_id));

        assert!(is_subagent_in(&dirs, sub_id));
        assert!(!is_subagent_in(&dirs, cli_id));

        let _ = std::fs::remove_dir_all(&d);
    }
}
