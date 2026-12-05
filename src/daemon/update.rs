//! Keeps a standalone install up to date: every hour the daemon looks for a newer release and, if there is one,
//! installs it over its own binary (with that release's install.sh, or install.ps1 on Windows, checksum verified, and
//! on macOS only a build signed with the release's certificate) and restarts on it once nothing is under way here
//! (`busy`); the daemon after it pops up a notification saying so. Off with `auto_update = false`; never for builds
//! run from a source tree, nor for the build the Reason CLI pins (in `~/.reason/bin`), which updates with the CLI.
//! The engine inside Peerly installs the release's Peerly app in place of its own instead (`peerly::install`): the
//! command line links to that engine, so it, the daemon and the island all come with the app.
//!
//! Releases are on the private repo, so a check with no credentials cannot see them. `gh release view` reads the
//! latest release (GitHub's latest is never a draft or a prerelease, and one that says it is one is refused) and the
//! install script of that release downloads its archive with `gh release download`: what lands is the release checked,
//! newer than this one, never an older one. No `gh`, or `gh` not logged in: skip, and the daemon logs that once.
//! Whether it is logged in is read where gh keeps its login, not asked of GitHub (`gh auth status` takes a moment
//! offline for a bad login). A check that got no answer (offline, GitHub not answering, gh not there or not logged in
//! yet) is tried again in ten minutes rather than an hour; an install that failed, in an hour (each try downloads it
//! again). Time asleep counts: a Mac that slept through the hour checks within a minute of waking. What the checks
//! found is kept for `doctor` (`update.json`).

use super::{Daemon, log};
use crate::util;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;

/// The first check, this long after the daemon starts.
const FIRST: Duration = Duration::from_secs(90);
/// Between checks that got an answer.
const EVERY: Duration = Duration::from_secs(3600);
/// After a check that got none (offline, GitHub not answering, gh not there or not logged in).
const RETRY: Duration = Duration::from_secs(10 * 60);
/// How often a wait looks at the wall clock: tokio's timers don't count time asleep (on macOS).
const LOOK: Duration = Duration::from_secs(60);
/// How long a restart onto a release just installed waits for what is under way here, at most.
const IDLE_WAIT: Duration = Duration::from_secs(10 * 60);
/// How long the install's `--version` may take: macOS checks a new program the first time it runs, which can take
/// half a minute while the machine is busy.
const VERSION_WAIT: Duration = Duration::from_secs(120);
/// What the checks found, for `doctor`.
const STATUS: &str = "update.json";
/// Left by a daemon restarting onto the release it installed, for the next one to say so (`announce_update`).
const UPDATED: &str = "updated.json";
/// Past this, a note left by a restart onto an update is not news.
const UPDATED_NEWS_MS: i64 = 24 * 3_600_000;

/// One check. `Skip` is not a failure: this install just cannot see the private repo.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Skip(&'static str),
    Current,
    Installed(String),
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Check {
    #[default]
    Idle,
    Checking,
    Downloading,
    Installing,
    Current,
    Installed(String),
    Skipped(String),
    Unavailable(String),
    Failed(String),
}

impl Check {
    pub(crate) fn can_check(&self) -> bool {
        !matches!(self, Self::Checking | Self::Downloading | Self::Installing | Self::Installed(_))
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub(crate) struct UpdateSnapshot {
    pub revision: u64,
    pub check: Check,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    /// The target before a successful restart, so a client on it does not take the daemon's place meanwhile.
    #[serde(skip)]
    target: Option<String>,
}

#[derive(Default)]
pub(super) struct Updates(watch::Sender<UpdateSnapshot>);

impl Updates {
    pub(super) fn target(&self) -> Option<String> {
        self.0.borrow().target.clone()
    }

    fn begin(&self) -> bool {
        self.0.send_if_modified(|snapshot| {
            if !snapshot.check.can_check() {
                return false;
            }
            snapshot.revision += 1;
            snapshot.check = Check::Checking;
            snapshot.progress = None;
            true
        })
    }

    fn set_stage(&self, stage: crate::desktop::peerly::InstallStage) {
        let (check, progress) = match stage {
            crate::desktop::peerly::InstallStage::Downloading(pct) => (Check::Downloading, pct.map(|p| p.min(100))),
            crate::desktop::peerly::InstallStage::Installing => (Check::Installing, None),
        };
        self.0.send_if_modified(|snapshot| {
            if snapshot.check == check && snapshot.progress == progress {
                return false;
            }
            snapshot.revision += 1;
            snapshot.check = check;
            snapshot.progress = progress;
            true
        });
    }

    fn finish(&self, check: Check, target: Option<String>) {
        self.0.send_modify(|snapshot| {
            snapshot.revision += 1;
            snapshot.target = target;
            snapshot.check = check;
            snapshot.progress = None;
        });
    }

    async fn snapshot(&self, after: Option<u64>) -> UpdateSnapshot {
        let mut updates = self.0.subscribe();
        if let Some(revision) = after {
            let _ = tokio::time::timeout(
                Duration::from_secs(25),
                updates.wait_for(|snapshot| snapshot.revision != revision),
            )
            .await;
        }
        updates.borrow().clone()
    }
}

impl Daemon {
    pub(super) async fn update_loop(self: Arc<Self>) {
        wait(FIRST).await;
        loop {
            if !self.updating.begin() {
                // A manual check is doing the work already. A successful install ends both loops at restart.
                let mut updates = self.updating.0.subscribe();
                let _ = updates.wait_for(|snapshot| snapshot.check.can_check()).await;
                wait(EVERY).await;
                continue;
            }
            let (next, installed) = check(&gh_exe(), &state(STATUS), &self.updating).await;
            if let Some(v) = installed {
                self.restart_when_idle(&v).await;
                return;
            }
            wait(next).await;
        }
    }

    pub(super) async fn update_status(self: &Arc<Self>, start: bool, after: Option<u64>) -> UpdateSnapshot {
        if start && self.updating.begin() {
            let this = self.clone();
            tokio::spawn(async move {
                if let Some(off) = off_because(true) {
                    this.updating.finish(Check::Unavailable(off.strip_prefix("off: ").unwrap_or(&off).into()), None);
                } else if check(&gh_exe(), &state(STATUS), &this.updating).await.1.is_some() {
                    this.restart_soon();
                }
            });
        }
        self.updating.snapshot(if start { None } else { after }).await
    }

    /// Triggers a Peerly update on this machine for an agent session, following the single global `execution_mode`:
    /// - `auto`: starts the daemon updater directly;
    /// - `review`: always asks the owner first (native popup + Feishu Approve/Deny), regardless of whether `about`
    ///   was supplied by the agent, and starts only on `Answer::Approved`.
    pub(super) async fn update_peerly_action(self: &Arc<Self>, key: String, about: Option<String>) -> Result<String> {
        let lang = self.lang();
        {
            let g = self.lock_inner();
            if !g.live.contains_key(&key) {
                return Err(super::mail::unregistered());
            }
            if self.is_reception(&g, &key) {
                bail!(
                    "{}",
                    lang.pick(
                        "自动接待会话不能升级本机 Starling，请在回信中告知对方需要本人处理。",
                        "Automatic reception sessions cannot update Starling; reply that the owner needs to handle it.",
                    )
                );
            }
        }
        let mode = self.cfg().execution_mode_for(None);
        if mode == crate::config::ExecutionMode::Review {
            let question = lang.pick(
                "升级本机 Starling 到最新版本并重启后台服务？",
                "Update Starling on this machine to the latest version and restart the background service?",
            );
            match self.ask_decision(key, question.into(), about).await? {
                super::ask::AskOutcome::Answered { answer: super::ask::Answer::Approved(_), .. } => {}
                super::ask::AskOutcome::Answered { text, .. } | super::ask::AskOutcome::TimedOut(text) => {
                    return Ok(lang.pick(format!("未执行升级：{text}"), format!("Update not started: {text}")));
                }
            }
        }
        let snapshot = self.update_status(true, None).await;
        Ok(match snapshot.check {
            Check::Checking | Check::Downloading | Check::Installing => lang
                .pick(
                    "已开始检查并升级 Starling，如有新版本将自动下载安装并在空闲时重启。",
                    "Checking for a Starling update; if a newer release is available it will download, install, and restart when idle.",
                )
                .into(),
            Check::Current => lang.pick(
                format!("Starling 已是最新版本（{}）。", version()),
                format!("Starling is already up to date ({}).", version()),
            ),
            Check::Installed(v) => lang.pick(
                format!("Starling 已安装新版本 {v}，即将重启生效。"),
                format!("Starling {v} is installed and will restart shortly."),
            ),
            Check::Unavailable(why) | Check::Skipped(why) => lang.pick(
                format!("当前环境不支持自动升级 Starling：{why}"),
                format!("Automatic Starling updates are unavailable here: {why}"),
            ),
            Check::Failed(why) => {
                lang.pick(format!("升级 Starling 失败：{why}"), format!("Starling update failed: {why}"))
            }
            Check::Idle => lang.pick("已触发 Starling 更新检查。", "Triggered Starling update check.").into(),
        })
    }

    /// Restarts onto `to`, just installed, once nothing is under way here (`busy`), seen twice a second apart, or after
    /// ten minutes regardless. Meanwhile a client of `to` talks to this daemon rather than taking its place (`updating`,
    /// `takeover::Holder::replaceable`). The next daemon says so (`announce_update`), however this one ends.
    async fn restart_when_idle(self: &Arc<Self>, to: &str) {
        let note = Updated { from: version(), to: to.to_string(), at: util::now_ms() };
        if let Err(e) = write_json(&state(UPDATED), &note) {
            log(&format!("couldn't leave a note of the update: {e:#}"));
        }
        let (wall, mono) = deadline(IDLE_WAIT);
        let mut idle = false;
        let mut said: Option<String> = None;
        loop {
            match self.busy() {
                None if idle => break,
                None => idle = true,
                Some(why) => {
                    idle = false;
                    if said.as_deref() != Some(why.as_str()) {
                        log(&format!("restarting on {to} once {why} is done"));
                        said = Some(why);
                    }
                }
            }
            if left(wall, mono, util::now_ms(), Instant::now()).is_none() {
                log(&format!("still busy after {} minutes: restarting on {to} anyway", IDLE_WAIT.as_secs() / 60));
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        log(&format!("restarting on {to}"));
        self.restart_soon();
    }

    /// What is under way here that a restart would cut short, if anything: a request from a session, hook or command
    /// being answered (but an inbox long-poll, which picks up again after), a message handed to a session and not yet
    /// confirmed, a session starting for a message, mail waiting for a running Codex turn to end.
    pub(super) fn busy(&self) -> Option<String> {
        let n = self.under_way.load(std::sync::atomic::Ordering::SeqCst);
        if n > 0 {
            return Some(format!("{n} request{} from this machine's sessions", if n == 1 { "" } else { "s" }));
        }
        let g = self.lock_inner();
        if g.in_flight.values().any(|at| at.elapsed() < super::mail::IN_FLIGHT_TTL) {
            return Some("handing a message to a session".into());
        }
        if !g.starting.is_empty() {
            return Some("starting a session for a message".into());
        }
        if !g.codex_watch.is_empty() {
            return Some("a Codex turn with mail waiting for it".into());
        }
        None
    }

    /// Says once that the daemon before this one installed this version and restarted on it: in the log, and to its
    /// person (`alert`), as an update nobody here asked for shouldn't go unnoticed.
    pub(super) fn announce_update(&self) {
        let claude = crate::setup::claude_plugin::dir().exists();
        if let Some((title, body)) = update_news(&state(UPDATED), &version(), util::now_ms(), claude, self.lang()) {
            self.alert("update", &title, &body, crate::proto::BannerClick::List);
        }
    }
}

/// What a restart onto an update left (`path`, removed once read) has to say, if this is the version it installed: a
/// title and what to do, if anything.
fn update_news(path: &Path, me: &str, now: i64, claude: bool, lang: crate::i18n::Lang) -> Option<(String, String)> {
    let text = std::fs::read_to_string(path).ok()?;
    let _ = std::fs::remove_file(path);
    let note: Updated = serde_json::from_str(&text).ok()?;
    if note.to != me {
        log(&format!("the update to {} didn't take: this is {me}", note.to));
        return None;
    }
    log(&format!("updated from {} to {me}", note.from));
    // Claude Code's plugin loads where it is, but a session keeps what it loaded until told.
    let body = if claude {
        lang.pick(
            "已开着的 Claude Code 会话运行 /reload-plugins 刷新 @ 列表",
            "Run /reload-plugins in open Claude Code sessions to refresh the @ list",
        )
        .to_string()
    } else {
        lang.pick(format!("从 {} 升级", note.from), format!("Updated from {}", note.from))
    };
    (now - note.at < UPDATED_NEWS_MS).then(|| {
        (lang.pick(format!("{} 已更新到 {me}", crate::BRAND), format!("{} updated to {me}", crate::BRAND)), body)
    })
}

#[derive(Serialize, Deserialize)]
struct Updated {
    from: String,
    to: String,
    at: i64,
}

/// One check by the daemon, kept in `status`: the release it installed if it did, and when to look again. `updating`
/// says which release, from before its install script replaces the binary (a client of it may run from then on) until
/// the daemon restarts on it; cleared if it didn't install.
async fn check(gh: &Path, status: &Path, updating: &Updates) -> (Duration, Option<String>) {
    let url = public_release_api_url();
    check_with(gh, status, updating, Some(&url)).await
}

async fn check_with(
    gh: &Path,
    status: &Path,
    updating: &Updates,
    public_api_url: Option<&str>,
) -> (Duration, Option<String>) {
    let mut s = Status::load_from(status);
    s.at = util::now_ms();
    let (next, installed, found) = match query_release_with(gh, public_api_url).await {
        Ok(Release::Skip(reason)) => {
            note_skip(reason);
            s.result = format!("skipped: {reason}");
            (RETRY, None, Check::Skipped(reason.into()))
        }
        Ok(Release::Latest(latest)) if !newer(&latest.version, &version()) => {
            s.result = format!("up to date (latest release {})", latest.version);
            (EVERY, None, Check::Current)
        }
        Ok(Release::Latest(latest)) => {
            updating.0.send_modify(|snapshot| snapshot.target = Some(latest.version.clone()));
            installed(install(&latest, |stage| updating.set_stage(stage)).await, &latest, &mut s)
        }
        Err(e) => {
            log(&format!("checking for updates: {e:#}; trying again in {} minutes", RETRY.as_secs() / 60));
            s.failed(format!("{e:#}"));
            (RETRY, None, Check::Failed(util::one_line(&format!("{e:#}"), 300)))
        }
    };
    if let Err(e) = write_json(status, &s) {
        log(&format!("couldn't keep what the update check found: {e:#}"));
    }
    updating.finish(found, installed.clone());
    (next, installed)
}

/// What `check` makes of an install of `latest`: the version that landed, and when to look again.
fn installed(done: Result<String>, latest: &Latest, s: &mut Status) -> (Duration, Option<String>, Check) {
    match done {
        Ok(v) => {
            log(&format!("updated to {v}"));
            s.result = format!("installed {v}");
            (EVERY, Some(v.clone()), Check::Installed(v))
        }
        // Not again in ten minutes: a download each time, failing the same way.
        Err(e) => {
            let why = format!("installing {}: {e:#}", latest.version);
            log(&format!("{why}; trying again in an hour"));
            s.failed(why.clone());
            (EVERY, None, Check::Failed(util::one_line(&why, 300)))
        }
    }
}

/// The same line every ten minutes is noise. One line for the life of this process.
fn note_skip(reason: &str) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        log(&format!("skipping update: {reason}"));
    }
}

/// Waits `d`, or less: once the wall clock says it has gone by too. A Mac asleep stops tokio's timers, and a check
/// due an hour after the last should come soon after it wakes, not an hour of being awake later.
async fn wait(d: Duration) {
    let (wall, mono) = deadline(d);
    while let Some(left) = left(wall, mono, util::now_ms(), Instant::now()) {
        tokio::time::sleep(left.min(LOOK)).await;
    }
}

/// `d` from now, on the wall clock (ms) and on this process's.
fn deadline(d: Duration) -> (i64, Instant) {
    (util::now_ms() + d.as_millis() as i64, Instant::now() + d)
}

/// What is left of a wait until `wall` (ms) and `mono`: nothing once either clock has got there. (A wall clock set
/// back can't hold it up past `mono`.)
fn left(wall: i64, mono: Instant, now_wall: i64, now: Instant) -> Option<Duration> {
    let left = mono.saturating_duration_since(now);
    (!left.is_zero() && now_wall < wall).then_some(left)
}

/// What the daemon's update checks found, for `doctor`.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Status {
    /// When the last check was (ms), and what it found.
    pub at: i64,
    pub result: String,
    /// The last that failed: when (ms), and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Status {
    pub(crate) fn load() -> Self {
        Self::load_from(&state(STATUS))
    }

    fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    fn failed(&mut self, why: String) {
        self.result = format!("failed: {why}");
        self.failed_at = Some(self.at);
        self.error = Some(why);
    }
}

fn state(name: &str) -> PathBuf {
    crate::paths::home().join(name)
}

/// Writes `value` to `path` whole: a new file renamed over the old one.
fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let tmp = path.with_extension("json.new");
    std::fs::write(&tmp, serde_json::to_vec_pretty(value)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// The version updates compare this engine's by: its own. Debug builds take `REASON_NETWORK_VERSION_AS` instead, for
/// tests of an update end to end; release builds never do.
pub(crate) fn version() -> String {
    #[cfg(debug_assertions)]
    if let Ok(v) = crate::paths::env_var("VERSION_AS") {
        return v;
    }
    env!("CARGO_PKG_VERSION").to_string()
}

/// Why this binary doesn't replace itself, if it doesn't (`enabled`: the config's `auto_update`).
pub(crate) fn off_because(enabled: bool) -> Option<String> {
    if crate::managed() {
        return Some(format!(
            "this engine updates with the Reason CLI: update reason, then run `{} setup`",
            crate::CLI
        ));
    }
    if util::from_source() {
        return Some("off: a build run from its source tree doesn't update itself".into());
    }
    if !enabled {
        return Some(format!(
            "off (auto_update = false in {}; `{} upgrade` updates by hand)",
            crate::paths::config().display(),
            crate::CLI
        ));
    }
    if crate::paths::env_var_os("NO_UPDATE").is_some() {
        return Some("off (REASON_NETWORK_NO_UPDATE is set)".into());
    }
    None
}

/// Whether this binary may replace itself.
pub(super) fn allowed(enabled: bool) -> bool {
    off_because(enabled).is_none()
}

/// `gh` from `REASON_NETWORK_GH`, else on `PATH` or in the usual install places (a launchd daemon's `PATH` is short).
pub(crate) fn gh_exe() -> std::path::PathBuf {
    if let Some(p) = std::env::var_os("REASON_NETWORK_GH") {
        let p = std::path::PathBuf::from(p);
        if p.is_file() {
            return p;
        }
    }
    if let Some(p) = crate::hosts::agent::find_bin("gh") {
        return p;
    }
    #[cfg(windows)]
    {
        let roots = [std::env::var_os("ProgramFiles"), std::env::var_os("ProgramFiles(x86)")];
        for root in roots.into_iter().flatten() {
            let p = std::path::PathBuf::from(root).join("GitHub CLI").join("gh.exe");
            if p.is_file() {
                return p;
            }
        }
        std::path::PathBuf::from("gh.exe")
    }
    #[cfg(not(windows))]
    std::path::PathBuf::from("gh")
}

/// What `reason-network upgrade` and the menu bar icon's "Check for updates" do: [`once`], and after an install, stops
/// the daemon, which the login service starts again on the new release.
pub(crate) async fn upgrade() -> Result<Outcome> {
    if crate::managed() {
        bail!("the network engine updates with the reason CLI: update reason, then run `{} setup`", crate::CLI);
    }
    let outcome = once().await?;
    if matches!(outcome, Outcome::Installed(_)) {
        crate::stop_daemon().await;
    }
    Ok(outcome)
}

/// Looks for a newer release and installs it. [`upgrade`] uses this; the daemon, `check`.
pub(crate) async fn once() -> Result<Outcome> {
    let latest = match query_release(&gh_exe()).await? {
        Release::Skip(reason) => return Ok(Outcome::Skip(reason)),
        Release::Latest(latest) => latest,
    };
    if !newer(&latest.version, &version()) {
        return Ok(Outcome::Current);
    }
    Ok(Outcome::Installed(install(&latest, |_| {}).await?))
}

/// Both automatic and manual updates replace the app when this is Peerly's engine.
async fn install(latest: &Latest, on_stage: impl Fn(crate::desktop::peerly::InstallStage)) -> Result<String> {
    match crate::desktop::peerly::app() {
        Some(app) => {
            let expected_bytes = latest.asset_size(&crate::desktop::peerly::asset(&latest.version));
            crate::desktop::peerly::install(&app, &latest.tag, &latest.version, expected_bytes, on_stage).await
        }
        None => install_over_self(latest).await,
    }
}

/// What `doctor` says of updates: whether this install updates itself, whether gh can read the releases (asked now),
/// what the daemon's last check found, and what to do when it can't update. `enabled`: the config's `auto_update`.
pub(crate) async fn report(enabled: bool) -> Vec<String> {
    if let Some(off) = off_because(enabled) {
        return vec![format!("- automatic updates: {off}")];
    }
    let mut out = vec![match query_release(&gh_exe()).await {
        Ok(Release::Latest(latest)) => {
            let mut line = format!(
                "✓ automatic updates: on, checked hourly; gh reads {} (latest release {})",
                crate::REPO,
                latest.version
            );
            if let Some(app) = crate::desktop::peerly::app() {
                line += &format!(
                    "\n  this is Starling's engine: an update replaces {}, the command line with it",
                    app.display()
                );
            }
            if newer(&latest.version, &version()) {
                line += &format!(
                    "\n  {} is newer than this one: the daemon installs it at its next check, or `{} upgrade` now",
                    latest.version,
                    crate::CLI
                );
            }
            line
        }
        Ok(Release::Skip(reason)) => format!("✗ automatic updates can't run: {reason}. {}", skip_fix(reason)),
        Err(e) => unreadable(&format!("{e:#}")),
    }];
    out.extend(last_checks(&Status::load(), util::now_ms()));
    out
}

/// How to get updates going again after `reason` (`Release::Skip`).
fn skip_fix(reason: &str) -> String {
    let login = format!("`gh auth login`, with a GitHub account that can see {}", crate::REPO);
    if reason == "gh is not installed" {
        format!("Install gh (https://cli.github.com/), then run {login}")
    } else {
        format!("Run {login}")
    }
}

/// `doctor`'s line for a `gh release view` that failed (`err`): no access to the repo, or no answer just now.
fn unreadable(err: &str) -> String {
    let lower = err.to_lowercase();
    if ["release not found", "not found", "404", "could not resolve to a repository"].iter().any(|s| lower.contains(s))
    {
        format!(
            "✗ automatic updates can't run: gh can't read {repo} ({err}). The GitHub account gh is logged in as (`gh auth \
             status`) needs access to it: ask for it, or run `gh auth login` with an account that has it",
            repo = crate::REPO
        )
    } else {
        format!(
            "! automatic updates: GitHub didn't answer just now ({err}); the daemon tries again within {} minutes",
            RETRY.as_secs() / 60
        )
    }
}

/// `doctor`'s lines on what the daemon's checks found (`s`).
fn last_checks(s: &Status, now: i64) -> Vec<String> {
    if s.at == 0 {
        return vec!["  no check yet: the daemon checks a minute and a half after it starts, then hourly".into()];
    }
    let mut out = vec![format!("  last check {} ago: {}", util::ago(s.at, now), util::one_line(&s.result, 300))];
    if let (Some(at), Some(e)) = (s.failed_at, &s.error)
        && at != s.at
    {
        out.push(format!("  last failure {} ago: {}", util::ago(at, now), util::one_line(e, 300)));
    }
    out
}

/// The latest release: its tag, the version it is, and known asset sizes for download progress.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Latest {
    tag: String,
    version: String,
    assets: Vec<(String, u64)>,
}

impl Latest {
    fn asset_size(&self, name: &str) -> Option<u64> {
        self.assets.iter().find_map(|(asset, size)| (asset == name && *size > 0).then_some(*size))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Release {
    Skip(&'static str),
    Latest(Latest),
}

#[cfg(target_os = "macos")]
pub(crate) async fn gh_logged_in(gh: &Path) -> bool {
    matches!(
        gh_output(gh, &["auth", "token", "--hostname", "github.com"]).await,
        Ok(out) if out.status.success()
    )
}

fn public_release_api_url() -> String {
    format!("https://api.github.com/repos/{}/releases/latest", crate::REPO)
}

async fn query_public_release(url: &str) -> Result<Latest> {
    let curl = if cfg!(windows) { "curl.exe" } else { "curl" };
    let out = tokio::process::Command::new(curl)
        .args([
            "-q",
            "-fsSL",
            "--max-time",
            "30",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: starling",
            url,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .output();
    let out = match tokio::time::timeout(Duration::from_secs(35), out).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => bail!("couldn't run curl to check releases ({e})"),
        Err(_) => bail!("timed out checking releases on GitHub"),
    };
    if !out.status.success() {
        let err = first_line(&out.stderr);
        bail!("no release found ({})", if err.is_empty() { "GitHub release check failed".into() } else { err });
    }
    latest_from_json(&out.stdout)
}

/// The latest release: uses `gh release view --repo <REPO>` when `gh` is logged in (higher rate limit), otherwise
/// falls back to the public GitHub Releases REST API so users without `gh` still receive automatic updates.
async fn query_release(gh: &Path) -> Result<Release> {
    let url = public_release_api_url();
    query_release_with(gh, Some(&url)).await
}

async fn query_release_with(gh: &Path, public_api_url: Option<&str>) -> Result<Release> {
    let skip_reason = match gh_output(gh, &["auth", "token", "--hostname", "github.com"]).await {
        Err(GhFail::Missing) => Some("gh is not installed"),
        Err(GhFail::Other(e)) => return Err(e),
        Ok(out) if !out.status.success() => Some("gh is not logged in"),
        Ok(_) => None,
    };
    if let Some(reason) = skip_reason {
        if let Some(url) = public_api_url {
            return Ok(Release::Latest(query_public_release(url).await?));
        }
        return Ok(Release::Skip(reason));
    }
    let view = ["release", "view", "--repo", crate::REPO, "--json", "tagName,isDraft,isPrerelease,assets"];
    let out = match gh_output(gh, &view).await {
        Ok(out) => out,
        Err(GhFail::Missing) => {
            if let Some(url) = public_api_url {
                return Ok(Release::Latest(query_public_release(url).await?));
            }
            return Ok(Release::Skip("gh is not installed"));
        }
        Err(GhFail::Other(e)) => return Err(e),
    };
    if !out.status.success() {
        let err = first_line(&out.stderr);
        bail!("no release found ({})", if err.is_empty() { "gh release view failed".into() } else { err });
    }
    Ok(Release::Latest(latest_from_json(&out.stdout)?))
}

enum GhFail {
    Missing,
    Other(anyhow::Error),
}

async fn gh_output(gh: &Path, args: &[&str]) -> std::result::Result<std::process::Output, GhFail> {
    let out = tokio::process::Command::new(gh)
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(60), out).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => Err(GhFail::Missing),
        Ok(Err(e)) => Err(GhFail::Other(e.into())),
        Err(_) => Err(GhFail::Other(anyhow::anyhow!("gh timed out"))),
    }
}

fn first_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().lines().next().unwrap_or("").to_string()
}

/// The release `gh release view --json tagName,isDraft,isPrerelease,assets` shows: its tag, its version as
/// `major.minor.patch`, and any listed asset sizes. Only releases install: a tag that is not three numbers (a release
/// candidate's, `-rc.N`, too) is refused, as is a draft or a prerelease (GitHub's latest is neither; never installed
/// should it say otherwise).
fn latest_from_json(stdout: &[u8]) -> Result<Latest> {
    let v: serde_json::Value = serde_json::from_slice(stdout)?;
    let tag = v.get("tagName").or_else(|| v.get("tag_name")).and_then(|t| t.as_str()).unwrap_or("");
    let ver = tag.strip_prefix('v').unwrap_or(tag);
    let plain = !ver.is_empty()
        && ver.split('.').count() == 3
        && ver.split('.').all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()));
    if !plain {
        bail!("release tag {tag:?} is not major.minor.patch");
    }
    for (fields, what) in [(["isDraft", "draft"], "a draft"), (["isPrerelease", "prerelease"], "a prerelease")] {
        if fields.iter().any(|field| v.get(field).and_then(|f| f.as_bool()) == Some(true)) {
            bail!("the latest release, {tag}, is {what}: not installing it");
        }
    }
    let assets = v
        .get("assets")
        .and_then(|a| a.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let name = item.get("name")?.as_str()?.to_string();
                    let size = item.get("size")?.as_u64()?;
                    Some((name, size))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Latest { tag: tag.to_string(), version: ver.to_string(), assets })
}

/// Installs `latest` over this binary; returns the version that actually landed.
async fn install_over_self(latest: &Latest) -> Result<String> {
    // The script's own "Downloading…" line is collected with the rest of its output and only shows up when it
    // finishes, which can take minutes. Say so before that wait. The daemon's stdout is its log.
    {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "Downloading {}...", latest.tag);
        let _ = out.flush();
    }
    let dir = crate::util::current_exe()?.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let exe = dir.join(format!("{}{}", crate::AGENT_NAME, std::env::consts::EXE_SUFFIX));
    let waiting = crate::migrate::waiting(&exe);
    let mut cmd = tokio::process::Command::from(crate::installer(&dir, &latest.tag));
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    // In its own process group, so a timeout kills the whole pipeline (gh and the inner sh too). (On Windows the
    // installer is one PowerShell, which `kill_on_drop` ends.)
    #[cfg(unix)]
    cmd.process_group(0);
    let child = cmd.spawn()?;
    #[cfg(unix)]
    let group = child.id();
    let out = match tokio::time::timeout(Duration::from_secs(300), child.wait_with_output()).await {
        Ok(out) => out?,
        Err(_) => {
            #[cfg(unix)]
            if let Some(pgid) = group {
                // SAFETY: signals the process group we just created.
                unsafe { libc::killpg(pgid as libc::pid_t, libc::SIGKILL) };
            }
            bail!("install timed out");
        }
    };
    if !out.status.success() {
        bail!("install failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    if waiting {
        crate::migrate::keep_waiting_copy(&exe);
    }
    // Restart only on a binary that really is newer (a release tagged without bumping its version must not loop).
    let installed = tokio::process::Command::new(&exe).arg("--version").kill_on_drop(true).output();
    let installed = tokio::time::timeout(VERSION_WAIT, installed).await??;
    let installed =
        String::from_utf8_lossy(&installed.stdout).trim().rsplit(' ').next().unwrap_or_default().to_string();
    if !newer(&installed, &version()) {
        bail!("the latest release installed as {installed:?}, which is not newer than this one; not restarting");
    }
    Ok(installed)
}

/// `a` is a later version than `b`: what updates install and restart onto, and which daemon of this engine keeps the
/// lock (`takeover`). A version is `major.minor.patch`, or `major.minor.patch-rc.N`, a release candidate of it: after
/// every version before that release, before the release itself (1.0.12 < 1.0.13-rc.1 < 1.0.13-rc.2 < 1.0.13). One that
/// is neither is never newer than another, and any version is newer than it.
pub(crate) fn newer(a: &str, b: &str) -> bool {
    match (rank(a), rank(b)) {
        (Some(a), Some(b)) => a > b,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// Where `v` stands among versions (see [`newer`]), if it is one.
fn rank(v: &str) -> Option<(u64, u64, u64, bool, u64)> {
    let number = |s: &str| -> Option<u64> { s.bytes().all(|c| c.is_ascii_digit()).then(|| s.parse().ok())? };
    let (release, candidate) = match v.split_once("-rc.") {
        Some((release, n)) => (release, Some(number(n)?)),
        None => (v, None),
    };
    let mut parts = release.split('.').map(number);
    let (major, minor, patch) = (parts.next()??, parts.next()??, parts.next()??);
    if parts.next().is_some() {
        return None;
    }
    // A release comes after each of its candidates.
    Some((major, minor, patch, candidate.is_none(), candidate.unwrap_or(0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn latest(v: &str) -> Release {
        Release::Latest(Latest { tag: format!("v{v}"), version: v.into(), assets: vec![] })
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(newer("0.10.0", "0.9.3"));
        assert!(newer("1.0.0", "0.99.99"));
        assert!(!newer("0.6.3", "0.6.3"));
        assert!(!newer("0.6.2", "0.6.10"));
        assert!(newer("0.13.0", "0.12.6"));
        assert!(!newer("0.12.6", "0.13.0"));
        // 1.0.0, after 0.13.0: newer than every 0.x, the Reason CLI's official engine included.
        assert!(newer("1.0.0", "0.13.0"));
        assert!(newer("1.0.0", "0.12.6"));
        assert!(!newer("0.13.0", "1.0.0"));
        assert!(!newer("1.0.0", "1.0.0"));
        assert!(newer("1.0.1", "1.0.0"));
        assert!(newer("1.10.0", "1.9.9"));
    }

    /// A release candidate comes after the release before it and before its own release; candidates go by number.
    /// So a candidate updates to its release, and never back to the release before it.
    #[test]
    fn a_release_candidate_comes_between_the_releases_around_it() {
        let order = ["1.0.12", "1.0.13-rc.1", "1.0.13-rc.2", "1.0.13-rc.10", "1.0.13", "1.0.14-rc.1", "1.1.0-rc.1"];
        for (i, a) in order.iter().enumerate() {
            for (j, b) in order.iter().enumerate() {
                assert_eq!(newer(a, b), i > j, "newer({a}, {b})");
            }
        }
        // A candidate's number is a number.
        assert!(!newer("1.0.13-rc.01", "1.0.13-rc.1"));
        assert!(newer("1.0.13-rc.1", "1.0.13-rc.0"));
    }

    /// A version that is neither of those is never newer: not installed, not restarted onto, not taking the lock from a
    /// daemon of this engine. A daemon of this engine that says such a version is taken over, as ever.
    #[test]
    fn a_version_that_isnt_one_is_never_newer() {
        for odd in [
            "",
            "garbage",
            "1.0",
            "1.0.13.1",
            "v1.0.13",
            "1.0.13-beta.1",
            "1.0.13-rc",
            "1.0.13-rc.",
            "1.0.13-rc1",
            "1.0.13-rc.x",
            "1.0.13-rc.1.2",
            "1.0.13-rc.1-rc.2",
            "+1.0.13",
            "1.0.13 ",
            "1..13",
            "99999999999999999999.0.0",
        ] {
            assert!(!newer(odd, "0.0.0"), "{odd:?}");
            assert!(!newer(odd, odd), "{odd:?}");
            assert!(!newer(odd, "garbage"), "{odd:?}");
            assert!(newer("0.0.0", odd), "{odd:?}");
        }
    }

    #[test]
    fn release_tag_must_be_plain_numbers() {
        let v = |json: &[u8]| latest_from_json(json).map(|l| l.version);
        assert_eq!(v(br#"{"tagName":"v1.0.0"}"#).unwrap(), "1.0.0");
        assert_eq!(v(br#"{"tagName":"1.0.1"}"#).unwrap(), "1.0.1");
        let l = latest_from_json(
            br#"{"tagName":"v1.0.12","isDraft":false,"isPrerelease":false,"assets":[{"name":"Peerly.zip","size":1024}]}"#,
        )
        .unwrap();
        assert_eq!(
            l,
            Latest { tag: "v1.0.12".into(), version: "1.0.12".into(), assets: vec![("Peerly.zip".into(), 1024)] }
        );
        assert_eq!(l.asset_size("Peerly.zip"), Some(1024));
        assert_eq!(l.asset_size("missing.zip"), None);
        assert!(newer(&l.version, "1.0.11"));
        assert!(!newer(&l.version, "1.0.12"));
        // `0-rc` would parse as 0 and look newer than the release it came from.
        assert!(latest_from_json(br#"{"tagName":"v1.0.1-rc.1"}"#).is_err());
        assert!(latest_from_json(br#"{"tagName":"v1.0"}"#).is_err());
        assert!(latest_from_json(br"{}").is_err());
        assert!(latest_from_json(br"not json").is_err());
    }

    /// GitHub's latest release is never a draft or a prerelease; one that says it is one isn't installed all the same.
    #[test]
    fn a_draft_or_a_prerelease_is_never_installed() {
        let draft = latest_from_json(br#"{"tagName":"v9.0.0","isDraft":true,"isPrerelease":false}"#).unwrap_err();
        assert!(format!("{draft}").contains("is a draft"), "{draft}");
        let pre = latest_from_json(br#"{"tagName":"v9.0.0","isDraft":false,"isPrerelease":true}"#).unwrap_err();
        assert!(format!("{pre}").contains("is a prerelease"), "{pre}");
    }

    struct Scratch(PathBuf);
    impl Scratch {
        fn new(name: &str) -> Self {
            let p = std::env::temp_dir().join(format!("rn-update-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn missing_gh_skips_when_public_api_disabled_and_uses_public_api_by_default() {
        let dir = Scratch::new("missing");
        let missing = dir.0.join("no-such-gh");
        let got = query_release_with(&missing, None).await.unwrap();
        assert_eq!(got, Release::Skip("gh is not installed"));

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let body =
            r#"{"tag_name":"v1.2.3","draft":false,"prerelease":false,"assets":[{"name":"Starling.zip","size":42}]}"#;
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });
        let url = format!("http://{addr}/repos/hey-starling/starling/releases/latest");
        let got = query_release_with(&missing, Some(&url)).await.unwrap();
        server.join().unwrap();
        assert_eq!(
            got,
            Release::Latest(Latest {
                tag: "v1.2.3".into(),
                version: "1.2.3".into(),
                assets: vec![("Starling.zip".into(), 42)],
            })
        );
    }

    /// A shell stand-in. Windows can't execute a script as `gh` the way `Command` spawns it, and CI's Windows job
    /// still runs the parse tests above plus `missing_gh_skips`.
    #[cfg(unix)]
    fn fake_gh(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("gh");
        std::fs::write(&path, format!("#!/bin/sh\n[ \"$1\" = --warm ] && exit 0\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        super::super::first_run(&path, "--warm");
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn logged_out_gh_skips() {
        let dir = Scratch::new("logged-out");
        let gh = fake_gh(
            &dir.0,
            r#"echo "not logged in" >&2
exit 1"#,
        );
        let got = query_release_with(&gh, None).await.unwrap();
        assert_eq!(got, Release::Skip("gh is not logged in"));
    }

    /// Offline, `gh auth status` says the token is invalid; whether gh is logged in is read from its store instead.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_login_gh_cant_check_with_github_is_still_a_login() {
        let dir = Scratch::new("offline-login");
        let gh = fake_gh(
            &dir.0,
            r#"case "$1 $2" in
  "auth status") echo "X Failed to log in to github.com account alex (keyring)" >&2; exit 1 ;;
  "auth token") echo "gho_not_a_real_token"; exit 0 ;;
  "release view") printf '%s\n' '{"tagName":"v1.0.3"}'; exit 0 ;;
esac
echo "unexpected: $*" >&2
exit 1"#,
        );
        assert_eq!(query_release(&gh).await.unwrap(), latest("1.0.3"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn gh_release_view_reads_the_tag() {
        let dir = Scratch::new("view");
        let gh = fake_gh(
            &dir.0,
            r#"if [ "$1" = auth ]; then
  case " $* " in
    *" --hostname github.com "*) exit 0 ;;
    *) echo "auth without --hostname github.com: $*" >&2; exit 1 ;;
  esac
fi
if [ "$1" = release ] && [ "$2" = view ]; then
  repo=
  json=
  prev=
  for a in "$@"; do
    if [ "$prev" = --repo ]; then repo=$a; fi
    if [ "$prev" = --json ]; then json=$a; fi
    prev=$a
  done
  if [ "$repo" != hey-starling/starling ]; then echo "wrong repo: $repo" >&2; exit 1; fi
  if [ "$json" != tagName,isDraft,isPrerelease,assets ]; then echo "wrong fields: $json" >&2; exit 1; fi
  printf '%s\n' '{"isDraft":false,"isPrerelease":false,"tagName":"v1.0.1"}'
  exit 0
fi
echo "unexpected: $*" >&2
exit 1"#,
        );
        let got = query_release(&gh).await.unwrap();
        assert_eq!(got, latest("1.0.1"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn gh_release_view_failure_is_an_error() {
        let dir = Scratch::new("view-fail");
        let gh = fake_gh(
            &dir.0,
            r#"if [ "$1" = auth ]; then exit 0; fi
echo "release not found" >&2
exit 1"#,
        );
        let err = query_release(&gh).await.unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("release not found"), "{msg}");
    }

    /// What a check found is kept for doctor, and when to look again follows from it: an hour after an answer, ten
    /// minutes after none (offline, gh not logged in yet). The latest release no newer than this one (older, even) is
    /// never installed. A failure stays on record past the checks after it.
    #[cfg(unix)]
    #[tokio::test]
    async fn each_check_is_kept_and_sets_the_next() {
        let dir = Scratch::new("check");
        let status = dir.0.join("update.json");
        let gh = |name: &str, body: &str| {
            let d = dir.0.join(name);
            std::fs::create_dir_all(&d).unwrap();
            fake_gh(&d, body)
        };
        let older = gh(
            "older",
            r#"if [ "$1" = auth ]; then exit 0; fi
if [ "$1 $2" = "release view" ]; then printf '%s\n' '{"tagName":"v0.9.0"}'; exit 0; fi
echo "never downloads: $*" >&2
exit 91"#,
        );
        let updating = Updates::default();
        assert_eq!(check(&older, &status, &updating).await, (EVERY, None));
        let s = Status::load_from(&status);
        assert_eq!((s.result.as_str(), s.failed_at), ("up to date (latest release 0.9.0)", None));
        let offline = gh(
            "offline",
            r#"if [ "$1" = auth ]; then exit 0; fi
echo "error connecting to api.github.com" >&2
exit 1"#,
        );
        assert_eq!(check(&offline, &status, &updating).await, (RETRY, None));
        let failed = Status::load_from(&status);
        assert!(failed.result.starts_with("failed: no release found (error connecting"), "{failed:?}");
        assert_eq!(failed.failed_at, Some(failed.at));
        let logged_out = gh("logged-out", "exit 1");
        assert_eq!(check_with(&logged_out, &status, &updating, None).await, (RETRY, None));
        assert_eq!(updating.target(), None);
        let s = Status::load_from(&status);
        assert_eq!(s.result, "skipped: gh is not logged in");
        assert_eq!((s.failed_at, s.error.as_deref()), (failed.failed_at, failed.error.as_deref()));
        let lines = last_checks(&s, s.at + 5 * 60_000);
        assert_eq!(lines[0], "  last check 5m ago: skipped: gh is not logged in");
        assert!(lines[1].starts_with("  last failure ") && lines[1].contains("error connecting"), "{lines:?}");
    }

    /// Run inside a temporary Peerly so app detection uses the real executable path and its own OnceLock.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn automatic_peerly_updates_use_the_app_installer() {
        const CHILD: &str = "REASON_NETWORK_TEST_PEERLY_UPDATE";
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root);
            let status = root.join("update.json");
            let gh = root.join("gh");
            let updating = Updates::default();
            assert!(crate::desktop::peerly::app().is_some());
            assert!(updating.begin());
            let start = updating.snapshot(None).await;
            let wait_for_file = |name| {
                let path = root.join(name);
                async move {
                    tokio::time::timeout(Duration::from_secs(10), async {
                        while !path.exists() {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    })
                    .await
                    .unwrap_or_else(|_| panic!("{} was never created", path.display()));
                }
            };
            let observe = async {
                wait_for_file("download-started").await;
                let mut watch = updating.0.subscribe();
                let downloading = tokio::time::timeout(
                    Duration::from_secs(5),
                    watch.wait_for(|s| s.check == Check::Downloading && s.progress == Some(40)),
                )
                .await
                .expect("download progress should reach 40%")
                .unwrap()
                .clone();
                assert_eq!(downloading.check, Check::Downloading, "the updater is still running gh release download");
                assert_eq!(downloading.progress, Some(40));
                assert_ne!(downloading.revision, start.revision);
                assert!(!updating.begin(), "another check joins the one that is downloading");
                std::fs::write(root.join("finish-download"), "").unwrap();
                wait_for_file("install-started").await;
                let installing = updating.snapshot(None).await;
                assert_eq!(installing.check, Check::Installing, "the download finished before unpacking");
                assert_eq!(installing.progress, None);
                assert_ne!(installing.revision, downloading.revision);
                std::fs::write(root.join("finish-install"), "").unwrap();
            };
            let (checked, ()) = tokio::join!(check(&gh, &status, &updating), observe);
            assert_eq!(checked, (EVERY, None));
            let s = Status::load_from(&status);
            assert!(s.error.as_deref().unwrap_or_default().contains("ditto failed"), "{s:?}");
            assert!(matches!(updating.snapshot(None).await.check, Check::Failed(_)));
            assert_eq!(updating.target(), None);
            return;
        }

        use std::os::unix::fs::PermissionsExt;
        let dir = Scratch::new("peerly-check");
        let app = dir.0.join("Starling.app");
        let engine = app.join("Contents/Resources/starling");
        std::fs::create_dir_all(engine.parent().unwrap()).unwrap();
        std::fs::copy(std::env::current_exe().unwrap(), &engine).unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            "<plist><dict><key>CFBundleIdentifier</key><string>com.starling.app</string></dict></plist>",
        )
        .unwrap();
        let zip_name = crate::desktop::peerly::asset("99.0.0");
        let gh = fake_gh(
            &dir.0,
            &format!(
                r#"case "$1 $2" in
  "auth token") exit 0 ;;
  "release view") printf '%s\n' '{{"tagName":"v99.0.0","assets":[{{"name":"{zip_name}","size":5}}]}}'; exit 0 ;;
  "release download")
    root=$(dirname "$0")
    while [ "$1" != --pattern ]; do shift; done
    zip=$2
    while [ "$1" != --dir ]; do shift; done
    stage=$2
    printf he > "$stage/$zip"
    touch "$root/download-started"
    until [ -f "$root/finish-download" ]; do sleep 0.02; done
    printf hello > "$stage/$zip"
    printf '2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824  %s\n' "$zip" > "$stage/$zip.sha256"
    exit 0 ;;
esac
echo "unexpected: $*" >&2
exit 1"#
            ),
        );
        let codesign = dir.0.join("codesign");
        std::fs::write(&codesign, "#!/bin/sh\necho 'TeamIdentifier=TESTTEAM' >&2\n").unwrap();
        std::fs::set_permissions(&codesign, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ditto = dir.0.join("ditto");
        std::fs::write(
            &ditto,
            "#!/bin/sh\nroot=$(dirname \"$0\")\ntouch \"$root/install-started\"\n\
             until [ -f \"$root/finish-install\" ]; do sleep 0.02; done\nexit 9\n",
        )
        .unwrap();
        std::fs::set_permissions(&ditto, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = std::process::Command::new(&engine)
            .args(["--exact", "daemon::update::tests::automatic_peerly_updates_use_the_app_installer", "--nocapture"])
            .env(CHILD, &dir.0)
            .env("REASON_NETWORK_HOME", &dir.0)
            .env("REASON_NETWORK_GH", gh)
            .env("PATH", format!("{}:{}", dir.0.display(), std::env::var("PATH").unwrap_or_default()))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn doctor_says_how_to_get_updates_going() {
        assert_eq!(
            skip_fix("gh is not installed"),
            "Install gh (https://cli.github.com/), then run `gh auth login`, with a GitHub account that can see \
             hey-starling/starling"
        );
        assert_eq!(
            skip_fix("gh is not logged in"),
            "Run `gh auth login`, with a GitHub account that can see hey-starling/starling"
        );
        let no_access = unreadable("no release found (release not found)");
        assert!(
            no_access.starts_with("✗ automatic updates can't run: gh can't read hey-starling/starling"),
            "{no_access}"
        );
        assert!(no_access.contains("`gh auth status`"), "{no_access}");
        let offline = unreadable("no release found (error connecting to api.github.com)");
        assert!(offline.starts_with("! automatic updates: GitHub didn't answer just now"), "{offline}");
        assert_eq!(
            last_checks(&Status::default(), 1)[0],
            "  no check yet: the daemon checks a minute and a half after it starts, then hourly"
        );
    }

    /// Time asleep counts: a wait is over once the wall clock says so, though this process's clock (stopped while the
    /// Mac slept) doesn't; and a wall clock set back holds it up no longer than this process's.
    #[test]
    fn a_wait_ends_by_either_clock() {
        let now = Instant::now();
        let hour = Duration::from_secs(3600);
        let wall = 1_000_000_000_000;
        assert_eq!(left(wall + 3_600_000, now + hour, wall, now), Some(hour));
        // Slept 59 minutes of it: this process saw one go by, the wall clock all of them.
        assert_eq!(left(wall + 3_600_000, now + hour, wall + 3_600_000, now + Duration::from_secs(60)), None);
        // The wall clock set back a day: done when this process's hour is.
        assert_eq!(left(wall + 3_600_000, now + hour, wall - 86_400_000, now + hour), None);
        assert!(left(wall + 3_600_000, now + hour, wall - 86_400_000, now).is_some());
    }

    /// The daemon after a restart onto an update says so once, if it is the version installed.
    #[test]
    fn the_next_daemon_tells_of_the_update() {
        let dir = Scratch::new("updated");
        let path = dir.0.join("updated.json");
        let note =
            |to: &str, at: i64| write_json(&path, &Updated { from: "1.0.12".into(), to: to.into(), at }).unwrap();
        note("1.0.13", 1_000);
        let news = |title: &str, body: &str| Some((title.to_string(), body.to_string()));
        assert_eq!(
            update_news(&path, "1.0.13", 61_000, false, crate::i18n::Lang::Zh),
            news("Starling 已更新到 1.0.13", "从 1.0.12 升级")
        );
        assert!(!path.exists());
        assert_eq!(update_news(&path, "1.0.13", 61_000, false, crate::i18n::Lang::Zh), None, "once");
        // With Claude Code's plugin here: sessions open from before keep the @ list they loaded until told.
        note("1.0.13", 1_000);
        assert_eq!(
            update_news(&path, "1.0.13", 61_000, true, crate::i18n::Lang::Zh),
            news("Starling 已更新到 1.0.13", "已开着的 Claude Code 会话运行 /reload-plugins 刷新 @ 列表")
        );
        note("1.0.13", 1_000);
        assert_eq!(
            update_news(&path, "1.0.13", 61_000, false, crate::i18n::Lang::En),
            news("Starling updated to 1.0.13", "Updated from 1.0.12")
        );
        note("1.0.13", 1_000);
        assert_eq!(
            update_news(&path, "1.0.13", 61_000, true, crate::i18n::Lang::En),
            news(
                "Starling updated to 1.0.13",
                "Run /reload-plugins in open Claude Code sessions to refresh the @ list"
            )
        );
        note("1.0.13", 1_000);
        assert_eq!(update_news(&path, "1.0.12", 61_000, false, crate::i18n::Lang::Zh), None, "it didn't take");
        assert!(!path.exists());
        note("1.0.13", 1_000);
        assert_eq!(
            update_news(&path, "1.0.13", 1_000 + UPDATED_NEWS_MS, false, crate::i18n::Lang::Zh),
            None,
            "old news"
        );
    }

    #[test]
    fn busy_while_something_is_under_way() {
        let d = super::super::test_daemon(crate::config::Config::default());
        assert_eq!(d.busy(), None);
        d.under_way.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(d.busy().as_deref(), Some("1 request from this machine's sessions"));
        d.under_way.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        d.lock_inner().in_flight.insert("m1".into(), Instant::now());
        assert_eq!(d.busy().as_deref(), Some("handing a message to a session"));
        // Unconfirmed past its time, it is tried again after a restart as it would be anyway.
        let stale = Instant::now() - super::super::mail::IN_FLIGHT_TTL - Duration::from_secs(1);
        d.lock_inner().in_flight.insert("m1".into(), stale);
        assert_eq!(d.busy(), None);
        d.lock_inner().codex_watch.insert("codex:1".into());
        assert_eq!(d.busy().as_deref(), Some("a Codex turn with mail waiting for it"));
    }

    #[tokio::test]
    async fn update_peerly_in_review_mode_requires_approval_even_without_about() {
        let binding = crate::config::Feishu { ready: true, callback_ready: true, ..crate::feishu::tests::binding() };
        let cfg = crate::config::Config {
            execution_mode: crate::config::ExecutionMode::Review,
            feishu: Some(binding),
            projects: vec![crate::config::Project::at("/work/api")],
            ..Default::default()
        };
        let d = Arc::new(super::super::test_daemon(cfg));
        let key = "codex:1".to_string();
        d.register(Some(1), crate::proto::SessionReg::at(&key, "/work/api"), crate::git::GitInfo::default()).unwrap();

        // Calling update_peerly with about=None in Review mode MUST still go through ask_decision and block until denied
        // (or refuse immediately on headless hosts with no local dialog) without starting the updater.
        let d2 = d.clone();
        let key2 = key.clone();
        let task = tokio::spawn(async move { d2.update_peerly_action(key2, None).await });

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let request_id = loop {
            if let Some(id) = d.asks.lock().unwrap().get(&key).map(|up| up.request_id.clone()) {
                break Some(id);
            }
            if task.is_finished() {
                break None;
            }
            assert!(tokio::time::Instant::now() < deadline, "timed out waiting for ask or refusal");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        if let Some(request_id) = request_id {
            assert!(d.resolve_ask(&request_id, false).await);
            let reply = task.await.unwrap().unwrap();
            assert!(reply.starts_with("未执行升级：") || reply.starts_with("Update not started: "), "{reply}");
        } else {
            let err = task.await.unwrap().expect_err("review mode without local dialog or about must refuse");
            assert!(err.to_string().contains("has no screen to ask"), "{err}");
        }
        assert_eq!(d.updating.snapshot(None).await.check, Check::Idle, "denied review must not start updater");
    }
}
