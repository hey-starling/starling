//! Who is where: this machine's sessions, teammates' sessions (from their presence), and resolving an address
//! like `alice/api-cursor`, `repo:api` or `*` to recipients.

use super::Daemon;
use crate::{
    CLI,
    git::GitInfo,
    hosts::agent,
    hosts::claude::{self, ClaudeSession},
    hosts::doing,
    network::net::{Presence, Remote},
    network::team::TeamState,
    proto::*,
    store::Remembered,
    util,
};
use anyhow::{Result, bail};
use iroh::EndpointId;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// A resolved recipient.
pub(super) enum Target {
    /// A session on this machine; `key` is set when it is running.
    Session { address: String, key: Option<String> },
    /// A project on this machine, which picks the session (`route`).
    Project { address: String, name: String },
    /// A project, session or person on a teammate's machine; `project`: a project there, whose machine picks the
    /// session (and doesn't say which).
    Remote { address: String, machine: EndpointId, machine_name: String, online: bool, project: bool },
}

impl Target {
    pub(super) fn address(&self) -> String {
        match self {
            Target::Session { address, .. } | Target::Project { address, .. } | Target::Remote { address, .. } => {
                address.clone()
            }
        }
    }
}

/// Something an address can match.
struct Cand {
    person: String,
    name: String,
    machine: String,
    live: bool,
    repo: Option<String>,
    place: Place,
    /// A project's row (a machine of this build lists its projects in place of its sessions).
    project: bool,
    /// Whether a message to a group (`*`, `alex/*`, `repo:…`) goes to it: not to this machine's own sessions, which
    /// its projects stand for.
    group: bool,
    /// The name a session here goes by now, when `name` is one it had (`Daemon::renamed`).
    now: Option<String>,
}

enum Place {
    Local(Option<String>),
    Project,
    Remote(EndpointId, bool),
}

/// The one machine a message may go to, by its key: this one, or a teammate's.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Pin {
    Here,
    Machine(EndpointId),
}

/// How long, and how many of, the messages a teammate's machine sent this one it is told how they get on.
const PROGRESS_KEPT_MS: i64 = 24 * 3_600_000;
const PROGRESS_PER_MACHINE: u32 = 100;

/// How old a scan of this machine's sessions (`Scan`) may be for a lookup that will do with a recent one
/// (`Request::Who`'s `recent`): an `@` send looks the directory up for every prompt, and a full scan (Codex's sessions,
/// Claude Code's, what each is doing) can take seconds on a busy machine, every time.
pub(super) const RECENT_SCAN: std::time::Duration = std::time::Duration::from_secs(3);

/// A full scan of this machine's sessions (`Daemon::scan`): when it began, Claude Code's sessions as its registry had
/// them, and what each session was doing (by its key; `pid:<n>` for a Claude Code session without Reason Network).
pub(super) struct Scan {
    at: std::time::Instant,
    claude: Vec<ClaudeSession>,
    doings: HashMap<String, String>,
}

impl Scan {
    /// Whether it saw Claude Code's session `key` (`claude-code:<its id>`).
    fn has(&self, key: &str) -> bool {
        let id = key.strip_prefix(agent::CLAUDE_CODE).and_then(|k| k.strip_prefix(':'));
        id.is_some_and(|id| self.claude.iter().any(|c| c.session_id.as_deref() == Some(id)))
    }
}

impl Daemon {
    /// A CLI can reply just after daemon startup, before a directory poll discovers its host.
    pub(super) async fn discover_sender(self: &Arc<Self>, from: &str) -> Result<()> {
        let known = {
            let mut g = self.lock_inner();
            self.prune(&mut g);
            g.live.contains_key(from) || g.live.values().any(|l| self.addr(&l.name) == from || l.name == from)
        };
        // Unit daemons have synthetic sessions; never scan the developer's actual agents for them.
        if known || cfg!(test) {
            return Ok(());
        }
        // Seen by a scan a moment ago: what a scan finds of it, that one found.
        if self.recent_scan(Some(from)).is_some() {
            return Ok(());
        }
        self.codex.lock().await.invalidate();
        self.local_rows(None, false).await?;
        Ok(())
    }

    /// The last scan of this machine's sessions, if it is under `RECENT_SCAN` old and has `me` (running, or seen by it):
    /// one that came on since is looked for afresh.
    fn recent_scan(&self, me: Option<&str>) -> Option<Arc<Scan>> {
        let scan = self.last_scan.lock().unwrap().clone().filter(|s| s.at.elapsed() < RECENT_SCAN)?;
        let has = |k: &str| self.lock_inner().live.contains_key(k) || scan.has(k);
        me.is_none_or(has).then_some(scan)
    }

    /// This machine's sessions: running ones, plus (if `unmanaged`) Claude Code sessions without Reason Network.
    pub(super) async fn local_rows(self: &Arc<Self>, me: Option<&str>, unmanaged: bool) -> Result<Vec<SessionInfo>> {
        self.local_rows_with(me, unmanaged, false).await
    }

    /// The same, from a scan a few seconds old where that will do (`recent`) and there is one (`recent_scan`): the
    /// running sessions are as they are now either way.
    async fn local_rows_with(
        self: &Arc<Self>,
        me: Option<&str>,
        unmanaged: bool,
        recent: bool,
    ) -> Result<Vec<SessionInfo>> {
        let scan = match recent.then(|| self.recent_scan(me)).flatten() {
            Some(scan) => scan,
            None => self.scan().await?,
        };
        let (claude, doings) = (&scan.claude, &scan.doings);
        let cfg = self.cfg();
        let mut cwds: Vec<String> = self.lock_inner().live.values().map(|l| l.reg.cwd.clone()).collect();
        cwds.extend(claude.iter().filter_map(|c| c.cwd.clone()));
        let mut gits: HashMap<String, GitInfo> = HashMap::new();
        for cwd in cwds {
            let info = self.git(&cwd).await;
            gits.insert(cwd, info);
        }

        let mut g = self.lock_inner();
        self.prune(&mut g);
        for l in g.live.values_mut() {
            if let Some(info) = gits.get(&l.reg.cwd) {
                l.git = info.clone();
            }
        }
        let mut rows = Vec::new();
        let mut matched = HashSet::new();
        for l in g.live.values() {
            let mut row = self.row(&l.name, &l.reg.agent, &l.reg.cwd, Some(&l.git));
            // The person's terminal is no project's session.
            if !super::projects::is_terminal(&l.reg.key) {
                row.project = cfg.project_of(&l.reg.cwd, &l.dirs).map(|p| p.name());
            }
            row.since = Some(l.since);
            if let Some((st, at)) = &l.status {
                row.status = st.clone();
                row.since = Some(*at);
            }
            // Claude Code's registry knows whether the session is busy or idle.
            if let Some(c) = claude.iter().find(|c| claude_match(c, &l.reg)) {
                matched.insert(c.pid);
                if let Some(st) = &c.status {
                    row.status = st.clone();
                    row.since = c.status_updated_at.or(row.since);
                }
            }
            row.doing = l.doing.clone().or_else(|| doings.get(&l.reg.key).cloned());
            row.tier = l.reg.tier;
            row.unread = g.unread_count(&row.address)?;
            row.is_me = me == Some(l.reg.key.as_str());
            rows.push(row);
        }
        if unmanaged {
            for c in claude.iter().filter(|c| !matched.contains(&c.pid)) {
                let cwd = c.cwd.clone().unwrap_or_default();
                let name = c.label().unwrap_or_else(|| format!("claude-{}", c.pid));
                let mut row = self.row(&name, agent::CLAUDE_CODE, &cwd, gits.get(&cwd));
                row.project = cfg.project_for(&cwd).map(|p| p.name());
                row.status = c.status.clone().unwrap_or_else(|| "live".into());
                row.since = c.status_updated_at.or(c.started_at);
                row.doing = doings.get(&format!("pid:{}", c.pid)).cloned();
                rows.push(row);
            }
        }
        Ok(rows)
    }

    /// Scans this machine's sessions afresh: Codex's, Claude Code's (each put on the network as it is, by the name it
    /// goes by), and what each is doing. Kept as the last scan (`recent_scan`).
    async fn scan(self: &Arc<Self>) -> Result<Arc<Scan>> {
        let at = std::time::Instant::now();
        if self.headless {
            let scan = Arc::new(Scan { at, claude: Vec::new(), doings: HashMap::new() });
            *self.last_scan.lock().unwrap() = Some(scan.clone());
            return Ok(scan);
        }
        self.discover_codex().await;
        let claude = self.shared(tokio::task::spawn_blocking(claude::scan).await?);

        // With Claude Code on Reason Network, every open Claude session is on it: sessions started before Reason Network was set
        // up have no Reason Network tools, but take messages through their own socket and reply with the CLI.
        if claude::wired() {
            let now = util::now_ms();
            for c in &claude {
                let git = match &c.cwd {
                    Some(cwd) => self.git(cwd).await,
                    None => GitInfo::default(),
                };
                self.claude_seen(c, git, now);
            }
        }
        // A Claude Code session someone renamed (or its desktop app titled) goes by that name here too; by the first
        // free `-2`, `-3`, … of it when another session here goes or went by it (offline, or before a rename of its own).
        let renames: Vec<(String, String)> = {
            let g = self.lock_inner();
            g.live
                .iter()
                .filter(|(_, l)| l.reg.agent == agent::CLAUDE_CODE)
                .filter_map(|(k, l)| {
                    let name = util::slug(claude.iter().find(|c| claude_match(c, &l.reg))?.chosen_name()?);
                    let suffixed = (2..10).any(|i| util::joined(&name, &i.to_string()) == l.name);
                    (!name.is_empty() && name != l.name && !suffixed).then(|| (k.clone(), name))
                })
                .collect()
        };
        for (key, name) in renames {
            let tries = std::iter::once(name.clone()).chain((2..10).map(|i| util::joined(&name, &i.to_string())));
            for n in tries {
                if self.set_status(&key, None, Some(n)).is_ok() {
                    break;
                }
            }
        }
        // What each session is doing, from what its agent records anyway (title, task in progress).
        let sources: Vec<(String, doing::Source)> = {
            let g = self.lock_inner();
            let live = g.live.iter().map(|(k, l)| {
                let session = claude.iter().find(|c| claude_match(c, &l.reg)).and_then(|c| c.session_id.clone());
                let session = session.or_else(|| l.reg.agent_session_id.clone());
                (k.clone(), doing::Source { agent: l.reg.agent.clone(), session, transcript: l.transcript.clone() })
            });
            let unmanaged = claude.iter().map(|c| {
                let source =
                    doing::Source { agent: agent::CLAUDE_CODE.into(), session: c.session_id.clone(), transcript: None };
                (format!("pid:{}", c.pid), source)
            });
            live.chain(unmanaged).collect()
        };
        let doings: HashMap<String, String> = tokio::task::spawn_blocking(move || {
            sources.into_iter().filter_map(|(k, s)| Some((k, doing::of(&s)?))).collect()
        })
        .await?;
        let scan = Arc::new(Scan { at, claude, doings });
        *self.last_scan.lock().unwrap() = Some(scan.clone());
        Ok(scan)
    }

    /// Discover even without a team or an open directory window: an old session has no MCP or hooks to announce it.
    pub(super) async fn codex_loop(self: Arc<Self>) {
        loop {
            self.discover_codex().await;
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    }

    pub(super) async fn agy_loop(self: Arc<Self>) {
        loop {
            self.discover_agy().await;
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    }

    async fn discover_codex(self: &Arc<Self>) {
        // Unit daemons use synthetic sessions, never discover or message the developer's real agents.
        if self.headless || cfg!(test) {
            return;
        }
        // Serialize scans and their application, so a slower snapshot never removes a newer one.
        let mut scanner = self.codex.lock().await;
        match scanner.scan().await {
            Ok(sessions) => self.codex_sessions(sessions).await,
            Err(e) => {
                self.codex_sessions(Vec::new()).await;
                super::log(&format!("looking for Codex sessions: {e:#}"));
            }
        }
    }

    async fn discover_agy(self: &Arc<Self>) {
        if self.headless || cfg!(test) {
            return;
        }
        let mut scanner = self.agy.lock().await;
        match scanner.scan().await {
            Ok(sessions) => self.agy_sessions(sessions).await,
            Err(e) => {
                self.agy_sessions(Vec::new()).await;
                super::log(&format!("looking for AGY sessions: {e:#}"));
            }
        }
    }

    async fn codex_sessions(self: &Arc<Self>, sessions: Vec<crate::hosts::codex::Session>) {
        self.scanned_sessions("codex", sessions).await;
    }

    async fn agy_sessions(self: &Arc<Self>, sessions: Vec<crate::hosts::codex::Session>) {
        self.scanned_sessions(agent::AGY, sessions).await;
    }

    async fn scanned_sessions(self: &Arc<Self>, agent_kind: &str, sessions: Vec<crate::hosts::codex::Session>) {
        let mut held = HashSet::new();
        for s in sessions {
            // Its process ended since the scan: no session, though its file was open then (one on here goes below).
            if !util::pid_alive(s.pid) {
                continue;
            }
            let key = format!("{agent_kind}:{}", s.id);
            let moved = {
                let g = self.lock_inner();
                g.live.get(&key).or_else(|| g.parked.get(&key)).is_some_and(|l| !l.hooked && l.reg.cwd != s.cwd)
            };
            let git = if moved && !self.off_network(&key, &s.cwd) { Some(self.git(&s.cwd).await) } else { None };
            let rejoined = {
                let mut g = self.lock_inner();
                // Real hooks remain authoritative. MCP alone vouches for liveness, not the record's old folders.
                if g.off.contains_key(&key) || g.live.get(&key).or_else(|| g.parked.get(&key)).is_some_and(|l| l.hooked)
                {
                    continue;
                }
                let outside = !self.folder_admitted(&s.cwd) || s.dirs.iter().any(|d| !self.folder_admitted(d));
                let was_live = g.live.contains_key(&key);
                let mut rejoined = false;
                if let Some(mut l) = g.live.remove(&key).or_else(|| g.parked.remove(&key)) {
                    let changed = l.reg.cwd != s.cwd || l.dirs != s.dirs;
                    l.scanned = true;
                    (l.reg.cwd, l.dirs) = (s.cwd.clone(), s.dirs.clone());
                    if let Some(git) = git {
                        l.git = git;
                    }
                    if changed {
                        // A reconnect or daemon restart must not admit it using its previous registered folder.
                        if let Err(e) = g.store.upsert_session(&super::sessions::remembered(&l, util::now_ms())) {
                            super::log(&format!("saving {} session {} folders: {e:#}", agent::label(agent_kind), s.id));
                        }
                        self.presence_changed();
                    }
                    if outside {
                        if l.conn.is_some() {
                            g.parked.insert(key.clone(), l);
                        }
                    } else {
                        rejoined = !was_live;
                        g.live.insert(key.clone(), l);
                    }
                } else if let Ok(Some(mut r)) = g.store.session_by_key(&key)
                    && (r.cwd != s.cwd || r.dirs != s.dirs)
                {
                    (r.cwd, r.dirs) = (s.cwd.clone(), s.dirs.clone());
                    if let Err(e) = g.store.upsert_session(&r) {
                        super::log(&format!("saving {} session {} folders: {e:#}", agent::label(agent_kind), s.id));
                    }
                }
                if outside {
                    continue;
                }
                rejoined
            };
            held.insert(key.clone());
            let joining = !self.lock_inner().live.contains_key(&key);
            if joining {
                let git = self.git(&s.cwd).await;
                let agy_push =
                    agent_kind == agent::AGY && self.agy_desktop_pushable(&self.lock_inner(), &s.id, false).is_some();
                let reg = SessionReg {
                    key: key.clone(),
                    agent: agent_kind.into(),
                    cwd: s.cwd.clone(),
                    agent_session_id: Some(s.id.clone()),
                    pid: Some(s.pid),
                    tier: if agent_kind == "codex" || agy_push { Tier::Push } else { Tier::Pull },
                    name: None,
                };
                let (cwd_init, dirs_init) = (s.cwd.clone(), s.dirs.clone());
                let (pid_init, exec_init) = (s.pid, s.exec);
                let id_init = s.id.clone();
                if let Err(e) = self.register_quiet_with(None, reg, git, super::sessions::Said::Guess, move |g, k| {
                    let agy_push = agent_kind == agent::AGY
                        && g.live
                            .get(k)
                            .is_some_and(|l| self.agy_desktop_pushable(g, &id_init, l.push_failed).is_some());
                    if let Some(l) = g.live.get_mut(k) {
                        l.scanned = true;
                        if l.conn.is_none() && !l.hooked {
                            l.reg.pid = Some(pid_init);
                            l.reg.cwd = cwd_init;
                            l.last_hook = Some(util::now_ms());
                            l.dirs = dirs_init;
                            l.reg.tier = if (agent_kind == "codex"
                                && !exec_init
                                && !l.push_failed
                                && agent::codex_bin(Some(pid_init)).is_some())
                                || agy_push
                            {
                                Tier::Push
                            } else {
                                Tier::Pull
                            };
                        }
                    }
                }) {
                    super::log(&format!("adding {} session {}: {e:#}", agent::label(agent_kind), s.id));
                    continue;
                }
            }
            let mut g = self.lock_inner();
            let mut can_push = false;
            let agy_push = agent_kind == agent::AGY
                && g.live.get(&key).is_some_and(|l| self.agy_desktop_pushable(&g, &s.id, l.push_failed).is_some());
            if let Some(l) = g.live.get_mut(&key) {
                l.scanned = true;
                if l.conn.is_none() && !l.hooked {
                    l.reg.pid = Some(s.pid);
                    l.reg.cwd = s.cwd;
                    l.last_hook = Some(util::now_ms());
                    l.dirs = s.dirs;
                    // No hooks can feed an old exec's current turn, and queue would be aborted as exec exits.
                    let previous = l.reg.tier;
                    l.reg.tier = if (agent_kind == "codex"
                        && !s.exec
                        && !l.push_failed
                        && agent::codex_bin(Some(s.pid)).is_some())
                        || agy_push
                    {
                        Tier::Push
                    } else {
                        Tier::Pull
                    };
                    can_push = previous != Tier::Push && l.reg.tier == Tier::Push;
                }
            }
            if let Some(l) = g.live.get(&key)
                && joining
            {
                let _ = g.store.upsert_session(&super::sessions::remembered(l, util::now_ms()));
            }
            // A thread that was exec's is now held by an interactive client: deliver the mail that waited for it.
            if (joining || rejoined || can_push) && g.live.get(&key).is_some_and(|l| l.reg.tier == Tier::Push) {
                let address = self.addr(&g.live[&key].name);
                let pending = g.pending(&address).unwrap_or_default();
                let waking = self.waking(&g, &key, pending);
                if !waking.is_empty() {
                    self.deliver(&mut g, &key, waking, true);
                }
            }
        }
        let mut g = self.lock_inner();
        let gone: Vec<String> = g
            .live
            .iter()
            .filter(|(key, l)| {
                l.reg.agent == agent_kind && l.scanned && l.conn.is_none() && !l.hooked && !held.contains(*key)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in gone {
            if let Some(l) = g.live.remove(&key) {
                let _ = g.store.touch_session(&l.name, util::now_ms());
                self.presence_changed();
            }
        }
    }

    /// A live Claude Code session in Claude Code's own registry: on the network, and the conversation its process is in.
    pub(super) fn claude_seen(self: &Arc<Self>, c: &ClaudeSession, git: GitInfo, now: i64) {
        let Some(id) = &c.session_id else { return };
        let key = format!("{}:{id}", agent::CLAUDE_CODE);
        // Its process is in this conversation now: after `/clear`, the one it was in has ended, though its MCP server
        // (which the registration names by this process) hasn't said so; until then mail for it would go to this one.
        // Registering it ends that one (by the process), and puts it on in its place; known already, it ends it here.
        let has_socket = c.messaging_socket_path.is_some();
        if self.lock_inner().live.contains_key(&key) {
            let mut g = self.lock_inner();
            let before: Vec<String> = g
                .live
                .iter()
                .filter(|(k, l)| l.reg.agent == agent::CLAUDE_CODE && l.reg.pid == Some(c.pid) && **k != key)
                .map(|(k, _)| k.clone())
                .collect();
            let ended = self.moved_on(&mut g, before, now);
            super::sessions::went_on_from(&mut g, &key, &ended);
            if let Some(l) = g.live.get_mut(&key) {
                l.last_hook = Some(now);
                if has_socket && !l.push_failed {
                    l.reg.tier = Tier::Push;
                }
            }
        } else {
            let reg = SessionReg {
                key: key.clone(),
                agent: agent::CLAUDE_CODE.into(),
                cwd: c.cwd.clone().unwrap_or_else(|| "/".into()),
                agent_session_id: Some(id.clone()),
                pid: Some(c.pid),
                tier: Tier::Push,
                name: c.named_label(),
            };
            match self.register_quiet_with(None, reg, git, super::sessions::Said::Guess, |g, k| {
                if let Some(l) = g.live.get_mut(k) {
                    l.last_hook = Some(now);
                    if has_socket && !l.push_failed {
                        l.reg.tier = Tier::Push;
                    }
                }
            }) {
                Ok((_, (k, pending))) if !pending.is_empty() => {
                    let mut g = self.lock_inner();
                    self.deliver(&mut g, &k, pending, true);
                }
                Ok(_) => {}
                Err(e) => {
                    super::log(&format!("adding the Claude session of process {}: {e:#}", c.pid));
                }
            }
        }
    }

    fn row(&self, name: &str, agent: &str, cwd: &str, git: Option<&GitInfo>) -> SessionInfo {
        SessionInfo {
            address: self.addr(name),
            name: name.to_string(),
            person: self.person.clone(),
            machine: self.machine.clone(),
            agent: agent.to_string(),
            cwd: util::tilde(cwd),
            repo: self.declared_repo(cwd).or_else(|| git.and_then(|g| g.repo.clone())),
            branch: git.and_then(|g| g.branch.clone()),
            status: "live".into(),
            since: None,
            doing: None,
            tier: Tier::None,
            unread: 0,
            is_me: false,
            sessions: None,
            project: None,
            members: None,
            person_name: None,
        }
    }

    /// Claude Code sessions in registered projects, none this machine keeps off the network.
    fn shared(&self, mut claude: Vec<ClaudeSession>) -> Vec<ClaudeSession> {
        let off = |id: &String| self.left_out(&format!("{}:{id}", agent::CLAUDE_CODE)).unwrap_or(true);
        claude.retain(|c| {
            c.cwd.as_deref().is_some_and(|d| self.folder_admitted(d)) && !c.session_id.as_ref().is_some_and(off)
        });
        claude
    }

    /// Sessions this machine remembers (gone for now), but none kept off the network.
    fn remembered(&self, g: &super::Inner) -> Vec<Remembered> {
        let live: HashSet<&str> = g.live.values().map(|l| l.name.as_str()).collect();
        let mut known = g.store.sessions().unwrap_or_default();
        known.retain(|r| !live.contains(r.name.as_str()) && !self.kept_off(g, r));
        known
    }

    /// What this machine tells teammates about itself: its projects, in place of its sessions.
    pub async fn presence(self: &Arc<Self>) -> Presence {
        let local = self.local_rows(None, false).await.unwrap_or_default();
        let projects = self.project_rows(&local).await;
        self.presence_of(projects, &local)
    }

    /// A row per registered project, read as a session's by engines from before projects (so they can message it): its
    /// name, a line on it with how many of its sessions are online, and how soon the one a message would go to sees it
    /// (never `none`, which those engines take for offline: with no session or several, it waits in the inbox). And
    /// which sessions those are, for a teammate to pick one (`members`).
    async fn project_rows(self: &Arc<Self>, local: &[SessionInfo]) -> Vec<SessionInfo> {
        let cfg = self.cfg();
        let odd = cfg.odd_projects();
        // As teammates keep it: never another's account in the roster, one who joined after it was set included.
        let people = self.team_state().map(|t| t.people()).unwrap_or_default();
        let person_name =
            cfg.person_name(&self.person).filter(|n| util::names_another(n, &self.person, &people).is_none());
        let mut rows = Vec::new();
        for p in cfg.projects.iter().filter(|p| !odd.contains(p)) {
            let name = p.name();
            let mine: Vec<&SessionInfo> =
                local.iter().filter(|s| s.tier != Tier::None && s.project.as_deref() == Some(&name)).collect();
            let n = mine.len();
            let git = self.git(&crate::config::expand_home(p.working_directory())).await;
            let mut row = self.row(&name, "project", &crate::config::expand_home(p.working_directory()), Some(&git));
            row.branch = None;
            row.status = match n {
                0 => "no sessions".into(),
                _ if mine.iter().any(|s| s.status == "busy") => "busy".into(),
                _ => "idle".into(),
            };
            let online = match n {
                0 => "no session online".to_string(),
                1 => "1 session online".to_string(),
                n => format!("{n} sessions online"),
            };
            row.doing = Some(match p.description_summary() {
                Some(d) => format!("{d} · {online}"),
                None => online,
            });
            row.tier = match mine.as_slice() {
                [one] => one.tier,
                _ => Tier::Pull,
            };
            row.sessions = Some(n as u32);
            // By name: the same sessions in another order are no news to teammates (`presence_loop`).
            let mut members: Vec<ProjectSession> = mine
                .iter()
                .map(|s| ProjectSession {
                    name: s.name.clone(),
                    agent: s.agent.clone(),
                    status: if matches!(s.status.as_str(), "busy" | "idle") { s.status.clone() } else { "live".into() },
                })
                .collect();
            members.sort_by(|a, b| a.name.cmp(&b.name));
            row.members = Some(members);
            row.person_name = person_name.clone();
            rows.push(row);
        }
        rows
    }

    /// `projects` as teammates are told of them, and the names this machine's sessions answer to (what they send
    /// from): not shown, but a teammate's engine, older ones too, can reply to them.
    fn presence_of(&self, mut projects: Vec<SessionInfo>, local: &[SessionInfo]) -> Presence {
        if !self.cfg().share_paths {
            for s in &mut projects {
                s.cwd =
                    std::path::Path::new(&s.cwd).file_name().map_or("~".into(), |n| n.to_string_lossy().into_owned());
            }
        }
        // A project that takes messages from no teammate has no session for them to pick.
        for s in &mut projects {
            if self.project_named(&s.name).is_none_or(|p| p.senders.as_ref().is_some_and(Vec::is_empty)) {
                s.members = None;
            }
        }
        let g = self.lock_inner();
        let mut remembered = self.remembered(&g);
        remembered.sort_by_key(|r| -r.last_seen);
        let mut known: Vec<String> = Vec::new();
        let live = local.iter().filter(|s| s.tier != Tier::None).map(|s| s.name.clone());
        // And the names they had before they were renamed (`Daemon::renamed`): a teammate's answer to what one sent
        // by an older name reaches it.
        let old = g
            .store
            .old_names()
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, key)| g.live.contains_key(key) || remembered.iter().any(|r| r.key == *key));
        let old: Vec<String> = old.map(|(name, _)| name).collect();
        for n in live.chain(remembered.into_iter().map(|r| r.name)).chain(old) {
            if !known.contains(&n) && !projects.iter().any(|p| p.name == n) {
                known.push(n);
            }
        }
        known.truncate(100);
        let progress = self.progress(&g);
        Presence {
            sessions: projects,
            known,
            features: [crate::files::FEATURE, crate::files::STREAMS, crate::progress::FEATURE, super::watch::NOTICES]
                .into_iter()
                .chain(self.desk_on().then_some(super::desk::FEATURE))
                .map(String::from)
                .collect(),
            progress,
            label: self.cfg().device.label(),
        }
    }

    /// How the messages each teammate's machine sent this one lately get on, each for that machine only (`to`).
    fn progress(&self, g: &super::Inner) -> Vec<crate::progress::Progress> {
        let Some(team) = g.team.as_ref() else { return Vec::new() };
        let me = self.key.public();
        let since = util::now_ms() - PROGRESS_KEPT_MS;
        let mut out = Vec::new();
        for m in team.active().filter(|m| m.endpoint != me) {
            let Ok(steps) = g.store.progress_of(
                &team.id,
                &m.person,
                &m.machine,
                &m.endpoint.to_string(),
                since,
                PROGRESS_PER_MACHINE,
            ) else {
                continue;
            };
            out.extend(steps.into_iter().map(|p| crate::progress::Progress { to: Some(m.endpoint), ..p }));
        }
        out
    }

    pub(super) async fn who(
        self: &Arc<Self>,
        me: Option<String>,
        filter: Option<String>,
        all: bool,
    ) -> Result<Directory> {
        self.who_with(me, filter, all, false).await
    }

    /// The same, with this machine's sessions from a scan a few seconds old where that will do (`recent`: `@` sends).
    pub(super) async fn who_with(
        self: &Arc<Self>,
        me: Option<String>,
        filter: Option<String>,
        all: bool,
        recent: bool,
    ) -> Result<Directory> {
        // A session kept off the network sees none of it, even one whose client still takes it for registered. (A
        // person's terminal names no session.)
        if let Some(k) = &me
            && self.left_out(k)?
        {
            bail!(crate::config::not_registered());
        }
        let sessions = self.local_rows_with(me.as_deref(), true, recent).await?;
        let mut rows = self.project_rows(&sessions).await;
        rows.extend(sessions);
        if all {
            let g = self.lock_inner();
            for r in self.remembered(&g) {
                let git = GitInfo { root: None, repo: r.repo.clone(), branch: r.branch.clone() };
                let mut row = self.row(&r.name, &r.agent, &r.cwd, Some(&git));
                row.status = "offline".into();
                row.since = Some(r.last_seen);
                row.doing = r.doing.clone();
                row.tier = r.tier;
                row.unread = g.unread_count(&row.address)?;
                rows.push(row);
            }
        }
        let mut machines = self.machines();
        if let Some(here) = machines.iter_mut().find(|m| m.is_me) {
            (here.desk, here.label) = (self.desk_on(), self.cfg().device.label());
        }
        if let (Some(net), Some(team)) = (self.net(), self.team_state()) {
            let remotes = net.remotes();
            as_said(&mut machines, &remotes);
            rows.extend(remote_rows(&team, remotes, all));
        }
        if let Some(f) = filter.map(|f| f.to_lowercase()).filter(|f| !f.is_empty()) {
            rows.retain(|r| {
                [&r.address, &r.agent, &r.cwd, &r.machine]
                    .into_iter()
                    .chain([&r.repo, &r.branch, &r.doing].into_iter().flatten())
                    .any(|s| s.to_lowercase().contains(&f))
            });
        }
        // Me first, then teammates; on Reason Network before not; live before offline.
        let rank = |r: &SessionInfo| {
            (
                r.person != self.person,
                r.person.clone(),
                r.machine.clone(),
                r.tier == Tier::None,
                r.status == "offline",
                r.name.clone(),
            )
        };
        rows.sort_by_key(rank);
        Ok(Directory {
            team: self.team_state().map(|t| t.shown_name()),
            person: self.person.clone(),
            machine: self.machine.clone(),
            machines,
            sessions: rows,
            invite_line: self.current_link().map(|l| crate::invite_line(&l)),
        })
    }

    /// Every address target we know about, here and on teammates' machines.
    fn candidates(&self, g: &super::Inner, remotes: &HashMap<EndpointId, Remote>) -> Vec<Cand> {
        let mut out = Vec::new();
        let projects = self.project_names();
        let cfg = self.cfg();
        for p in cfg.projects.iter().filter(|p| projects.contains(&p.name())) {
            out.push(Cand {
                person: self.person.clone(),
                name: p.name(),
                machine: self.machine.clone(),
                live: true,
                repo: self.repo_of(&crate::config::expand_home(p.working_directory())),
                place: Place::Project,
                project: true,
                group: true,
                now: None,
            });
        }
        // This machine's sessions answer by their own names (what they sent from), unless a project has it.
        for l in g.live.values().filter(|l| !projects.contains(&l.name)) {
            out.push(Cand {
                person: self.person.clone(),
                name: l.name.clone(),
                machine: self.machine.clone(),
                live: true,
                repo: l.git.repo.clone(),
                place: Place::Local(Some(l.reg.key.clone())),
                project: false,
                group: false,
                now: None,
            });
        }
        let remembered = self.remembered(g);
        for r in remembered.iter().filter(|r| !projects.contains(&r.name)) {
            out.push(Cand {
                person: self.person.clone(),
                name: r.name.clone(),
                machine: self.machine.clone(),
                live: false,
                repo: r.repo.clone(),
                place: Place::Local(None),
                project: false,
                group: false,
                now: None,
            });
        }
        // A session renamed since (by its user, or by its app titling its conversation) still answers to the names it
        // had, which no other goes by: what answers it by one goes to it, or waits for it.
        let named: HashSet<String> = out.iter().map(|c| c.name.clone()).collect();
        for (name, key) in g.store.old_names().unwrap_or_default() {
            let (now, live, repo, place) = match g.live.get(&key) {
                Some(l) => (l.name.clone(), true, l.git.repo.clone(), Place::Local(Some(key))),
                None => match remembered.iter().find(|r| r.key == key) {
                    Some(r) => (r.name.clone(), false, r.repo.clone(), Place::Local(None)),
                    None => continue,
                },
            };
            if named.contains(&name) || projects.contains(&now) {
                continue;
            }
            out.push(Cand {
                person: self.person.clone(),
                name,
                machine: self.machine.clone(),
                live,
                repo,
                place,
                project: false,
                group: false,
                now: Some(now),
            });
        }
        let Some(team) = &g.team else { return out };
        for (id, rem) in remotes {
            let Some(m) = team.member(id).filter(|m| m.active) else { continue };
            let mut names: HashSet<&str> = rem.presence.sessions.iter().map(|s| s.name.as_str()).collect();
            for s in &rem.presence.sessions {
                out.push(Cand {
                    person: m.person.clone(),
                    name: s.name.clone(),
                    machine: m.machine.clone(),
                    live: rem.online && s.tier != Tier::None,
                    repo: s.repo.clone(),
                    place: Place::Remote(*id, rem.online),
                    project: s.sessions.is_some(),
                    group: true,
                    now: None,
                });
            }
            // The sessions its projects name, each by its own name: online with that machine, and in no group (their
            // project is).
            for (s, member) in
                rem.presence.sessions.iter().flat_map(|s| s.members.iter().flatten().map(move |m| (s, m)))
            {
                if !names.insert(&member.name) {
                    continue;
                }
                out.push(Cand {
                    person: m.person.clone(),
                    name: member.name.clone(),
                    machine: m.machine.clone(),
                    live: rem.online,
                    repo: s.repo.clone(),
                    place: Place::Remote(*id, rem.online),
                    project: false,
                    group: false,
                    now: None,
                });
            }
            for n in rem.presence.known.iter().filter(|n| !names.contains(n.as_str())) {
                out.push(Cand {
                    person: m.person.clone(),
                    name: n.clone(),
                    machine: m.machine.clone(),
                    live: false,
                    repo: None,
                    place: Place::Remote(*id, rem.online),
                    project: false,
                    group: true,
                    now: None,
                });
            }
        }
        out
    }

    /// A folder's repository (`owner/name`), as last looked up (presence keeps it fresh), else looked up now.
    fn repo_of(&self, dir: &str) -> Option<String> {
        if let Some(repo) = self.declared_repo(dir) {
            return Some(repo);
        }
        if let Some((_, info)) = self.git_cache.lock().unwrap().get(dir) {
            return info.repo.clone();
        }
        let info = crate::git::lookup(dir);
        self.git_cache.lock().unwrap().insert(dir.to_string(), (std::time::Instant::now(), info.clone()));
        info.repo
    }

    fn declared_repo(&self, dir: &str) -> Option<String> {
        self.cfg().project_for(dir).and_then(|p| p.repository.clone())
    }

    /// Resolves an address. `exclude` is the sender's session key (not messaged by its own broadcasts); `pin`, the one
    /// machine it may be on, by its key, whatever another (of the same name or not) has by that address.
    pub(super) fn resolve(
        &self,
        g: &super::Inner,
        remotes: &HashMap<EndpointId, Remote>,
        to: &str,
        exclude: Option<&str>,
        pin: Option<&Pin>,
    ) -> Result<Vec<Target>> {
        let mut all = self.candidates(g, remotes);
        match pin {
            None => {}
            Some(Pin::Here) => all.retain(|c| !matches!(c.place, Place::Remote(..))),
            Some(Pin::Machine(id)) => all.retain(|c| matches!(c.place, Place::Remote(r, _) if r == *id)),
        }
        // `person@machine/name`, or `person/name@machine` (`name@machine`), for a person with the same name on two.
        let spelled: String;
        let (spec, at) = match to.split_once('/') {
            Some((pm, name)) if pm.contains('@') && !name.is_empty() => {
                let (person, machine) = pm.split_once('@').expect("contains @");
                spelled = format!("{person}/{name}");
                (spelled.as_str(), Some(machine).filter(|m| !m.is_empty()))
            }
            _ => match to.rsplit_once('@') {
                Some((s, m)) if !s.is_empty() && !m.is_empty() => (s, Some(m)),
                _ => (to, None),
            },
        };
        let cands: Vec<&Cand> = all
            .iter()
            .filter(|c| at.is_none_or(|m| c.machine == m))
            .filter(|c| !matches!(&c.place, Place::Local(Some(k)) if Some(k.as_str()) == exclude))
            .filter(|c| !(c.person == self.person && c.name == "*"))
            .collect();
        let mut people: Vec<String> = g.team.as_ref().map(|t| t.people()).unwrap_or_default();
        if !people.contains(&self.person) {
            people.push(self.person.clone());
        }
        let target = |c: &Cand| match &c.place {
            Place::Local(key) => {
                Target::Session { address: self.addr(c.now.as_deref().unwrap_or(&c.name)), key: key.clone() }
            }
            Place::Project => Target::Project { address: self.addr(&c.name), name: c.name.clone() },
            Place::Remote(id, online) => Target::Remote {
                address: format!("{}/{}", c.person, c.name),
                machine: *id,
                machine_name: c.machine.clone(),
                online: *online,
                project: c.project,
            },
        };
        let live_matching = |f: &dyn Fn(&Cand) -> bool| -> Vec<Target> {
            cands.iter().filter(|c| c.live && c.group && f(c)).map(|c| target(c)).collect()
        };
        // A person's projects, for one who named none of them.
        let projects_of = |person: &str| -> Vec<String> {
            let mut theirs: Vec<String> =
                cands.iter().filter(|c| c.person == person && c.project).map(|c| c.name.clone()).collect();
            theirs.sort();
            theirs.dedup();
            theirs
        };

        let targets = if spec == "*" {
            live_matching(&|_| true)
        } else if let Some(repo) = spec.strip_prefix("repo:") {
            let repo = repo.to_lowercase();
            live_matching(&|c| {
                c.repo.as_deref().is_some_and(|r| {
                    let r = r.to_lowercase();
                    r == repo || r.ends_with(&format!("/{repo}"))
                })
            })
        } else if let Some((person, name)) = spec.split_once('/') {
            if !people.iter().any(|p| p == person) {
                bail!("nobody called '{person}' in the team (people: {})", people.join(", "));
            }
            if name == "*" {
                live_matching(&|c| c.person == person)
            } else if name == super::desk::LEAD {
                let theirs = projects_of(person);
                let Some(t) = self.desk_target(g, remotes, person, at, pin, &theirs, true)? else {
                    bail!("{}", unknown(&g.store, person, name, &theirs, None));
                };
                vec![t]
            } else {
                let found: Vec<&Cand> =
                    cands.iter().copied().filter(|c| c.person == person && c.name == name).collect();
                let theirs = projects_of(person);
                if found.is_empty() && !theirs.is_empty() {
                    bail!("{}", unknown(&g.store, person, name, &theirs, None));
                }
                self.pick(found, spec, &target)?
            }
        } else if people.iter().any(|p| p == spec)
            && !cands.iter().any(|c| c.name == spec)
            && let Some(t) = self.desk_target(g, remotes, spec, at, pin, &projects_of(spec), false)?
        {
            // A person, or one of their machines: that machine's desk picks the project.
            vec![t]
        } else if people.iter().any(|p| p == spec) && cands.iter().any(|c| c.name == spec) {
            // A teammate's name, which messages them by default (their computer picks the project), and the name of a
            // project or session too: which is meant isn't guessed, nor is the project taken for it as it used to be.
            // Their computer by a name that is its alone: with its machine, or (a project or session there has their
            // name too) its desk by name, which no project or session can be called.
            let mut ways: Vec<String> = Vec::new();
            if let Ok(Some(Target::Remote { machine_name, .. })) =
                self.desk_target(g, remotes, spec, at, pin, &projects_of(spec), false)
            {
                let there = cands.iter().any(|c| c.name == spec && c.person == spec && c.machine == machine_name);
                let computer = match there {
                    false => format!("{spec}@{machine_name}"),
                    true => format!("{spec}@{machine_name}/{}", super::desk::LEAD),
                };
                ways.push(format!("{computer} (their computer: it picks the project)"));
            }
            let mut named: Vec<String> =
                cands.iter().filter(|c| c.name == spec).map(|c| format!("{}/{}", c.person, c.name)).collect();
            named.sort();
            named.dedup();
            ways.extend(named);
            bail!("'{spec}' is a teammate's name and a project's or session's: say which, {}", ways.join(", "));
        } else if people.iter().any(|p| p == spec) && !cands.iter().any(|c| c.name == spec) {
            // Messages go to agents (by their project), never to a person.
            let theirs = projects_of(spec);
            if !theirs.is_empty() {
                let to: Vec<String> = theirs.iter().map(|p| format!("{spec}/{p}")).collect();
                bail!("messages go to a project; {spec}'s are: {}", to.join(", "));
            }
            let mut theirs: Vec<String> = cands
                .iter()
                .filter(|c| c.person == spec && c.live)
                .map(|c| format!("{}/{}", c.person, c.name))
                .collect();
            theirs.sort();
            theirs.dedup();
            if theirs.is_empty() {
                bail!("messages go to agent sessions, and {spec} has none on {} right now", crate::BRAND);
            }
            bail!("messages go to agent sessions; {spec}'s are: {}", theirs.join(", "));
        } else {
            self.pick(cands.iter().copied().filter(|c| c.name == spec).collect(), spec, &target)?
        };
        if targets.is_empty() {
            bail!("nobody matches '{to}' right now; run list_team (or `{CLI} who`) to see who is around");
        }
        Ok(targets)
    }

    /// The teammate's session that sent the message `id` here, when `to` names it as it sent it: on its machine, which
    /// takes what answers it to that session whatever it goes by now, though this one may not know the name (any more:
    /// it closed, or was renamed).
    pub(super) fn asked_from(
        &self,
        g: &super::Inner,
        remotes: &HashMap<EndpointId, Remote>,
        id: &str,
        to: &str,
    ) -> Option<Target> {
        let r = g.store.record_by_id(id).ok()??;
        // `person@machine/name` and `person/name@machine` name `person/name`.
        let (person, name) = to.split_once('/')?;
        let (person, name) = (person.split('@').next()?, name.rsplit_once('@').map_or(name, |(n, _)| n));
        if r.direction != Direction::Incoming || r.message.from != format!("{person}/{name}") {
            return None;
        }
        let machine: EndpointId = g.store.sender(id).ok()??.key?.parse().ok()?;
        let m = g.team.as_ref()?.member(&machine).filter(|m| m.active && m.person == person)?;
        Some(Target::Remote {
            address: r.message.from,
            machine,
            machine_name: m.machine.clone(),
            online: remotes.get(&machine).is_some_and(|r| r.online),
            project: false,
        })
    }

    /// The desk of `person`'s machine (`at`, if named; only `pin`'s, if pinned) a message to them goes to: the one of
    /// their machines other than this one whose engine takes messages to it (`desk::FEATURE`). None when they have no
    /// machine but this one, whose projects are named as they are, or none that takes them and the desk wasn't named
    /// (`explicit`): a message to a person goes on as it always did. An error when they have several that do (name one),
    /// or the desk was named and none takes them (their engine is older, or its desk off: their projects, `theirs`,
    /// still take messages).
    #[allow(clippy::too_many_arguments)]
    fn desk_target(
        &self,
        g: &super::Inner,
        remotes: &HashMap<EndpointId, Remote>,
        person: &str,
        at: Option<&str>,
        pin: Option<&Pin>,
        theirs: &[String],
        explicit: bool,
    ) -> Result<Option<Target>> {
        let Some(team) = g.team.as_ref() else { return Ok(None) };
        let me = self.key.public();
        let machines: Vec<&crate::network::team::Member> = team
            .active()
            .filter(|m| m.person == person && at.is_none_or(|a| m.machine == a))
            .filter(|m| match pin {
                None => true,
                Some(Pin::Here) => m.endpoint == me,
                Some(Pin::Machine(id)) => m.endpoint == *id,
            })
            .collect();
        // This computer's own desk is no way to reach its projects: they are named as they are.
        let others: Vec<&crate::network::team::Member> = machines.into_iter().filter(|m| m.endpoint != me).collect();
        if others.is_empty() {
            return Ok(None);
        }
        let takes = |m: &&crate::network::team::Member| {
            remotes.get(&m.endpoint).is_some_and(|r| r.presence.has(super::desk::FEATURE))
        };
        let able: Vec<&crate::network::team::Member> = others.iter().copied().filter(takes).collect();
        match able.as_slice() {
            [one] => Ok(Some(Target::Remote {
                address: format!("{person}/{}", super::desk::LEAD),
                machine: one.endpoint,
                machine_name: one.machine.clone(),
                online: remotes.get(&one.endpoint).is_some_and(|r| r.online),
                project: false,
            })),
            [] if !explicit => Ok(None),
            [] => {
                let on: Vec<&str> = others.iter().map(|m| m.machine.as_str()).collect();
                let instead = if theirs.is_empty() {
                    String::new()
                } else {
                    let to: Vec<String> = theirs.iter().map(|p| format!("{person}/{p}")).collect();
                    format!("，或者先发给具体项目：{}", to.join("、"))
                };
                bail!(
                    "还不能直接发给 {person} 的电脑（{}）：{} 版本较旧，或者没有开启。请让对方更新或开启{instead}。",
                    on.join("、"),
                    crate::BRAND
                )
            }
            many => {
                let named: Vec<String> = many.iter().map(|m| format!("{person}@{}", m.machine)).collect();
                bail!("{person} has {} computers to message: name one, {}", many.len(), named.join(", "))
            }
        }
    }

    /// One session among same-named candidates: the live one, else an offline one to queue for.
    fn pick(&self, found: Vec<&Cand>, spec: &str, target: &dyn Fn(&Cand) -> Target) -> Result<Vec<Target>> {
        let live: Vec<&&Cand> = found.iter().filter(|c| c.live).collect();
        // A project of the same name on more than one of its person's machines is named with its machine, whichever
        // is online: a message to one that isn't waits for it, and the other is never taken for it.
        let projects = found.iter().filter(|c| c.project).count();
        let pool: Vec<&&Cand> = if live.is_empty() || projects > 1 { found.iter().collect() } else { live };
        match pool.as_slice() {
            [] => bail!(
                "no session called '{spec}'. Run list_team (or `{CLI} who`) to see who is around (sessions without {} can't \
                 receive).",
                crate::BRAND
            ),
            [one] => Ok(vec![target(one)]),
            many => {
                let opts: Vec<String> = many.iter().map(|c| format!("{}@{}/{}", c.person, c.machine, c.name)).collect();
                bail!("'{spec}' is on more than one machine: name one, {}", opts.join(", "))
            }
        }
    }
}

/// Why nothing of `person`'s goes by `name` (on `machine`), with the projects that do (`theirs`): a session that isn't on
/// now (one that sent a message this machine keeps), else no project or session of that name. Either way, how an answer
/// still reaches the session that asked: with `reply_to`.
pub(super) fn unknown(
    store: &crate::store::Store,
    person: &str,
    name: &str,
    theirs: &[String],
    machine: Option<&str>,
) -> String {
    let on = machine.map(|m| format!(" on {m}")).unwrap_or_default();
    let projects = match theirs {
        [] => format!("{person} has no project on {}{on}", crate::BRAND),
        _ => format!("{person}'s projects{on}: {}", theirs.join(", ")),
    };
    let reply = "to answer a message from a session, send with reply_to set to that message's id: the answer reaches \
                 the session that sent it, wherever it is";
    if store.sent_as(person, name).unwrap_or(false) {
        format!(
            "the session {person}/{name} isn't on {}{on} now (it may have closed, or been renamed); {reply}. {projects}",
            crate::BRAND
        )
    } else {
        format!("{person} has no project or session called '{name}'{on}; {projects}. ({reply}.)")
    }
}

/// What the teammates' machines say of themselves, as their presence has it (an offline one's as last heard, a message
/// to it waiting for it): whether their desk takes messages to them as a whole (`MachineInfo::desk`), and the name they
/// go by (`MachineInfo::label`). By the machine's key, whatever it is called.
fn as_said(machines: &mut [MachineInfo], remotes: &HashMap<EndpointId, Remote>) {
    for m in machines.iter_mut().filter(|m| !m.is_me) {
        let remote = m.endpoint.parse::<EndpointId>().ok().and_then(|id| remotes.get(&id));
        m.desk = remote.is_some_and(|r| r.presence.has(super::desk::FEATURE));
        m.label = remote.and_then(|r| r.presence.label.clone());
    }
}

/// Teammates' rows, as their machines' presence tells them (only online machines', unless `all`).
fn remote_rows(team: &TeamState, remotes: HashMap<EndpointId, Remote>, all: bool) -> Vec<SessionInfo> {
    let mut rows = Vec::new();
    let people = team.people();
    for (id, rem) in remotes {
        let Some(m) = team.member(&id).filter(|m| m.active) else { continue };
        if !rem.online && !all {
            continue;
        }
        for mut s in rem.presence.sessions {
            // Trust the roster, not the peer, for who and where; and a nickname as plain text (`util::person_name`),
            // never one naming another's account in the roster (`util::names_another`).
            s.person = m.person.clone();
            s.person_name = s
                .person_name
                .take()
                .and_then(|n| util::person_name(&n, &m.person))
                .filter(|n| util::names_another(n, &m.person, &people).is_none());
            s.machine = m.machine.clone();
            s.address = format!("{}/{}", m.person, s.name);
            s.is_me = false;
            if !rem.online {
                s.status = "offline".into();
                s.since = Some(rem.last_seen);
                // Its sessions are no more online than it is.
                if let Some(members) = &mut s.members {
                    members.clear();
                }
            }
            rows.push(s);
        }
    }
    rows
}

fn claude_match(c: &ClaudeSession, reg: &SessionReg) -> bool {
    (reg.agent_session_id.is_some() && c.session_id == reg.agent_session_id) || reg.pid == Some(c.pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A teammate's project, by its address, is a project there (its machine picks the session, and doesn't say
    /// which); a name that machine only knows (a session it had) is not.
    #[test]
    fn a_teammates_project_resolves_as_a_project_there() {
        let d = super::super::test_daemon(crate::config::Config { person: Some("alex".into()), ..Default::default() });
        let bob = iroh::SecretKey::generate();
        let mut team = crate::network::team::TeamState::found("acme", &d.person, &d.machine, &d.key);
        team.put_member(&d.key, bob.public(), "bob", "xps", true);
        let mut g = d.inner.lock().unwrap();
        g.team = Some(team);
        let row: SessionInfo = serde_json::from_value(serde_json::json!({
            "address": "bob/api", "name": "api", "person": "bob", "machine": "xps", "agent": "project", "cwd": "",
            "status": "live", "tier": "pull", "unread": 0, "is_me": false, "sessions": 2
        }))
        .unwrap();
        let presence = Presence { sessions: vec![row], known: vec!["api-codex".into()], ..Default::default() };
        let remotes = HashMap::from([(bob.public(), Remote { presence, last_seen: 0, online: true })]);
        let to = d.resolve(&g, &remotes, "bob/api", None, None).unwrap();
        assert!(matches!(to.as_slice(), [Target::Remote { project: true, address, .. }] if address == "bob/api"));
        let to = d.resolve(&g, &remotes, "bob/api-codex", None, None).unwrap();
        assert!(matches!(to.as_slice(), [Target::Remote { project: false, .. }]));
    }

    /// rn50: an `@` send looks the directory up for every prompt, and a full scan of this machine's sessions takes
    /// seconds on a busy one. Its lookups take one a few seconds old; nothing else does, nor one older, nor one that
    /// hasn't seen the session asking (it may have just come on, and a scan puts it on the network).
    #[tokio::test]
    async fn an_at_sends_lookup_takes_a_scan_a_few_seconds_old_and_nothing_else_does() {
        let d = Arc::new(super::super::test_daemon(crate::config::Config::default()));
        let reg = SessionReg::at("codex:1", "/work/api");
        d.register(Some(1), reg, GitInfo::default()).unwrap();
        let entry = |id: &str| -> ClaudeSession {
            serde_json::from_value(
                serde_json::json!({ "pid": 1, "sessionId": id, "cwd": "/work/web", "kind": "interactive" }),
            )
            .unwrap()
        };
        // A scan `age` ago, which saw Claude Code's session `seen`, and what codex:1 was doing then.
        let kept = |age: std::time::Duration, seen: &str| {
            let doings = HashMap::from([("codex:1".to_string(), "from the scan".to_string())]);
            let at = std::time::Instant::now().checked_sub(age).unwrap();
            *d.last_scan.lock().unwrap() = Some(Arc::new(Scan { at, claude: vec![entry(seen)], doings }));
        };
        let doing = |dir: Directory| dir.sessions.into_iter().find(|r| r.agent == "codex").and_then(|r| r.doing);
        let at_send = |me: &str| d.who_with(Some(me.into()), None, true, true);
        let now = std::time::Duration::ZERO;

        kept(now, "seen");
        assert_eq!(doing(at_send("codex:1").await.unwrap()).as_deref(), Some("from the scan"));
        // Asked as a session the scan saw (it may not be on the network itself): the same.
        kept(now, "seen");
        assert_eq!(doing(at_send("claude-code:seen").await.unwrap()).as_deref(), Some("from the scan"));
        // Anything but an `@` send: afresh.
        kept(now, "seen");
        assert_eq!(doing(d.who(Some("codex:1".into()), None, true).await.unwrap()), None);
        // Too old: afresh.
        kept(RECENT_SCAN + std::time::Duration::from_secs(1), "seen");
        assert_eq!(doing(at_send("codex:1").await.unwrap()), None);
        // Asked as a session it never saw: afresh.
        kept(now, "seen");
        assert_eq!(doing(at_send("claude-code:new").await.unwrap()), None);
        // And what it scanned afresh is the scan kept from then on.
        assert!(d.recent_scan(None).is_some_and(|s| !s.has("claude-code:seen")));
        assert!(
            !Scan { at: std::time::Instant::now(), claude: vec![entry("x")], doings: HashMap::new() }.has("codex:x")
        );
    }

    #[tokio::test]
    async fn after_clear_the_registry_ends_the_cleared_conversation_before_any_tool_call() {
        let d = Arc::new(super::super::test_daemon(crate::config::Config::default()));
        // A live process, standing in for Claude Code's.
        let pid = std::process::id();
        let reg = |key: &str, agent: &str, cwd: &str, conn: u64| {
            let reg = SessionReg { agent: agent.into(), pid: Some(pid), tier: Tier::Push, ..SessionReg::at(key, cwd) };
            d.register(Some(conn), reg, GitInfo::default()).unwrap().name
        };
        // A Claude Code session, registered by its MCP server under its process; and another agent run from it.
        assert_eq!(reg("claude-code:before", agent::CLAUDE_CODE, "/work/api", 1), "api-claude");
        reg("codex:1", "codex", "/work/web", 2);
        // `/clear`: Claude Code's registry names the new conversation; its MCP server hasn't made a call since.
        let entry: ClaudeSession = serde_json::from_value(serde_json::json!({
            "pid": pid, "sessionId": "after", "cwd": "/work/api", "kind": "interactive"
        }))
        .unwrap();
        d.claude_seen(&entry, GitInfo::default(), util::now_ms());
        let mut live: Vec<String> = d.inner.lock().unwrap().live.keys().cloned().collect();
        live.sort();
        // Another agent's session from that process stays; the new conversation goes on by the cleared one's name.
        assert_eq!(live, ["claude-code:after", "codex:1"]);
        assert_eq!(d.inner.lock().unwrap().live["claude-code:after"].name, "api-claude");
        // Served by the MCP server of the one before, which follows its process: pushed through it, as before.
        let g = d.inner.lock().unwrap();
        assert_eq!((g.live["claude-code:after"].conn, g.live["claude-code:after"].mcp_push), (Some(1), true));
    }

    #[tokio::test]
    async fn a_headless_claude_run_from_an_interactive_ones_shell_is_a_session_of_its_own() {
        let d = Arc::new(super::super::test_daemon(crate::config::Config::default()));
        // The interactive Claude, in `outer`, in Claude Code's registry.
        let pid = std::process::id();
        let entry: ClaudeSession = serde_json::from_value(serde_json::json!({
            "pid": pid, "sessionId": "outer", "cwd": "/work/api", "kind": "interactive"
        }))
        .unwrap();
        d.claude_seen(&entry, GitInfo::default(), util::now_ms());
        // A headless Claude it ran, in `inner`, with no entry: its MCP server registers it with no process.
        let reg =
            SessionReg { agent_session_id: Some("inner".into()), ..SessionReg::at("claude-code:inner", "/work/api") };
        assert_eq!(d.register(Some(1), reg, GitInfo::default()).unwrap().name, "api-claude-2");
        // The scan, again and again, leaves it alone.
        for _ in 0..3 {
            d.claude_seen(&entry, GitInfo::default(), util::now_ms());
        }
        let mut live: Vec<String> = d.inner.lock().unwrap().live.keys().cloned().collect();
        live.sort();
        assert_eq!(live, ["claude-code:inner", "claude-code:outer"]);
    }

    fn codex(id: &str, cwd: &str) -> crate::hosts::codex::Session {
        crate::hosts::codex::Session {
            id: id.into(),
            cwd: cwd.into(),
            dirs: Vec::new(),
            pid: std::process::id(),
            transcript: format!("/missing/{id}.jsonl").into(),
            exec: false,
        }
    }

    #[tokio::test]
    async fn codex_discovery_obeys_projects_and_drops_unloaded_threads_even_with_the_server_alive() {
        let cfg = crate::config::Config {
            projects: vec![crate::config::Project {
                name: Some("api".into()),
                ..crate::config::Project::at("/work/api")
            }],
            ..Default::default()
        };
        let d = Arc::new(super::super::test_daemon_as_is(cfg));
        let refused = d
            .handle(
                42,
                Request::Register {
                    version: None,
                    session: SessionReg {
                        agent_session_id: Some("a".into()),
                        ..SessionReg::at("codex:a", "/work/private")
                    },
                },
            )
            .await;
        assert!(refused.is_err());
        let a = codex("a", "/work/api/src");
        let b = codex("b", "/work/api");
        let private = codex("private", "/work/api-private");
        let mixed = crate::hosts::codex::Session { dirs: vec!["/work/private".into()], ..codex("mixed", "/work/api") };
        d.codex_sessions(vec![a.clone(), b.clone(), private, mixed]).await;
        {
            let g = d.inner.lock().unwrap();
            assert_eq!(g.live.len(), 2);
            for id in ["a", "b"] {
                let l = &g.live[&format!("codex:{id}")];
                assert!(l.scanned && !l.hooked && l.conn.is_none());
                assert!(l.transcript.is_none(), "discovery doesn't populate permanent doing::scan task caches");
                assert_eq!(l.reg.pid, Some(std::process::id()));
            }
        }
        d.codex_sessions(vec![b]).await;
        assert!(!d.inner.lock().unwrap().live.contains_key("codex:a"));
        assert!(d.inner.lock().unwrap().store.session_by_key("codex:a").unwrap().is_some(), "history kept");
        d.codex_sessions(Vec::new()).await;
        assert!(d.inner.lock().unwrap().live.is_empty());
    }

    /// A Codex that has exited, still in a scan from a moment before (its rollout was open then), isn't put on again:
    /// put on, it would be gone at the next look, and the look (this machine's presence) is what scans again, so round
    /// and round. Nor is it by anything else without a connection of its own; with one, it is.
    #[tokio::test]
    async fn a_codex_that_has_exited_isnt_put_on_again_by_a_scan_from_before() {
        let d = Arc::new(super::super::test_daemon(crate::config::Config::default()));
        let mut codex_process = util::running_child();
        let s = crate::hosts::codex::Session { pid: codex_process.id(), ..codex("thread", "/work/api") };
        d.codex_sessions(vec![s.clone()]).await;
        assert!(d.inner.lock().unwrap().live.contains_key("codex:thread"));
        codex_process.kill().unwrap();
        codex_process.wait().unwrap();
        for _ in 0..20 {
            d.codex_sessions(vec![s.clone()]).await;
            let mut g = d.inner.lock().unwrap();
            assert!(!g.live.contains_key("codex:thread"));
            d.prune(&mut g);
        }
        let reg = SessionReg {
            agent_session_id: Some("thread".into()),
            pid: Some(s.pid),
            ..SessionReg::at("codex:thread", "/work/api")
        };
        let refused = d.register_quiet(None, reg.clone(), GitInfo::default(), super::super::sessions::Said::Guess);
        assert_eq!(refused.unwrap_err().to_string(), format!("its process ({}) has ended", s.pid));
        assert!(!d.inner.lock().unwrap().live.contains_key("codex:thread"));
        d.register(Some(7), reg, GitInfo::default()).unwrap();
        assert!(d.inner.lock().unwrap().live.contains_key("codex:thread"), "its server vouches for it");
    }

    #[tokio::test]
    async fn a_codex_found_without_mcp_keeps_its_name_when_its_own_mcp_connects() {
        let d = Arc::new(super::super::test_daemon(crate::config::Config::default()));
        let s = codex("thread", "/work/api");
        d.codex_sessions(vec![s.clone()]).await;
        let (reg, name) = {
            let g = d.inner.lock().unwrap();
            (g.live["codex:thread"].reg.clone(), g.live["codex:thread"].name.clone())
        };
        d.register(Some(7), reg, GitInfo::default()).unwrap();
        d.codex_sessions(vec![s]).await;
        {
            let g = d.inner.lock().unwrap();
            assert_eq!(g.live.len(), 1);
            assert_eq!(g.live["codex:thread"].name, name);
            assert_eq!(g.live["codex:thread"].conn, Some(7));
        }
        d.codex_sessions(Vec::new()).await;
        assert!(d.inner.lock().unwrap().live.contains_key("codex:thread"), "its MCP still vouches for it");
    }

    #[tokio::test]
    async fn codex_rollout_folders_still_control_admission_after_mcp_takeover() {
        for extra_root in [false, true] {
            let cfg = crate::config::Config {
                projects: vec![crate::config::Project {
                    name: Some("api".into()),
                    ..crate::config::Project::at("/work/api")
                }],
                ..Default::default()
            };
            let d = Arc::new(super::super::test_daemon_as_is(cfg));
            let s = codex("thread", "/work/api");
            d.codex_sessions(vec![s.clone()]).await;
            let (reg, name) = {
                let g = d.inner.lock().unwrap();
                let l = &g.live["codex:thread"];
                (l.reg.clone(), l.name.clone())
            };
            d.register(Some(7), reg.clone(), GitInfo::default()).unwrap();
            // A change within registered projects applies even with MCP, including its additional workspace roots.
            let mut moved = codex("thread", "/work/api/src");
            moved.dirs = vec!["/work/api/tests".into()];
            let mut private = s;
            if extra_root {
                private.dirs.push("/work/private".into());
            } else {
                private.cwd = "/work/private".into();
            }
            d.codex_sessions(vec![private.clone()]).await;
            {
                let g = d.inner.lock().unwrap();
                assert!(!g.live.contains_key("codex:thread"), "MCP cannot override fresh private folders");
                let parked = &g.parked["codex:thread"];
                assert_eq!(parked.conn, Some(7));
                assert_eq!(parked.name, name);
                let r = g.store.session_by_key("codex:thread").unwrap().unwrap();
                assert_eq!(r.cwd, private.cwd);
                assert_eq!(r.dirs, private.dirs);
                assert!(d.kept_off(&g, &r));
                assert!(d.resolve(&g, &HashMap::new(), &d.addr(&name), None, None).is_err());
            }
            assert!(d.left_out("codex:thread").unwrap());
            assert!(d.who(Some("codex:thread".into()), None, true).await.is_err());
            assert!(!d.who(None, None, true).await.unwrap().sessions.iter().any(|r| r.name == name));
            assert!(!d.presence().await.known.contains(&name));
            assert!(d.register(Some(8), reg.clone(), GitInfo::default()).is_err(), "old MCP cwd cannot re-admit");
            let other = SessionReg {
                key: "codex:other".into(),
                agent_session_id: Some("other".into()),
                name: Some(name.clone()),
                ..reg.clone()
            };
            let other = d.register(Some(8), other, GitInfo::default()).unwrap();
            assert_ne!(other.name, name, "a parked MCP identity cannot be inherited by another session");
            // Returning to admitted folders preserves the connection and identity instead of creating a new session.
            d.codex_sessions(vec![moved.clone()]).await;
            {
                let g = d.inner.lock().unwrap();
                let l = &g.live["codex:thread"];
                assert_eq!(l.conn, Some(7));
                assert_eq!(l.name, name);
                assert!(!l.hooked);
                assert_eq!(l.reg.cwd, moved.cwd);
                assert_eq!(l.dirs, moved.dirs);
            }
            d.codex_sessions(vec![private]).await;
            d.drop_conn(7);
            // With no in-memory connection left, admission still uses the persisted folders, as after a restart.
            assert!(d.register(Some(8), reg, GitInfo::default()).is_err());
        }
    }

    #[tokio::test]
    async fn codex_rollout_does_not_override_its_own_hooks_folders() {
        let d = Arc::new(super::super::test_daemon(crate::config::Config::default()));
        d.codex_sessions(vec![codex("thread", "/work/api")]).await;
        {
            let mut g = d.inner.lock().unwrap();
            let l = g.live.get_mut("codex:thread").unwrap();
            l.hooked = true;
            l.dirs = vec!["/work/hooks-root".into()];
        }
        d.codex_sessions(vec![codex("thread", "/work/other")]).await;
        let g = d.inner.lock().unwrap();
        let l = &g.live["codex:thread"];
        assert_eq!(l.reg.cwd, "/work/api");
        assert_eq!(l.dirs, ["/work/hooks-root"]);
    }

    #[test]
    fn presence_leaves_out_sessions_outside_the_registered_projects() {
        let project = crate::config::Project::at("/work/api");
        let cfg = crate::config::Config { projects: vec![project], ..Default::default() };
        let d = super::super::test_daemon(cfg);
        // Remembered from before its project was taken off, and one in a project.
        for (name, cwd) in [("taxes-claude", "/work/private/taxes"), ("api-claude", "/work/api")] {
            let r = Remembered {
                name: name.into(),
                key: format!("claude-code:{name}"),
                agent: agent::CLAUDE_CODE.into(),
                cwd: cwd.into(),
                repo: None,
                branch: None,
                doing: None,
                tier: Tier::Push,
                last_seen: util::now_ms(),
                dirs: Vec::new(),
            };
            d.inner.lock().unwrap().store.upsert_session(&r).unwrap();
        }
        assert_eq!(d.presence_of(Vec::new(), &[]).known, ["api-claude"]);
        // Claude Code's own list: neither registered nor shown without Reason Network, nor without a folder.
        let claude = |pid: u32, cwd: Option<&str>| -> ClaudeSession {
            serde_json::from_value(serde_json::json!({ "pid": pid, "cwd": cwd })).unwrap()
        };
        let shown = d.shared(vec![
            claude(1, Some("/work/private")),
            claude(2, Some("/work/api")),
            claude(3, Some("/work/private/x")),
            claude(4, None),
        ]);
        assert_eq!(shown.iter().map(|c| c.pid).collect::<Vec<_>>(), [2]);
        // Nor one in a registered folder this machine keeps off (its hooks last said it works elsewhere).
        d.inner.lock().unwrap().off.insert(
            "claude-code:s5".into(),
            super::super::Off { busy: false, at: util::now_ms(), folders: vec!["/work/private".into()] },
        );
        let off =
            serde_json::from_value(serde_json::json!({ "pid": 5, "cwd": "/work/api", "sessionId": "s5" })).unwrap();
        assert!(d.shared(vec![off]).is_empty());
        // Nor can a message reach the remembered one.
        let g = d.inner.lock().unwrap();
        let names: Vec<String> =
            d.candidates(&g, &HashMap::new()).into_iter().filter(|c| !c.project).map(|c| c.name).collect();
        assert_eq!(names, ["api-claude"]);
    }

    /// A project's row names its sessions online, as little of each as picking one takes, for a teammate to pick one:
    /// not those of a project that takes messages from no teammate, nor any outside the registered projects.
    #[tokio::test]
    async fn presence_names_the_sessions_of_each_registered_project() {
        let project = |path: &str, senders: Option<Vec<String>>| crate::config::Project {
            senders,
            ..crate::config::Project::at(path)
        };
        let cfg = crate::config::Config {
            projects: vec![project("/work/api", None), project("/work/vault", Some(Vec::new()))],
            ..Default::default()
        };
        let d = Arc::new(super::super::test_daemon(cfg));
        let session = |name: &str, project: Option<&str>, status: &str, tier: Tier| SessionInfo {
            project: project.map(Into::into),
            status: status.into(),
            doing: Some("the secret plan".into()),
            tier,
            ..d.row(name, agent::CLAUDE_CODE, "/work/api/src", None)
        };
        let local = [
            session("web-claude", Some("api"), "waiting", Tier::Push),
            session("api-claude", Some("api"), "busy", Tier::Push),
            session("vault-claude", Some("vault"), "idle", Tier::Push),
            session("loose-claude", None, "idle", Tier::Push),
            // Not on Reason Network.
            session("bare-claude", Some("api"), "idle", Tier::None),
        ];
        let p = d.presence_of(d.project_rows(&local).await, &local);
        let members = |name: &str| p.sessions.iter().find(|s| s.name == name).unwrap().members.clone();
        let member = |name: &str, status: &str| ProjectSession {
            name: name.into(),
            agent: agent::CLAUDE_CODE.into(),
            status: status.into(),
        };
        assert_eq!(members("api"), Some(vec![member("api-claude", "busy"), member("web-claude", "live")]));
        assert_eq!(members("vault"), None);
        let wire = serde_json::to_string(&p).unwrap();
        assert!(!wire.contains("secret plan") && !wire.contains("/src"), "{wire}");
        // This machine's own directory shows them all.
        let rows = d.project_rows(&local).await;
        let vault = rows.iter().find(|r| r.name == "vault").unwrap();
        assert_eq!(vault.members, Some(vec![member("vault-claude", "idle")]));
    }

    /// A teammate's project rows keep the sessions its machine names while that machine is online; offline, none is.
    /// A machine that names none (an older engine) leaves the project all there is to pick.
    #[test]
    fn a_teammates_project_rows_keep_their_sessions_while_its_machine_is_online() {
        let d = super::super::test_daemon(crate::config::Config { person: Some("alex".into()), ..Default::default() });
        let bob = iroh::SecretKey::generate();
        let mut team = crate::network::team::TeamState::found("acme", &d.person, &d.machine, &d.key);
        team.put_member(&d.key, bob.public(), "bob", "xps", true);
        let row = |name: &str, members: serde_json::Value| -> SessionInfo {
            serde_json::from_value(serde_json::json!({
                "address": "", "name": name, "person": "eve", "machine": "eve-pc", "agent": "project", "cwd": "",
                "status": "busy", "tier": "pull", "unread": 0, "is_me": false, "sessions": 1, "members": members
            }))
            .unwrap()
        };
        let api = serde_json::json!([{ "name": "api-codex", "agent": "codex", "status": "busy" }]);
        let presence =
            Presence { sessions: vec![row("api", api), row("web", serde_json::Value::Null)], ..Default::default() };
        let remotes =
            |online| HashMap::from([(bob.public(), Remote { presence: presence.clone(), last_seen: 7, online })]);
        let rows = remote_rows(&team, remotes(true), false);
        let of = |rows: &[SessionInfo], name: &str| rows.iter().find(|r| r.name == name).cloned().unwrap();
        let api = of(&rows, "api");
        assert_eq!((api.person.as_str(), api.machine.as_str(), api.address.as_str()), ("bob", "xps", "bob/api"));
        let names: Vec<String> = api.members.unwrap().into_iter().map(|m| m.name).collect();
        assert_eq!(names, ["api-codex"]);
        assert_eq!(of(&rows, "web").members, None);
        assert!(remote_rows(&team, remotes(false), false).is_empty());
        let offline = of(&remote_rows(&team, remotes(false), true), "api");
        assert_eq!((offline.status.as_str(), offline.members), ("offline", Some(Vec::new())));
    }

    /// A machine says its person's nickname on its project rows; a teammate's is kept as plain text, whatever it reads
    /// as (two may share one), but never where it names another's account in the roster; and a machine that doesn't say
    /// (an older engine) leaves none.
    #[tokio::test]
    async fn a_persons_nickname_goes_with_their_projects_and_never_names_anothers_account() {
        let project = crate::config::Project::at("/work/仓库");
        let cfg = crate::config::Config {
            person: Some("chun-lin".into()),
            person_name: Some("春林".into()),
            projects: vec![project],
            ..Default::default()
        };
        let d = Arc::new(super::super::test_daemon(cfg));
        assert_eq!(d.person, "chun-lin");
        let p = d.presence_of(d.project_rows(&[]).await, &[]);
        let row = &p.sessions[0];
        assert_eq!(
            (row.name.as_str(), row.cwd.as_str(), row.person_name.as_deref()),
            ("cang-ku", "仓库", Some("春林"))
        );
        // Read back by an engine that knows the field, and by one that doesn't (it is just left out).
        let wire = serde_json::to_value(&p).unwrap();
        assert_eq!(wire["sessions"][0]["person_name"], "春林");
        let bob = iroh::SecretKey::generate();
        let mut team = crate::network::team::TeamState::found("acme", &d.person, &d.machine, &d.key);
        team.put_member(&d.key, bob.public(), "bob", "xps", true);
        let han = iroh::SecretKey::generate();
        team.put_member(&d.key, han.public(), "chenhanbin1101", "mbp", true);
        let said_by = |who: &iroh::SecretKey, name: Option<&str>| {
            let mut row = row.clone();
            row.person_name = name.map(Into::into);
            let presence = crate::network::net::tidy_presence(Presence { sessions: vec![row], ..Default::default() });
            let remotes = HashMap::from([(who.public(), Remote { presence, last_seen: 0, online: true })]);
            remote_rows(&team, remotes, false).remove(0).person_name
        };
        let said = |name: Option<&str>| said_by(&bob, name);
        // Any nickname, chun-lin's own `春林` too: it is shown beside `bob`.
        for nick in ["春林", "鲍勃", "Bób", "老板"] {
            assert_eq!(said(Some(nick)).as_deref(), Some(nick), "{nick}");
        }
        assert_eq!(said(None), None);
        // Plain text: what would turn it around, or read as an account beside it, is gone.
        assert_eq!(said(Some("老\u{202E}板")).as_deref(), Some("老板"));
        assert_eq!(said(Some("春林\n(bob)")).as_deref(), Some("春林 bob"));
        // Never another's account in the roster, however written; their own is no nickname at all.
        for nick in ["chun-lin", "ChunLin", "春林（chun-lin）", "chenhanbin1101", "bob"] {
            assert_eq!(said(Some(nick)), None, "{nick}");
        }
        assert_eq!(said_by(&han, Some("陈汉斌")).as_deref(), Some("陈汉斌"));
        assert_eq!(said_by(&han, Some("春林")).as_deref(), Some("春林"));
        assert_eq!(said_by(&han, Some("Bob")), None);
    }

    /// This machine's nickname, set before an account of that name joined, goes to teammates (and its own `who`) only
    /// while no one in the roster goes by it.
    #[tokio::test]
    async fn a_nickname_naming_an_account_that_joined_since_is_not_told() {
        let cfg = crate::config::Config {
            person: Some("alice".into()),
            person_name: Some("Bob".into()),
            projects: vec![crate::config::Project::at("/work/api")],
            ..Default::default()
        };
        let d = Arc::new(super::super::test_daemon(cfg));
        let mut team = crate::network::team::TeamState::found("acme", &d.person, &d.machine, &d.key);
        d.lock_inner().team = Some(team.clone());
        assert_eq!(d.project_rows(&[]).await[0].person_name.as_deref(), Some("Bob"));
        team.put_member(&d.key, iroh::SecretKey::generate().public(), "bob", "mac", true);
        d.lock_inner().team = Some(team);
        assert_eq!(d.project_rows(&[]).await[0].person_name, None);
    }

    /// A teammate's machine takes messages as a whole only where its presence says its desk does: online, or as last
    /// heard while it is away. Found by its key, so a machine renamed since is still the one it was; and this machine
    /// is never marked by a teammate's word.
    #[test]
    fn a_machine_takes_messages_as_a_whole_where_its_presence_says_so() {
        let (bob, old, eve) = (iroh::SecretKey::generate(), iroh::SecretKey::generate(), iroh::SecretKey::generate());
        let machine = |key: &iroh::SecretKey, name: &str, is_me: bool| MachineInfo {
            person: "bob".into(),
            machine: name.into(),
            endpoint: key.public().to_string(),
            is_me,
            online: true,
            link: None,
            rtt_ms: None,
            last_seen: None,
            verified: false,
            has_proof: false,
            desk: false,
            label: None,
        };
        let says = |desk: bool, online: bool| Remote {
            presence: Presence {
                features: if desk { vec![super::super::desk::FEATURE.into()] } else { Vec::new() },
                ..Default::default()
            },
            last_seen: 7,
            online,
        };
        let me = iroh::SecretKey::generate();
        let labelled = Remote {
            presence: Presence { label: Some("Bob 的工作站".into()), ..says(true, false).presence },
            ..says(true, false)
        };
        let remotes = HashMap::from([
            (bob.public(), labelled),
            (old.public(), says(false, true)),
            (me.public(), says(true, true)),
        ]);
        // Renamed since its presence came: still the same machine, by its key.
        let mut machines = vec![
            machine(&me, "here", true),
            machine(&bob, "renamed", false),
            machine(&old, "old", false),
            machine(&eve, "never-heard", false),
        ];
        as_said(&mut machines, &remotes);
        let marked: Vec<(&str, bool)> = machines.iter().map(|m| (m.machine.as_str(), m.desk)).collect();
        assert_eq!(marked, [("here", false), ("renamed", true), ("old", false), ("never-heard", false)]);
        let labels: Vec<Option<&str>> = machines.iter().map(|m| m.label.as_deref()).collect();
        assert_eq!(labels, [None, Some("Bob 的工作站"), None, None]);
    }

    /// What the `@` lists offer for a teammate's machine that takes messages as a whole is what this machine sends to
    /// that machine's desk, and nowhere else: bob's xps (his air's engine is older), carol's mini. A machine that
    /// doesn't take them (dan's, older) is offered nothing of the kind, naming its person says why, and its projects
    /// are offered and sent to as ever, this machine's own desk on or not.
    #[test]
    fn a_machine_picked_in_the_at_lists_is_sent_to_its_desk() {
        let mut cfg = crate::config::Config { person: Some("alex".into()), ..Default::default() };
        cfg.lead.enabled = true;
        let d = super::super::test_daemon(cfg);
        let (xps, air, mini, old) = (
            iroh::SecretKey::generate(),
            iroh::SecretKey::generate(),
            iroh::SecretKey::generate(),
            iroh::SecretKey::generate(),
        );
        let mut team = crate::network::team::TeamState::found("acme", &d.person, &d.machine, &d.key);
        team.put_member(&d.key, xps.public(), "bob", "xps", true);
        team.put_member(&d.key, air.public(), "bob", "air", true);
        team.put_member(&d.key, mini.public(), "carol", "mini", true);
        team.put_member(&d.key, old.public(), "dan", "pc", true);
        d.inner.lock().unwrap().team = Some(team);
        let says = |desk: bool| Remote {
            presence: Presence {
                features: if desk { vec![super::super::desk::FEATURE.into()] } else { Vec::new() },
                ..Default::default()
            },
            last_seen: 7,
            online: true,
        };
        let older = Remote {
            presence: Presence { sessions: vec![project_row("x", &[("x-codex", "idle")])], ..Default::default() },
            ..says(false)
        };
        let remotes = HashMap::from([
            (xps.public(), says(true)),
            (air.public(), says(false)),
            (mini.public(), says(true)),
            (old.public(), older),
        ]);
        let mut machines = d.machines();
        as_said(&mut machines, &remotes);
        let team = d.team_state().unwrap();
        let dir = Directory {
            team: Some("acme".into()),
            person: d.person.clone(),
            machine: d.machine.clone(),
            machines,
            sessions: remote_rows(&team, remotes.clone(), true),
            invite_line: None,
        };
        let picks = crate::at::picks(&dir);
        let offered: Vec<(&str, &str)> = picks.iter().map(|p| (p.handle.as_str(), p.address.as_str())).collect();
        assert_eq!(
            offered,
            [("bob@xps", "bob@xps"), ("carol", "carol@mini"), ("dan-x", "dan@pc/x"), ("dan-x-codex", "dan@pc/x-codex"),]
        );
        let g = d.inner.lock().unwrap();
        for (p, key) in picks.iter().zip([xps.public(), mini.public()]) {
            match d.resolve(&g, &remotes, &p.address, None, None).unwrap().as_slice() {
                [Target::Remote { address, machine, project: false, .. }] => {
                    assert_eq!((address.as_str(), *machine), (format!("{}/-lead", p.person).as_str(), key));
                }
                _ => panic!("{} goes to its machine's desk", p.address),
            }
        }
        // As typed in a prompt: bob has one machine that takes them, so `@bob` is that one, here and there alike.
        let ctx = crate::at::Context::default();
        let crate::at::Verdict::Send { pick, .. } = crate::at::read("@bob 在忙什么", &picks, &ctx) else {
            panic!("@bob is a send");
        };
        assert_eq!(pick.address, "bob@xps");
        assert!(
            matches!(&d.resolve(&g, &remotes, "bob", None, None).unwrap()[..], [Target::Remote { machine, .. }] if *machine == xps.public())
        );
        assert_eq!(crate::at::read("@dan hi", &picks, &ctx), crate::at::Verdict::Pass);
        assert!(d.resolve(&g, &remotes, "dan", None, None).is_err());
        let crate::at::Verdict::Send { pick, .. } = crate::at::read("@dan-x 接口改了", &picks, &ctx) else {
            panic!("@dan-x is a send");
        };
        for to in [pick.address.as_str(), "dan/x"] {
            match d.resolve(&g, &remotes, to, None, None).unwrap().as_slice() {
                [Target::Remote { address, machine, project: true, .. }] => {
                    assert_eq!((address.as_str(), *machine), ("dan/x", old.public()), "{to}");
                }
                _ => panic!("{to} goes to dan's project"),
            }
        }
    }

    /// A teammate's machine is the one it is by its key: renamed in the middle of a conversation with this machine's
    /// desk, what it sends on that conversation goes on it, and the conversation still shows it as it was called when
    /// it began (only shown, never compared).
    #[test]
    fn a_machine_renamed_goes_on_with_its_conversations() {
        let project = crate::config::Project::at("/work/api");
        let mut cfg =
            crate::config::Config { person: Some("alex".into()), projects: vec![project], ..Default::default() };
        cfg.lead.enabled = true;
        let d = Arc::new(super::super::test_daemon(cfg));
        let bob = crate::daemon::test_team(&d);
        let to_desk = |body: &str, reply_to: Option<&str>| Message {
            from_agent: Some("codex".into()),
            reply_to: reply_to.map(String::from),
            sent_at: util::now_ms(),
            ..Message::plain("bob/web-codex", format!("{}/{}", d.person, super::super::desk::LEAD), body)
        };
        let first = to_desk("解析器的进度怎么样？", None);
        d.receive(bob.public(), first.clone()).unwrap();
        // bob's machine is called otherwise now.
        {
            let mut g = d.inner.lock().unwrap();
            let team = g.team.as_mut().unwrap();
            team.put_member(&d.key, bob.public(), "bob", "xps-renamed", true);
        }
        let more = to_desk("那测试呢？", Some(&first.id));
        d.receive(bob.public(), more.clone()).unwrap();
        let g = d.inner.lock().unwrap();
        assert_eq!(g.store.conversation_of(&more.id).unwrap().as_deref(), Some(first.id.as_str()));
        let c = g.store.conversation(&first.id).unwrap().unwrap();
        assert_eq!((c.peer_key, c.peer_machine.as_deref()), (bob.public().to_string(), Some("xps")));
    }

    /// The name this machine goes by (`[device] label`) goes in its presence and on its own line in `who`, one line
    /// and short; a teammate's is tidied the same way as it comes in. One that says none says nothing of it, as engines
    /// before it.
    #[tokio::test]
    async fn a_machines_own_name_goes_in_its_presence() {
        let cfg: crate::config::Config = toml::from_str("[device]\nlabel = \"  陈汉斌的\\n个人电脑 \"\n").unwrap();
        assert_eq!(cfg.device.label().as_deref(), Some("陈汉斌的 个人电脑"));
        assert!(toml::to_string(&crate::config::Config::default()).unwrap().find("[device]").is_none());
        let d = Arc::new(super::super::test_daemon(cfg));
        let p = d.presence_of(Vec::new(), &[]);
        assert_eq!(serde_json::to_value(&p).unwrap()["label"], "陈汉斌的 个人电脑");
        let dir = d.who(None, None, false).await.unwrap();
        assert_eq!(dir.machines[0].label.as_deref(), Some("陈汉斌的 个人电脑"));
        let plain = super::super::test_daemon(Default::default()).presence_of(Vec::new(), &[]);
        assert!(serde_json::to_value(&plain).unwrap().get("label").is_none());
        // A teammate's, as it comes in.
        let said = |label: &str| {
            crate::network::net::tidy_presence(Presence { label: Some(label.into()), ..Default::default() })
        };
        assert_eq!(said(&format!("x\u{1b}[31m{}", "y".repeat(80))).label.map(|l| l.chars().count()), Some(40));
        assert_eq!(said(" \t\n ").label, None);
    }

    /// A name that is a teammate's (which messages them, by default: their computer) and a project's or session's as
    /// well is never taken for the project: refused, naming each way to say it. Each way it names goes where it says,
    /// their computer's too, and so does the name list_team and the `@` lists give that computer: none is refused again.
    /// A name that is only a project's, and `person/project`, go there as they always did.
    #[test]
    fn a_name_both_a_teammates_and_a_projects_is_refused_naming_each() {
        let mut cfg = crate::config::Config { person: Some("alex".into()), ..Default::default() };
        cfg.lead.enabled = true;
        let d = super::super::test_daemon(cfg);
        let (bob, carol, dan) = (iroh::SecretKey::generate(), iroh::SecretKey::generate(), iroh::SecretKey::generate());
        let mut team = crate::network::team::TeamState::found("acme", &d.person, &d.machine, &d.key);
        team.put_member(&d.key, bob.public(), "bob", "xps", true);
        team.put_member(&d.key, carol.public(), "carol", "mini", true);
        team.put_member(&d.key, dan.public(), "dan", "pc", true);
        d.inner.lock().unwrap().team = Some(team);
        let says = |desk: bool, projects: &[&str]| Remote {
            presence: Presence {
                sessions: projects.iter().map(|p| project_row(p, &[])).collect(),
                features: if desk { vec![super::super::desk::FEATURE.into()] } else { Vec::new() },
                ..Default::default()
            },
            last_seen: 7,
            online: true,
        };
        let to_desk = |g: &super::super::Inner, remotes: &HashMap<EndpointId, Remote>, to: &str| match d
            .resolve(g, remotes, to, None, None)
        {
            Ok(t) => match t.as_slice() {
                [Target::Remote { address, machine, project: false, .. }] => Ok((address.clone(), *machine)),
                _ => Err(format!("{to}: not one desk")),
            },
            Err(e) => Err(e.to_string()),
        };
        // The way the refusal gives their computer, as it is written there.
        let computer_in = |refused: &str| -> String {
            let at = refused.find(" (their computer").expect(refused);
            refused[..at].rsplit([' ', ',']).next().unwrap().to_string()
        };
        // What list_team and the `@` lists call bob's computer.
        let listed = |remotes: &HashMap<EndpointId, Remote>| -> String {
            let mut machines = d.machines();
            as_said(&mut machines, remotes);
            let dir = Directory {
                team: Some("acme".into()),
                person: d.person.clone(),
                machine: d.machine.clone(),
                machines,
                sessions: remote_rows(&d.team_state().unwrap(), remotes.clone(), true),
                invite_line: None,
            };
            crate::device::devices(&dir).into_iter().find(|v| v.person == "bob").unwrap().name
        };
        // carol has a project called bob, and one called garden; dan (an older engine) one called dan.
        let remotes = HashMap::from([
            (bob.public(), says(true, &["api"])),
            (carol.public(), says(true, &["bob", "garden"])),
            (dan.public(), says(false, &["dan"])),
        ]);
        {
            let g = d.inner.lock().unwrap();
            let refused = d.resolve(&g, &remotes, "bob", None, None).err().expect("refused").to_string();
            assert!(
                refused.contains("'bob' is a teammate's name and a project's or session's")
                    && refused.contains("bob@xps (their computer: it picks the project)")
                    && refused.contains("carol/bob"),
                "{refused}"
            );
            // Sent again as the refusal says: bob's computer, not refused again; carol's project, as always.
            let computer = computer_in(&refused);
            assert_eq!(computer, "bob@xps");
            assert_eq!(to_desk(&g, &remotes, &computer), Ok(("bob/-lead".to_string(), bob.public())));
            let project = |to: &str| match d.resolve(&g, &remotes, to, None, None).unwrap().as_slice() {
                [Target::Remote { address, project, .. }] => (address.clone(), *project),
                _ => panic!("{to}"),
            };
            assert_eq!(project("carol/bob"), ("carol/bob".to_string(), true));
            assert_eq!(project("garden"), ("carol/garden".to_string(), true));
            // dan's computer doesn't take messages as a whole: only his project is a way to say it.
            let refused = d.resolve(&g, &remotes, "dan", None, None).err().expect("refused").to_string();
            assert!(refused.contains("say which, dan/dan") && !refused.contains("their computer"), "{refused}");
        }
        // list_team and the `@` lists call bob's computer what reaches it.
        let name = listed(&remotes);
        assert_eq!(name, "bob@xps");
        assert_eq!(to_desk(&d.inner.lock().unwrap(), &remotes, &name), Ok(("bob/-lead".to_string(), bob.public())));
        // bob has a project called bob on that very computer too: then even bob@xps names two, and his computer is
        // named by its desk, which no project is called. That goes there, as the refusal and list_team give it.
        let remotes = HashMap::from([
            (bob.public(), says(true, &["api", "bob"])),
            (carol.public(), says(true, &["bob", "garden"])),
            (dan.public(), says(false, &["dan"])),
        ]);
        {
            let g = d.inner.lock().unwrap();
            for to in ["bob", "bob@xps"] {
                let refused = d.resolve(&g, &remotes, to, None, None).err().expect("refused").to_string();
                let computer = computer_in(&refused);
                assert_eq!(computer, "bob@xps/-lead", "{refused}");
                assert_eq!(to_desk(&g, &remotes, &computer), Ok(("bob/-lead".to_string(), bob.public())));
            }
        }
        let name = listed(&remotes);
        assert_eq!(name, "bob@xps/-lead");
        assert_eq!(to_desk(&d.inner.lock().unwrap(), &remotes, &name), Ok(("bob/-lead".to_string(), bob.public())));
    }

    /// A project's row as a teammate's machine sends it, naming its sessions online (`name`, `status`).
    fn project_row(name: &str, members: &[(&str, &str)]) -> SessionInfo {
        let members: Vec<serde_json::Value> = members
            .iter()
            .map(|(name, status)| serde_json::json!({ "name": name, "agent": "codex", "status": status }))
            .collect();
        serde_json::from_value(serde_json::json!({
            "address": "", "name": name, "person": "", "machine": "", "agent": "project", "cwd": "", "status": "idle",
            "tier": "pull", "unread": 0, "is_me": false, "sessions": members.len(), "members": members
        }))
        .unwrap()
    }

    /// bob has a project of the same name on two machines: `bob/warehouse` names neither, online or not (it is never
    /// sent to whichever is), and each is reached with its machine.
    #[test]
    fn a_project_of_the_same_name_on_two_machines_is_named_with_its_machine() {
        let both = || Presence { sessions: vec![project_row("warehouse", &[])], ..Default::default() };
        let (d, mut remotes) = bob_on_two_machines(both(), both());
        let team = d.team_state().unwrap();
        for (id, r) in remotes.iter_mut() {
            r.online = team.member(id).is_some_and(|m| m.machine == "xps");
        }
        let g = d.inner.lock().unwrap();
        let Err(e) = d.resolve(&g, &remotes, "bob/warehouse", None, None) else { panic!("bob/warehouse named one") };
        let e = e.to_string();
        assert!(
            e.contains("on more than one machine")
                && e.contains("bob@xps/warehouse")
                && e.contains("bob@air/warehouse"),
            "{e}"
        );
        for (address, machine) in
            [("bob@xps/warehouse", "xps"), ("bob@air/warehouse", "air"), ("bob/warehouse@air", "air")]
        {
            let to = d.resolve(&g, &remotes, address, None, None).unwrap();
            assert!(
                matches!(to.as_slice(), [Target::Remote { machine_name, project: true, .. }] if machine_name == machine),
                "{address}"
            );
        }
    }

    /// alex's daemon, in a team with bob on two machines (`xps`, `air`), and what each tells of itself.
    fn bob_on_two_machines(xps: Presence, air: Presence) -> (Daemon, HashMap<EndpointId, Remote>) {
        let d = super::super::test_daemon(crate::config::Config { person: Some("alex".into()), ..Default::default() });
        let (x, a) = (iroh::SecretKey::generate().public(), iroh::SecretKey::generate().public());
        let mut team = crate::network::team::TeamState::found("acme", &d.person, &d.machine, &d.key);
        team.put_member(&d.key, x, "bob", "xps", true);
        team.put_member(&d.key, a, "bob", "air", true);
        d.inner.lock().unwrap().team = Some(team);
        let remote = |presence| Remote { presence, last_seen: 0, online: true };
        (d, HashMap::from([(x, remote(xps)), (a, remote(air))]))
    }

    /// A session a teammate's project names is reached at its machine by its own name, the one online there before one
    /// another machine of theirs only remembers; it is in no group, which its project already is.
    #[test]
    fn a_teammates_session_resolves_as_that_session_there_and_in_no_group() {
        let xps = Presence {
            sessions: vec![project_row("api", &[("api-codex", "busy"), ("web-codex", "idle")])],
            known: vec!["api-codex".into(), "web-codex".into(), "old-codex".into()],
            ..Default::default()
        };
        let air =
            Presence { sessions: vec![project_row("web", &[])], known: vec!["api-codex".into()], ..Default::default() };
        let (d, remotes) = bob_on_two_machines(xps, air);
        let g = d.inner.lock().unwrap();
        let machine_of = |t: &Target| match t {
            Target::Remote { machine_name, project: false, address, .. } => format!("{address}@{machine_name}"),
            _ => panic!("not a teammate's session"),
        };
        let to = |spec: &str| d.resolve(&g, &remotes, spec, None, None);
        let one = |spec: &str| to(spec).unwrap().iter().map(machine_of).collect::<Vec<_>>();
        assert_eq!(one("bob@xps/api-codex"), ["bob/api-codex@xps"]);
        assert_eq!(one("bob@air/api-codex"), ["bob/api-codex@air"]);
        assert_eq!(one("bob/api-codex"), ["bob/api-codex@xps"]);
        assert_eq!(one("bob/old-codex"), ["bob/old-codex@xps"]);
        for group in ["bob/*", "*"] {
            // (Besides this machine's own projects, for `*`.)
            let mut to: Vec<String> =
                to(group).unwrap().iter().map(Target::address).filter(|a| a.starts_with("bob/")).collect();
            to.sort();
            assert_eq!(to, ["bob/api", "bob/web"], "{group}");
        }
        // A machine that is offline has none of its sessions online, nor so the one to prefer.
        let offline: HashMap<EndpointId, Remote> =
            remotes.iter().map(|(id, r)| (*id, Remote { online: false, ..r.clone() })).collect();
        let Err(e) = d.resolve(&g, &offline, "bob/api-codex", None, None) else { panic!("one picked") };
        assert!(e.to_string().contains("more than one machine"), "{e}");
    }

    /// What `who` makes of teammates' presence is what the prompt box offers: `person-project-session` for a session
    /// (its name without its project's in front), the exact address where that names two, and a send to it reaches that session on that machine.
    #[test]
    fn a_teammates_sessions_are_picked_by_name_and_sent_to_where_they_are() {
        let xps = Presence {
            sessions: vec![project_row("api", &[("api-codex", "busy"), ("web", "idle")]), project_row("old", &[])],
            ..Default::default()
        };
        let mut old = project_row("ui", &[]);
        old.members = None;
        // `api` + `web` and `api-web` read alike; an engine from before members names no session in `ui`.
        let air = Presence {
            sessions: vec![project_row("api-web", &[("api-web-codex", "idle")]), old],
            ..Default::default()
        };
        let (d, remotes) = bob_on_two_machines(xps, air);
        let team = d.team_state().unwrap();
        let directory = |rows| Directory {
            team: None,
            person: d.person.clone(),
            machine: d.machine.clone(),
            machines: Vec::new(),
            sessions: rows,
            invite_line: None,
        };
        let picks = crate::at::picks(&directory(remote_rows(&team, remotes.clone(), true)));
        let mut handles: Vec<(&str, &str)> = picks.iter().map(|p| (p.handle.as_str(), p.address.as_str())).collect();
        handles.sort();
        assert_eq!(
            handles,
            [
                ("bob-api", "bob@xps/api"),
                ("bob-api-codex", "bob@xps/api-codex"),
                ("bob-api-web-codex", "bob@air/api-web-codex"),
                // The session `web` of `api`, and the project `api-web`: told apart by their machines.
                ("bob-api-web@air", "bob@air/api-web"),
                ("bob-api-web@xps", "bob@xps/web"),
                ("bob-old", "bob@xps/old"),
                ("bob-ui", "bob@air/ui"),
            ]
        );
        let ctx = crate::at::Context::default();
        let crate::at::Verdict::Send { pick, body, .. } = crate::at::read("@bob-api-codex 接口好了", &picks, &ctx)
        else {
            panic!("not a send")
        };
        assert_eq!(
            (pick.address.as_str(), pick.session.as_deref(), body.as_str()),
            ("bob@xps/api-codex", Some("api-codex"), "接口好了")
        );
        assert!(matches!(crate::at::read("@bob-api-web hi", &picks, &ctx), crate::at::Verdict::Refuse { .. }));
        let g = d.inner.lock().unwrap();
        for address in ["bob@xps/api-codex", "bob@xps/web", "bob@air/api-web-codex"] {
            let to = d.resolve(&g, &remotes, address, None, None).unwrap();
            assert!(matches!(to.as_slice(), [Target::Remote { project: false, online: true, .. }]), "{address}");
        }
        drop(g);
        // Offline, a machine's projects are still there to send to, its sessions not.
        let offline: HashMap<EndpointId, Remote> =
            remotes.into_iter().map(|(id, r)| (id, Remote { online: false, ..r })).collect();
        let picks = crate::at::picks(&directory(remote_rows(&team, offline, true)));
        assert!(picks.iter().all(|p| p.session.is_none()) && picks.len() == 4, "{picks:?}");
    }
}
