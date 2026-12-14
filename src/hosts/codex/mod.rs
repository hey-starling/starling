//! Live Codex threads, including ones opened before setup: only rollouts a Codex process still holds, never history
//! merely written recently. A shared app-server can hold several threads after their TUI has closed.

pub mod app_server;
pub(crate) mod host;
mod turn;
pub(crate) use host::CodexHost;
pub use turn::turn_running;

use anyhow::Result;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[cfg(test)]
thread_local! {
    static TEST_HOME: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_home<T>(dir: &Path, f: impl FnOnce() -> T) -> T {
    struct HomeGuard(Option<PathBuf>);
    impl Drop for HomeGuard {
        fn drop(&mut self) {
            TEST_HOME.with(|slot| {
                *slot.borrow_mut() = self.0.take();
            });
        }
    }
    TEST_HOME.with(|slot| {
        let prev = slot.replace(Some(dir.to_path_buf()));
        let _guard = HomeGuard(prev);
        f()
    })
}

/// The Codex state folder, including an explicit CODEX_HOME override.
pub fn home() -> PathBuf {
    #[cfg(test)]
    if let Some(dir) = TEST_HOME.with(|slot| slot.borrow().clone()) {
        return dir;
    }
    std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| crate::paths::user_home().join(".codex"))
}

/// Whether a Codex turn error message indicates an authentication/token refresh failure
/// (e.g. stale managed-daemon credentials after switching accounts or an expired session).
pub fn is_auth_error(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    lower.contains("unauthorized")
        || lower.contains("access token could not be refreshed")
        || lower.contains("token_expired")
        || lower.contains("please sign in again")
}

/// The active ChatGPT `account_id` recorded in `<codex_home>/auth.json`, if present.
pub fn current_account_id_in(codex_home: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(codex_home.join("auth.json")).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    v["tokens"]["account_id"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

/// The `creator_account_id` recorded in the first `session_meta` line of a Codex rollout, if present.
pub fn session_account_id_from_transcript(path: &Path) -> Option<String> {
    let mut line = String::new();
    BufReader::new(File::open(path).ok()?).take(META_LIMIT).read_line(&mut line).ok()?;
    let v: Value = serde_json::from_str(&line).ok()?;
    if v["type"] != "session_meta" {
        return None;
    }
    v["payload"]["creator_account_id"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

/// Returns `true` when both the local `auth.json` and the Codex thread rollout record a ChatGPT `account_id`
/// and they differ — meaning the user has switched Codex accounts since the thread was created.
pub fn account_mismatch_in(codex_home: &Path, transcript: &Path) -> bool {
    let Some(current) = current_account_id_in(codex_home) else { return false };
    let Some(creator) = session_account_id_from_transcript(transcript) else { return false };
    current != creator
}

/// Restarts Codex's local managed app-server daemon so it reloads fresh credentials from `auth.json`.
pub fn restart_managed_daemon(bin: &Path) -> Result<()> {
    let out = std::process::Command::new(bin)
        .args(["app-server", "daemon", "restart"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let detail = if stderr.trim().is_empty() { stdout.trim() } else { stderr.trim() };
        anyhow::bail!("codex app-server daemon restart failed: {}", crate::util::one_line(detail, 200));
    }
    Ok(())
}

const EVERY: Duration = Duration::from_secs(5);
const META_LIMIT: u64 = 1 << 20;

#[derive(Clone, Debug)]
pub struct Session {
    pub id: String,
    pub cwd: String,
    pub dirs: Vec<String>,
    pub pid: u32,
    pub transcript: PathBuf,
    pub exec: bool,
}

#[derive(Default)]
pub struct Scanner {
    at: Option<Instant>,
    sessions: Vec<Session>,
    /// Metadata is immutable; keep it only while its process holds the file.
    metadata: HashMap<(u32, PathBuf), Record>,
}

impl Scanner {
    pub fn invalidate(&mut self) {
        self.at = None;
    }

    /// The Codex sessions running now: as of the last look (at most `EVERY` ago), less those whose process has ended
    /// since. One that ended is no session, though its rollout was open then.
    pub async fn scan(&mut self) -> Result<Vec<Session>> {
        if self.at.is_some_and(|t| t.elapsed() < EVERY) {
            self.sessions.retain(|s| crate::util::pid_alive(s.pid));
            return Ok(self.sessions.clone());
        }
        self.at = Some(Instant::now());
        let home = home();
        let root = home.join("sessions").canonicalize().unwrap_or_else(|_| home.join("sessions"));
        let files = match open_rollouts(&home).await {
            Ok(files) => files,
            Err(e) => {
                self.sessions.clear();
                self.metadata.clear();
                return Err(e);
            }
        };
        let mut state = std::mem::take(self);
        *self = tokio::task::spawn_blocking(move || {
            state.collect(&root, files);
            state
        })
        .await?;
        self.sessions.retain(|s| crate::util::pid_alive(s.pid));
        Ok(self.sessions.clone())
    }

    fn collect(&mut self, root: &Path, files: Vec<(u32, PathBuf)>) {
        let mut held = HashSet::new();
        let mut ids = HashSet::new();
        self.sessions.clear();
        for (pid, path) in files {
            let Ok(path) = path.canonicalize() else { continue };
            if !path.starts_with(root) || !rollout(&path) {
                continue;
            }
            let key = (pid, path.clone());
            held.insert(key.clone());
            // An incomplete first line is tried again next scan.
            if !self.metadata.contains_key(&key)
                && let Some(session) = metadata(pid, &path)
            {
                self.metadata.insert(key.clone(), Record { session, offset: 0, mid: false, run: Default::default() });
            }
            if let Some(record) = self.metadata.get_mut(&key)
                && record.refresh()
                && Path::new(&record.session.cwd).is_dir()
                && ids.insert(record.session.id.clone())
            {
                self.sessions.push(record.session.clone());
            }
        }
        self.metadata.retain(|k, _| held.contains(k));
    }
}

struct Record {
    session: Session,
    offset: u64,
    mid: bool,
    run: crate::hosts::seen::Run,
}

impl Record {
    /// Follow working-directory changes on resume, with bounded reads and buffers. Large histories catch up over
    /// successive scans; until then they are not advertised using a possibly stale folder.
    fn refresh(&mut self) -> bool {
        let Some(mut reader) = File::open(&self.session.transcript).ok().map(BufReader::new) else { return false };
        let Ok(len) = reader.get_ref().metadata().map(|m| m.len()) else { return false };
        if len < self.offset {
            let Some(session) = metadata(self.session.pid, &self.session.transcript) else { return false };
            self.session = session;
            self.offset = 0;
            self.mid = false;
            self.run = Default::default();
        }
        if reader.seek(SeekFrom::Start(self.offset)).is_err() {
            return false;
        }
        let mut budget = 8 << 20;
        let mut line = Vec::new();
        while self.offset < len && budget > 0 {
            line.clear();
            let limit = META_LIMIT.min(budget);
            let Ok(n) = reader.by_ref().take(limit).read_until(b'\n', &mut line) else { return false };
            if n == 0 {
                break;
            }
            if !line.ends_with(b"\n") && n < META_LIMIT as usize {
                return false;
            }
            self.offset += n as u64;
            budget -= n as u64;
            if !self.mid
                && line.ends_with(b"\n")
                && let Ok(v) = serde_json::from_slice::<Value>(&line)
                && v["type"] == "turn_context"
            {
                if let Some(cwd) = v["payload"]["cwd"].as_str() {
                    self.session.cwd = cwd.into();
                }
                if let Some(dirs) = v["payload"]["runtime_workspace_roots"].as_array() {
                    self.session.dirs = dirs.iter().filter_map(Value::as_str).map(str::to_string).collect();
                }
            }
            if !self.mid && line.ends_with(b"\n") {
                self.run.see(&line);
            }
            self.mid = !line.ends_with(b"\n");
        }
        self.session.exec = self.run.is_exec();
        self.offset == len
    }
}

/// Whether `pid` is Codex's background `app-server --managed-daemon` (used by `codex queue --resume`),
/// which caches headless threads briefly after a turn with no interactive UI subscribed to drain `queue`.
pub fn is_managed_daemon(pid: Option<u32>) -> bool {
    is_managed_daemon_in(&home(), pid)
}

pub fn is_managed_daemon_in(codex_home: &Path, pid: Option<u32>) -> bool {
    let Some(pid) = pid else { return false };
    if crate::util::process_args(pid).is_some_and(|args| args.iter().any(|a| a == "--managed-daemon")) {
        return true;
    }
    crate::hosts::agent::running_codex_of(Some(pid)).is_some()
        && std::fs::read_to_string(codex_home.join("app-server-daemon").join("daemon.pid"))
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|v| v["pid"].as_u64())
            == Some(u64::from(pid))
}

/// Whether an interactive Codex client (TUI or desktop app, excluding the headless `--managed-daemon`)
/// currently holds `id` live and drains its message queue without `--resume`.
pub fn interactive_live(pid: Option<u32>, id: &str) -> bool {
    !is_managed_daemon(pid) && still_live(pid, id)
}

/// A 0.162 thread's writer lock disappears on unload, before the next directory scan. Don't let a cached online row
/// make `queue` start that closed thread again. Process exit covers stale locks left by a crash.
pub fn still_live(pid: Option<u32>, id: &str) -> bool {
    if !uuid(id) || crate::hosts::agent::running_codex_of(pid).is_none() {
        return false;
    }
    let locks = home().join("thread-writer-locks");
    !locks.is_dir() || locks.join(format!("{id}.lock")).is_file()
}

/// Codex archives move rollouts here (also read by history); filenames are enough, never load their contents.
pub fn archived(root: &Path, id: &str) -> bool {
    if !uuid(id) {
        return false;
    }
    std::fs::read_dir(root.join("archived_sessions")).ok().into_iter().flatten().filter_map(Result::ok).any(|e| {
        e.file_name().to_str().is_some_and(|name| {
            name.starts_with("rollout-")
                && [format!("-{id}.jsonl"), format!("-{id}.jsonl.zst")].iter().any(|suffix| name.ends_with(suffix))
        })
    })
}

fn rollout(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("rollout-") && n.ends_with(".jsonl"))
}

fn metadata(pid: u32, path: &Path) -> Option<Session> {
    let mut line = Vec::new();
    BufReader::new(File::open(path).ok()?).take(META_LIMIT).read_until(b'\n', &mut line).ok()?;
    if !line.ends_with(b"\n") {
        return None;
    }
    let v: Value = serde_json::from_slice(&line).ok()?;
    if v["type"] != "session_meta" {
        return None;
    }
    let p = &v["payload"];
    // Subagents, remote workers and imports aren't independently addressable local user sessions.
    if !matches!(
        p["originator"].as_str(),
        Some("codex-tui" | "codex_exec" | "codex_vscode" | "Codex Desktop" | app_server::ORIGINATOR)
    ) {
        return None;
    }
    if p["source"].is_object() || p["thread_source"].is_object() {
        return None;
    }
    let id = p["id"].as_str()?.to_string();
    if !uuid(&id) || !path.file_name()?.to_str()?.ends_with(&format!("-{id}.jsonl")) {
        return None;
    }
    let cwd = p["cwd"].as_str()?.to_string();
    if !Path::new(&cwd).is_absolute() || !Path::new(&cwd).is_dir() {
        return None;
    }
    let dirs = p["runtime_workspace_roots"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|d| *d != cwd)
        .map(str::to_string)
        .collect();
    Some(Session { id, cwd, dirs, pid, transcript: path.to_path_buf(), exec: false })
}

pub(crate) fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(
            |(i, c)| {
                if matches!(i, 8 | 13 | 18 | 23) { c == b'-' } else { c.is_ascii_hexdigit() }
            },
        )
}

#[cfg(target_os = "macos")]
async fn open_rollouts(_home: &Path) -> Result<Vec<(u32, PathBuf)>> {
    let mut command = tokio::process::Command::new("/usr/sbin/lsof");
    command.args(["-nP", "-a", "-u", &unsafe { libc::geteuid() }.to_string(), "-c", "codex", "-F0pfacn"]);
    command.kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(3), command.output()).await??;
    // lsof exits 1 when no process matched.
    anyhow::ensure!(output.status.success() || output.status.code() == Some(1), "lsof: {}", output.status);
    Ok(lsof(&output.stdout))
}

#[cfg(any(target_os = "macos", test))]
fn lsof(bytes: &[u8]) -> Vec<(u32, PathBuf)> {
    let (mut pid, mut codex, mut writable) = (None, false, false);
    let mut files = Vec::new();
    for field in bytes.split(|&b| b == 0) {
        let field = field.strip_prefix(b"\n").unwrap_or(field);
        let Some((&kind, value)) = field.split_first() else { continue };
        let Ok(value) = std::str::from_utf8(value) else { continue };
        match kind {
            b'p' => {
                pid = value.parse().ok();
                codex = false;
                writable = false;
            }
            b'c' => codex = value == "codex",
            b'f' => writable = false,
            b'a' => writable = matches!(value, "w" | "u"),
            b'n' if codex && writable => {
                let path = PathBuf::from(value);
                if let Some(pid) = pid.filter(|_| rollout(&path)) {
                    files.push((pid, path));
                }
            }
            _ => {}
        }
    }
    files
}

#[cfg(target_os = "linux")]
async fn open_rollouts(_home: &Path) -> Result<Vec<(u32, PathBuf)>> {
    Ok(tokio::task::spawn_blocking(|| {
        let mut files = Vec::new();
        let Ok(processes) = std::fs::read_dir("/proc") else { return files };
        for p in processes.flatten() {
            let Some(pid) = p.file_name().to_str().and_then(|n| n.parse().ok()) else { continue };
            if crate::hosts::agent::running_codex_of(Some(pid)).is_none() {
                continue;
            }
            let Ok(fds) = std::fs::read_dir(p.path().join("fd")) else { continue };
            files.extend(fds.flatten().filter_map(|f| {
                let path = std::fs::read_link(f.path()).ok()?;
                let flags = std::fs::read_to_string(p.path().join("fdinfo").join(f.file_name())).ok()?;
                let flags = flags.lines().find_map(|l| l.strip_prefix("flags:"))?.trim();
                let writable = u32::from_str_radix(flags, 8).ok()? & libc::O_ACCMODE as u32 != libc::O_RDONLY as u32;
                (rollout(&path) && writable).then_some((pid, path))
            }));
        }
        files
    })
    .await?)
}

#[cfg(windows)]
async fn open_rollouts(home: &Path) -> Result<Vec<(u32, PathBuf)>> {
    let home = home.to_path_buf();
    Ok(tokio::task::spawn_blocking(move || {
        let mut files = Vec::new();
        let Ok(locks) = std::fs::read_dir(home.join("thread-writer-locks")) else { return files };
        for lock in locks.flatten() {
            let path = lock.path();
            let Some(id) = path.file_stem().and_then(|s| s.to_str()).filter(|s| uuid(s)) else { continue };
            for pid in owners(&path) {
                if crate::hosts::agent::running_codex_of(Some(pid)).is_some()
                    && let Some(rollout) = crate::hosts::seen::find_codex_file(&home.join("sessions"), id)
                {
                    files.push((pid, rollout));
                }
            }
        }
        files
    })
    .await?)
}

/// Query file users only: never ask Restart Manager to stop or restart anything.
#[cfg(windows)]
fn owners(path: &Path) -> Vec<u32> {
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::{Foundation::*, System::RestartManager::*};
    struct Session(u32);
    impl Drop for Session {
        fn drop(&mut self) {
            unsafe {
                RmEndSession(self.0);
            }
        }
    }
    // SAFETY: buffers live throughout the calls and have the sizes the API asks for; the session closes on every exit.
    unsafe {
        let mut handle = 0;
        let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
        if RmStartSession(&mut handle, 0, key.as_mut_ptr()) != ERROR_SUCCESS {
            return Vec::new();
        }
        let session = Session(handle);
        let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        if RmRegisterResources(session.0, 1, &name.as_ptr(), 0, ptr::null(), 0, ptr::null()) != ERROR_SUCCESS {
            return Vec::new();
        }
        let (mut needed, mut count, mut reason) = (0, 0, 0);
        let mut rows: Vec<RM_PROCESS_INFO> = Vec::new();
        for _ in 0..3 {
            let result = RmGetList(
                session.0,
                &mut needed,
                &mut count,
                if rows.is_empty() { ptr::null_mut() } else { rows.as_mut_ptr() },
                &mut reason,
            );
            if result == ERROR_SUCCESS {
                return rows[..count as usize].iter().map(|r| r.Process.dwProcessId).collect();
            }
            if result != ERROR_MORE_DATA || needed > 4096 {
                break;
            }
            rows.resize(needed as usize, RM_PROCESS_INFO::default());
            count = needed;
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// What it found a moment ago, less a session whose process has ended since: its rollout was open then.
    #[tokio::test]
    async fn a_recent_scan_leaves_out_a_codex_that_has_exited_since() {
        let session = |id: &str, pid: u32| Session {
            id: id.into(),
            cwd: "/work/api".into(),
            dirs: Vec::new(),
            pid,
            transcript: PathBuf::from(format!("/missing/{id}.jsonl")),
            exec: false,
        };
        let mut scanner = Scanner {
            at: Some(Instant::now()),
            sessions: vec![session("running", std::process::id()), session("ended", crate::util::ended_pid())],
            ..Default::default()
        };
        let found = scanner.scan().await.unwrap();
        assert_eq!(found.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["running"]);
    }

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("rn-codex-{}", ulid::Ulid::generate()));
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }
        fn file(&self, id: &str, change: impl FnOnce(&mut Value)) -> PathBuf {
            let path = self.0.join(format!("rollout-2026-10-23T10-00-00-{id}.jsonl"));
            let mut meta = json!({"type":"session_meta","payload":{
                "id":id,"cwd":self.0,"originator":"codex-tui","source":"vscode","thread_source":"user"
            }});
            change(&mut meta);
            std::fs::write(&path, format!("{meta}\n")).unwrap();
            path.canonicalize().unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    const ID: &str = "01a16844-0031-7a62-856c-ee1750a4f6f2";

    #[test]
    fn only_held_rollouts_are_live_and_a_shared_process_can_hold_several() {
        let f = Fixture::new();
        let root = f.0.canonicalize().unwrap();
        let a = f.file(ID, |_| {});
        let b = f.file("01a16844-0031-7a62-856c-ee1750a4f6f3", |_| {});
        let _history = f.file("01a16844-0031-7a62-856c-ee1750a4f6f4", |_| {});
        let mut scanner = Scanner::default();
        scanner.collect(&root, vec![(1, a.clone()), (1, a.clone()), (1, b.clone())]);
        assert_eq!(scanner.sessions.len(), 2);
        assert_eq!(scanner.metadata.len(), 2);
        assert!(scanner.sessions.iter().all(|s| s.pid == 1));
        scanner.collect(&root, vec![(1, b)]);
        assert_eq!(scanner.sessions.len(), 1, "one thread unloaded, same server still alive");
        assert_eq!(scanner.metadata.len(), 1);
        scanner.collect(&root, Vec::new());
        assert!(scanner.sessions.is_empty() && scanner.metadata.is_empty());
    }

    #[test]
    fn metadata_rejects_foreign_files_subagents_bad_ids_and_incomplete_or_oversized_lines() {
        let f = Fixture::new();
        let foreign = Fixture::new();
        let path = f.file(ID, |_| {});
        let other = foreign.file(ID, |_| {});
        let mut scanner = Scanner::default();
        scanner.collect(&f.0.canonicalize().unwrap(), vec![(1, other)]);
        assert!(scanner.sessions.is_empty());
        for change in [
            json!({"originator":"another-program"}),
            json!({"source":{"subagent":{"thread_spawn":{}}}}),
            json!({"thread_source":{"subagent":{}}}),
            json!({"cwd":f.0.join("removed")}),
            json!({"id":"../../not-a-thread"}),
            json!({"id":"01a16844-0031-7a62-856c-ee1750a4f6f3"}),
        ] {
            f.file(ID, |m| {
                for (k, v) in change.as_object().unwrap() {
                    m["payload"][k] = v.clone();
                }
            });
            assert!(metadata(1, &path).is_none(), "{change}");
        }
        f.file(ID, |m| m["payload"]["originator"] = json!("codex_exec"));
        assert!(metadata(1, &path).is_some(), "exec is discovered, delivery decides whether to queue");
        let line = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, line.trim_end()).unwrap();
        scanner.collect(&f.0.canonicalize().unwrap(), vec![(1, path.clone())]);
        assert!(scanner.sessions.is_empty());
        f.file(ID, |_| {});
        scanner.collect(&f.0.canonicalize().unwrap(), vec![(1, path.clone())]);
        assert_eq!(scanner.sessions.len(), 1, "retry an incomplete first write");
        std::fs::write(&path, " ".repeat(META_LIMIT as usize + 1) + "\n").unwrap();
        assert!(metadata(1, &path).is_none());
    }

    #[test]
    fn discovery_cache_is_bounded_by_live_threads_after_churn() {
        let f = Fixture::new();
        let mut scanner = Scanner::default();
        for n in 0..128 {
            let id = format!("01a16844-0031-7a62-856c-{n:012x}");
            let path = f.file(&id, |_| {});
            scanner.collect(&f.0.canonicalize().unwrap(), vec![(1, path)]);
            assert_eq!(scanner.metadata.len(), 1);
        }
        scanner.collect(&f.0.canonicalize().unwrap(), Vec::new());
        assert!(scanner.metadata.is_empty());
    }

    #[test]
    fn discovery_follows_the_last_working_directory_and_retries_partial_writes() {
        let f = Fixture::new();
        let next = Fixture::new();
        let path = f.file(ID, |_| {});
        let root = f.0.canonicalize().unwrap();
        let mut scanner = Scanner::default();
        scanner.collect(&root, vec![(1, path.clone())]);
        let context =
            json!({"type":"turn_context","payload":{"cwd":next.0,"runtime_workspace_roots":[next.0]}}).to_string();
        use std::io::Write;
        let mut out = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        write!(out, "{context}").unwrap();
        scanner.collect(&root, vec![(1, path.clone())]);
        assert!(scanner.sessions.is_empty(), "wait for the folder record to finish");
        writeln!(out).unwrap();
        scanner.collect(&root, vec![(1, path.clone())]);
        assert_eq!(scanner.sessions[0].cwd, next.0.to_string_lossy());
        assert_eq!(scanner.sessions[0].dirs, vec![next.0.to_string_lossy()]);
        f.file(ID, |_| {});
        scanner.collect(&root, vec![(1, path)]);
        assert_eq!(scanner.sessions[0].cwd, f.0.to_string_lossy(), "a rewritten rollout starts again");
    }

    #[test]
    fn lsof_keeps_exact_process_file_ownership_with_spaces_and_newlines_in_paths() {
        let data = b"p10\0ccodex\0f10\0au\0n/home/a/rollout-one.jsonl\0f11\0ar\0n/home/a/rollout-history.jsonl\0\np11\0cnode\0n/home/a/rollout-wrong.jsonl\0\np12\0ccodex-updater\0n/home/a/rollout-wrong.jsonl\0\np13\0ccodex\0f12\0aw\0n/home/a space/a\nb/rollout-two.jsonl\0n/other\0";
        assert_eq!(
            lsof(data),
            vec![(10, "/home/a/rollout-one.jsonl".into()), (13, "/home/a space/a\nb/rollout-two.jsonl".into())]
        );
    }

    #[test]
    fn auth_error_and_account_mismatch_detection_work_across_account_switches() {
        assert!(is_auth_error("unauthorized: Your access token could not be refreshed. Please sign in again."));
        assert!(is_auth_error("token_expired"));
        assert!(!is_auth_error("rate_limit_exceeded: try again later"));

        let f = Fixture::new();
        let path = f.file(ID, |m| {
            m["payload"]["creator_account_id"] = json!("acct-old");
        });
        assert_eq!(session_account_id_from_transcript(&path).as_deref(), Some("acct-old"));
        assert!(!account_mismatch_in(&f.0, &path), "missing auth.json must not report a mismatch");

        std::fs::write(f.0.join("auth.json"), json!({"tokens": {"account_id": "acct-old"}}).to_string()).unwrap();
        assert!(!account_mismatch_in(&f.0, &path), "same account must not report a mismatch");

        std::fs::write(f.0.join("auth.json"), json!({"tokens": {"account_id": "acct-new"}}).to_string()).unwrap();
        assert!(account_mismatch_in(&f.0, &path), "switched account must be detected as a mismatch");
    }

    #[test]
    fn managed_daemon_pid_is_not_treated_as_an_interactive_live_writer() {
        struct ChildGuard(std::process::Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let f = Fixture::new();
        let locks = f.0.join("thread-writer-locks");
        std::fs::create_dir_all(&locks).unwrap();
        std::fs::write(locks.join(format!("{ID}.lock")), "").unwrap();

        let bin_dir = f.0.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let codex_exe = bin_dir.join(format!("codex{}", std::env::consts::EXE_SUFFIX));
        crate::util::copy_test_exe(&std::env::current_exe().unwrap(), &codex_exe);
        let child = ChildGuard(
            std::process::Command::new(&codex_exe)
                .args(["--ignored", "--exact", "util::tests::runs_until_killed"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let pid = child.0.id();

        with_home(&f.0, || {
            // Without `daemon.pid` (or `--managed-daemon`), a live `codex` process holding `{ID}.lock` is interactive.
            assert!(still_live(Some(pid), ID));
            assert!(interactive_live(Some(pid), ID));

            // Once recorded as Codex's background `app-server-daemon`, `still_live` stays true for process/lock
            // liveness, while `interactive_live` returns false so queue delivery passes `--resume`.
            let daemon_dir = f.0.join("app-server-daemon");
            std::fs::create_dir_all(&daemon_dir).unwrap();
            std::fs::write(daemon_dir.join("daemon.pid"), json!({ "pid": pid }).to_string()).unwrap();
            assert!(is_managed_daemon(Some(pid)));
            assert!(still_live(Some(pid), ID));
            assert!(!interactive_live(Some(pid), ID));
        });
        drop(child);
    }

    #[cfg(windows)]
    #[test]
    fn windows_reports_the_process_that_holds_a_file() {
        let f = Fixture::new();
        let path = f.0.join("held.lock");
        let _file = File::create(&path).unwrap();
        assert!(owners(&path).contains(&std::process::id()));
    }
}
