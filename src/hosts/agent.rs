//! Which agent are we running under, what is its session, and how do we reach it.

use crate::{git::GitInfo, paths, util};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::{Path, PathBuf},
};

pub const CLAUDE_CODE: &str = "claude-code";
/// Antigravity (`agy` CLI and desktop app) as it is named in session records, hooks and settings.
pub const AGY: &str = "agy";

/// Best guess from the environment the agent gives its children. `REASON_NETWORK_AGENT` (set by `reason network setup` in the
/// MCP config) wins.
pub fn detect_env() -> Option<&'static str> {
    let has = |k: &str| std::env::var_os(k).is_some();
    if let Ok(a) = crate::paths::env_var("AGENT") {
        return from_client_name(&a);
    }
    if has("CLAUDECODE") || has("CLAUDE_CODE_SESSION_ID") {
        Some(CLAUDE_CODE)
    } else if has("CODEX_THREAD_ID") || has("CODEX_SESSION_ID") {
        Some("codex")
    } else if has("GROK_SESSION_ID") || has("GROK_WORKSPACE_ROOT") {
        Some("grok")
    } else if has("ANTIGRAVITY_AGENT") || has("ANTIGRAVITY_CONVERSATION_ID") {
        Some(AGY)
    } else if has("GEMINI_CLI") {
        Some("gemini")
    } else if has("CURSOR_AGENT") {
        Some("cursor")
    } else if has("OPENCODE") {
        Some("opencode")
    } else if has("COPILOT_CLI") || has("COPILOT_AGENT_SESSION_ID") {
        Some("copilot")
    } else {
        None
    }
}

/// From the MCP client's `clientInfo.name`, which beats the environment (agents get launched from each
/// other's terminals and inherit their variables).
pub fn from_client_name(name: &str) -> Option<&'static str> {
    let n = name.to_ascii_lowercase();
    let has = |s: &str| n.contains(s);
    Some(if has("claude-code") || has("claude code") {
        CLAUDE_CODE
    } else if has("codex") {
        "codex"
    } else if has("cursor") {
        "cursor"
    } else if has("antigravity") || n == "agy" || n.starts_with("agy-") {
        AGY
    } else if has("gemini") {
        "gemini"
    } else if has("grok") {
        "grok"
    } else if has("opencode") {
        "opencode"
    } else if has("copilot") {
        "copilot"
    } else if n == "pi" || n.starts_with("pi-") || n.starts_with("pi ") {
        "pi"
    } else if n == "dsh" || n.starts_with("dsh-") {
        // DeepSeek Harness: its MCP client says `dsh-mcp-client`.
        "dsh"
    } else if n == "zcode" || n.starts_with("zcode-") || n.starts_with("zcode ") {
        "zcode"
    } else if has("reason") {
        "reason"
    } else if n == "amp" || n.starts_with("amp-") || n.starts_with("amp ") {
        "amp"
    } else if has("zed") {
        "zed"
    } else if has("devin") || has("windsurf") {
        "devin"
    } else if has("claude") {
        "claude-desktop"
    } else {
        return None;
    })
}

/// Agents that run one MCP server process for many sessions, so the session must come from each call.
pub fn multiplexed(agent: &str) -> bool {
    matches!(agent, "codex" | "opencode" | "cursor" | AGY)
}

/// Agents whose turn goes on when their stop hook hands them text (Claude Code's context, Cursor's follow-up, the
/// others' block: see `hook::format_for`).
pub fn stop_continues(agent: &str) -> bool {
    matches!(agent, CLAUDE_CODE | "cursor" | "codex" | "gemini" | "copilot" | "grok" | AGY)
}

/// The session id an agent exports to its MCP servers, if any. `REASON_NETWORK_SESSION` is set by our own pi extension.
/// Claude Code's is read from its session registry first: `/clear` starts a new conversation in the same process, and
/// the variable it gave us at start still names the old one.
pub fn env_session_id(agent: &str) -> Option<String> {
    if let Some(id) = crate::paths::env_var("SESSION").ok().filter(|s| !s.is_empty()) {
        return Some(id);
    }
    if agent == CLAUDE_CODE
        && let Some(id) = claude_pid().and_then(|pid| registry_session_id(&paths::claude_sessions(), pid))
    {
        return Some(id);
    }
    let var = match agent {
        CLAUDE_CODE => "CLAUDE_CODE_SESSION_ID",
        AGY => "ANTIGRAVITY_CONVERSATION_ID",
        "copilot" => "COPILOT_AGENT_SESSION_ID",
        "gemini" => "GEMINI_SESSION_ID",
        "codex" => "CODEX_THREAD_ID",
        "grok" => "GROK_SESSION_ID",
        "opencode" => "OPENCODE_SESSION_ID",
        _ => return None,
    };
    std::env::var(var).ok().filter(|s| !s.is_empty())
}

/// The session id carried in a tool call's `_meta`. Codex sends `sessionId` (the root thread, the same id its
/// hooks see) and `threadId` (which differs inside subagents); opencode V2 sends `ai.opencode/sessionID`.
pub fn meta_session_id(meta: &serde_json::Map<String, Value>) -> Option<String> {
    [
        "antigravity.google/root_conversation_id",
        "antigravity.google/conversation_id",
        "conversationId",
        "sessionId",
        "ai.opencode/sessionID",
        "threadId",
    ]
    .iter()
    .find_map(|k| meta.get(*k).and_then(Value::as_str))
    .filter(|s| !s.is_empty())
    .map(str::to_string)
}

/// Finds an executable on `PATH` or in the usual install places (a launchd/systemd daemon has a bare `PATH`). On
/// Windows that is `<name>.exe`, or the `<name>.cmd` npm installs.
pub fn find_bin(name: &str) -> Option<PathBuf> {
    if let Some(p) = crate::paths::env_var_os(&format!("{}_BIN", name.to_uppercase())) {
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    let home = paths::user_home();
    #[cfg(unix)]
    let extra = [
        home.join(".local/bin"),
        home.join(".bun/bin"),
        home.join(".npm-global/bin"),
        home.join(".cargo/bin"),
        home.join(".opencode/bin"),
        home.join(".volta/bin"),
        home.join(".asdf/shims"),
        home.join("Library/pnpm"),
        home.join(".local/share/pnpm"),
        home.join(".local/share/fnm/aliases/default/bin"),
        home.join("Library/Application Support/fnm/aliases/default/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/opt/local/bin"),
        PathBuf::from("/usr/bin"),
    ]
    .into_iter()
    // npm's global packages under nvm: each Node version's own, newest first.
    .chain(versions(&home.join(".nvm/versions/node")).into_iter().map(|v| v.join("bin")));
    #[cfg(windows)]
    let extra = [
        home.join(r".local\bin"),
        home.join(r"AppData\Local\agy\bin"),
        home.join(r"AppData\Roaming\npm"),
        home.join(r".bun\bin"),
    ];
    let exts: &[&str] = if cfg!(windows) { &[".exe", ".cmd"] } else { &[""] };
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(extra)
        .flat_map(|d| exts.iter().map(move |ext| d.join(format!("{name}{ext}"))))
        .find(|p| executable(p))
}

/// The folders in `dir` named for versions (`v22.11.0`), newest first.
#[cfg(unix)]
fn versions(dir: &Path) -> Vec<PathBuf> {
    let number = |p: &PathBuf| -> Vec<u64> {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default().trim_start_matches('v');
        name.split('.').map(|n| n.parse().unwrap_or(0)).collect()
    };
    let mut found: Vec<PathBuf> =
        std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    found.sort_by_key(|p| std::cmp::Reverse(number(p)));
    found
}

/// The `codex` to run for a Codex session whose agent is process `pid`: the very program running it, whichever way Codex
/// was installed (and without the Node wrapper npm puts on the `PATH`, which a service's bare `PATH` can't start), else
/// one on the `PATH` or in the usual places.
pub fn codex_bin(pid: Option<u32>) -> Option<PathBuf> {
    if crate::paths::env_var_os("CODEX_BIN").is_some() {
        return find_bin("codex");
    }
    running_codex_of(pid).or_else(|| find_bin("codex"))
}

/// Whether the `codex` at `bin` can resume a thread nothing has open to run what it queues there (`codex queue
/// --resume`, which Codex has since 0.166), as its help says: asked once for each build of it.
pub fn codex_queue_resumes(bin: &Path) -> bool {
    static SEEN: std::sync::Mutex<std::collections::BTreeMap<PathBuf, (Option<std::time::SystemTime>, bool)>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());
    let built = bin.metadata().and_then(|m| m.modified()).ok();
    if let Some((at, can)) = SEEN.lock().unwrap().get(bin)
        && *at == built
    {
        return *can;
    }
    let help = std::process::Command::new(bin)
        .args(["queue", "--help"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    let can = help.is_ok_and(|o| {
        let text = String::from_utf8_lossy(&o.stdout);
        o.status.success() && text.contains("codex queue") && text.contains("--resume")
    });
    SEEN.lock().unwrap().insert(bin.to_path_buf(), (built, can));
    can
}

/// The `codex` program process `pid` runs, if it is one.
pub fn running_codex_of(pid: Option<u32>) -> Option<PathBuf> {
    pid.and_then(util::process_exe).filter(|p| p.file_stem().is_some_and(|n| n == "codex") && executable(p))
}

#[cfg(unix)]
pub(crate) fn executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(windows)]
pub(crate) fn executable(p: &Path) -> bool {
    p.is_file()
}

/// The agent process behind a hook: our parent, skipping the shell some agents run hooks through.
pub fn hook_agent_pid() -> Option<u32> {
    let mut pid = util::parent_pid();
    for _ in 0..3 {
        let (ppid, name) = util::process(pid)?;
        if !matches!(name.as_str(), "sh" | "bash" | "zsh" | "fish" | "dash" | "ksh" | "cmd" | "powershell" | "pwsh") {
            return Some(pid);
        }
        pid = ppid;
    }
    Some(pid)
}

pub fn short(agent: &str) -> &str {
    match agent {
        CLAUDE_CODE | "claude-desktop" => "claude",
        "" => "agent",
        a => a,
    }
}

/// How people write the agent's name, for notes to senders.
pub fn label(agent: &str) -> &str {
    match agent {
        "codex" => "Codex",
        AGY => "AGY",
        "grok" => "Grok",
        "reason" => "Reason",
        a => a,
    }
}

/// `<repo-or-dir>-<agent>`, e.g. `api-claude`.
pub fn default_name(agent: &str, cwd: &str, git: &GitInfo) -> String {
    let dir = git.root.as_deref().unwrap_or(cwd);
    let base = util::slug(Path::new(dir).file_name().and_then(|n| n.to_str()).unwrap_or("home"));
    let base = if base.is_empty() { "home".into() } else { base };
    util::joined(&base, short(agent))
}

/// Whether the environment carries markers of a coding agent other than Claude Code.
fn other_agent_env() -> bool {
    [
        "CODEX_THREAD_ID",
        "CODEX_SESSION_ID",
        "GROK_SESSION_ID",
        "GROK_WORKSPACE_ROOT",
        "ANTIGRAVITY_AGENT",
        "ANTIGRAVITY_CONVERSATION_ID",
        "GEMINI_CLI",
        "CURSOR_AGENT",
        "OPENCODE",
        "COPILOT_CLI",
        "COPILOT_AGENT_SESSION_ID",
    ]
    .iter()
    .any(|k| std::env::var_os(k).is_some())
}

fn cwd_from(
    agent: Option<&str>,
    claude_project_dir: Option<&str>,
    current_dir: Option<String>,
    other_agent: bool,
) -> String {
    if agent == Some(CLAUDE_CODE)
        && !other_agent
        && let Some(dir) = claude_project_dir.filter(|s| !s.is_empty())
    {
        return dir.to_string();
    }
    current_dir.unwrap_or_else(|| "/".into())
}

fn agent_pid_from(agent: Option<&str>, claude_pid: Option<u32>, parent_pid: u32, other_agent: bool) -> u32 {
    if agent == Some(CLAUDE_CODE) && !other_agent { claude_pid.unwrap_or(parent_pid) } else { parent_pid }
}

/// Working directory for `agent`: `CLAUDE_PROJECT_DIR` only when running directly as Claude Code, else current dir.
pub fn cwd_for(agent: Option<&str>) -> String {
    let claude_dir = std::env::var("CLAUDE_PROJECT_DIR").ok();
    let current = std::env::current_dir().ok().map(|p| p.display().to_string());
    cwd_from(
        agent,
        claude_dir.as_deref(),
        current,
        agent.is_none() || (agent == Some(CLAUDE_CODE) && other_agent_env()),
    )
}

pub fn cwd() -> String {
    cwd_for(detect_env())
}

/// The agent process for `agent`: `CLAUDE_PID` only when running directly as Claude Code, else our parent.
pub fn agent_pid_for(agent: Option<&str>) -> u32 {
    let claude_pid = std::env::var("CLAUDE_PID").ok().and_then(|s| s.parse().ok());
    agent_pid_from(
        agent,
        claude_pid,
        util::parent_pid(),
        agent.is_none() || (agent == Some(CLAUDE_CODE) && other_agent_env()),
    )
}

/// The Claude Code process we run under, if any: the nearest of our ancestors (a shell or a launcher can sit between),
/// else `CLAUDE_PID`, whose entry in Claude Code's session registry names the conversation Claude Code started us in
/// (`CLAUDE_CODE_SESSION_ID`). Another's isn't ours: a headless Claude run from an interactive one's shell has no entry
/// of its own, and the entry above it is the other conversation's. Kept once found, and its entry followed from then
/// on (after `/clear` it names the new conversation). Not found, it is looked for again after a while (Claude Code may
/// not have written its entry yet), not on every call: each look can run `ps` for each ancestor.
pub fn claude_pid() -> Option<u32> {
    static PID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    if let Some(pid) = PID.get() {
        return Some(*pid);
    }
    // Our ancestors don't change: they are looked up once (each can take a `ps`), their entries each time.
    let chain = ancestors();
    let dir = paths::claude_sessions();
    let found = find_claude(
        chain.first().copied().unwrap_or_else(util::parent_pid),
        std::env::var("CLAUDE_CODE_SESSION_ID").ok().as_deref(),
        std::env::var("CLAUDE_PID").ok().and_then(|s| s.parse().ok()),
        |p| registry_session_id(&dir, p),
        |p| chain.iter().position(|a| *a == p).and_then(|i| chain.get(i + 1).copied()),
    );
    if let Some(pid) = found {
        let _ = PID.set(pid);
    }
    found
}

/// Our parent and its ancestors, a few levels up: found once.
fn ancestors() -> &'static [u32] {
    static CHAIN: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();
    CHAIN.get_or_init(|| {
        let mut chain = vec![util::parent_pid()];
        while chain.len() < 5 {
            let last = *chain.last().expect("never empty");
            match parent_of(last) {
                Some(p) if p > 1 && !chain.contains(&p) => chain.push(p),
                _ => break,
            }
        }
        chain
    })
}

/// The Claude Code process in conversation `given`: the nearest of `start` and its ancestors, else `claude_pid`, whose
/// registry entry (`entry`) names it. None without a conversation to match.
fn find_claude(
    start: u32,
    given: Option<&str>,
    claude_pid: Option<u32>,
    entry: impl Fn(u32) -> Option<String>,
    parent: impl Fn(u32) -> Option<u32>,
) -> Option<u32> {
    let given = given.filter(|g| !g.is_empty())?;
    let ours = |p: u32| entry(p).as_deref() == Some(given);
    registry_ancestor(start, ours, parent).or_else(|| claude_pid.filter(|p| ours(*p)))
}

/// The nearest of `pid` and its ancestors (a few levels up) that `has_entry`.
fn registry_ancestor(
    mut pid: u32,
    has_entry: impl Fn(u32) -> bool,
    parent: impl Fn(u32) -> Option<u32>,
) -> Option<u32> {
    for _ in 0..5 {
        if has_entry(pid) {
            return Some(pid);
        }
        match parent(pid) {
            Some(p) if p > 1 && p != pid => pid = p,
            _ => return None,
        }
    }
    None
}

/// A process's parent: from `/proc` on Linux, else as `ps` (or Windows) says.
fn parent_of(pid: u32) -> Option<u32> {
    #[cfg(target_os = "linux")]
    return stat_parent(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?);
    #[cfg(not(target_os = "linux"))]
    return util::process(pid).map(|(parent, _)| parent);
}

/// The parent pid in a `/proc/<pid>/stat` line: `<pid> (<name>) <state> <ppid> …`, where the name can hold spaces and
/// parentheses of its own.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn stat_parent(stat: &str) -> Option<u32> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

/// The conversation Claude Code process `pid` is in now, from its registry entry.
fn registry_session_id(dir: &Path, pid: u32) -> Option<String> {
    let s: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(format!("{pid}.json"))).ok()?).ok()?;
    s["sessionId"].as_str().filter(|id| !id.is_empty()).map(str::to_string)
}

/// The inbox socket of the Claude Code session that spawned us. Posting a `user` frame there puts the text in
/// the conversation between tool calls, or starts a turn if the session is idle.
#[derive(Debug, Clone)]
pub struct ClaudeSocket {
    pub path: PathBuf,
    pub token: Option<String>,
}

/// The inbox of the Claude Code session we serve: the one Claude Code gave us (`CLAUDE_CODE_MESSAGING_SOCKET`, which it
/// sets once its inbox listens, having dropped any it inherited), else the one named by the registry entry of the
/// process in our conversation (`claude_pid`). Never another's: a headless Claude run from another's shell has no entry,
/// and a `CLAUDE_PID` it inherited would be the other session's. Then nothing is pushed, and mail waits for
/// `check_inbox`.
pub fn claude_socket() -> Option<ClaudeSocket> {
    let token = std::env::var("CLAUDE_CODE_MESSAGING_TOKEN").ok().filter(|s| !s.is_empty());
    if let Some(path) = std::env::var_os("CLAUDE_CODE_MESSAGING_SOCKET").filter(|p| !p.is_empty()) {
        return Some(ClaudeSocket { path: path.into(), token });
    }
    let pid = claude_pid()?;
    socket_of(&paths::claude_sessions(), pid, None, token, crate::hosts::claude::peer_token)
}

/// The inbox Claude Code process `pid`'s registry entry names, with its token: the one we were given, when that is for
/// this very inbox, else what Claude Code keeps for its peers.
fn socket_of(
    dir: &Path,
    pid: u32,
    given: Option<PathBuf>,
    given_token: Option<String>,
    peer_token: impl Fn(u32) -> Option<String>,
) -> Option<ClaudeSocket> {
    let s: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(format!("{pid}.json"))).ok()?).ok()?;
    let path = PathBuf::from(s["messagingSocketPath"].as_str().filter(|p| !p.is_empty())?);
    let token = given_token.filter(|_| given.as_deref() == Some(path.as_path())).or_else(|| peer_token(pid));
    Some(ClaudeSocket { path, token })
}

pub fn post_to_claude(sock: &ClaudeSocket, text: &str) -> std::io::Result<()> {
    let mut c = open_inbox(&sock.path)?;
    if let Some(t) = &sock.token {
        writeln!(c, "{}", json!({ "type": "auth", "token": t }))?;
    }
    writeln!(c, "{}", json!({ "type": "user", "message": { "role": "user", "content": text } }))?;
    c.flush()
}

#[cfg(unix)]
fn open_inbox(path: &Path) -> std::io::Result<std::os::unix::net::UnixStream> {
    let c = std::os::unix::net::UnixStream::connect(path)?;
    c.set_write_timeout(Some(std::time::Duration::from_secs(5)))?;
    Ok(c)
}

/// On Windows the session's inbox is a named pipe, which opens like a file.
#[cfg(windows)]
fn open_inbox(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().read(true).write(true).open(path)
}

/// A program named `codex` that runs until killed, as a Codex session's agent process: a copy of `sleep` (`ping` on
/// Windows).
#[cfg(test)]
pub(crate) fn running_codex() -> (std::process::Child, PathBuf) {
    #[cfg(unix)]
    let (program, name, args) = ("/bin/sleep", "codex", &["60"][..]);
    #[cfg(windows)]
    let (program, name, args) = (r"C:\Windows\System32\PING.EXE", "codex.exe", &["-n", "60", "127.0.0.1"][..]);
    let dir = std::env::temp_dir().join(format!("reason-network-codex-{}", ulid::Ulid::generate()));
    std::fs::create_dir_all(&dir).unwrap();
    let codex = dir.join(name);
    // Written by a child: a file this process has open for writing, which a test forking at that moment
    // holds open until its exec, can't be run (ETXTBSY).
    #[cfg(unix)]
    {
        let copied = std::process::Command::new("cp").arg(program).arg(&codex).status().unwrap();
        assert!(copied.success());
    }
    #[cfg(windows)]
    std::fs::copy(program, &codex).unwrap();
    let child = std::process::Command::new(&codex).args(args).stdout(std::process::Stdio::null()).spawn().unwrap();
    // Until it runs as itself (not the test, which forked it). A new program's first run can take seconds on macOS,
    // which checks it first, while a test run starts many.
    for _ in 0..4000 {
        if util::process_exe(child.id()).is_some_and(|p| p.file_name() == codex.file_name()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    (child, codex.canonicalize().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_codex_to_run_is_the_program_running_the_session() {
        let (mut child, codex) = running_codex();
        let found = codex_bin(Some(child.id())).and_then(|p| p.canonicalize().ok());
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(found, Some(codex));
        // A process that isn't Codex's isn't taken for it.
        let me = std::env::current_exe().unwrap();
        assert_ne!(codex_bin(Some(std::process::id())), Some(me));
    }

    #[cfg(unix)]
    #[test]
    fn node_versions_are_looked_in_newest_first() {
        let dir = std::env::temp_dir().join(format!("reason-network-nvm-{}", ulid::Ulid::generate()));
        for v in ["v9.11.2", "v22.11.0", "v18.20.4"] {
            std::fs::create_dir_all(dir.join(v)).unwrap();
        }
        let names: Vec<String> =
            versions(&dir).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["v22.11.0", "v18.20.4", "v9.11.2"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn client_names() {
        assert_eq!(from_client_name("claude-code"), Some(CLAUDE_CODE));
        assert_eq!(from_client_name("codex-mcp-client"), Some("codex"));
        assert_eq!(from_client_name("cursor-vscode"), Some("cursor"));
        assert_eq!(from_client_name("gemini-cli-mcp-client"), Some("gemini"));
        // grok names its client after the server, so this one also contains "reason".
        assert_eq!(from_client_name("grok-shell-reason-network"), Some("grok"));
        assert_eq!(from_client_name("dsh-mcp-client"), Some("dsh"));
        assert_eq!(from_client_name("ashdsh"), None);
        assert_eq!(from_client_name("ZCode"), Some("zcode"));
        assert_eq!(from_client_name("zcode-mcp-client"), Some("zcode"));
        assert_eq!(from_client_name("not-zcode"), None);
        assert_eq!(from_client_name("claude-ai"), Some("claude-desktop"));
        assert_eq!(from_client_name("example-client"), None);
    }

    #[test]
    fn claude_codes_registry_names_the_conversation_its_process_is_in_now() {
        let dir = std::env::temp_dir().join(format!("reason-network-claude-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        // After `/clear`, the same process is in a new conversation.
        std::fs::write(dir.join("4242.json"), r#"{"pid":4242,"sessionId":"after-clear","kind":"interactive"}"#)
            .unwrap();
        std::fs::write(dir.join("4343.json"), r#"{"pid":4343,"sessionId":""}"#).unwrap();
        assert_eq!(registry_session_id(&dir, 4242).as_deref(), Some("after-clear"));
        assert_eq!(registry_session_id(&dir, 4343), None);
        assert_eq!(registry_session_id(&dir, 4444), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_claude_process_is_the_nearest_ancestor_with_a_registry_entry() {
        // 900 (us) ← 800 (a shell) ← 700 (Claude Code, with an entry) ← 600 (another Claude Code, with one) ← 1.
        let parent = |p: u32| match p {
            900 => Some(800),
            800 => Some(700),
            700 => Some(600),
            600 => Some(1),
            _ => None,
        };
        assert_eq!(registry_ancestor(900, |p| p == 700 || p == 600, parent), Some(700));
        assert_eq!(registry_ancestor(900, |p| p == 600, parent), Some(600));
        assert_eq!(registry_ancestor(900, |_| false, parent), None);
        // Not past init, nor round a loop.
        assert_eq!(registry_ancestor(900, |p| p == 1, parent), None);
        assert_eq!(registry_ancestor(5, |_| false, |_| Some(5)), None);
    }

    #[test]
    fn the_claude_process_is_the_one_whose_entry_names_our_conversation() {
        // 900 (us) ← 800 (a headless Claude, no entry) ← 700 (an interactive Claude, in `outer`) ← 1.
        let parent = |p: u32| match p {
            900 => Some(800),
            800 => Some(700),
            700 => Some(1),
            _ => None,
        };
        let entry = |p: u32| (p == 700).then(|| "outer".to_string());
        // The headless Claude's server, started in `inner`: not the interactive one's, by walking up or by CLAUDE_PID.
        assert_eq!(find_claude(900, Some("inner"), None, entry, parent), None);
        assert_eq!(find_claude(900, Some("inner"), Some(700), entry, parent), None);
        // The interactive one's own server.
        assert_eq!(find_claude(900, Some("outer"), None, entry, parent), Some(700));
        assert_eq!(find_claude(5, Some("outer"), Some(700), entry, |_| None), Some(700));
        // Nothing to match by.
        assert_eq!(find_claude(900, None, Some(700), entry, parent), None);
    }

    #[test]
    fn a_headless_claude_pushes_nothing_into_the_session_it_was_run_from() {
        let dir = std::env::temp_dir().join(format!("reason-network-claude-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        // The interactive Claude (700, in `outer`) and its inbox, which a headless Claude it runs (no entry, in
        // `inner`) may have inherited, with CLAUDE_PID=700.
        std::fs::write(
            dir.join("700.json"),
            r#"{"pid":700,"sessionId":"outer","messagingSocketPath":"/run/outer.sock"}"#,
        )
        .unwrap();
        let entry = |p: u32| registry_session_id(&dir, p);
        let parent = |p: u32| match p {
            900 => Some(800),
            800 => Some(700),
            _ => None,
        };
        // The headless one's server finds no process of its own: no inbox, whatever it inherited.
        assert_eq!(find_claude(900, Some("inner"), Some(700), entry, parent), None);
        // The interactive one's server gets its own inbox, with the token it was given for it.
        let pid = find_claude(900, Some("outer"), None, entry, parent).unwrap();
        let none = |_| None;
        let s = socket_of(&dir, pid, Some("/run/outer.sock".into()), Some("t".into()), none).unwrap();
        assert_eq!((s.path, s.token.as_deref()), (PathBuf::from("/run/outer.sock"), Some("t")));
        // A token that came with another inbox isn't this one's.
        let s = socket_of(&dir, pid, Some("/run/other.sock".into()), Some("t".into()), none).unwrap();
        assert_eq!(s.token, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_parent_is_read_from_proc_stat() {
        assert_eq!(stat_parent("4242 (claude) S 4100 4242 4100 0 -1 4194560"), Some(4100));
        assert_eq!(stat_parent("4242 (node (my) ) app) R 77 1 1"), Some(77));
        assert_eq!(stat_parent("garbage"), None);
    }

    #[test]
    fn names() {
        let git = GitInfo { root: Some("/Users/alex/src/API".into()), ..Default::default() };
        assert_eq!(default_name(CLAUDE_CODE, "/Users/alex/src/API/web", &git), "api-claude");
        assert_eq!(default_name("codex", "/tmp/My Thing", &GitInfo::default()), "my-thing-codex");
        assert_eq!(default_name(AGY, "/Users/alex/src/API/web", &git), "api-agy");
    }

    #[test]
    fn agy_identity_and_metadata() {
        assert_eq!(from_client_name("antigravity-client"), Some(AGY));
        assert_eq!(from_client_name("agy"), Some(AGY));
        assert_eq!(from_client_name("agy-cli"), Some(AGY));
        assert_eq!(from_client_name("gemini-cli"), Some("gemini"));
        assert!(multiplexed(AGY));
        assert!(stop_continues(AGY));
        assert_eq!(label(AGY), "AGY");

        // Subagents include both root_conversation_id and conversation_id; root wins.
        let mut meta = serde_json::Map::new();
        meta.insert("antigravity.google/conversation_id".into(), Value::String("child-id".into()));
        meta.insert("antigravity.google/root_conversation_id".into(), Value::String("root-id".into()));
        assert_eq!(meta_session_id(&meta).as_deref(), Some("root-id"));

        meta.remove("antigravity.google/root_conversation_id");
        assert_eq!(meta_session_id(&meta).as_deref(), Some("child-id"));
    }

    #[test]
    fn cwd_and_agent_pid_ignore_claude_env_outside_claude_code() {
        // Direct Claude Code session (no nested agent markers) still honors CLAUDE_PROJECT_DIR and CLAUDE_PID.
        assert_eq!(
            cwd_from(Some(CLAUDE_CODE), Some("/outer/claude"), Some("/work/sub".into()), false),
            "/outer/claude"
        );
        assert_eq!(agent_pid_from(Some(CLAUDE_CODE), Some(700), 900, false), 700);

        // AGY, Codex, unknown shells, or nested agents launched from Claude Code must never inherit Claude's dir/pid.
        for (agent, other) in [(Some(AGY), false), (Some("codex"), false), (None, true), (Some(CLAUDE_CODE), true)] {
            assert_eq!(
                cwd_from(agent, Some("/outer/claude"), Some("/work/inner".into()), other),
                "/work/inner",
                "agent={agent:?} other={other}"
            );
            assert_eq!(agent_pid_from(agent, Some(700), 900, other), 900, "agent={agent:?} other={other}");
        }
    }
}
