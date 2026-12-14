//! The per-machine daemon: knows the live sessions here, talks to teammates' daemons, routes messages, keeps
//! mailboxes. Split by concern: `sessions` (who is running here), `directory` (who is where, and resolving
//! addresses), `mail` (sending, receiving, delivering), `teamops` (membership and the network).

mod addresses;
mod ask;
pub(crate) mod attention;
mod automation;
mod board;
mod choose;
mod desk;
pub(crate) use desk::LEAD;
mod directory;
mod feishu;
mod feishu_callback;
mod find_recipient;
mod grok;
#[cfg(unix)]
pub(crate) mod hosted;
mod inbox;
mod lead;
mod lead_rules;
mod logs;
mod mail;
mod notify;
mod offline;
mod output;
mod pick;
mod project_ui;
mod projects;
#[cfg(test)]
mod prompt_sends;
mod reason;
mod reception;
mod resend;
mod route;
mod sessions;
mod spawn;
mod teamops;
pub(crate) mod update;
mod watch;
mod web;

use crate::{
    config::{self, Config},
    git::{self, GitInfo},
    ipc,
    network::net::Net,
    network::team::TeamState,
    paths,
    proto::*,
    store::Store,
    util,
};
use anyhow::{Result, anyhow, bail};
use iroh::SecretKey;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    ops::{Deref, DerefMut},
    sync::{Arc, Mutex, MutexGuard, RwLock},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    sync::{Notify, mpsc},
};

const GIT_TTL: Duration = Duration::from_secs(30);
/// The open files the daemon asks to be allowed, as the login service's limits also say.
#[cfg(unix)]
pub const OPEN_FILES: u64 = 4096;

/// Search user-level installations in precedence order. Keep the first path and all source labels.
fn discover_local_skills(home: &std::path::Path) -> Vec<LocalSkillOption> {
    let mut skills = std::collections::BTreeMap::new();
    for (source, parts) in [
        ("Agents", &[".agents", "skills"][..]),
        ("Claude", &[".claude", "skills"]),
        ("Codex", &[".codex", "skills"]),
        ("AGY", &[".gemini", "config", "skills"]),
        ("Cursor", &[".cursor", "skills"]),
    ] {
        let mut folder = home.to_path_buf();
        folder.extend(parts);
        let Ok(entries) = std::fs::read_dir(folder) else { continue };
        let mut dirs: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
        dirs.sort();
        for dir in dirs {
            let path = dir.join("SKILL.md");
            if !path.is_file() {
                continue;
            }
            let Ok(body) = std::fs::read_to_string(&path) else { continue };
            if crate::brand::is_our_skill(&body) {
                continue;
            }
            let (name, description) = local_skill_metadata(&body);
            let Some(name) = name.or_else(|| dir.file_name()?.to_str()) else { continue };
            let skill = skills.entry(name.to_lowercase()).or_insert_with(|| LocalSkillOption {
                name: name.to_owned(),
                description,
                path: path.display().to_string(),
                sources: Vec::new(),
            });
            if skill.sources.last().map(String::as_str) != Some(source) {
                skill.sources.push(source.to_owned());
            }
        }
    }
    skills.into_values().collect()
}

fn local_skill_metadata(body: &str) -> (Option<&str>, String) {
    let mut lines = body.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (None, String::new());
    }
    let mut lines = lines.take_while(|line| line.trim_end() != "---").peekable();
    let mut name = None;
    let mut description = String::new();
    while let Some(line) = lines.next() {
        let Some((field, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        let scalar = value
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(value);
        match field {
            "name" if !scalar.trim().is_empty() => name = Some(scalar.trim()),
            "description" if value.starts_with(['>', '|']) => {
                let mut parts = Vec::new();
                while let Some(line) = lines.next_if(|l| l.is_empty() || l.starts_with(char::is_whitespace)) {
                    if !line.trim().is_empty() {
                        parts.push(line.trim());
                    }
                }
                description = parts.join(" ");
            }
            "description" => description = scalar.to_owned(),
            _ => {}
        }
    }
    (name, description)
}

/// Runs the daemon. Only one runs per state folder (`REASON_NETWORK_HOME`): a second one exits, or with `service` waits
/// its turn, unless the one running isn't this engine or is an older version of it, which it takes over from
/// (`take_lock`).
pub async fn run(service: bool) -> Result<()> {
    // Windows runs what starts at logon in a console window of its own: carry on in a hidden process instead.
    #[cfg(windows)]
    if service && std::io::IsTerminal::is_terminal(&std::io::stderr()) {
        crate::client::start_daemon(true)?;
        return Ok(());
    }
    paths::ensure_home()?;
    // launchd starts agents allowed 256 open files; every client connection is one.
    #[cfg(unix)]
    if let Some((from, to)) = util::raise_open_files(OPEN_FILES) {
        log(&format!("open files: raised the limit from {from} to {to}"));
    }
    let Some(_lock) = take_lock(service).await? else {
        log("another daemon is already running");
        return Ok(());
    };
    #[cfg(unix)]
    {
        // Before the lock is ours, default SIGTERM must still stop its blocking wait immediately.
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        // Returning through the runtime drops pending picks: their process groups and private folders too.
        tokio::select! {
            result = listen(service) => result,
            _ = term.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    listen(service).await
}

/// The answer to a request this daemon can't read (from a newer client, say): under its id when that much reads, so
/// the caller gets it rather than waiting.
fn bad_request(line: &str, e: serde_json::Error) -> Reply {
    let id = serde_json::from_str::<Value>(line).ok().and_then(|v| v.get("id")?.as_u64()).unwrap_or(0);
    Reply::err(id, anyhow!("bad request: {e}"))
}

/// How often a service daemon waiting for the lock tries again.
const LOCK_POLL: Duration = Duration::from_millis(250);

/// The state folder's lock: when it is free, or once the daemon holding it, which isn't this engine or is an older
/// version of it, has gone (`takeover`). Held by this engine at its version or a newer one: with `service`, waits its
/// turn; else none.
async fn take_lock(service: bool) -> Result<Option<util::Lock>> {
    use crate::takeover::{self, Holder};
    let place = takeover::Place { lock: paths::lock(), socket: paths::socket() };
    // A holder found to keep the lock, not asked again while it holds it; one that was asked to go.
    let (mut keeps, mut asked) = (None, None);
    loop {
        let path = paths::lock();
        if let Some(lock) = tokio::task::spawn_blocking(move || util::lock(&path, false)).await?? {
            if let Some(h) = asked {
                log(&format!("took over the lock from pid {h}"));
            }
            return Ok(Some(lock));
        }
        let pid = crate::client::running_daemon();
        if pid.is_some() && pid != keeps {
            let found = takeover::find(&place, Duration::from_secs(3)).await;
            let h = found.holder.clone();
            if h.replaceable() {
                log(&format!("{h}: asking it to exit, to take its place"));
                let pid = h.pid();
                if takeover::stop(found, log).await {
                    asked = pid;
                    continue;
                }
                log(&format!("{h}: it still holds the lock"));
                if !service {
                    return Ok(None);
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
            if matches!(h, Holder::Ours { .. }) {
                keeps = pid;
            }
        }
        // Gone meanwhile: the lock is tried again (a client checking it holds it an instant).
        if pid.is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
            continue;
        }
        if !service {
            return Ok(None);
        }
        tokio::time::sleep(LOCK_POLL).await;
    }
}

async fn listen(service: bool) -> Result<()> {
    tokio::spawn(logs::run());
    let daemon = Arc::new(Daemon::open()?);
    if !daemon.headless {
        match tokio::task::spawn_blocking(crate::setup::repair_codex_permissions).await {
            Ok(Ok(())) => {}
            result => log(&format!("Codex messaging permissions not updated: {result:?}")),
        }
    }
    let mut listener = ipc::Listener::bind()?;
    daemon.restore_sessions();
    daemon.deliver_restored();
    if !daemon.headless {
        tokio::spawn(daemon.clone().automation_loop());
        tokio::spawn(daemon.clone().codex_loop());
        tokio::spawn(daemon.clone().agy_loop());
        tokio::spawn(daemon.clone().feishu_loop());
        tokio::spawn(daemon.clone().feishu_callback_loop());
    }
    let unplaced = {
        let g = daemon.lock_inner();
        g.store.unplaced(g.team.as_ref().map(|t| t.id.as_str())).unwrap_or_default()
    };
    if !daemon.headless
        && let Err(e) = web::start(&daemon).await
    {
        log(&format!("message window not started: {e:#}"));
    }
    log(&format!("listening on {} as {}@{}", paths::socket().display(), daemon.person, daemon.machine));
    if !daemon.headless {
        daemon.announce_update();
    }
    if daemon.team_state().is_some()
        && let Err(e) = daemon.start_net().await
    {
        log(&format!("network not started: {e:#}"));
    }
    // Normally the service's daemon; a daemon started some other way stands in for it while it runs. Peerly's engine
    // leaves it to Peerly, which shows it while it is open.
    if daemon.cfg().tray() && (service || crate::setup::service_installed()) && crate::desktop::peerly::app().is_none()
    {
        tokio::spawn(tray());
    }
    if daemon.cfg().reason {
        tokio::spawn(daemon.clone().reason_loop());
    }
    if !daemon.headless && crate::managed() {
        tokio::spawn(daemon.clone().relay_loop());
    }
    if !daemon.headless {
        tokio::spawn(crate::migrate::run(log));
        // Set up before setup told Claude Code to take teammates' messages and answer them without asking, gave its prompt
        // hook the time it gives now, and added its plugin: do it now, once. One after the other: each writes its settings.
        let auto_wire_daemon = daemon.clone();
        tokio::spawn(async move {
            let upgrades: [fn() -> Option<String>; 4] = [
                crate::setup::claude_inbound_upgrade,
                crate::setup::claude_allow_upgrade,
                crate::setup::claude_hook_time_upgrade,
                crate::setup::claude_plugin_upgrade,
            ];
            for upgrade in upgrades {
                if let Ok(Some(did)) = tokio::task::spawn_blocking(upgrade).await {
                    log(&did);
                }
            }
            if auto_wire_daemon.team_state().is_some() {
                let _guard = auto_wire_daemon.setup_actions.lock().await;
                let wired = crate::setup::auto_wire_installed().await;
                if !wired.is_empty() {
                    log(&format!("auto-wired installed hosts: {}", wired.join(", ")));
                    auto_wire_daemon.address_notify.notify_one();
                }
            }
        });
        // Worktrees come and go: each project's are noted as they are, so the history of one removed later keeps its
        // project (`history`).
        tokio::spawn(async {
            loop {
                let _ = tokio::task::spawn_blocking(|| {
                    crate::history::remember_worktrees(&crate::config::Config::read(), &crate::history::Roots::here())
                })
                .await;
                tokio::time::sleep(std::time::Duration::from_secs(600)).await;
            }
        });
    }
    tokio::spawn(daemon.clone().config_loop());
    if !daemon.headless {
        tokio::spawn(daemon.clone().address_files_loop());
        tokio::spawn(daemon.clone().watch_loop());
        tokio::spawn(daemon.clone().output_loop());
        tokio::spawn(daemon.clone().desk_loop());
    }
    tokio::spawn(daemon.clone().resume_routing(unplaced));
    if update::allowed(daemon.cfg().auto_update) {
        tokio::spawn(daemon.clone().update_loop());
    }
    let mut accepting = Accepting::new("the local socket");
    loop {
        match listener.accept().await {
            Ok(stream) => {
                accepting.accepted();
                tokio::spawn(daemon.clone().serve(stream));
            }
            Err(e) => accepting.failed(&e).await,
        }
    }
}

/// Counts a request as under way (`Daemon::under_way`) for as long as it lives.
struct UnderWay<'a>(&'a std::sync::atomic::AtomicUsize);

impl<'a> UnderWay<'a> {
    fn new(count: &'a std::sync::atomic::AtomicUsize) -> Self {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        UnderWay(count)
    }
}

impl Drop for UnderWay<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// An accept loop's errors, which it carries on from rather than end the daemon: a connection gone before it was
/// taken, at once; anything else (out of file descriptors, of memory) after a pause, logged when it starts and once a
/// minute while it lasts, and its end too.
pub(super) struct Accepting {
    what: &'static str,
    failures: u32,
}

/// How long an accept loop waits after an error it can't retry at once.
const ACCEPT_PAUSE: Duration = Duration::from_secs(1);

impl Accepting {
    pub(super) fn new(what: &'static str) -> Self {
        Accepting { what, failures: 0 }
    }

    pub(super) fn accepted(&mut self) {
        if self.failures > 0 {
            log(&format!("{}: accepting connections again", self.what));
            self.failures = 0;
        }
    }

    pub(super) async fn failed(&mut self, e: &std::io::Error) {
        use std::io::ErrorKind::*;
        if matches!(e.kind(), ConnectionAborted | ConnectionReset | Interrupted) {
            return;
        }
        if self.failures.is_multiple_of(60) {
            log(&format!("{}: can't accept connections ({e}); trying again", self.what));
        }
        self.failures += 1;
        tokio::time::sleep(ACCEPT_PAUSE).await;
    }
}

/// Keeps the menu bar icon up while we run. It exits 0 when the user hides it, and on its own when we exit.
async fn tray() {
    let Ok(exe) = util::current_exe() else { return };
    for _ in 0..5 {
        match tokio::process::Command::new(&exe).arg("tray").stdin(std::process::Stdio::null()).status().await {
            Ok(st) if st.success() => return,
            Ok(st) => log(&format!("menu bar icon exited ({st}); restarting it")),
            Err(e) => return log(&format!("menu bar icon not started: {e}")),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

fn log(msg: &str) {
    // A full disk can make stderr fail too: a line that can't be written is no reason to panic with the daemon's lock held.
    let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("[{}] {msg}\n", util::now_ms()));
}

pub struct Daemon {
    state: paths::State,
    hosted_restart: Option<Arc<Notify>>,
    retired: std::sync::atomic::AtomicBool,
    /// Chosen at startup; config edits cannot start desktop integrations in a running cloud node.
    headless: bool,
    gui: std::sync::OnceLock<Arc<web::Gui>>,
    feishu: Mutex<feishu::State>,
    feishu_client: crate::feishu::Client,
    inbox_actions: tokio::sync::Mutex<()>,
    project_actions: tokio::sync::Mutex<()>,
    setup_actions: tokio::sync::Mutex<()>,
    address_notify: Arc<Notify>,
    lead_rules_path: Option<std::path::PathBuf>,
    project_candidates: Mutex<Vec<crate::projects::Candidate>>,
    codex: tokio::sync::Mutex<crate::hosts::codex::Scanner>,
    agy: tokio::sync::Mutex<crate::hosts::agy::Scanner>,
    person: String,
    machine: String,
    /// Swapped when the config file changes (see `projects`).
    cfg: RwLock<Arc<Config>>,
    key: SecretKey,
    inner: Mutex<Inner>,
    /// The database again, only for reading (see `read`); none in memory.
    reader: Mutex<Option<Store>>,
    /// Each local connection's way to push events to it, by number. Outside `inner`, so a connection that only reads
    /// isn't held up just coming in.
    conns: Mutex<HashMap<u64, mpsc::UnboundedSender<String>>>,
    next_conn: std::sync::atomic::AtomicU64,
    /// Woken on every new message, for `Inbox` long-polls.
    arrived: Notify,
    git_cache: Mutex<HashMap<String, (Instant, GitInfo)>>,
    /// The last full scan of this machine's sessions (`directory::Scan`).
    last_scan: Mutex<Option<Arc<directory::Scan>>>,
    net: RwLock<Option<Arc<Net>>>,
    #[cfg(test)]
    net_bind_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    /// Held while the network starts, stops or is swapped, and while an invite is made: one at a time, so two networks
    /// never run on this machine's key, and an invite isn't made on one that is going away.
    net_lock: tokio::sync::Mutex<()>,
    /// Recent message times per sender, for the rate limit.
    rate: Mutex<HashMap<String, VecDeque<Instant>>>,
    /// When a banner from each sender was last handed to Peerly here.
    shown: Mutex<HashMap<String, Instant>>,
    /// What a test daemon told its person (title, body), by a banner or their next turn: it shows nothing. Its own, not
    /// shared with the other tests running at the same time.
    #[cfg(test)]
    popped: Mutex<Vec<(String, String)>>,
    /// Each session's `ask_user` question that is up, with its answer once there is one.
    asks: Mutex<HashMap<String, ask::Asking>>,
    /// Whether the island is up: then what it pops up itself gets no banner (`remind`).
    presence: notify::Presence,
    /// Whether Peerly is open, and the banners it is to post (`banners`).
    peerly: notify::Peerly,
    /// What waits to be told at its person's next turn in Claude Code or Codex (`session_reminders`).
    untold: notify::Untold,
    /// When this daemon started: sessions live before it register again in the while after.
    started: Instant,
    /// Until when Reason sessions are listed without `--fields`, which the installed `reason` refused.
    plain_until: Mutex<Option<Instant>>,
    /// Local requests being answered now, but for inbox long-polls: a restart onto an update waits for them (`busy`).
    under_way: std::sync::atomic::AtomicUsize,
    /// The current check and the release this daemon is replacing itself with, if any.
    updating: update::Updates,
    /// The sessions started here for a message (`spawn`) whose agent is still running, by key: its process.
    spawned: Mutex<HashMap<String, u32>>,
    /// Pending `Event::AgyStart` requests waiting for the Antigravity desktop sidecar to return a conversation ID.
    agy_starts: Mutex<HashMap<String, tokio::sync::oneshot::Sender<Result<String, String>>>>,
    /// Started sessions this daemon sees through to their end (`spawn::after_run`): the ones it started and waits for,
    /// and those it took up when they left without (one that ran on through a restart).
    awaited: Mutex<HashSet<String>>,
    /// The front desk's locks and room for the Lead's decisions (`desk`).
    desk: desk::Desk,
    #[cfg(test)]
    picker: Mutex<choose::Picker>,
    /// What tests have my other machines show as projects (names and machines), in place of the network's.
    #[cfg(test)]
    elsewhere: Mutex<Option<Vec<(String, String)>>>,
}

/// `inner`, for work that is tried again if it fails: a teammate's message (its machine sends it again), an answer for
/// one of ours, a teammate's presence, the outbox. While another process holds the database, a write waits a second for
/// it rather than the usual five, so the local API, behind the same lock, isn't held up as long. As usual once let go.
struct Brief<'a>(MutexGuard<'a, Inner>);

impl Deref for Brief<'_> {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl DerefMut for Brief<'_> {
    fn deref_mut(&mut self) -> &mut Inner {
        &mut self.0
    }
}

impl Drop for Brief<'_> {
    fn drop(&mut self) {
        let _ = self.0.store.wait_for_locks(crate::store::LOCK_WAIT);
    }
}

struct Inner {
    store: Store,
    live: HashMap<String, Live>,
    /// Starts reserved before the agent registers, including the exchange and sender they belong to.
    starting: HashMap<String, spawn::Started>,
    team: Option<TeamState>,
    /// Messages handed to a push channel or a hook and not yet confirmed; hidden from inbox and hooks meanwhile.
    in_flight: HashMap<String, Instant>,
    /// Of those, the ones a client took a look at (`inbox` with `peek`: `listen`, `check_inbox`): the connection it
    /// asked on, and for which session. Its own until it confirms them, gives up on the call (`StopWaiting`) or its
    /// connection closes, however long that takes: no other caller gets them meanwhile.
    peeked: HashMap<String, (u64, String)>,
    /// Sessions waiting in `check_inbox` right now (they get new mail there instead of a push).
    polling: HashMap<String, usize>,
    /// Recent agent-to-agent message times per (from, to), for the loop guard.
    pairs: HashMap<(String, String), VecDeque<Instant>>,
    /// When the inbox folder was last swept of files no longer kept (ms).
    swept: i64,
    /// Teammates' files taken in the last hour, for the quota.
    quota: crate::files::Quota,
    /// Sessions kept off the network, by their hooks or by a project taken off, while their folders aren't all in
    /// registered projects.
    off: HashMap<String, Off>,
    /// Connected sessions whose project was taken off the network: they come back if it is registered again.
    parked: HashMap<String, Live>,
    /// Messages handed to sessions, by id, until their agents' records show them (see `watch`).
    watching: HashMap<String, watch::Watch>,
    /// Messages their models saw, by id, until their people take a turn of their own in those sessions (see `watch`).
    viewing: HashMap<String, watch::Viewing>,
    /// Messages taken back from sessions that didn't take them up (`watch`), and those sessions: placed anew, never
    /// with them.
    not_taken: HashMap<String, watch::NotTaken>,
    /// By session key: the messages handed to it that may ask it for an answer, with the address each was for then,
    /// which the end of its turn checks on (`sessions::unanswered`). By key, not on its `Live`: a session put on again
    /// keeps them.
    owed: HashMap<String, Vec<(String, String)>>,
    /// Messages handed over again to a session whose conversation has them in full already: only brought up this
    /// time, in that session (by key), with why (the failure their turn hit), while it is in that transcript.
    brief: HashMap<String, (String, String, std::path::PathBuf)>,
    /// Hook-capable Codex sessions with wake mail waiting for a running turn to pause or finish.
    codex_watch: HashSet<String>,
    /// Offline sessions currently being woken (`offline::wake_offline` / `wake_offline_agy`), to deduplicate concurrent wakes.
    waking_offline: HashSet<String>,
    /// By session key: messages queued into a Codex thread as its person reads them (`render::codex_bubble`), and
    /// when, whose note for its model a hook of the thread's is yet to add (`mail::bubble_note`).
    bubbled: HashMap<String, Vec<(String, i64)>>,
    /// Tokens handed out with messages to sessions whose only way to reply is their answer (`output`).
    output: Vec<output::Grant>,
    /// Started sessions that left with no one here seeing them through (`spawn::left`), and their process, for the
    /// next round of looks to see to what they left (`spawn::after_run`).
    left_started: Vec<(String, u32)>,
    /// Connected Antigravity desktop sidecar (`reason-network agy-sidecar`), which pushes mail via `agentapi`.
    agy_sidecar: Option<u64>,
}

/// A session kept off the network.
#[derive(serde::Serialize, serde::Deserialize)]
struct Off {
    /// Whether it was mid-turn, as of `at`.
    busy: bool,
    at: i64,
    /// The folders it works in, as far as they are known: once every one is in a registered project, it isn't off.
    folders: Vec<String>,
}

/// A session running on this machine.
struct Live {
    reg: SessionReg,
    name: String,
    /// The client connection (`reason network mcp`) that owns it; `None` for sessions known only through hooks.
    conn: Option<u64>,
    git: GitInfo,
    doing: Option<String>,
    since: i64,
    /// From hooks: `busy`/`idle` and when it changed.
    status: Option<(String, i64)>,
    last_hook: Option<i64>,
    /// Its agent's own hooks have called (not only something else vouching that it is alive): what waits for it is
    /// handed over at its next pause.
    hooked: bool,
    /// Also found by an open Codex rollout; a shared process alone does not keep this thread online.
    scanned: bool,
    /// Its push channel failed (e.g. `codex queue`); stick to hooks from now on.
    push_failed: bool,
    /// The agent's transcript (from its hooks), which says what the session is doing.
    transcript: Option<std::path::PathBuf>,
    /// A push that failed is retried from this time on, after waiting this long (doubling up to 30 min).
    retry: Option<(Instant, Duration)>,
    /// Bumped to end this session's `check_inbox` wait (its client gave up on it).
    stop_gen: u64,
    /// Its MCP connection pushes into it (it registered as `push`, knowing the agent's inbox). Claude Code's only.
    mcp_push: bool,
    /// The other folders its agent says it works in (besides `reg.cwd`): it was let in by all of them, and goes when one
    /// of them is no longer in a registered project.
    dirs: Vec<String>,
    /// Put back on, though nothing has it open, to take mail that came while it was offline (`wake_offline`): the
    /// `codex` that resumes it for what it queues there, while no Codex has it open. A queue that fails takes it off
    /// again (`resume_failed`).
    resuming: Option<std::path::PathBuf>,
}

pub fn load_key() -> Result<SecretKey> {
    load_key_at(&paths::home())
}

fn load_key_at(home: &std::path::Path) -> Result<SecretKey> {
    let path = home.join("machine.key");
    if let Ok(bytes) = std::fs::read(&path) {
        let arr: [u8; 32] = bytes.as_slice().try_into().map_err(|_| anyhow!("{} is corrupt", path.display()))?;
        return Ok(SecretKey::from_bytes(&arr));
    }
    let key = SecretKey::generate();
    std::fs::write(&path, key.to_bytes())?;
    #[cfg(unix)]
    util::chmod(&path, 0o600)?;
    Ok(key)
}

impl Daemon {
    /// `inner`; waiting for it, when another task holds it, out of the async runtime's way (`util::blocking`).
    fn lock_inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        match self.inner.try_lock() {
            Ok(g) => g,
            Err(_) => util::blocking(|| self.inner.lock().unwrap()),
        }
    }

    fn inner_briefly(&self) -> Brief<'_> {
        let g = self.lock_inner();
        let _ = g.store.wait_for_locks(crate::store::BRIEF_LOCK_WAIT);
        Brief(g)
    }

    fn open() -> Result<Self> {
        let mut d = Self::with(Config::load(), Store::open(&paths::db(), paths::inbox())?, load_key()?)?;
        if !d.headless {
            d.lead_rules_path = Some(paths::home().join("lead/AGENTS.md"));
            if let Ok(cfg) = Config::load_strict()
                && let Err(e) = d.sync_lead_projects(&cfg)
            {
                log(&format!("Lead project view could not be updated: {e:#}"));
            }
        }
        match Store::reader(&paths::db(), paths::inbox()) {
            Ok(reader) => *d.reader.lock().unwrap() = reader,
            Err(e) => log(&format!("reading through the daemon's own connection: {e:#}")),
        }
        Ok(d)
    }

    /// A read that needs nothing else from `inner`: on the read-only connection when there is one, so a write another
    /// process holds up (and everything waiting on `inner` behind it) doesn't hold it up too. It sees every write this
    /// daemon made before it starts, and, all its queries on one snapshot, none made while it runs.
    fn read<T>(&self, read: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        if let Some(reader) = &*self.reader.lock().unwrap() {
            return reader.snapshot(read);
        }
        read(&self.lock_inner().store)
    }

    fn with(cfg: Config, store: Store, key: SecretKey) -> Result<Self> {
        Self::with_at(cfg, store, key, paths::State::current())
    }

    fn with_at(cfg: Config, store: Store, key: SecretKey, state: paths::State) -> Result<Self> {
        let cfg = cfg.for_daemon();
        let mut team: Option<TeamState> =
            store.get("team")?.and_then(|s| serde_json::from_str(&s).ok()).map(TeamState::without_odd_names);
        if let Some(team) = team.as_mut()
            && team.migrate_relay(&key)
        {
            store.set("team", &serde_json::to_string(team)?)?;
        }
        // In a team, who we are is what the signed roster says, whatever the config file says.
        let member = team.as_ref().and_then(|t| t.member(&key.public()).cloned());
        let no_project = (!cfg.headless).then(|| state.no_project());
        let off = projects::saved_off(&store, &cfg, no_project.as_deref());
        let watching = watch::saved(&store);
        let viewing = watch::saved_viewing(&store);
        let bubbled = mail::saved_bubbles(&store);
        let output = output::saved(&store);
        Ok(Daemon {
            state,
            hosted_restart: None,
            retired: Default::default(),
            headless: cfg.headless,
            gui: Default::default(),
            feishu: Default::default(),
            feishu_client: Default::default(),
            inbox_actions: Default::default(),
            project_actions: Default::default(),
            setup_actions: Default::default(),
            address_notify: Arc::new(Notify::new()),
            lead_rules_path: None,
            project_candidates: Default::default(),
            codex: Default::default(),
            agy: Default::default(),
            person: member.as_ref().map_or_else(|| cfg.person(), |m| m.person.clone()),
            machine: member.map_or_else(util::hostname, |m| m.machine),
            key,
            cfg: RwLock::new(Arc::new(cfg)),
            reader: Mutex::new(None),
            conns: Mutex::new(HashMap::new()),
            next_conn: Default::default(),
            inner: Mutex::new(Inner {
                store,
                live: HashMap::new(),
                starting: HashMap::new(),
                team,
                in_flight: HashMap::new(),
                peeked: HashMap::new(),
                polling: HashMap::new(),
                pairs: HashMap::new(),
                swept: 0,
                quota: Default::default(),
                off,
                parked: HashMap::new(),
                watching,
                viewing,
                not_taken: HashMap::new(),
                owed: HashMap::new(),
                brief: HashMap::new(),
                left_started: Vec::new(),
                codex_watch: HashSet::new(),
                waking_offline: HashSet::new(),
                bubbled,
                output,
                agy_sidecar: None,
            }),
            arrived: Notify::new(),
            git_cache: Mutex::new(HashMap::new()),
            last_scan: Mutex::new(None),
            net: RwLock::new(None),
            #[cfg(test)]
            net_bind_gate: Default::default(),
            net_lock: tokio::sync::Mutex::new(()),
            rate: Mutex::new(HashMap::new()),
            shown: Mutex::new(HashMap::new()),
            #[cfg(test)]
            popped: Mutex::new(Vec::new()),
            asks: Mutex::new(HashMap::new()),
            presence: Default::default(),
            peerly: Default::default(),
            untold: Default::default(),
            started: Instant::now(),
            plain_until: Mutex::new(None),
            under_way: Default::default(),
            updating: update::Updates::default(),
            spawned: Mutex::new(HashMap::new()),
            agy_starts: Mutex::new(HashMap::new()),
            awaited: Mutex::new(HashSet::new()),
            desk: Default::default(),
            #[cfg(test)]
            picker: Default::default(),
            #[cfg(test)]
            elsewhere: Default::default(),
        })
    }

    fn addr(&self, name: &str) -> String {
        format!("{}/{name}", self.person)
    }

    pub(super) fn has_agy_sidecar(&self) -> bool {
        let Some(conn) = self.lock_inner().agy_sidecar else {
            return false;
        };
        self.conns.lock().unwrap().contains_key(&conn)
    }

    fn finish_agy_start(&self, req_id: &str, conversation_id: Option<String>, error: Option<String>) {
        let Some(tx) = self.agy_starts.lock().unwrap().remove(req_id) else {
            return;
        };
        let res = match conversation_id.filter(|id| !id.trim().is_empty()) {
            Some(id) => Ok(id),
            None => Err(error.unwrap_or_else(|| "agy-sidecar returned no conversation_id".into())),
        };
        let _ = tx.send(res);
    }

    pub(super) async fn start_agy_desktop(
        &self,
        cwd: &str,
        title: &str,
        model: Option<&str>,
        prompt: &str,
    ) -> Result<String> {
        let tx_conn = {
            let conn =
                self.lock_inner().agy_sidecar.ok_or_else(|| anyhow!("Antigravity desktop sidecar is not connected"))?;
            self.conns
                .lock()
                .unwrap()
                .get(&conn)
                .cloned()
                .ok_or_else(|| anyhow!("Antigravity desktop sidecar connection closed"))?
        };
        let req_id = ulid::Ulid::generate().to_string();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.agy_starts.lock().unwrap().insert(req_id.clone(), tx);
        let ev = Event::AgyStart {
            req_id: req_id.clone(),
            cwd: cwd.to_string(),
            title: title.to_string(),
            model: model.map(str::to_string),
            prompt: prompt.to_string(),
        };
        if tx_conn.send(serde_json::to_string(&ev).expect("event serializes")).is_err() {
            self.agy_starts.lock().unwrap().remove(&req_id);
            bail!("failed to send AgyStart to Antigravity desktop sidecar");
        }
        match tokio::time::timeout(Duration::from_secs(30), rx).await {
            Ok(Ok(Ok(id))) => Ok(id),
            Ok(Ok(Err(err))) => bail!("{err}"),
            Ok(Err(_)) => {
                self.agy_starts.lock().unwrap().remove(&req_id);
                bail!("Antigravity desktop sidecar dropped AgyStart request")
            }
            Err(_) => {
                self.agy_starts.lock().unwrap().remove(&req_id);
                bail!("Antigravity desktop sidecar timed out starting conversation")
            }
        }
    }

    /// A session, as the log names it: by its address. Its key carries its agent's session id, which stays out of it.
    fn logged(&self, g: &Inner, key: &str) -> String {
        g.live.get(key).map_or_else(|| "a session that has gone".into(), |l| self.addr(&l.name))
    }

    fn net(&self) -> Option<Arc<Net>> {
        self.net.read().unwrap().clone()
    }

    /// A session here came or went: teammates hear about it right away.
    fn presence_changed(&self) {
        if let Some(net) = self.net() {
            net.presence_changed();
        }
    }

    async fn serve(self: Arc<Self>, stream: ipc::Accepted) {
        let (rd, wr) = tokio::io::split(stream);
        self.serve_parts(BufReader::new(rd), wr, None, None).await;
    }

    async fn serve_parts<R, W>(
        self: Arc<Self>,
        mut rd: R,
        mut wr: W,
        mut first: Option<String>,
        node_id: Option<String>,
    ) where
        R: tokio::io::AsyncBufRead + Unpin + Send + 'static,
        W: tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let conn = self.next_conn.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        self.conns.lock().unwrap().insert(conn, tx.clone());
        let writer = tokio::spawn(async move {
            while let Some(mut line) = rx.recv().await {
                line.push('\n');
                if wr.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        // Inbox long-polls end with their connection; anything else finishes (a half-done `leave` would not).
        let mut waits = tokio::task::JoinSet::new();
        loop {
            let line = match first.take() {
                Some(line) => line,
                None => match ipc::read_line(&mut rd).await {
                    Ok(Some(line)) => line,
                    _ => break,
                },
            };
            while waits.try_join_next().is_some() {}
            let f = match serde_json::from_str::<Frame<Request>>(&line) {
                Ok(f) => f,
                Err(e) => {
                    let _ = tx.send(serde_json::to_string(&bad_request(&line, e)).expect("reply serializes"));
                    continue;
                }
            };
            #[cfg(unix)]
            if let Some(node_id) = &node_id {
                let named = serde_json::from_str::<Value>(&line)
                    .ok()
                    .and_then(|v| v.get("node_id")?.as_str().map(String::from));
                let allowed = named.as_deref() == Some(node_id) && hosted::allows(self.as_ref(), &f.body);
                if !allowed {
                    let reply = Reply::err(
                        f.id,
                        anyhow!("this hosted connection is bound to one node and its messaging controls"),
                    );
                    let _ = tx.send(serde_json::to_string(&reply).expect("reply serializes"));
                    continue;
                }
            }
            #[cfg(not(unix))]
            let _ = &node_id;
            let wait = matches!(
                f.body,
                Request::Inbox { .. }
                    | Request::UpdateStatus { after: Some(_), check: false }
                    | Request::Ask { .. }
                    | Request::UpdatePeerly { .. }
                    | Request::AddProject { .. }
            );
            let (this, tx) = (self.clone(), tx.clone());
            // Each request runs on its own task: an inbox long-poll must not block the connection.
            let task = async move {
                let reply = match this.handle(conn, f.body).await {
                    Ok(v) => Reply::ok(f.id, v),
                    Err(e) => Reply::err(f.id, e),
                };
                let _ = tx.send(serde_json::to_string(&reply).expect("reply serializes"));
            };
            if wait {
                waits.spawn(task);
            } else {
                tokio::spawn(task);
            }
        }
        waits.abort_all();
        self.drop_conn(conn);
        writer.abort();
    }

    async fn handle(self: &Arc<Self>, conn: u64, req: Request) -> Result<Value> {
        // An inbox long-poll picks up again after a restart; anything else is under way until it is answered.
        // Increment before checking retirement, without taking the message-store lock. Admission, retirement and
        // drain share one SeqCst order: an accepted request's increment precedes retirement, so drain cannot see
        // zero until its guard drops. An increment after drain's zero must instead observe retirement and fail.
        let _under_way =
            (!matches!(req, Request::Inbox { .. } | Request::UpdateStatus { after: Some(_), check: false }))
                .then(|| UnderWay::new(&self.under_way));
        self.ensure_active()?;
        Ok(match req {
            Request::Register { session, version } => {
                let git = self.git(&session.cwd).await;
                match self.register(Some(conn), session, git) {
                    Ok(r) => json!(r),
                    Err(e) if version.is_none() && e.to_string() == config::not_registered() => bail!(config::OFF_HERE),
                    Err(e) => return Err(e),
                }
            }
            Request::SetStatus { key, doing, name } => json!(self.set_status(&key, doing, name)?),
            Request::Who { me, filter, all, recent } => json!(self.who_with(me, filter, all, recent).await?),
            Request::FindRecipient { key, question } => json!(self.find_recipient(key, &question).await?),
            Request::Send {
                from,
                to,
                body,
                summary,
                reply_to,
                wake,
                notify,
                files,
                typed,
                idempotency_key,
                expected_team,
                board_id,
            } => {
                let sent = self
                    .send_idempotent(
                        from,
                        &to,
                        &body,
                        summary,
                        reply_to,
                        wake,
                        notify,
                        None,
                        files,
                        idempotency_key,
                        expected_team,
                        board_id,
                    )
                    .await?;
                // It went all the same: unmarked, a reply to it only doesn't say its person typed it (`answered_own`).
                if typed && let Err(e) = self.lock_inner().store.mark_typed(&sent.ids) {
                    log(&format!("prompt-box send {:?} not marked typed: {e:#}", sent.ids));
                }
                json!(sent)
            }
            Request::MessageResend { message_id } => json!(self.message_resend(&message_id).await?),
            Request::Inbox { key, wait_secs, peek, limit } => {
                json!(self.inbox_for(Some(conn), key, wait_secs.min(MAX_WAIT), peek, limit).await?)
            }
            Request::Unread { key } => json!(self.unread(&key)?),
            Request::Messages { filter } => {
                let mut list = if filter.inbox {
                    self.local_inbox_messages(&filter)?
                } else {
                    self.read(|s| s.messages(&filter))?
                };
                self.mark_reports(&mut list);
                json!(list)
            }
            Request::MessageThread { message_id } => {
                let mut thread = self.read(|s| s.thread(&message_id))?;
                self.mark_reports(&mut thread);
                json!(thread)
            }
            Request::Projects { refresh_candidates } => self.gui_projects(refresh_candidates).await?,
            Request::Automations => {
                json!({ "automations": self.read(Store::automations)?, "projects": self.project_names() })
            }
            Request::AutomationSave { automation } => {
                self.save_automation(automation).await?;
                json!({ "automations": self.read(Store::automations)? })
            }
            Request::AutomationDelete { id } => {
                self.lock_inner().store.delete_automation(&id)?;
                json!({ "automations": self.read(Store::automations)? })
            }
            Request::Workflows => json!({ "workflows": self.load_validated_workflows().await? }),
            Request::WorkflowSave { workflow } => json!({ "workflows": self.gui_save_workflow(workflow).await? }),
            Request::WorkflowDelete { id } => json!({ "workflows": self.gui_delete_workflow(&id).await? }),
            Request::ProjectSave(edit) => json!(self.gui_save_project(edit).await?),
            Request::HostAgents => json!(self.host_agents().await?),
            Request::SetupAgents { agent, install_cli } => {
                json!(self.setup_host_agents(agent.as_deref(), install_cli).await?)
            }
            Request::CodexSandboxNetwork { enabled, retry_board_id, retry_task_id } => {
                crate::setup::set_codex_sandbox_network_access(enabled)?;
                if enabled && let Some(bid) = retry_board_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let _ = self.board_retry_stage(bid, retry_task_id.as_deref());
                }
                json!(self.host_agents().await?)
            }
            Request::Grok { action, data } => self.grok(&action, data).await?,
            Request::Gui => {
                json!(self.gui.get().ok_or_else(|| anyhow!("desktop window unavailable"))?.url()?)
            }
            Request::InboxAssign { message_id, session } => json!(self.inbox_assign(&message_id, &session).await?),
            Request::InboxReply { message_id, body } => json!(self.inbox_reply(&message_id, &body).await?),
            Request::InboxIgnore { message_id } => json!(self.inbox_ignore(&message_id).await?),
            Request::InboxStart { message_id, project } => {
                json!(self.inbox_start_in(&message_id, project.as_deref()).await?)
            }
            Request::Ask { key, question, about } => json!(self.ask(key, question, about).await?),
            Request::UpdatePeerly { key, about } => json!(self.update_peerly_action(key, about).await?),
            Request::Attention => json!(self.attention()?),
            Request::AttentionViewed { updates } => {
                self.attention_viewed(&updates)?;
                Value::Null
            }
            Request::AttentionReminded { keys } => {
                self.attention_reminded(&keys)?;
                Value::Null
            }
            Request::Banners { allowed, posted } => json!(self.banners(allowed, &posted)?),
            Request::UpdateStatus { check, after } => json!(self.update_status(check, after).await),
            Request::FocusAsk { request_id } => json!(self.focus_ask(&request_id)?),
            Request::MessageOpen { message_id, project, start_if_unassigned } => {
                json!(self.message_open(&message_id, project.as_deref(), start_if_unassigned).await?)
            }
            Request::SessionWindow { message_id } => json!(self.session_window(&message_id)?),
            Request::StopWaiting { key } => {
                self.stop_waiting(conn, &key).await;
                Value::Null
            }
            Request::Delivered { key, ids, via } => {
                self.delivered(&mut self.lock_inner(), &key, &ids, via.as_deref())?;
                Value::Null
            }
            Request::PushFailed { key, ids, reason } => {
                self.push_failed(&key, &ids, reason.as_deref());
                Value::Null
            }
            Request::RegisterAgySidecar => {
                self.register_agy_sidecar(conn);
                Value::Null
            }
            Request::AgyStarted { req_id, conversation_id, error } => {
                self.finish_agy_start(&req_id, conversation_id, error);
                Value::Null
            }
            Request::Hook(h) => json!(self.hook(h).await?),
            Request::Attach { agent, cwd } => json!(self.attach(&agent, &cwd)?),
            Request::CreateTeam { name, person, written, relay, proof } => {
                json!(self.create_team(&name, &person, written.as_deref().unwrap_or(&person), relay, proof).await?)
            }
            Request::Join { ticket, person, written, proof, expected_team } => {
                json!(
                    self.join_team(
                        &ticket,
                        &person,
                        written.as_deref().unwrap_or(&person),
                        proof,
                        expected_team.as_deref()
                    )
                    .await?
                )
            }
            Request::Proof { jws } => json!(self.attach_proof(&jws)?),
            Request::Invite { me, hours } => json!(self.invite(me, hours).await?),
            Request::Team => json!(self.team_info()?),
            Request::Link { new } => json!(self.link(new).await?),
            Request::Remove { who } => json!(self.remove(&who)?),
            Request::Leave { force } => json!(self.leave(force).await?),
            Request::SetRelay { url } => json!(self.set_relay(url).await?),
            Request::Held => json!(self.read(|s| s.held())?),
            Request::Settle { ids, release } => json!(self.settle(&ids, release)?),
            Request::AddProject { path, name, description, confirm, agent } => json!(
                self.add_project(&path, name.as_deref(), description.as_deref(), confirm, agent.as_deref()).await?
            ),
            Request::RemoveProject { project } => {
                let _edit = self.project_actions.lock().await;
                json!(self.remove_project(&project)?)
            }
            Request::DisplayName { name } => json!(self.display_name(name)?),
            Request::Language { language } => json!(self.language(language)?),
            Request::ExecutionMode { mode } => json!(self.execution_mode(mode)?),
            Request::Shutdown => {
                self.restart_soon();
                Value::Null
            }
            Request::Version => json!(crate::takeover::this_engine(self.updating.target())),
            Request::HistoryScope { key } => json!(self.history_scope(&key)),
            Request::Sent { from, message_id } => json!(self.sent_status(&from, message_id.as_deref())?),
            Request::Board { key, action } => match action {
                crate::proto::BoardRequestAction::PublishPr { board_id, commit_message, title, body, base, files } => {
                    json!(self.board_publish_pr(&key, &board_id, commit_message, title, body, base, files).await?)
                }
                crate::proto::BoardRequestAction::PrChecks { board_id, wait_secs } => {
                    json!(self.board_pr_checks(&key, &board_id, wait_secs).await?)
                }
                other => self.board_action(key, other)?,
            },
            Request::Boards { include_archived } => json!(self.boards(include_archived)?),
            Request::BoardDetail { board_id } => json!(self.board_detail(&board_id)?),
            Request::BoardStart { project, workflow_id, title, goal, stages, files } => {
                json!(self.board_start(project, workflow_id, title, goal, stages, files).await?)
            }
            Request::BoardAdvance { board_id, action } => json!(self.board_advance(board_id, action)?),
            Request::BoardComment { board_id, body } => json!(self.board_comment(&board_id, &body)?),
            Request::BoardDecide {
                board_id,
                decision_seq,
                ref_seq,
                answers,
                option_id,
                option_label,
                custom_input,
            } => json!(self.board_decide(
                board_id,
                decision_seq,
                ref_seq,
                answers,
                option_id,
                option_label,
                custom_input,
            )?),
            Request::BoardRecoverAuth { board_id } => json!(self.board_recover_auth(&board_id).await?),
        })
    }

    async fn host_agents(&self) -> Result<crate::proto::HostAgentsReport> {
        if self.headless {
            return Ok(crate::proto::HostAgentsReport::default());
        }
        tokio::task::spawn_blocking(|| {
            let exe = crate::setup::exe()?;
            let mut report = crate::setup::host_agents_status(&exe);
            report.skills = discover_local_skills(&paths::user_home());
            let codex_models = Self::discover_codex_models();
            if !codex_models.is_empty() {
                report.models.insert("codex".to_string(), codex_models);
            }
            let agy_models = Self::discover_agy_models();
            if !agy_models.is_empty() {
                report.models.insert("agy".to_string(), agy_models);
            }
            report.models.insert("cursor".to_string(), Self::discover_cursor_models());
            report.models.insert(
                "claude".to_string(),
                vec![
                    crate::proto::HostModelOption { id: "opus".into(), label: "Claude Opus (最新)".into() },
                    crate::proto::HostModelOption { id: "sonnet".into(), label: "Claude Sonnet (最新)".into() },
                    crate::proto::HostModelOption { id: "haiku".into(), label: "Claude Haiku (最新)".into() },
                ],
            );
            Ok(report)
        })
        .await?
    }

    /// Reads Codex's local `models_cache.json` (instant, no network) for live available models.
    fn discover_codex_models() -> Vec<crate::proto::HostModelOption> {
        let home = crate::hosts::codex::home();
        let Ok(raw) = std::fs::read_to_string(home.join("models_cache.json")) else {
            return Vec::new();
        };
        let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return Vec::new();
        };
        let Some(models) = parsed.get("models").and_then(|v| v.as_array()) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for m in models {
            if m.get("visibility").and_then(|v| v.as_str()).is_some_and(|v| v == "hide") {
                continue;
            }
            let Some(slug) = m.get("slug").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let label =
                m.get("display_name").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).unwrap_or(slug);
            out.push(crate::proto::HostModelOption { id: slug.to_string(), label: label.to_string() });
        }
        out
    }

    /// Discovers live selectable models from `agy models` (`<id>\t<label>` per line), cached in-process.
    fn discover_agy_models() -> Vec<crate::proto::HostModelOption> {
        static CACHE: std::sync::OnceLock<Vec<crate::proto::HostModelOption>> = std::sync::OnceLock::new();
        if let Some(cached) = CACHE.get() {
            return cached.clone();
        }
        let Some(bin) = crate::hosts::agent::find_bin("agy") else {
            return Vec::new();
        };
        let Ok(out) = std::process::Command::new(bin).arg("models").output() else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        let list: Vec<crate::proto::HostModelOption> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|line| {
                let (id, label) = line.split_once('\t')?;
                let id = id.trim();
                let label = label.trim();
                if id.is_empty() || id.contains(' ') {
                    return None;
                }
                Some(crate::proto::HostModelOption {
                    id: id.to_string(),
                    label: if label.is_empty() { id.to_string() } else { label.to_string() },
                })
            })
            .collect();
        if !list.is_empty() {
            let _ = CACHE.set(list.clone());
        }
        list
    }

    /// Discovers live selectable models from `cursor-agent models`, falling back to common Cursor models.
    fn discover_cursor_models() -> Vec<crate::proto::HostModelOption> {
        static CACHE: std::sync::OnceLock<Vec<crate::proto::HostModelOption>> = std::sync::OnceLock::new();
        if let Some(cached) = CACHE.get() {
            return cached.clone();
        }
        let discovered: Vec<crate::proto::HostModelOption> = crate::hosts::cursor::find_bin()
            .and_then(|bin| std::process::Command::new(bin).arg("models").output().ok())
            .filter(|out| out.status.success())
            .map(|out| {
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .filter_map(|line| {
                        let line = line.trim();
                        if line.is_empty() || line.starts_with("Available") || line.starts_with("Tip:") {
                            return None;
                        }
                        let (id, label) =
                            line.split_once('\t').or_else(|| line.split_once(" - ")).unwrap_or((line, line));
                        let id = id.trim().trim_start_matches(['*', '-', '•', ' ']);
                        let label = label.trim();
                        if id.is_empty() || id.contains(' ') {
                            return None;
                        }
                        Some(crate::proto::HostModelOption {
                            id: id.to_string(),
                            label: if label.is_empty() { id.to_string() } else { label.to_string() },
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !discovered.is_empty() {
            let _ = CACHE.set(discovered.clone());
            return discovered;
        }
        vec![
            crate::proto::HostModelOption { id: "auto".into(), label: "Auto".into() },
            crate::proto::HostModelOption { id: "claude-4-sonnet".into(), label: "Claude 4 Sonnet".into() },
            crate::proto::HostModelOption { id: "claude-4-opus".into(), label: "Claude 4 Opus".into() },
            crate::proto::HostModelOption { id: "gpt-5".into(), label: "GPT-5".into() },
        ]
    }

    async fn setup_host_agents(
        &self,
        agent: Option<&str>,
        install_cli: bool,
    ) -> Result<crate::proto::HostAgentsReport> {
        let lang = self.lang();
        if self.headless {
            bail!(
                "{}",
                lang.pick(
                    "无界面节点不支持本机 Agent 接入",
                    "Local agent integration is unavailable on a headless node"
                )
            );
        }
        let _guard = self.setup_actions.lock().await;
        let report = crate::setup::setup_host_agents(agent, install_cli).await?;
        self.address_notify.notify_one();
        Ok(report)
    }

    pub(crate) fn lang(&self) -> crate::i18n::Lang {
        crate::i18n::resolve(self.cfg().language)
    }

    fn language(&self, language: Option<String>) -> Result<crate::proto::LanguageInfo> {
        if let Some(raw) = language {
            let trimmed = raw.trim();
            let next = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                None
            } else {
                Some(crate::i18n::Lang::parse_exact(trimmed).ok_or_else(|| {
                    anyhow!(
                        "{}",
                        self.lang().pick(
                            "不支持的语言设置，请使用 zh、en 或 auto",
                            "Unsupported language setting; use zh, en, or auto",
                        )
                    )
                })?)
            };
            let path = self.state.config();
            Config::load_at(&path).map_err(|e| anyhow!("fix {} first: {e}", path.display()))?;
            crate::config::set_language_at(&path, next)?;
            self.reload_config();
        }
        let configured = self.cfg().language;
        Ok(crate::proto::LanguageInfo { configured, effective: crate::i18n::resolve(configured) })
    }

    fn execution_mode(&self, mode: Option<String>) -> Result<crate::proto::ExecutionModeInfo> {
        if let Some(raw) = mode {
            let next = crate::config::ExecutionMode::parse_exact(&raw).ok_or_else(|| {
                anyhow!(
                    "{}",
                    self.lang().pick(
                        "不支持的执行权限设置，请使用 auto 或 review",
                        "Unsupported execution mode; use auto or review",
                    )
                )
            })?;
            let path = self.state.config();
            Config::load_at(&path).map_err(|e| anyhow!("fix {} first: {e}", path.display()))?;
            crate::config::set_execution_mode_at(&path, next)?;
            self.reload_config();
        }
        Ok(crate::proto::ExecutionModeInfo { mode: self.cfg().execution_mode })
    }

    /// Pairs a non-local message origin with the effective execution mode for `project` (or machine-level default).
    pub(super) fn with_execution_mode(
        &self,
        project: Option<&crate::config::Project>,
        origin: crate::render::Origin,
    ) -> crate::render::Origin {
        if matches!(origin, crate::render::Origin::Here | crate::render::Origin::Reception { .. }) {
            return origin;
        }
        crate::render::Origin::WithMode { sender: Box::new(origin), mode: self.cfg().execution_mode_for(project) }
    }

    /// Exits shortly (after the reply goes out). The service manager, or the next client, starts a fresh
    /// daemon, which picks up changed team state, and the settings read only at the start.
    fn restart_soon(self: &Arc<Self>) {
        self.retire();
        if let Some(restart) = &self.hosted_restart {
            restart.notify_one();
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            // Unlink the socket immediately so new clients wait for the replacement daemon instead of
            // talking to this retiring instance (especially `gui --url` during the ~3s QUIC shutdown).
            // Existing open connections keep flushing their replies during the 150ms grace window.
            #[cfg(unix)]
            let _ = std::fs::remove_file(paths::socket());
            tokio::time::sleep(Duration::from_millis(150)).await;
            if let Some(net) = this.net() {
                let _ = tokio::time::timeout(Duration::from_secs(5), net.shutdown()).await;
            }
            // Windows has no service manager to bring us back: start the one that takes over once we're gone.
            #[cfg(windows)]
            if !this.headless && crate::setup::service_installed() {
                let _ = crate::client::start_daemon(true);
            }
            std::process::exit(0);
        });
    }

    async fn git(&self, cwd: &str) -> GitInfo {
        let cached = self
            .git_cache
            .lock()
            .unwrap()
            .get(cwd)
            .filter(|(at, _)| at.elapsed() < GIT_TTL)
            .map(|(_, info)| info.clone());
        let mut info = if self.headless {
            GitInfo::default()
        } else if let Some(info) = cached {
            info
        } else {
            let dir = cwd.to_string();
            let info = tokio::task::spawn_blocking(move || git::lookup(&dir)).await.unwrap_or_default();
            self.git_cache.lock().unwrap().insert(cwd.to_string(), (Instant::now(), info.clone()));
            info
        };
        info.repo = self.cfg().project_for(cwd).and_then(|p| p.repository.clone()).or(info.repo);
        info
    }

    pub(crate) fn route_file(&self) -> std::path::PathBuf {
        self.state.route()
    }

    fn ensure_active(&self) -> Result<()> {
        if self.retired.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "this logical node is restarting; reconnect and retry",
            )
            .into());
        }
        Ok(())
    }

    /// Serialize retirement with admitted mutations and network publication. Neither lock is held across an await.
    fn retire(&self) {
        let mut g = self.lock_inner();
        {
            let _publishing = self.net.write().unwrap();
            self.retired.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        for live in g.live.values_mut() {
            live.stop_gen = live.stop_gen.wrapping_add(1);
        }
        self.arrived.notify_waiters();
    }
}

/// A program a test wrote a moment ago, run once to its end (with `arg`) before the test runs it, as an installed CLI has
/// been. macOS checks a program the first time it runs, which takes seconds while many new ones do (more than ten, as a
/// test run makes them): no test is about that, and one under a time limit (a pick asks a CLI's version within a few
/// seconds) would run out of it. Run again while it's busy (ETXTBSY, 26 on Linux and macOS): one written just now can't
/// be run while a process another test's thread forked meanwhile still holds it open for writing, until that process
/// execs and lets go, a moment later.
#[cfg(all(test, unix))]
fn first_run(bin: &std::path::Path, arg: &str) {
    use std::process::{Command, Stdio};
    let run = || Command::new(bin).arg(arg).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    let mut ran = run();
    for _ in 0..100 {
        match &ran {
            Err(e) if e.raw_os_error() == Some(26) => std::thread::sleep(std::time::Duration::from_millis(20)),
            _ => break,
        }
        ran = run();
    }
    assert!(ran.as_ref().is_ok_and(|s| s.success()), "{}: {ran:?}", bin.display());
}

/// A daemon on an in-memory store, outside any team, with `cfg`. With no project in it, every folder is in one (`/`), as
/// the tests of all but projects want.
#[cfg(test)]
fn test_daemon(mut cfg: Config) -> Daemon {
    if cfg.projects.is_empty() {
        let everything = crate::config::Project { name: Some("all".into()), ..crate::config::Project::at("/") };
        cfg.projects.push(everything);
    }
    test_daemon_as_is(cfg)
}

/// `test_daemon`, on a database file with its read-only connection, as a running daemon has; and the folder to remove.
#[cfg(test)]
fn test_daemon_on_disk(cfg: Config) -> (Daemon, std::path::PathBuf) {
    let d = test_daemon(cfg);
    let dir = std::env::temp_dir().join(format!("reason-network-db-{}", ulid::Ulid::generate()));
    std::fs::create_dir_all(&dir).unwrap();
    let (db, inbox) = (dir.join("network.db"), dir.join("inbox"));
    d.inner.lock().unwrap().store = Store::open(&db, inbox.clone()).unwrap();
    *d.reader.lock().unwrap() = Store::reader(&db, inbox).unwrap();
    (d, dir)
}

/// `test_daemon`, with no project in `cfg` meaning none.
#[cfg(test)]
fn test_daemon_as_is(cfg: Config) -> Daemon {
    let home = std::env::temp_dir().join(format!("reason-network-test-{}", ulid::Ulid::generate()));
    let inbox = home.join("inbox");
    let store = Store::open(std::path::Path::new(":memory:"), inbox).unwrap();
    Daemon::with_at(cfg, store, SecretKey::generate(), paths::State::new(home)).unwrap()
}

#[cfg(test)]
mod headless_tests {
    use super::*;

    #[tokio::test]
    async fn headless_daemon_keeps_registered_transport_sessions_without_local_execution() {
        let cfg: Config = toml::from_str("headless = true\nreason = true\ntray = true\nauto_update = true\n").unwrap();
        let d = Arc::new(test_daemon(cfg));
        assert!(!d.desk_on(), "a cloud transport must not advertise a Lead that executes a local model");
        assert!(!d.chooses("all"));
        assert!(!d.cfg().reason && !d.cfg().tray && !d.cfg().auto_update);
        assert_eq!(d.cfg().new_session.off, ["all"]);
        let folder = std::env::temp_dir().join(format!("reason-network-headless-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&folder).unwrap();
        let session =
            SessionReg { tier: Tier::Push, ..SessionReg::at("grok:bot", folder.to_string_lossy().into_owned()) };
        d.handle(7, Request::Register { session, version: None }).await.unwrap();
        let rows = d.local_rows(None, true).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].agent, "grok");
        assert_eq!(rows[0].tier, Tier::Pull);
        assert!(
            rows[0].repo.is_none() && rows[0].branch.is_none(),
            "an empty communication folder has no invented repo"
        );
        let second = SessionReg::at("grok:other", folder.to_string_lossy().into_owned());
        d.handle(8, Request::Register { session: second, version: None }).await.unwrap();
        let to = d.addr(&rows[0].name);
        let send: Request = serde_json::from_value(json!({
            "op": "send", "from": "grok:other", "to": to, "body": "hello from the other session",
            "idempotency_key": "headless-job"
        }))
        .unwrap();
        let sent: SendResult = serde_json::from_value(d.handle(8, send).await.unwrap()).unwrap();
        let inbox: Inbox = serde_json::from_value(
            d.handle(7, Request::Inbox { key: "grok:bot".into(), wait_secs: 0, peek: true, limit: None })
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(inbox.messages.iter().map(|m| m.id.clone()).collect::<Vec<_>>(), sent.ids);
        d.handle(7, Request::Delivered { key: "grok:bot".into(), ids: sent.ids, via: Some("pull".into()) })
            .await
            .unwrap();
        assert!(d.lock_inner().store.unread(&to).unwrap().is_empty());
        assert!(d.ask("grok:bot".into(), "approve something".into(), None).await.is_err());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[tokio::test]
    async fn headless_mode_survives_configuration_reload_without_planning_local_agents() {
        let cfg: Config = toml::from_str("headless = true\n").unwrap();
        assert!(toml::to_string(&cfg).unwrap().contains("headless = true"));
        let d = Arc::new(test_daemon(cfg));
        let mut desktop = Config::default();
        desktop.projects.push(config::Project { name: Some("messages".into()), ..config::Project::at("/") });
        desktop.reason = true;
        desktop.auto_update = true;
        d.set_config(desktop);
        assert!(d.cfg().headless);
        assert!(!d.desk_on());
        assert!(!d.cfg().projects[0].pick);
        assert_eq!(d.cfg().new_session.off, ["messages"]);
        assert!(d.runs(&d.cfg().picker).await.is_err());
        assert!(d.agent_for("messages", None).is_err());
        assert!(!Config::default().headless, "desktop defaults remain unchanged");
    }
}

/// Puts `d` in team acme, founded by its machine, with bob's machine (xps) in it; and bob's key.
#[cfg(test)]
fn test_team(d: &Daemon) -> SecretKey {
    let bob = SecretKey::generate();
    let mut team = crate::network::team::TeamState::found("acme", &d.person, &d.machine, &d.key);
    team.put_member(&d.key, bob.public(), "bob", "xps", true);
    d.inner.lock().unwrap().team = Some(team);
    bob
}

/// The message kept as `id`.
#[cfg(test)]
fn record(d: &Daemon, id: &str) -> crate::proto::MessageRecord {
    d.inner.lock().unwrap().store.record_by_id(id).unwrap().expect("a record")
}

/// The message kept as `id`, once it no longer waits for a session to be picked or started.
#[cfg(test)]
async fn placed(d: &Daemon, id: &str) -> crate::proto::MessageRecord {
    for _ in 0..4000 {
        let r = record(d, id);
        if r.status != "routing" && !matches!(r.selection.as_deref(), Some("choosing")) {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{id} is still waiting: {:?}", record(d, id).timeline);
}

/// The message kept as `id`, once `done` says it is.
#[cfg(all(test, unix))]
async fn once(
    d: &Daemon,
    id: &str,
    done: impl Fn(&crate::proto::MessageRecord) -> bool,
) -> crate::proto::MessageRecord {
    for _ in 0..2000 {
        let r = record(d, id);
        if done(&r) {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{id}: {:?}", record(d, id).timeline);
}

/// `f` run to its end, on a runtime of its own.
#[cfg(test)]
fn block<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loaded_teams_persist_the_default_relay_migration_and_preserve_custom_relays() {
        let key = SecretKey::generate();
        for legacy in [None, Some("https://relay-sfo1.compute.reasonmachines.com"), Some("https://relay.example.com/")]
        {
            let dir = std::env::temp_dir().join(format!("reason-relay-migration-{}", ulid::Ulid::generate()));
            std::fs::create_dir_all(&dir).unwrap();
            let (db, inbox) = (dir.join("network.db"), dir.join("inbox"));
            let store = Store::open(&db, inbox.clone()).unwrap();
            let mut old = TeamState::found("acme", "alice", "mbp", &key);
            old.meta = crate::network::team::Signed::new(
                crate::network::team::Meta { relay: legacy.map(str::to_owned), ..old.meta.body.clone() },
                &key,
                &old.id,
                "meta",
            );
            store.set("team", &serde_json::to_string(&old).unwrap()).unwrap();
            let d = Daemon::with(Config::default(), store, key.clone()).unwrap();
            let loaded = d.team_state().unwrap();
            let custom = legacy.is_some_and(|url| url.contains("example.com"));
            assert_eq!(
                loaded.meta.body.relay.as_deref(),
                Some(if custom { legacy.unwrap() } else { crate::network::relay::DEFAULT })
            );
            let saved: TeamState =
                serde_json::from_str(&d.inner.lock().unwrap().store.get("team").unwrap().unwrap()).unwrap();
            assert_eq!(saved, loaded, "the signed migration must be saved before the network starts");
            assert_eq!(TeamState::verified(&saved).unwrap(), saved);
            if custom {
                assert_eq!(saved, old);
            }
            drop(d);
            let reopened = Daemon::with(Config::default(), Store::open(&db, inbox).unwrap(), key.clone()).unwrap();
            assert_eq!(reopened.team_state().unwrap(), loaded, "reopening must not sign another migration");
            drop(reopened);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn opening_an_empty_store_keeps_the_daemon_outside_a_team() {
        let d = test_daemon(Config::default());
        assert!(d.team_state().is_none());
        assert!(d.net().is_none());
        assert!(d.inner.lock().unwrap().store.get("team").unwrap().is_none());
    }

    /// Ported from upstream (reason-machines/reason-network d9e86b0, #109).
    #[test]
    fn a_request_this_daemon_cant_read_is_answered_under_its_id() {
        let line = r#"{"id":42,"op":"something_newer","key":"x"}"#;
        let e = serde_json::from_str::<super::Frame<super::Request>>(line).unwrap_err();
        let r = super::bad_request(line, e);
        assert_eq!((r.id, r.ok), (42, false));
        assert!(r.error.unwrap().starts_with("bad request:"));
        let e = serde_json::from_str::<super::Frame<super::Request>>("not json").unwrap_err();
        assert_eq!(super::bad_request("not json", e).id, 0);
    }
}
