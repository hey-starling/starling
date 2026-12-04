//! Where Reason Network keeps its state: `~/.peerly`, or `REASON_NETWORK_HOME` (handy for running two "machines" side
//! by side). On Windows, `~` is the profile folder.
//!
//! Earlier builds kept it in `~/.reason/network` (the previous home), the folder of the upstream engine (Reason
//! Machines' reason-network, which the Reason CLI keeps in `~/.reason/bin`): two engines on one folder have one
//! identity, one lock and one socket between them. [`migrate`] moves it here once when it is this engine's
//! ([`previous_is_ours`]), with the daemon that holds it stopped; the upstream engine's stays where it is. Builds before
//! 0.10.1 kept it in `~/.<LEGACY_NAME>` (or `TINCAN_HOME`) as `<LEGACY_NAME>.db` and `.sock`, which moves to the previous
//! home first. Until a move has happened, every path below still names the state where it is, so a machine never loses
//! its team.

use crate::LEGACY_NAME;
use std::path::{Path, PathBuf};

pub fn user_home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// A setting from the environment: `STARLING_<name>`, falling back to `REASON_NETWORK_<name>` and earlier builds.
pub fn env_var(name: &str) -> Result<String, std::env::VarError> {
    std::env::var(format!("STARLING_{name}"))
        .or_else(|_| std::env::var(format!("REASON_NETWORK_{name}")))
        .or_else(|_| std::env::var(legacy_env(name)))
}

pub fn env_var_os(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(format!("STARLING_{name}"))
        .or_else(|| std::env::var_os(format!("REASON_NETWORK_{name}")))
        .or_else(|| std::env::var_os(legacy_env(name)))
}

fn legacy_env(name: &str) -> String {
    format!("{}_{name}", LEGACY_NAME.to_uppercase())
}

/// The upstream engine's login service, which this engine's ran as too while they shared the previous home.
pub const PREVIOUS_SERVICE: &str = "com.reasonmachines.network";

fn default_home_in(user: &Path) -> PathBuf {
    user.join(".starling")
}

fn previous_home_in(user: &Path) -> PathBuf {
    user.join(".reason").join("network")
}

fn legacy_home() -> PathBuf {
    user_home().join(format!(".{LEGACY_NAME}"))
}

pub fn home() -> PathBuf {
    if let Some(h) = env_var_os("HOME") {
        return h.into();
    }
    home_in(&user_home(), &legacy_home())
}

/// One logical node's persistent files. Shared hosts pass this explicitly; environment variables stay process-wide.
#[derive(Clone)]
pub(crate) struct State {
    pub home: PathBuf,
}

impl State {
    pub fn new(home: PathBuf) -> Self {
        Self { home }
    }

    pub fn current() -> Self {
        Self::new(home())
    }

    pub fn config(&self) -> PathBuf {
        self.home.join("config.toml")
    }

    pub fn db(&self) -> PathBuf {
        self.home.join(format!("{}.db", stem(&self.home)))
    }

    pub fn inbox(&self) -> PathBuf {
        self.home.join("inbox")
    }

    pub fn route(&self) -> PathBuf {
        self.home.join("relay-proxy")
    }

    /// Isolated empty workspace for projectless desk receptions when no project is registered here.
    pub fn no_project(&self) -> PathBuf {
        self.home.join("no-project")
    }
}

pub(crate) fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    let mut dir = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
    dir.recursive(true).create(path)
}

/// Where the state is, for the user's home folder `user`: here once it has a team, else where an earlier build left it
/// (the previous home only when it is this engine's).
fn home_in(user: &Path, legacy: &Path) -> PathBuf {
    let home = default_home_in(user);
    if has_db(&home) {
        return home;
    }
    let previous = previous_home_in(user);
    if has_db(&previous) {
        return if previous_is_ours(user) { previous } else { home };
    }
    if has_db(legacy) { legacy.to_path_buf() } else { home }
}

/// Whether the state in the previous home is this engine's: unless the upstream engine runs it. That is the Reason
/// CLI's (in `~/.reason/bin`) when the login service of that home runs it, or, with no such service (none we read on
/// Windows), when the Reason CLI's engine is installed.
fn previous_is_ours(user: &Path) -> bool {
    let cli = user.join(".reason").join("bin");
    #[cfg(unix)]
    if let Ok(service) = std::fs::read_to_string(service_file_in(user, PREVIOUS_SERVICE)) {
        return !service.contains(&cli.display().to_string());
    }
    !cli.join(format!("reason-network{}", std::env::consts::EXE_SUFFIX)).exists()
}

/// Whether the state is still in the previous home, waiting to move here.
#[cfg(unix)]
pub fn previous_pending() -> bool {
    env_var_os("HOME").is_none() && home() == previous_home_in(&user_home())
}

/// The file of the login service `label`: a launchd agent on macOS, a systemd user unit elsewhere.
#[cfg(unix)]
pub fn service_file(label: &str) -> PathBuf {
    service_file_in(&user_home(), label)
}

#[cfg(unix)]
fn service_file_in(user: &Path, label: &str) -> PathBuf {
    if cfg!(target_os = "macos") {
        user.join(format!("Library/LaunchAgents/{label}.plist"))
    } else {
        user.join(format!(".config/systemd/user/{label}.service"))
    }
}

fn has_db(home: &Path) -> bool {
    home.join("network.db").exists() || home.join(format!("{LEGACY_NAME}.db")).exists()
}

/// What the state files are called in `home`: `network`, or the old name while they haven't been moved.
fn stem(home: &Path) -> &'static str {
    if !home.join("network.db").exists() && home.join(format!("{LEGACY_NAME}.db")).exists() {
        LEGACY_NAME
    } else {
        "network"
    }
}

/// `~/.peerly/network.sock`, unless that is too long for a Unix socket address (104 bytes on macOS): then a
/// short path in a private `/tmp/reason-network-<uid>` directory, derived from the home directory so every client
/// agrees on it.
#[cfg(unix)]
pub fn socket() -> PathBuf {
    socket_in(&home())
}

#[cfg(unix)]
fn socket_in(home: &Path) -> PathBuf {
    let stem = stem(home);
    let path = home.join(format!("{stem}.sock"));
    if path.as_os_str().len() < 100 {
        return path;
    }
    short_dir(stem).join(format!("{:016x}.sock", hash(&path)))
}

/// A named pipe, named for the home directory so every client agrees on it.
#[cfg(windows)]
pub fn socket() -> PathBuf {
    pipe_in(&home())
}

/// Named for the directory as Windows knows it, not as it was spelled: `C:/Users/alex/.reason/network` and
/// `c:\users\alex\.reason\network\` are one directory, with one lock file, so they must be one pipe. (Before the
/// directory exists, as spelled; the daemon creating it names the pipe by what it then finds.)
#[cfg(windows)]
fn pipe_in(home: &Path) -> PathBuf {
    let stem = if stem(home) == LEGACY_NAME { LEGACY_NAME } else { "reason-network" };
    let dir = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    let dir = dir.to_str().and_then(|s| s.strip_prefix(r"\\?\")).map_or(dir.clone(), PathBuf::from);
    PathBuf::from(format!(r"\\.\pipe\{stem}-{:016x}", hash(&dir)))
}

/// FNV-1a: stable across builds, unlike `DefaultHasher`.
fn hash(path: &Path) -> u64 {
    path.as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf29ce484222325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

#[cfg(unix)]
fn short_dir(stem: &str) -> PathBuf {
    let name = if stem == LEGACY_NAME { LEGACY_NAME } else { "reason-network" };
    PathBuf::from(format!("/tmp/{name}-{}", unsafe { libc::getuid() }))
}

/// Moves state an earlier build left under the old names (see the module docs), once. Every command runs it first;
/// it costs a stat or two when there is nothing to move. One process moves while the others wait for it, and anything
/// that goes wrong leaves the old state in place, where [`home`] keeps finding it, to be moved next time.
pub fn migrate() {
    #[cfg(unix)]
    let _ = migrate_unix();
}

#[cfg(unix)]
fn migrate_unix() -> std::io::Result<()> {
    let explicit = env_var_os("HOME").map(PathBuf::from);
    from_legacy(explicit.as_deref())?;
    if explicit.is_none() {
        from_previous(&user_home())?;
    }
    Ok(())
}

/// tincan's state, into the previous home (or the explicit one).
#[cfg(unix)]
fn from_legacy(explicit: Option<&Path>) -> std::io::Result<()> {
    let to = explicit.map_or_else(|| previous_home_in(&user_home()), Path::to_path_buf);
    let legacy = legacy_home();
    // The old folder itself (not the link left in its place), holding a team this folder doesn't have yet.
    let folder = || {
        explicit.is_none()
            && std::fs::symlink_metadata(&legacy).is_ok_and(|m| m.is_dir())
            && legacy.join(format!("{LEGACY_NAME}.db")).exists()
            && !has_db(&to)
    };
    let files = || stem(&to) == LEGACY_NAME;
    if !folder() && !files() {
        return Ok(());
    }
    let dir = user_home().join(".reason");
    std::fs::create_dir_all(&dir)?;
    let Some(_moving) = crate::util::lock(&dir.join(".network-move.lock"), true)? else { return Ok(()) };
    if folder() {
        stop_daemon_in(&legacy)?;
        // A folder in the way holds no team (`folder` checked): only an empty one goes, anything else stops the move.
        let _ = std::fs::remove_dir(&to);
        std::fs::rename(&legacy, &to)?;
    }
    if files() {
        stop_daemon_in(&to)?;
        // Folding the write-ahead log into the database first makes the move one rename.
        let old = to.join(format!("{LEGACY_NAME}.db"));
        rusqlite::Connection::open(&old)
            .and_then(|db| db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())))
            .map_err(std::io::Error::other)?;
        std::fs::rename(&old, to.join("network.db"))?;
        for leftover in ["db-wal", "db-shm", "sock"] {
            let _ = std::fs::remove_file(to.join(format!("{LEGACY_NAME}.{leftover}")));
        }
        // The earlier build's log talks about its own names; the moved state starts a fresh one.
        let _ = std::fs::remove_file(to.join("daemon.log"));
    }
    // Agent sessions opened before the update keep running the earlier build's MCP server, which looks for the old
    // folder (and the daemon's service may still log into it): a link there keeps them working until they restart.
    if explicit.is_none() && !legacy.exists() && to.is_dir() {
        let _ = std::fs::remove_dir(&legacy);
        let _ = std::os::unix::fs::symlink(&to, &legacy);
    }
    Ok(())
}

/// The previous home, here when it is this engine's (see the module docs). The whole folder moves in one rename, once
/// the daemon holding it has stopped. The upstream engine's is left as it is.
#[cfg(unix)]
fn from_previous(user: &Path) -> std::io::Result<()> {
    let (from, to) = (previous_home_in(user), default_home_in(user));
    let waiting = || has_db(&from) && !has_db(&to) && previous_is_ours(user);
    if !waiting() {
        return Ok(());
    }
    let Some(_moving) = crate::util::lock(&user.join(".reason").join(".network-move.lock"), true)? else {
        return Ok(());
    };
    if !waiting() {
        return Ok(());
    }
    stop_daemon_in(&from)?;
    // A folder in the way holds no team (`waiting` checked): only an empty one goes, anything else stops the move.
    let _ = std::fs::remove_dir(&to);
    std::fs::rename(&from, &to)?;
    link_previous_socket(&from, &to);
    Ok(())
}

/// Agent sessions opened before the move keep running the earlier build's MCP server, which looks for the daemon in
/// the previous home: a link to its socket there keeps them working until they restart. It goes a week later
/// ([`forget_previous_socket`]): until then, the upstream engine's clients would find our daemon there too.
#[cfg(unix)]
fn link_previous_socket(from: &Path, to: &Path) {
    use std::os::unix::fs::DirBuilderExt;
    let old = from.join("network.sock");
    if socket_in(from) != old || std::fs::DirBuilder::new().mode(0o700).create(from).is_err() {
        return;
    }
    let _ = std::os::unix::fs::symlink(socket_in(to), old);
}

/// Takes away the link [`link_previous_socket`] left, once it is a week old: the previous home is the upstream
/// engine's alone from then on. The daemon runs it as it starts.
#[cfg(unix)]
pub fn forget_previous_socket() {
    if env_var_os("HOME").is_none() {
        forget_previous_socket_in(&user_home(), &socket(), std::time::Duration::from_secs(7 * 24 * 3600));
    }
}

#[cfg(unix)]
fn forget_previous_socket_in(user: &Path, ours: &Path, after: std::time::Duration) {
    let from = previous_home_in(user);
    let link = from.join("network.sock");
    let old = std::fs::symlink_metadata(&link).is_ok_and(|m| {
        m.file_type().is_symlink() && m.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age >= after)
    });
    if old && std::fs::read_link(&link).is_ok_and(|to| to == ours) {
        let _ = std::fs::remove_file(&link);
        // Gone with it, when nothing else is there.
        let _ = std::fs::remove_dir(&from);
    }
}

/// For the same sessions, the socket under its old name too.
#[cfg(unix)]
pub fn link_legacy_socket(sock: &Path) {
    if sock.file_name().is_some_and(|n| n == "network.sock") {
        let old = sock.with_file_name(format!("{LEGACY_NAME}.sock"));
        let _ = std::fs::remove_file(&old);
        let _ = std::os::unix::fs::symlink("network.sock", old);
    }
}

/// Asks the daemon holding `home` (an earlier build, on the old names) to exit, and waits until it has.
#[cfg(unix)]
fn stop_daemon_in(home: &Path) -> std::io::Result<()> {
    use std::io::Write;
    let lock = home.join("daemon.lock");
    if !crate::util::locked(&lock) {
        return Ok(());
    }
    if let Ok(mut s) = std::os::unix::net::UnixStream::connect(socket_in(home)) {
        let _ = s.write_all(b"{\"id\":1,\"op\":\"shutdown\"}\n");
    }
    for _ in 0..100 {
        if !crate::util::locked(&lock) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err(std::io::Error::other("the daemon on the old state didn't stop"))
}

/// Makes sure the socket's directory exists and that nobody else can get at it.
#[cfg(unix)]
pub fn ensure_socket_dir() -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let dir = socket().parent().map(PathBuf::from).unwrap_or_else(home);
    if dir != short_dir("network") && dir != short_dir(LEGACY_NAME) {
        return ensure_home();
    }
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    let meta = std::fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::getuid() } || meta.mode() & 0o077 != 0 {
        return Err(std::io::Error::other(format!("{} is not a private directory of yours; remove it", dir.display())));
    }
    Ok(())
}

pub fn db() -> PathBuf {
    State::current().db()
}

pub fn config() -> PathBuf {
    home().join("config.toml")
}

pub fn log() -> PathBuf {
    home().join("daemon.log")
}

/// Files that came with messages, one folder per message.
pub fn inbox() -> PathBuf {
    State::current().inbox()
}

/// Where the bytes of files on their way are kept, by their hash (`files`).
pub fn blobs() -> PathBuf {
    inbox().join(crate::files::BLOBS)
}

pub fn lock() -> PathBuf {
    home().join("daemon.lock")
}

/// Claude Code's own directory (`CLAUDE_CONFIG_DIR`, else `~/.claude`).
pub fn claude_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| user_home().join(".claude"))
}

/// Claude Code's settings and state file (`.claude.json` in `CLAUDE_CONFIG_DIR`, else in the home folder).
pub fn claude_json() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map_or_else(|| user_home().join(".claude.json"), |d| PathBuf::from(d).join(".claude.json"))
}

/// Shared Gemini / Antigravity root directory (`REASON_NETWORK_GEMINI_HOME`, else `GEMINI_CLI_HOME`, else `~/.gemini`).
pub fn gemini_dir() -> PathBuf {
    env_var_os("GEMINI_HOME")
        .or_else(|| std::env::var_os("GEMINI_CLI_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".gemini"))
}

/// Antigravity's shared config directory (`~/.gemini/config`), holding `mcp_config.json`, `hooks.json`, `skills/`, and
/// `projects/`.
pub fn agy_config_dir() -> PathBuf {
    gemini_dir().join("config")
}

/// Antigravity's runtime state directories, Desktop App first then CLI (`antigravity`, `antigravity-cli`).
pub fn agy_data_dirs() -> [PathBuf; 2] {
    let root = gemini_dir();
    [root.join("antigravity"), root.join("antigravity-cli")]
}

/// Claude Code's registry of live sessions, one `<pid>.json` per session.
pub fn claude_sessions() -> PathBuf {
    claude_dir().join("sessions")
}

/// Where Claude's desktop app keeps its Code conversations: `<account>/<org>/local_<id>.json` each. Tests keep their own.
#[cfg_attr(test, allow(dead_code))]
pub fn claude_desktop_sessions() -> PathBuf {
    user_home().join("Library/Application Support/Claude/claude-code-sessions")
}

/// Where Claude's desktop app keeps its session presets, the projects it starts its Code sessions in.
pub fn claude_desktop_presets() -> PathBuf {
    user_home().join("Library/Application Support/Claude/ccd-session-presets.json")
}

/// Only for you: mode 0700 (on Windows, the profile folder already is).
pub fn ensure_home() -> std::io::Result<()> {
    let mut dir = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
    dir.recursive(true).create(home())
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;

    /// A user's home folder of its own, short enough for a socket in it.
    #[cfg(unix)]
    fn user() -> PathBuf {
        let d = PathBuf::from("/tmp").join(format!("rn-paths-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[cfg(unix)]
    fn team_in(home: &Path) {
        std::fs::create_dir_all(home).unwrap();
        std::fs::write(home.join("network.db"), "").unwrap();
        std::fs::write(home.join("machine.key"), "key").unwrap();
    }

    #[cfg(unix)]
    fn previous_service(user: &Path, exe: &str) {
        let file = service_file_in(user, PREVIOUS_SERVICE);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, format!("<string>{exe}</string><string>daemon</string>")).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn the_previous_home_is_ours_unless_the_reason_cli_engine_runs_it() {
        let user = user();
        let (home, previous, legacy) = (user.join(".starling"), previous_home_in(&user), user.join(".tincan"));
        assert_eq!(home_in(&user, &legacy), home, "a machine with nothing yet starts here");
        team_in(&previous);
        assert_eq!(home_in(&user, &legacy), previous, "no service, no Reason CLI engine: our state, not moved yet");
        previous_service(&user, &format!("{}/.local/bin/reason-network", user.display()));
        assert_eq!(home_in(&user, &legacy), previous, "its service runs this engine");
        previous_service(&user, &format!("{}/.reason/bin/reason-network", user.display()));
        assert_eq!(home_in(&user, &legacy), home, "its service runs the Reason CLI's engine: the upstream engine's");
        std::fs::remove_file(service_file_in(&user, PREVIOUS_SERVICE)).unwrap();
        std::fs::create_dir_all(user.join(".reason/bin")).unwrap();
        std::fs::write(user.join(".reason/bin/reason-network"), "").unwrap();
        assert_eq!(home_in(&user, &legacy), home, "no service, and the Reason CLI's engine is installed");
        team_in(&home);
        std::fs::remove_dir_all(user.join(".reason/bin")).unwrap();
        assert_eq!(home_in(&user, &legacy), home, "once here, here");
        let _ = std::fs::remove_dir_all(&user);
    }

    #[test]
    #[cfg(unix)]
    fn our_previous_home_moves_here_whole_and_leaves_a_link_to_our_socket() {
        let user = user();
        let (home, previous) = (user.join(".starling"), previous_home_in(&user));
        team_in(&previous);
        std::fs::create_dir_all(previous.join("claude-plugin")).unwrap();
        from_previous(&user).unwrap();
        assert_eq!(std::fs::read_to_string(home.join("machine.key")).unwrap(), "key");
        assert!(home.join("network.db").exists() && home.join("claude-plugin").is_dir());
        assert!(!has_db(&previous), "nothing of the team is left there");
        assert_eq!(std::fs::read_link(previous.join("network.sock")).unwrap(), socket_in(&home));
        assert_eq!(home_in(&user, &user.join(".tincan")), home);
        from_previous(&user).unwrap();
        assert_eq!(std::fs::read_to_string(home.join("machine.key")).unwrap(), "key", "once");
        let _ = std::fs::remove_dir_all(&user);
    }

    #[test]
    #[cfg(unix)]
    fn the_upstream_engines_home_stays_where_it_is() {
        let user = user();
        team_in(&previous_home_in(&user));
        previous_service(&user, &format!("{}/.reason/bin/reason-network", user.display()));
        from_previous(&user).unwrap();
        assert!(has_db(&previous_home_in(&user)));
        assert!(!user.join(".starling").exists());
        let _ = std::fs::remove_dir_all(&user);
    }

    #[test]
    #[cfg(unix)]
    fn the_link_to_our_socket_goes_once_it_is_old_and_only_ours() {
        let user = user();
        let previous = previous_home_in(&user);
        std::fs::create_dir_all(&previous).unwrap();
        let ours = user.join(".starling/network.sock");
        std::os::unix::fs::symlink(&ours, previous.join("network.sock")).unwrap();
        forget_previous_socket_in(&user, &ours, std::time::Duration::from_secs(3600));
        assert!(std::fs::symlink_metadata(previous.join("network.sock")).is_ok(), "kept while it is new");
        forget_previous_socket_in(&user, &user.join("elsewhere.sock"), std::time::Duration::ZERO);
        assert!(std::fs::symlink_metadata(previous.join("network.sock")).is_ok(), "a link elsewhere isn't ours");
        forget_previous_socket_in(&user, &ours, std::time::Duration::ZERO);
        assert!(!previous.exists(), "gone, with the folder it was alone in");
        let _ = std::fs::remove_dir_all(&user);
    }

    #[test]
    #[cfg(windows)]
    fn every_spelling_of_the_home_names_one_pipe() {
        let dir = std::env::temp_dir().join(format!("reason-network-home-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let spelled = dir.to_str().unwrap();
        let slashes = spelled.replace('\\', "/");
        let shouting = format!("{}\\", spelled.to_uppercase());
        assert_eq!(super::pipe_in(&dir), super::pipe_in(std::path::Path::new(&slashes)));
        assert_eq!(super::pipe_in(&dir), super::pipe_in(std::path::Path::new(&shouting)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
