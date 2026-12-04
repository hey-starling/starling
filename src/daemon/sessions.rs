//! Sessions running on this machine: registered by `reason network mcp` (a connection), or by hooks (no connection,
//! kept alive by hook events and the agent's process).

use super::{Daemon, Inner, Live, Off, log};
use crate::{
    config::{BUSY_OFF, not_registered},
    git::GitInfo,
    hosts::agent,
    proto::*,
    render,
    store::{Remembered, StoredHostSession, Why},
    util,
};
use anyhow::{Result, anyhow, bail};
use std::{collections::HashSet, sync::Arc, time::Instant};

/// A hook-only session that hasn't fired a hook for this long is considered gone.
const HOOK_TTL_MS: i64 = 6 * 3_600_000;
/// A session gone this long isn't coming back: it is forgotten, the mail it never read left in the person's inbox.
pub(super) const FORGET_MS: i64 = 24 * 3_600_000;
/// A session in a folder that isn't registered counts as mid-turn this long after its last prompt or tool call.
const OFF_TURN_MS: i64 = 10 * 60_000;

/// How a registration knows where its session works.
pub(super) enum Said {
    /// Its hooks say so (or it is a session set aside, coming back as it was): `reg.cwd` and these other folders are
    /// where it works from now on.
    Hooks(Vec<String>),
    /// Only a guess (the folder an MCP server runs in, Claude Code's registry, …): it counts for a session this machine
    /// doesn't know yet. One it knows keeps the folders it has (live), or last had (saved), until its hooks say more.
    Guess,
}

impl Daemon {
    /// Whether this daemon currently has an active Antigravity desktop sidecar connection able to push into desktop
    /// session `id` (`agentapi send-message`).
    pub(super) fn agy_desktop_pushable(&self, g: &Inner, id: &str, push_failed: bool) -> Option<u64> {
        if self.headless || push_failed {
            return None;
        }
        let conn = g.agy_sidecar?;
        self.conns.lock().unwrap().contains_key(&conn).then_some(())?;
        crate::hosts::agy::pushable_in_desktop(id).then_some(conn)
    }

    /// Connects `conn` as this machine's Antigravity desktop sidecar, promoting live Desktop App AGY sessions to
    /// `Tier::Push` and flushing any waiting waking mail to them.
    pub(super) fn register_agy_sidecar(self: &Arc<Self>, conn: u64) {
        let mut g = self.lock_inner();
        if self.ensure_active().is_err() {
            return;
        }
        g.agy_sidecar = Some(conn);
        log("Antigravity desktop sidecar connected");
        let conn_alive = !self.headless && self.conns.lock().unwrap().contains_key(&conn);
        let mut keys = Vec::new();
        if conn_alive {
            for (key, l) in &mut g.live {
                if l.reg.agent == agent::AGY
                    && let Some(id) = l.reg.agent_session_id.as_deref()
                    && crate::hosts::agy::pushable_in_desktop(id)
                {
                    l.push_failed = false;
                    l.reg.tier = Tier::Push;
                    keys.push(key.clone());
                }
            }
        }
        if !keys.is_empty() {
            self.presence_changed();
            for key in keys {
                let _ = self.push_again(&mut g, &key);
            }
        }
    }

    /// How fast hooks let us reach an agent's session, whose agent is process `pid` (`push_failed`: its push channel
    /// didn't work).
    fn hook_tier(&self, agent: &str, push_failed: bool, pid: Option<u32>) -> Tier {
        if self.headless {
            return Tier::Pull;
        }
        match agent {
            "codex" if !push_failed && agent::codex_bin(pid).is_some() => Tier::Push,
            // Its messaging socket takes a message any time (through its reason-network mcp, or the daemon's own
            // post); its hooks only add what waits for a pause.
            agent::CLAUDE_CODE if !push_failed => Tier::Push,
            // Their plugin or extension delivers into idle sessions; Reason's CLI sends into its sessions.
            "opencode" | "pi" | "reason" => Tier::Push,
            _ => Tier::Turn,
        }
    }

    /// Registers (or refreshes) a session. Returns its mail that is waiting, for the caller to deliver.
    pub(super) fn register(self: &Arc<Self>, conn: Option<u64>, reg: SessionReg, git: GitInfo) -> Result<Registered> {
        let (registered, pending) = self.register_quiet(conn, reg, git, Said::Guess)?;
        let key = pending.0;
        if !pending.1.is_empty() {
            let mut g = self.lock_inner();
            self.deliver(&mut g, &key, pending.1, true);
        }
        Ok(registered)
    }

    /// Every session comes in here, and only by `admits`: by the folders its hooks give (`said`), else those it has or
    /// last had here, else the one the registration guesses.
    pub(super) fn register_quiet(
        &self,
        conn: Option<u64>,
        reg: SessionReg,
        git: GitInfo,
        said: Said,
    ) -> Result<(Registered, (String, Vec<Message>))> {
        self.register_quiet_with(conn, reg, git, said, |_, _| {})
    }

    /// As `register_quiet`, running `init` under the same `inner` lock right after the `Live` entry is inserted or
    /// updated, so hook-only registrations can initialize `last_hook` and related fields atomically without a window
    /// where a concurrent `prune()` could evict them.
    pub(super) fn register_quiet_with(
        &self,
        mut conn: Option<u64>,
        mut reg: SessionReg,
        mut git: GitInfo,
        said: Said,
        init: impl FnOnce(&mut Inner, &str),
    ) -> Result<(Registered, (String, Vec<Message>))> {
        let now = util::now_ms();
        if self.headless {
            reg.tier = Tier::Pull;
            reg.pid = None;
            git = GitInfo::default();
        }
        // However it comes (its server registers it, its registry entry is seen), a query of Claude's desktop app is no
        // conversation: on the network it would take a name and be gone in seconds.
        if reg.agent == agent::CLAUDE_CODE && reg.pid.is_some_and(crate::hosts::claude::desktop_query) {
            bail!("one of Claude's desktop app's own queries, not a conversation");
        }
        let others = self.my_names_elsewhere();
        let mut g = self.lock_inner();
        let g = &mut *g;
        self.ensure_active()?;
        let key = reg.key.clone();
        // Set aside when its project went: its hooks' word brings it back, with its connection; a guess doesn't.
        if let Said::Hooks(_) = said
            && let Some(p) = g.parked.remove(&key)
        {
            conn = conn.or(p.conn);
        }
        // With no connection of its own, its process is all that keeps it here: one that has ended would be gone again
        // at the next look (`prune`), and that look may be what registers it (a stale scan): it would never settle.
        if conn.is_none()
            && let Some(p) = reg.pid.filter(|p| !util::pid_alive(*p))
        {
            bail!("its process ({p}) has ended");
        }
        // An agent with an MCP server per session is in one conversation at a time: the one its server registers now
        // ends any other it served (Claude Code's `/clear`, which runs no new server). So does a new conversation of the
        // same Claude Code process, however it is known first (its hooks, Claude Code's registry): the one before has
        // ended, and this one goes on in its place, by its name (with what waits for it) unless it had one of its own.
        let before: Vec<String> = g
            .live
            .iter()
            .filter(|(k, l)| {
                **k != key
                    && l.reg.agent == reg.agent
                    && ((conn.is_some() && l.conn == conn && !agent::multiplexed(&reg.agent))
                        || (reg.agent == agent::CLAUDE_CODE && reg.pid.is_some() && l.reg.pid == reg.pid))
            })
            .map(|(k, _)| k.clone())
            .collect();
        let ended = self.moved_on(g, before, now);
        if g.live.contains_key(&key) {
            // On the network already (by its folders, which the projects changing rechecks): a guess changes none.
            if let Said::Hooks(dirs) = said {
                if !self.admits(g, &key, &reg.cwd, &dirs) {
                    bail!(not_registered());
                }
                let l = g.live.get_mut(&key).expect("looked up above");
                (l.reg.cwd, l.git, l.dirs) = (reg.cwd, git, dirs);
            }
            let prev_failed = g.live.get(&key).is_some_and(|l| l.push_failed);
            let agy_pushed = reg.agent == agent::AGY
                && reg
                    .agent_session_id
                    .as_deref()
                    .is_some_and(|id| self.agy_desktop_pushable(g, id, prev_failed).is_some());
            let l = g.live.get_mut(&key).expect("looked up above");
            if conn.is_some() {
                l.conn = conn;
                l.mcp_push = reg.tier == Tier::Push;
            }
            l.reg.tier = if agy_pushed {
                Tier::Push
            } else if l.push_failed {
                l.reg.tier.max(Tier::Turn)
            } else {
                l.reg.tier.min(reg.tier)
            };
            l.reg.pid = reg.pid.or(l.reg.pid);
        } else {
            let dirs = match said {
                Said::Hooks(dirs) => dirs,
                Said::Guess => match g.store.session_by_key(&key)? {
                    // As this machine last knew it (its hooks may have said so before a restart).
                    Some(r) => {
                        git = GitInfo { root: None, repo: r.repo, branch: r.branch };
                        reg.cwd = r.cwd;
                        r.dirs
                    }
                    None => Vec::new(),
                },
            };
            if !self.admits(g, &key, &reg.cwd, &dirs) {
                bail!(not_registered());
            }
            // Codex takes messages by `codex queue` into its thread, which needs no connection of its own: a session
            // its server puts on (with no hooks, or reconnecting after a restart) is as fast as that when it is the
            // thread of the codex running the server (its process), which is the one to run. A client merely calling
            // itself codex isn't: its thread may be no codex's.
            let queued =
                reg.agent == "codex" && reg.agent_session_id.is_some() && agent::running_codex_of(reg.pid).is_some();
            let agy_pushed = reg.agent == agent::AGY
                && reg.agent_session_id.as_deref().is_some_and(|id| self.agy_desktop_pushable(g, id, false).is_some());
            if agy_pushed {
                reg.tier = Tier::Push;
            } else if conn.is_none() || queued {
                reg.tier = reg.tier.min(self.hook_tier(&reg.agent, false, reg.pid));
            }
            let name = pick_name(g, &reg, &git, &others, &self.person, ended.first().map(|l| l.name.as_str()))?;
            // Going on by the name of the conversation it follows, it answers to the names that one had too.
            if let Some(e) = ended.first().filter(|e| e.name == name) {
                g.store.move_old_names(&e.reg.key, &key)?;
            }
            let mcp_push = conn.is_some() && reg.tier == Tier::Push;
            g.live.insert(
                key.clone(),
                Live {
                    reg,
                    name,
                    conn,
                    git,
                    doing: None,
                    since: now,
                    status: None,
                    last_hook: None,
                    hooked: false,
                    scanned: false,
                    push_failed: false,
                    transcript: None,
                    retry: None,
                    stop_gen: 0,
                    mcp_push,
                    dirs,
                    resuming: None,
                },
            );
            self.presence_changed();
        }
        went_on_from(g, &key, &ended);
        init(g, &key);
        let l = &g.live[&key];
        g.store.upsert_session(&remembered(l, now))?;
        let name = l.name.clone();
        let address = self.addr(&name);
        self.waiting_mail(g, &key)?;
        let pending: Vec<Message> = g.pending(&address)?;
        let wake = self.waking(g, &key, pending.clone());
        log(&format!("session {address} registered"));
        Ok((Registered { name, address, unread: pending.len() as u32 }, (key, wake)))
    }

    /// Ends sessions whose agent is in another conversation now: they are offline from here on. Returns them, for the
    /// conversation that goes on in their place (`went_on_from`). (The log names them by address: agents' session ids
    /// stay out of it.)
    pub(super) fn moved_on(&self, g: &mut Inner, keys: Vec<String>, now: i64) -> Vec<Live> {
        let mut ended = Vec::new();
        for k in keys {
            if let Some(l) = g.live.remove(&k) {
                let _ = g.store.touch_session(&l.name, now);
                log(&format!("session {} ended: its agent went on to another conversation", self.addr(&l.name)));
                self.presence_changed();
                ended.push(l);
            }
        }
        ended
    }

    /// Names in use on my other machines (their projects, and their sessions' names), and my projects here: my
    /// sessions' addresses stay unique across them.
    fn my_names_elsewhere(&self) -> HashSet<String> {
        let mut names: HashSet<String> = self.project_names().into_iter().collect();
        let (Some(net), Some(team)) = (self.net(), self.team_state()) else { return names };
        for (_, r) in
            net.remotes().into_iter().filter(|(id, _)| team.member(id).is_some_and(|m| m.person == self.person))
        {
            names.extend(r.presence.sessions.into_iter().map(|s| s.name));
            names.extend(r.presence.known);
        }
        names
    }

    /// The name the session here that went by `name` goes by now, when it was renamed since (by its user, or by its
    /// app titling its conversation) and no project or other session here goes by `name`: live, or remembered (its mail
    /// waits for it).
    pub(super) fn renamed(&self, g: &Inner, name: &str) -> Option<String> {
        if self.goes_by(g, name) {
            return None;
        }
        let key = g.store.renamed_from(name).ok()??;
        match g.live.get(&key) {
            Some(l) => Some(l.name.clone()),
            None => g.store.session_by_key(&key).ok().flatten().map(|r| r.name),
        }
    }

    /// Whether a project or session here goes by `name` now (a session running, or remembered).
    pub(super) fn goes_by(&self, g: &Inner, name: &str) -> bool {
        self.project_named(name).is_some()
            || g.live.values().any(|l| l.name == name)
            || g.store.session_by_name(name).ok().flatten().is_some()
    }

    pub(super) fn set_status(&self, key: &str, doing: Option<String>, name: Option<String>) -> Result<Registered> {
        let others = self.my_names_elsewhere();
        let mut g = self.lock_inner();
        let g = &mut *g;
        let new_name = match name.as_deref().map(util::slug) {
            Some(n) if n.is_empty() => bail!("a name needs letters or digits"),
            Some(n) if self.project_names().contains(&n) => {
                bail!("'{n}' is a project's name; pick another session name")
            }
            Some(n) if g.live.iter().any(|(k, l)| l.name == n && k != key) || others.contains(&n) => {
                bail!("'{n}' is taken by a live session")
            }
            Some(n) if n == self.person => bail!("'{n}' is your person name; pick another session name"),
            // What is sent to another session by its name, or one it had, goes to it, running or away.
            Some(n) if g.store.session_by_name(&n)?.is_some_and(|r| r.key != key) => {
                bail!("'{n}' is the name of a session here that is offline (its mail waits for it); pick another")
            }
            Some(n) if g.store.renamed_from(&n)?.is_some_and(|k| k != key) => {
                bail!("'{n}' was another session's name; pick another")
            }
            n => n,
        };
        let live = g.live.get_mut(key).ok_or_else(|| anyhow!("this session is not registered"))?;
        if let Some(d) = doing {
            let d = d.trim();
            live.doing = (!d.is_empty()).then(|| d.chars().take(200).collect());
        }
        if let Some(n) = new_name
            && n != live.name
        {
            let (old, new) = (self.addr(&live.name), self.addr(&n));
            g.store.rename(key, &live.name, &n, &old, &new)?;
            log(&format!("session {old} is {new} now"));
            live.name = n;
            // What it was handed by its old name and owes an answer to is still its.
            for (_, to) in g.owed.get_mut(key).into_iter().flatten().filter(|(_, to)| *to == old) {
                to.clone_from(&new);
            }
            self.presence_changed();
        }
        g.store.upsert_session(&remembered(live, util::now_ms()))?;
        let address = self.addr(&live.name);
        Ok(Registered { name: live.name.clone(), unread: g.unread_count(&address)?, address })
    }

    pub(super) fn unread(&self, key: &str) -> Result<Unread> {
        let msgs = {
            let mut g = self.lock_inner();
            let Some(l) = g.live.get(key) else { return Ok(Unread { count: 0, from: Vec::new() }) };
            let address = self.addr(&l.name);
            g.pending(&address)?
        };
        let mut from: Vec<String> = Vec::new();
        for m in &msgs {
            if !from.contains(&m.from) {
                from.push(m.from.clone());
            }
        }
        Ok(Unread { count: msgs.len() as u32, from })
    }

    /// A hook fired in an agent: keep its session alive, track busy/idle, hand back mail to inject.
    pub(super) async fn hook(self: &Arc<Self>, h: HookCall) -> Result<HookReply> {
        let HookCall {
            agent,
            event,
            session_id,
            cwd,
            pid,
            mail,
            transcript,
            doing,
            name,
            dirs,
            from_host,
            bubbles,
            typed,
        } = h;
        let pid = if self.headless { None } else { pid };
        let transcript = if self.headless { None } else { transcript };
        let from_host = from_host && !self.headless;
        let (agent, event) = (agent.as_str(), event.as_str());
        let key = format!("{agent}:{session_id}");
        let now = util::now_ms();
        // Ended, wherever it works and whether or not it is on here now: a restart doesn't bring it back.
        if event == "end" {
            let _ = self.lock_inner().store.unhook(&key);
        }
        // Outside every registered project, by any folder the agent names: never a session here, only noted as off.
        if cwd.iter().chain(&dirs).any(|d| self.off_network(&key, d)) {
            let mut g = self.lock_inner();
            if let Some(l) = g.live.remove(&key) {
                let _ = g.store.touch_session(&l.name, now);
                self.presence_changed();
            }
            // What this machine keeps of it says so too, so a restart doesn't let it back by an older folder.
            if let Some(mut r) = g.store.session_by_key(&key)? {
                r.cwd = cwd.clone().unwrap_or(r.cwd);
                r.dirs = cwd.iter().chain(&dirs).filter(|d| **d != r.cwd).cloned().collect();
                g.store.upsert_session(&r)?;
            }
            let folders: Vec<String> = cwd.iter().chain(&dirs).cloned().collect();
            match event {
                "end" => {
                    g.off.remove(&key);
                }
                "doing" => {}
                _ => {
                    g.off.insert(key.clone(), Off { busy: matches!(event, "prompt" | "tool"), at: now, folders });
                }
            }
            // Its turn too: a restart mustn't take a call of its for a session that is on (`attach`).
            if event != "doing" {
                super::projects::save_off(&g);
            }
            // Hooks print nothing either way; `listen --as` says why.
            bail!(not_registered());
        }
        // Only in registered projects (again): it left the folder outside them.
        {
            let mut g = self.lock_inner();
            if g.off.remove(&key).is_some() {
                super::projects::save_off(&g);
            }
        }
        if event == "end" {
            let mut g = self.lock_inner();
            let g = &mut *g;
            g.owed.remove(&key);
            if g.bubbled.remove(&key).is_some()
                && let Err(e) = super::mail::save_bubbles(g)
            {
                log(&format!("saving Codex mail notes after its session ended: {e:#}"));
            }
            // Its hooks vouch for it no more, its MCP server connected or not: no call naming no session is taken for it.
            if let Some(l) = g.live.get_mut(&key) {
                (l.last_hook, l.status) = (None, None);
            }
            if g.live.get(&key).is_some_and(|l| l.conn.is_none())
                && let Some(l) = g.live.remove(&key)
            {
                let _ = g.store.touch_session(&l.name, now);
                log(&format!("session {} ended", self.addr(&l.name)));
                self.left(g, &key, l.reg.pid);
                self.presence_changed();
            }
            return Ok(HookReply::default());
        }
        let known = self.lock_inner().live.contains_key(&key);
        // Where its hooks say it works is its folder, not the one its MCP server registered it from (an agent's shared
        // server runs anywhere).
        let moved_to =
            cwd.clone().filter(|c| known && self.lock_inner().live.get(&key).is_some_and(|l| l.reg.cwd != *c));
        let moved = match moved_to {
            Some(c) => {
                let git = self.git(&c).await;
                Some((c, git))
            }
            None => None,
        };
        // Prime the incremental turn reader outside `inner` and before registration: an old rollout may need a long
        // initial scan, and doing it after registration would widen the window before hook state is updated.
        if !self.headless
            && agent == "codex"
            && let Some(path) = transcript.as_deref()
        {
            util::blocking(|| crate::hosts::codex::turn_running(std::path::Path::new(path)));
        }
        if !known {
            // With the folder it works in, its hooks speak for where it works; without (the person's terminal, asked
            // for by the daemon), it goes by what this machine knows of it.
            let said = match &cwd {
                Some(c) => Said::Hooks(dirs.iter().filter(|d| *d != c).cloned().collect()),
                None => Said::Guess,
            };
            let at = cwd.clone().unwrap_or_else(|| "/".into());
            let git = self.git(&at).await;
            // A Claude Code session's hooks come before its reason-network mcp: by the name it was given (`-n`,
            // `/rename`) from the start, which its SessionStart tells it.
            let name = name.or_else(|| {
                (!self.headless && agent == agent::CLAUDE_CODE)
                    .then(|| crate::hosts::claude::named(&session_id))
                    .flatten()
            });
            let reg = SessionReg {
                key: key.clone(),
                agent: agent.to_string(),
                cwd: at,
                agent_session_id: Some(session_id.clone()),
                pid,
                tier: Tier::Pull,
                name,
            };
            self.register_quiet_with(None, reg, git, said, |g, k| {
                if event != "doing"
                    && let Some(l) = g.live.get_mut(k)
                {
                    l.last_hook = l.last_hook.or(Some(now));
                    l.hooked |= from_host;
                }
            })?;
        }
        let mut g = self.lock_inner();
        let g = &mut *g;
        let Some(at) = g.live.get(&key).map(|l| l.reg.cwd.clone()) else { return Ok(HookReply::default()) };
        // Its folders as its hooks give them now, let on by the one rule (as they were above, folder by folder).
        let at = moved.as_ref().map_or(at, |(c, _)| c.clone());
        let others: Vec<String> = cwd.iter().chain(&dirs).filter(|d| **d != at).cloned().collect();
        if !self.admits(g, &key, &at, &others) {
            bail!(not_registered());
        }
        let l = g.live.get_mut(&key).expect("looked up above");
        let mut changed = moved.is_some();
        if let Some((c, git)) = moved {
            (l.reg.cwd, l.git) = (c, git);
        }
        if others != l.dirs {
            l.dirs = others;
            changed = true;
        }
        if changed {
            let _ = g.store.upsert_session(&remembered(l, now));
            self.presence_changed();
        }
        if let Some(t) = transcript {
            l.transcript = Some(t.into());
        }
        // Only a report: it says nothing about the session's activity or how to reach it.
        if event == "doing" {
            if let Some(d) = doing {
                l.doing = Some(d.trim().chars().take(200).collect::<String>()).filter(|d| !d.is_empty());
            }
            return Ok(HookReply::default());
        }
        l.last_hook = Some(now);
        l.hooked |= from_host;
        if pid.is_some() {
            l.reg.pid = pid;
        }
        let push_failed = l.push_failed;
        let agy_pushed = agent == agent::AGY && self.agy_desktop_pushable(g, &session_id, push_failed).is_some();
        let l = g.live.get_mut(&key).expect("looked up above");
        l.reg.tier =
            if agy_pushed { Tier::Push } else { l.reg.tier.min(self.hook_tier(agent, l.push_failed, l.reg.pid)) };
        let address = self.addr(&l.name);
        let agent_kind = l.reg.agent.clone();
        self.waiting_mail(g, &key)?;
        // A hook may be the first sign that a thread with queued mail is back. Send that mail through its native
        // channel before considering hidden context, including after a restart or a first hook registration.
        if mail && (agent_kind == "codex" || agy_pushed) {
            self.push_again(g, &key)?;
        }
        // Mid-turn, only what should interrupt; at a pause, everything. opencode's and pi's pause is the session idle
        // (their plugins ask then, and what they get starts a turn): only what may wake it, an FYI waiting for the
        // session to ask (check_inbox, or the notice on its tools' results).
        let idle = event == "stop" && matches!(agent, "opencode" | "pi");
        let msgs: Vec<Message> = if mail {
            let pending = g.pending(&address)?;
            let pending = self.context_mail(g, &key, pending);
            if event == "tool" || idle { self.waking(g, &key, pending) } else { pending }
        } else {
            Vec::new()
        };
        // The end of its turn, as its host's own hook says: what it was handed since the last that asks for an answer
        // and has none, it is reminded of once, and its turn goes on to answer.
        let owed = if event == "stop" && mail && from_host {
            // Where its messages stand now: one its turn just failed on isn't brought up (it fails again), but handed
            // over again as a failed one is (`watch`).
            let ids: Vec<String> = g.owed.get(&key).into_iter().flatten().map(|(id, _)| id.clone()).collect();
            for id in &ids {
                self.look_at_turn_end(g, id);
            }
            self.unanswered(g, &key)
        } else {
            Vec::new()
        };
        // Mid-turn, or about to be: a stop hook that hands over mail starts another turn in some agents, whose tool
        // calls in it are this session's (`attach`).
        let more = !msgs.is_empty() || !owed.is_empty();
        let busy = matches!(event, "prompt" | "tool") || (event == "stop" && more && agent::stop_continues(agent));
        let l = g.live.get_mut(&key).expect("looked up above");
        let status = if busy { "busy" } else { "idle" };
        if l.status.as_ref().is_none_or(|(s, _)| s != status) {
            l.status = Some((status.to_string(), now));
        }
        let _ = g.store.hooked(&l.name, l.reg.pid, now, busy, l.hooked);
        // Not marked read here: the hook confirms with `Delivered` once it has printed them. Until then they are in
        // flight, so a hook asking at the same moment (opencode 2.x can run two plugin instances) doesn't get them too.
        let ids: Vec<String> = msgs.iter().map(|m| m.id.clone()).collect();
        g.store.delivery_method(&ids, "hooks")?;
        for id in &ids {
            g.in_flight.insert(id.clone(), Instant::now());
        }
        // Its answer is its only way to reply (planning, say): a token for each message, for a reply in it.
        let tokens = if msgs.is_empty() { None } else { self.output_offer(g, &key, &msgs) };
        let mut text = (!msgs.is_empty()).then(|| {
            self.framed(g, &key, &msgs, Some(&agent_kind), false, tokens.as_deref(), |msgs| match &tokens {
                Some(tokens) => render::for_output(msgs, |m| self.origin_to(g, &key, m), tokens),
                None => render::for_agent(msgs, |m| self.origin_to(g, &key, m), Some(&agent_kind), false),
            })
        });
        // What was queued into a Codex thread as its person reads it: its model is told the rest as the turn it started
        // begins (or, that hook not having come, at its next tool call), before anything else handed over now.
        if agent == "codex"
            && mail
            && from_host
            && let Some(note) = self.bubble_note(g, &key, event, &bubbles)
        {
            text = Some(match text {
                Some(t) => format!("{note}\n\n{t}"),
                None => note,
            });
        }
        if !owed.is_empty() {
            // Told how to answer as its messages were: in its answer, with the tokens they came with; else from the
            // shell when it has no Reason Network tools of its own (a Claude Code session's register at its start; a
            // Codex thread's hooks come with them).
            let cli = g.live.get(&key).is_some_and(|l| l.conn.is_none() && (agent == agent::CLAUDE_CODE || !l.hooked));
            let owed_ids: Vec<&str> = owed.iter().map(|m| m.id.as_str()).collect();
            log(&format!("{address}: its turn ended with no answer to {}; reminded once", owed_ids.join(", ")));
            let held = |m: &Message| super::output::held(g, &key, &m.id);
            let (answer_only, rest): (Vec<Message>, Vec<Message>) =
                owed.iter().cloned().partition(|m| held(m).is_some());
            let tokens: Vec<(String, String)> =
                answer_only.iter().filter_map(|m| Some((m.id.clone(), held(m)?))).collect();
            let reminders = [
                render::unanswered_in_answer(&answer_only, |m| self.origin_to(g, &key, m), &tokens),
                render::unanswered(&rest, |m| self.origin_to(g, &key, m), Some(&agent_kind), cli),
            ];
            let reminder = reminders.into_iter().filter(|r| !r.is_empty()).collect::<Vec<_>>().join("\n\n");
            text = Some(match text {
                Some(t) => format!("{t}\n\n{reminder}"),
                None => reminder,
            });
        }
        // Its person's own turn: what Reason Network couldn't show them otherwise (Peerly isn't open, or may show no
        // banners), for its model to pass on.
        if event == "prompt" && typed && mail && from_host && matches!(agent, agent::CLAUDE_CODE | "codex" | agent::AGY)
        {
            let told: Vec<(String, String)> =
                self.session_reminders(g).into_iter().map(|n| (n.title, n.body)).collect();
            if !told.is_empty() {
                log(&format!("{address}: told its person {} thing(s) Peerly couldn't show", told.len()));
                let line = render::person_reminders(&told);
                text = Some(match text {
                    Some(t) => format!("{t}\n\n{line}"),
                    None => line,
                });
            }
        }
        Ok(HookReply { address: Some(address), text, ids })
    }

    /// Tracks requests for the end of a Claude Code, Codex, or AGY turn. Sender-linked replies to this session's own
    /// messages, FYIs and signed approvals need no reminder: delivery already lets the model decide whether to answer.
    pub(super) fn owe(&self, g: &mut Inner, key: &str, ids: &[String]) {
        let Some(address) = g
            .live
            .get(key)
            .filter(|l| matches!(l.reg.agent.as_str(), agent::CLAUDE_CODE | "codex" | agent::AGY))
            .map(|l| self.addr(&l.name))
        else {
            return;
        };
        for id in ids {
            let Ok(Some(m)) = g.store.message(id) else { continue };
            if !m.wake || m.approval.is_some() || self.answers_own(g, &m, &address) {
                continue;
            }
            let owed = g.owed.entry(key.to_string()).or_default();
            if !owed.iter().any(|(o, _)| o == id) {
                owed.push((id.clone(), m.to));
            }
        }
    }

    /// Follow only sender-supplied links: a receiver's routing guess may be a new request after an old exchange.
    /// A sender-linked reply may itself ask for more work; the model decides that without another Stop reminder.
    pub(super) fn answers_own(&self, g: &Inner, m: &Message, address: &str) -> bool {
        self.own_original(g, m, address).is_some()
    }

    /// What `m` answers that the session at `address` sent (`answers_own`): its words, and whether its person typed
    /// them in the prompt box, its model never seeing them (`Store::typed`).
    pub(super) fn answered_own(&self, g: &Inner, m: &Message, address: &str) -> Option<render::Answered> {
        let original = self.own_original(g, m, address)?;
        Some(render::Answered { typed: g.store.typed(&original.id).unwrap_or(false), body: original.body })
    }

    /// The message of the session at `address` that `m` answers, by its sender's own links.
    fn own_original(&self, g: &Inner, m: &Message, address: &str) -> Option<Message> {
        let mut child = m.id.clone();
        let mut next = m.reply_to.clone();
        let mut seen = HashSet::from([m.id.clone()]);
        while let Some(id) = next.take() {
            if !g.store.reply_from_sender(&child).unwrap_or(false) || !seen.insert(id.clone()) {
                break;
            }
            let Ok(Some(parent)) = g.store.message(&id) else { break };
            // The address alone cannot prove it came from this machine.
            if parent.from == address && g.store.sender(&id).ok().flatten().is_some_and(|s| s.outgoing) {
                return Some(parent);
            }
            child = id;
            next = parent.reply_to.clone();
        }
        None
    }

    /// At the end of session `key`'s turn: the messages handed to it that ask for an answer and still have none, each of
    /// which it is reminded of this once. Only while a message is still its (for the address it was handed to it for:
    /// one taken back and placed anew is another's, or the inbox's). One its host holds back it hasn't seen: kept for
    /// a later end, once its host lets it in. None it has no tool to answer with (its sender heard so).
    fn unanswered(&self, g: &mut Inner, key: &str) -> Vec<Message> {
        let (mut out, mut held) = (Vec::new(), Vec::new());
        for (id, to) in g.owed.remove(key).unwrap_or_default() {
            let Ok(Some(r)) = g.store.record_by_id(&id) else { continue };
            let answered = r.timeline.iter().any(|s| s.status == "replied");
            let reminded = r.timeline.iter().any(|s| s.evidence_kind.as_deref() == Some("stop_reminder"));
            // One its turn just failed on isn't brought up: its next turn would fail the same way (`watch`).
            if r.message.to != to || answered || r.no_reply || reminded || super::watch::failing(g, &id) {
                continue;
            }
            match r.status.as_str() {
                "held_by_host" => held.push((id, to)),
                // Queue or AGY sidecar acceptance can precede the end of another turn. Its Stop hook must not process
                // the accepted request invisibly before the next turn gets the visible bubble.
                "handed_to_session" if matches!(r.delivery_method.as_deref(), Some("codex_queue" | "agy_sidecar")) => {
                    held.push((id, to))
                }
                "handed_to_session" | "seen_by_model" => {
                    // Keep this with the message so a restart or redelivery cannot nag the model again.
                    let why = crate::store::Why::new("stop_reminder", "reminded at the end of the session's turn");
                    if g.store.event(&id, &why).is_ok() {
                        out.push(r.message);
                    }
                }
                _ => {}
            }
        }
        if !held.is_empty() {
            g.owed.insert(key.to_string(), held);
        }
        out
    }

    /// Puts back the sessions known through hooks that hadn't left when the last daemon stopped and whose agent still
    /// runs, as their hooks last left them: a restart loses none of them, nor their names, how they are reached, or the
    /// turn they are in. Before any client connects, so none takes their names meanwhile.
    pub(super) fn restore_sessions(&self) {
        let now = util::now_ms();
        let hooked = match self.lock_inner().store.hooked_sessions() {
            Ok(h) => h,
            Err(e) => {
                log(&format!("reading the sessions known through hooks: {e:#}"));
                return;
            }
        };
        for (r, h) in hooked {
            // As while it ran (`gone`): within its hooks' time, its process still there if it has one (a `listen`
            // mailbox has none, and stays reachable between its commands).
            if now - h.at > HOOK_TTL_MS || h.pid.is_some_and(|p| !util::pid_alive(p)) {
                continue;
            }
            // Before the first new hook after a daemon restart, its native rollout still tells a running turn
            // from an idle one. Scan before registering so `last_hook` is initialized atomically under one lock.
            let transcript = (!self.headless && r.agent == "codex")
                .then(|| util::blocking(|| crate::hosts::seen::transcript_now("codex", r.key.strip_prefix("codex:")?)))
                .flatten();
            let reg = SessionReg {
                key: r.key.clone(),
                agent: r.agent.clone(),
                cwd: r.cwd.clone(),
                agent_session_id: r.key.split_once(':').map(|(_, id)| id.to_string()),
                pid: h.pid,
                tier: r.tier,
                name: None,
            };
            let git = GitInfo { root: None, repo: r.repo.clone(), branch: r.branch.clone() };
            let doing = r.doing.clone();
            if let Err(e) = self.register_quiet_with(None, reg, git, Said::Hooks(r.dirs.clone()), move |g, k| {
                if let Some(l) = g.live.get_mut(k) {
                    (l.last_hook, l.hooked, l.doing) = (Some(h.at), h.host, doing);
                    l.status = Some((if h.busy { "busy" } else { "idle" }.into(), h.at));
                    l.transcript = transcript;
                }
            }) {
                log(&format!("session {} ({}) not back: {e:#}", self.addr(&r.name), r.key));
                continue;
            }
        }
    }

    /// The hook-known session of `agent` that is calling a tool right now, when that is unambiguous: the only
    /// busy one in `cwd` (the caller is mid-turn), else the only busy one at all. None while a session of `agent` in a
    /// folder that isn't registered is mid-turn: the caller may be that one, which must never get another session's key.
    pub(super) fn attach(&self, agent: &str, cwd: &str) -> Result<Option<String>> {
        let mut g = self.lock_inner();
        self.prune(&mut g);
        let now = util::now_ms();
        let prefix = format!("{agent}:");
        if g.off.iter().any(|(k, o)| o.busy && now - o.at < OFF_TURN_MS && k.starts_with(&prefix)) {
            bail!(BUSY_OFF);
        }
        let busy: Vec<(&String, &Live)> = g
            .live
            .iter()
            .filter(|(_, l)| {
                l.reg.agent == agent && l.last_hook.is_some() && l.status.as_ref().is_some_and(|(s, _)| s == "busy")
            })
            .collect();
        let here: Vec<&(&String, &Live)> = busy.iter().filter(|(_, l)| l.reg.cwd == cwd).collect();
        Ok(match (here.as_slice(), busy.as_slice()) {
            ([(k, _)], _) => Some((*k).clone()),
            ([], [(k, _)]) => Some((*k).clone()),
            _ => None,
        })
    }

    pub(super) fn drop_conn(&self, conn: u64) {
        let now = util::now_ms();
        let mut g = self.lock_inner();
        // Under `inner`, as those that look for it: none sees it gone while its sessions are still here.
        self.conns.lock().unwrap().remove(&conn);
        if g.agy_sidecar == Some(conn) {
            g.agy_sidecar = None;
            log("Antigravity desktop sidecar disconnected");
            let mut changed = false;
            for l in g.live.values_mut() {
                if l.reg.agent == agent::AGY && l.reg.tier == Tier::Push {
                    l.reg.tier = if l.hooked { Tier::Turn } else { Tier::Pull };
                    changed = true;
                }
            }
            if changed {
                self.presence_changed();
            }
        }
        if self.ensure_active().is_err() {
            return;
        }
        // What it looked at and didn't confirm (a `listen` killed before it said it printed them) is back, for whoever
        // waits for it now.
        if self.release_peeked(&mut g, conn, None) {
            self.arrived.notify_waiters();
        }
        g.parked.retain(|_, l| l.conn != Some(conn));
        let mine: Vec<String> = g.live.iter().filter(|(_, l)| l.conn == Some(conn)).map(|(k, _)| k.clone()).collect();
        for key in mine {
            let l = g.live.get_mut(&key).expect("listed above");
            // Hooks still vouch for it: keep it, reachable through them.
            if l.last_hook.is_some() && l.reg.pid.is_some_and(util::pid_alive) {
                l.conn = None;
                continue;
            }
            if let Some(l) = g.live.remove(&key) {
                let _ = g.store.touch_session(&l.name, now);
                log(&format!("session {} left", self.addr(&l.name)));
                self.left(&mut g, &key, l.reg.pid);
                self.presence_changed();
            }
        }
    }

    /// Forgets hook-only sessions whose agent is gone or has been silent too long, saying so in the log, as a session
    /// whose connection closes is (`drop_conn`).
    pub(super) fn prune(&self, g: &mut Inner) {
        if self.ensure_active().is_err() {
            return;
        }
        let now = util::now_ms();
        let dead: Vec<(String, String)> = g.live.iter().filter_map(|(k, l)| Some((k.clone(), gone(l, now)?))).collect();
        for (key, why) in dead {
            if let Some(l) = g.live.remove(&key) {
                let _ = g.store.touch_session(&l.name, now);
                log(&format!("session {} gone: {why}", self.addr(&l.name)));
                self.left(g, &key, l.reg.pid);
                self.presence_changed();
            }
        }
        let marked = g.off.len();
        g.off.retain(|_, o| now - o.at <= HOOK_TTL_MS);
        if g.off.len() != marked {
            super::projects::save_off(g);
        }
        // Just after a start, sessions that are still up haven't registered again: none is forgotten until each has had
        // the time a hook-only session gets to show it is there.
        if self.started.elapsed().as_millis() > HOOK_TTL_MS as u128 {
            let live: HashSet<&str> = g.live.values().map(|l| l.name.as_str()).collect();
            let cfg = self.cfg();
            let project_of = |cwd: &str, dirs: &[String]| cfg.project_of(cwd, dirs).map(|p| p.name());
            if let Ok(moved) = g.store.forget_sessions(
                now - FORGET_MS,
                &live,
                &self.person,
                g.team.as_ref().map(|t| t.id.as_str()),
                project_of,
            ) {
                self.tell_moved(g, &moved);
            }
        }
        // Files of messages that are gone, or were read a day ago.
        if now - g.swept > 10 * 60_000 {
            g.swept = now;
            self.archived_to_inbox(g);
            if let Err(e) = g.store.sweep_files(now) {
                log(&format!("sweeping the inbox folder: {e:#}"));
            }
            // Held for the person's approval too long: expired, as one with files is (its sender is told so).
            match g.store.sweep_held(now) {
                Ok(0) => {}
                Ok(n) => {
                    log(&format!("{n} held message(s) expired unapproved"));
                    self.presence_changed();
                }
                Err(e) => log(&format!("expiring held messages: {e:#}")),
            }
        }
    }

    /// Mail waiting for a Claude Code or AGY session its person archived in its desktop app/CLI, which stopped it and
    /// doesn't bring it back by itself: in their inbox now, rather than once it has been gone a day (`forget_sessions`).
    /// The session stays known: unarchived, it gets what comes for it after.
    fn archived_to_inbox(&self, g: &Inner) {
        if self.headless {
            return;
        }
        let Ok(sessions) = g.store.sessions() else { return };
        for s in sessions {
            let (why_code, why_text) = if let Some(id) = s.key.strip_prefix(&format!("{}:", agent::CLAUDE_CODE)) {
                let target = StoredHostSession { agent: agent::CLAUDE_CODE.into(), session_id: id.into() };
                if !super::attention::desktop_conversation(&target).is_some_and(|c| c.is_archived) {
                    continue;
                }
                ("session_archived", "the session it was sent to is archived in Claude's desktop app")
            } else if let Some(id) = s.key.strip_prefix(&format!("{}:", agent::AGY)) {
                if !crate::hosts::agy::archived(id) {
                    continue;
                }
                ("agy_archived", "the session it was sent to is archived in AGY")
            } else {
                continue;
            };
            let to = self.addr(&s.name);
            if g.live.values().any(|l| l.name == s.name) || g.unread_count(&to).unwrap_or(0) == 0 {
                continue;
            }
            let project = self.cfg().project_of(&s.cwd, &s.dirs).map(|p| p.name());
            let why = Why::new(why_code, why_text);
            if let Ok(moved) =
                g.store.unread_to_inbox(&to, g.team.as_ref().map(|t| t.id.as_str()), project.as_deref(), &why)
            {
                self.tell_moved(g, &moved);
            }
        }
    }

    /// Tells the person of mail its session won't take, now in their inbox (`Store::unread_to_inbox`), as of any the
    /// inbox takes.
    pub(super) fn tell_moved(&self, g: &Inner, ids: &[String]) {
        for id in ids {
            if let Ok(Some(r)) = g.store.record_by_id(id) {
                log(&format!("message {id} to {} left in the inbox: its session won't take it", r.requested_recipient));
                self.tell_inbox(g, &r.message, r.recipient.project.as_deref());
            }
        }
    }
}

/// Why a session known only through hooks (no connection of its own) is gone, if it is: its agent's process ended, or
/// no hook has vouched for it lately (`HOOK_TTL_MS`).
fn gone(l: &Live, now: i64) -> Option<String> {
    if l.conn.is_some() {
        return None;
    }
    match (l.reg.pid, l.last_hook) {
        (Some(p), _) if !util::pid_alive(p) => Some(format!("its process ({p}) ended")),
        (_, None) => Some("no hook vouches for it".into()),
        (_, Some(t)) if now - t > HOOK_TTL_MS => Some(format!("no hook for {}", util::ago(t, now))),
        _ => None,
    }
}

pub(super) fn remembered(l: &Live, now: i64) -> Remembered {
    Remembered {
        name: l.name.clone(),
        key: l.reg.key.clone(),
        agent: l.reg.agent.clone(),
        cwd: l.reg.cwd.clone(),
        repo: l.git.repo.clone(),
        branch: l.git.branch.clone(),
        doing: l.doing.clone(),
        tier: l.reg.tier,
        last_seen: now,
        dirs: l.dirs.clone(),
    }
}

/// The Claude Code conversation `key` went on from those `ended` (its process's, after `/clear`): it is served by their
/// MCP server, which follows its process into it, unless a server of its own registered it. So mail goes on through
/// that server, as it did, with how to answer by its tools, though its agent may make no call that would say so (it
/// answers by the shell, as mail the daemon posts itself would tell it to).
pub(super) fn went_on_from(g: &mut Inner, key: &str, ended: &[Live]) {
    let Some(l) = g.live.get_mut(key).filter(|l| l.conn.is_none() && l.reg.agent == agent::CLAUDE_CODE) else {
        return;
    };
    let Some(before) = ended.iter().find(|e| e.conn.is_some() && e.reg.agent == agent::CLAUDE_CODE) else { return };
    (l.conn, l.mcp_push) = (before.conn, before.mcp_push);
    if before.mcp_push && !l.push_failed {
        l.reg.tier = Tier::Push;
    }
}

/// Reuse this session's previous name, else the one it asks for, else the name of the conversation it goes on from
/// (`succeeds`: its agent's, before `/clear`, with its mail), else `<repo>-<agent>`, else the first free `-2`, `-3`, …
/// Never a name another session here goes by, running or away (remembered: its mail waits for it), or went by before
/// it was renamed: what is sent to it by that name, or answers it, goes to it, not to one that came after it.
fn pick_name(
    g: &Inner,
    reg: &SessionReg,
    git: &GitInfo,
    elsewhere: &HashSet<String>,
    person: &str,
    succeeds: Option<&str>,
) -> Result<String> {
    // A discovered thread parked outside the projects still owns its MCP identity until that connection ends. The
    // person's own name is never a session's (`<person>/<person>` would read as the person), as for a rename.
    let other = |k: &str| k != reg.key;
    let taken = |n: &str| {
        n == person
            || g.live.values().chain(g.parked.values().filter(|l| l.scanned)).any(|l| l.name == n)
            || elsewhere.contains(n)
            || g.store.renamed_from(n).ok().flatten().is_some_and(|k| other(&k))
            || (Some(n) != succeeds && g.store.session_by_name(n).ok().flatten().is_some_and(|r| other(&r.key)))
    };
    if let Some(r) = g.store.session_by_key(&reg.key)?
        && !taken(&r.name)
    {
        return Ok(r.name);
    }
    let base = reg
        .name
        .as_deref()
        .map(util::slug)
        .filter(|s| !s.is_empty())
        .or_else(|| succeeds.map(str::to_string))
        .unwrap_or_else(|| agent::default_name(&reg.agent, &reg.cwd, git));
    if !taken(&base) {
        return Ok(base);
    }
    Ok((2..).map(|i| util::joined(&base, &i.to_string())).find(|n| !taken(n)).expect("some suffix is free"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, NOT_REGISTERED, Project};

    #[test]
    fn another_sessions_messages_and_broken_reply_chains_still_need_a_reminder() {
        let d = super::super::test_daemon(Config::default());
        let address = d.addr("api-codex");
        let g = d.inner.lock().unwrap();
        let mut context = crate::store::RecordContext {
            direction: Direction::Outgoing,
            team: None,
            sender_machine: Some(d.machine.clone()),
            sender_key: Some(d.own_key()),
            recipient_machine: Some("peer".into()),
            requested_recipient: "bob/site".into(),
            sender_project: None,
            recipient_project: None,
        };
        let message = |id: &str, from: &str, parent: Option<&str>| Message {
            id: id.into(),
            reply_to: parent.map(str::to_string),
            ..Message::plain(from, "bob/site", "hello")
        };
        let mut other = message("other", &d.addr("another-session"), None);
        g.store.record(&mut other, false, false, &context).unwrap();
        context.direction = Direction::Incoming;
        for mut m in [
            message("impostor", &address, None),
            message("cycle-a", "bob/site", Some("cycle-b")),
            message("cycle-b", "bob/site", Some("cycle-a")),
        ] {
            g.store.record(&mut m, false, false, &context).unwrap();
        }
        for parent in ["other", "impostor", "cycle-a", "missing", "self"] {
            let id = format!("request-{parent}");
            let reply = if parent == "self" { id.as_str() } else { parent };
            let mut m = message(&id, "bob/site", Some(reply));
            g.store.record(&mut m, false, false, &context).unwrap();
            assert!(!d.answers_own(&g, &m, &address), "{parent}");
        }
    }

    /// A reply is told what it answers of this session's: its words, and whether its person typed them in the prompt
    /// box, which marks only what was sent from here.
    #[test]
    fn a_reply_finds_what_it_answers_and_whether_its_person_typed_it() {
        let d = super::super::test_daemon(Config::default());
        let address = d.addr("new-session");
        let g = d.inner.lock().unwrap();
        let mut context = crate::store::RecordContext {
            direction: Direction::Outgoing,
            team: None,
            sender_machine: Some(d.machine.clone()),
            sender_key: Some(d.own_key()),
            recipient_machine: Some("peer".into()),
            requested_recipient: "bob/-lead".into(),
            sender_project: None,
            recipient_project: None,
        };
        let message = |id: &str, from: &str, body: &str, parent: Option<&str>| Message {
            id: id.into(),
            reply_to: parent.map(str::to_string),
            ..Message::plain(from, "bob/-lead", body)
        };
        for mut m in
            [message("typed", &address, "问下他那边最近进展如何", None), message("tool", &address, "要哪个？", None)]
        {
            g.store.record(&mut m, false, false, &context).unwrap();
        }
        context.direction = Direction::Incoming;
        let mut replies = Vec::new();
        for (id, parent) in [("to-typed", "typed"), ("to-tool", "tool")] {
            let mut m = message(id, "bob/-lead", "你想问哪个项目？", Some(parent));
            g.store.record(&mut m, false, false, &context).unwrap();
            replies.push(m);
        }
        g.store.mark_typed(&["typed".into(), "to-tool".into()]).unwrap();
        assert!(!g.store.typed("to-tool").unwrap(), "only what was sent from here");
        let answered = |m: &Message| d.answered_own(&g, m, &address);
        assert_eq!(
            answered(&replies[0]),
            Some(render::Answered { body: "问下他那边最近进展如何".into(), typed: true })
        );
        assert_eq!(answered(&replies[1]), Some(render::Answered { body: "要哪个？".into(), typed: false }));
        assert_eq!(d.answered_own(&g, &replies[0], &d.addr("another-session")), None);
    }

    fn registered(paths: &[&str]) -> Config {
        let projects = paths.iter().map(|p| Project::at(p.to_string())).collect();
        Config { projects, ..Config::default() }
    }

    #[test]
    fn a_codex_session_its_server_puts_on_is_pushed_to_when_its_codex_runs() {
        let (mut child, _) = agent::running_codex();
        let d = Arc::new(super::super::test_daemon(Config::default()));
        let codex = |key: &str, id: Option<&str>| SessionReg {
            agent: "codex".into(),
            agent_session_id: id.map(str::to_string),
            pid: Some(child.id()),
            ..SessionReg::at(key, "/work/web")
        };
        // Its server comes back after a restart, saying pull (it can't push itself): `codex queue` can, by the thread.
        d.register(Some(7), codex("codex:t1", Some("t1")), GitInfo::default()).unwrap();
        // Without the thread's id, nothing can be queued into it.
        d.register(Some(8), codex("proc:42", None), GitInfo::default()).unwrap();
        let tiers = {
            let g = d.inner.lock().unwrap();
            (g.live["codex:t1"].reg.tier, g.live["proc:42"].reg.tier)
        };
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(tiers, (Tier::Push, Tier::Pull));
    }

    fn reg(key: &str, agent: &str, cwd: &str) -> SessionReg {
        SessionReg { agent: agent.into(), ..SessionReg::at(key, cwd) }
    }

    /// A session known only through hooks goes when its process ends or its hooks stop, saying which (the log says it
    /// as it does for one whose connection closes: none goes unsaid).
    #[test]
    fn a_session_known_through_hooks_is_gone_when_its_process_ends_or_its_hooks_stop() {
        let d = super::super::test_daemon(registered(&["/work/api"]));
        // A process that ended, on any platform: this test program, listing its tests.
        let mut ended = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        ended.wait().unwrap();
        let now = util::now_ms();
        // Put on while its process ran (one that has ended isn't, without a connection), then that process is `pid`.
        let hooked = |key: &str, conn: Option<u64>, pid: Option<u32>, last_hook: Option<i64>| {
            d.register_quiet(conn, reg(key, "codex", "/work/api"), GitInfo::default(), Said::Guess).unwrap();
            let mut g = d.inner.lock().unwrap();
            let l = g.live.get_mut(key).unwrap();
            (l.last_hook, l.reg.pid) = (last_hook, pid);
            gone(&g.live[key], now)
        };
        assert_eq!(
            hooked("codex:1", None, Some(ended.id()), Some(now)),
            Some(format!("its process ({}) ended", ended.id()))
        );
        assert_eq!(
            hooked("codex:2", None, Some(std::process::id()), Some(now - 7 * 3_600_000)),
            Some("no hook for 7h".into())
        );
        assert_eq!(hooked("codex:3", None, None, None), Some("no hook vouches for it".into()));
        assert_eq!(hooked("codex:4", None, Some(std::process::id()), Some(now - 60_000)), None);
        assert_eq!(hooked("codex:5", Some(1), Some(ended.id()), None), None, "its connection speaks for it");
        let mut g = d.inner.lock().unwrap();
        d.prune(&mut g);
        let mut left: Vec<&String> = g.live.keys().collect();
        left.sort();
        assert_eq!(left, ["codex:4", "codex:5"]);
    }

    /// After `/clear`, the conversation its hooks (or the registry scan) put on first is served by the MCP server of the
    /// one before, which follows its process into it: mail goes on through it, though its agent may make no call.
    #[test]
    fn the_conversation_after_clear_goes_on_through_the_mcp_server_of_the_one_before() {
        let d = super::super::test_daemon(registered(&["/work/api"]));
        let me = Some(std::process::id());
        let claude = |key: &str, tier: Tier| SessionReg { pid: me, tier, ..reg(key, agent::CLAUDE_CODE, "/work/api") };
        let join = |conn: Option<u64>, r: SessionReg| {
            d.register_quiet(conn, r, GitInfo::default(), Said::Guess).unwrap();
        };
        let served = |key: &str| {
            let g = d.inner.lock().unwrap();
            let l = &g.live[key];
            (l.conn, l.mcp_push, l.reg.tier)
        };
        // Its MCP server, knowing its inbox, registered it under its process.
        join(Some(7), claude("claude-code:a", Tier::Push));
        // `/clear`: its hooks put the new conversation on, with no connection of its own.
        join(None, claude("claude-code:b", Tier::Turn));
        assert!(!d.inner.lock().unwrap().live.contains_key("claude-code:a"));
        assert_eq!(served("claude-code:b"), (Some(7), true, Tier::Push));
        // A server that knew no inbox goes on not pushing; one of the conversation's own stays its own.
        join(Some(8), claude("claude-code:c", Tier::Pull));
        join(None, claude("claude-code:d", Tier::Pull));
        assert_eq!(served("claude-code:d").0, Some(8));
        assert!(!served("claude-code:d").1);
        join(Some(9), claude("claude-code:e", Tier::Push));
        assert_eq!(served("claude-code:e"), (Some(9), true, Tier::Push));
    }

    /// Claude Code's `/clear` (and `/resume`) puts its process in another conversation, its MCP server going on.
    #[test]
    fn a_new_conversation_from_the_same_mcp_server_or_claude_code_process_ends_the_one_before() {
        let d = super::super::test_daemon(registered(&["/work/api"]));
        let claude = |key: &str, pid: Option<u32>| SessionReg { pid, ..reg(key, agent::CLAUDE_CODE, "/work/api") };
        let join = |conn: Option<u64>, r: SessionReg| {
            d.register_quiet(conn, r, GitInfo::default(), Said::Guess).unwrap().0.name
        };
        let live = || {
            let mut k: Vec<String> = d.inner.lock().unwrap().live.keys().cloned().collect();
            k.sort();
            k
        };
        assert_eq!(join(Some(1), claude("claude-code:a", None)), "api-claude");
        assert_eq!(join(Some(2), claude("claude-code:other", None)), "api-claude-2");
        // Its MCP server registers the new conversation: the one before ended, and this one goes on by its name.
        assert_eq!(join(Some(1), claude("claude-code:b", None)), "api-claude");
        assert_eq!(live(), ["claude-code:b", "claude-code:other"]);
        // Known first by its hooks (or Claude Code's registry), by the Claude Code process it is in.
        let me = Some(std::process::id());
        assert_eq!(join(Some(3), claude("claude-code:c", me)), "api-claude-3");
        assert_eq!(join(None, claude("claude-code:d", me)), "api-claude-3");
        assert_eq!(live(), ["claude-code:b", "claude-code:d", "claude-code:other"]);
        // Known before its server says so: the server's call still ends the one before, and takes the new one.
        join(None, claude("claude-code:e", None));
        join(Some(1), claude("claude-code:e", None));
        assert_eq!(live(), ["claude-code:d", "claude-code:e", "claude-code:other"]);
        assert_eq!(d.inner.lock().unwrap().live["claude-code:e"].conn, Some(1));
        // One shared MCP server serves many sessions at once.
        join(Some(9), reg("codex:1", "codex", "/work/api"));
        join(Some(9), reg("codex:2", "codex", "/work/api"));
        assert_eq!(live(), ["claude-code:d", "claude-code:e", "claude-code:other", "codex:1", "codex:2"]);
        // A session its person named (`claude -n lab`): the conversation after `/clear`, which its server names no
        // way, goes on by that name too.
        assert_eq!(join(Some(4), SessionReg { name: Some("lab".into()), ..claude("claude-code:f", None) }), "lab");
        assert_eq!(join(Some(4), claude("claude-code:g", None)), "lab");
    }

    #[tokio::test]
    async fn after_clear_what_waits_for_the_conversation_goes_on_to_the_new_one() {
        let d = Arc::new(super::super::test_daemon(registered(&["/work/api", "/work/web"])));
        d.register(Some(9), reg("codex:1", "codex", "/work/web"), GitInfo::default()).unwrap();
        let to = d.register(Some(1), reg("claude-code:a", agent::CLAUDE_CODE, "/work/api"), GitInfo::default());
        let to = to.unwrap().address;
        let r = d.send("codex:1".into(), &to, "for whoever is there", None, true, false, None, Vec::new()).await;
        assert_eq!(r.unwrap().recipients[0].state, "queued");
        // `/clear`: the new conversation has the address, and what waited there.
        let r = d.register(Some(1), reg("claude-code:b", agent::CLAUDE_CODE, "/work/api"), GitInfo::default());
        let r = r.unwrap();
        assert_eq!((r.address, r.unread), (to, 1));
        assert!(!d.inner.lock().unwrap().live.contains_key("claude-code:a"));
    }

    #[test]
    fn no_session_is_named_after_its_person() {
        let d = super::super::test_daemon(Config { person: Some("lars".into()), ..registered(&["/work/api"]) });
        let join =
            |conn: u64, r: SessionReg| d.register_quiet(Some(conn), r, GitInfo::default(), Said::Guess).unwrap().0.name;
        // `listen --as lars`, and a Claude Code session someone named Lars.
        let listen = SessionReg { name: Some("lars".into()), ..reg("cli:lars", "cli", "/work/api") };
        assert_eq!(join(1, listen), "lars-2");
        let named = SessionReg { name: Some("Lars".into()), ..reg("claude-code:a", agent::CLAUDE_CODE, "/work/api") };
        assert_eq!(join(2, named), "lars-3");
        // Nor a session coming back to such a name an older engine gave it.
        let r = Remembered {
            name: "lars".into(),
            key: "claude-code:old".into(),
            agent: agent::CLAUDE_CODE.into(),
            cwd: "/work/api".into(),
            repo: None,
            branch: None,
            doing: None,
            tier: Tier::Push,
            last_seen: util::now_ms(),
            dirs: Vec::new(),
        };
        d.inner.lock().unwrap().store.upsert_session(&r).unwrap();
        assert_eq!(join(3, reg("claude-code:old", agent::CLAUDE_CODE, "/work/api")), "api-claude");
    }

    #[test]
    fn only_a_session_in_a_registered_project_registers() {
        let d = super::super::test_daemon(registered(&["/work/api"]));
        let err = d
            .register_quiet(None, reg("codex:1", "codex", "/work/private/notes"), GitInfo::default(), Said::Guess)
            .unwrap_err();
        assert!(err.to_string().starts_with(NOT_REGISTERED), "{err}");
        assert!(
            d.register_quiet(None, reg("codex:3", "codex", "/work/api-old"), GitInfo::default(), Said::Guess).is_err()
        );
        let (r, _) = d
            .register_quiet(Some(1), reg("codex:2", "codex", "/work/api/src"), GitInfo::default(), Said::Guess)
            .unwrap();
        assert_eq!(r.name, "src-codex");
        let g = d.inner.lock().unwrap();
        assert_eq!(g.live.keys().collect::<Vec<_>>(), ["codex:2"]);
        assert!(g.store.session_by_key("codex:1").unwrap().is_none());
        drop(g);
        // With no project registered, none does.
        let d = super::super::test_daemon_as_is(Config::default());
        assert!(d.register_quiet(None, reg("codex:1", "codex", "/work/api"), GitInfo::default(), Said::Guess).is_err());
    }

    /// 0.12.x clients take a refusal in words other than their own for a reason to try again, on a new connection,
    /// leaving the one refused open (see `config::OFF_HERE`): they are refused in theirs. From 1.0.1 on, clients say
    /// their version and are told what to do about it.
    #[tokio::test]
    async fn a_client_before_1_0_1_is_refused_a_session_in_the_words_it_knows() {
        let d = Arc::new(super::super::test_daemon(registered(&["/work/api"])));
        let register = |key: &str, cwd: &str, version: Option<&str>| Request::Register {
            session: reg(key, "codex", cwd),
            version: version.map(str::to_string),
        };
        let e = d.handle(1, register("codex:1", "/work/private", None)).await.unwrap_err();
        assert_eq!(e.to_string(), crate::config::OFF_HERE);
        let e = d.handle(1, register("codex:1", "/work/private", Some("1.0.1"))).await.unwrap_err();
        assert_eq!(e.to_string(), crate::config::not_registered());
        // In a registered project, either registers.
        d.handle(1, register("codex:2", "/work/api", None)).await.unwrap();
        d.handle(2, register("codex:3", "/work/api/web", Some("1.0.1"))).await.unwrap();
        assert!(d.inner.lock().unwrap().live.contains_key("codex:2"));
        assert!(d.inner.lock().unwrap().live.contains_key("codex:3"));
    }

    #[tokio::test]
    async fn a_session_its_hooks_put_outside_the_registered_projects_never_gets_a_key() {
        let d = Arc::new(super::super::test_daemon(registered(&["/work/api"])));
        let call = |id: &str, event: &str, dirs: &[&str]| HookCall {
            agent: "cursor".into(),
            event: event.into(),
            session_id: id.into(),
            cwd: Some("/work/api".into()),
            pid: None,
            mail: true,
            transcript: None,
            doing: None,
            name: None,
            dirs: dirs.iter().map(|d| d.to_string()).collect(),
            from_host: true,
            bubbles: Vec::new(),
            typed: false,
        };
        // Working in /work/api, with /work/private open too.
        let e = d.hook(call("c1", "prompt", &["/work/private"])).await.unwrap_err();
        assert!(e.to_string().starts_with(NOT_REGISTERED), "{e}");
        assert!(!d.inner.lock().unwrap().live.contains_key("cursor:c1"));
        // Its MCP server (shared, in a registered folder) can't register it either.
        let e = d
            .register_quiet(Some(1), reg("cursor:c1", "cursor", "/work/api"), GitInfo::default(), Said::Guess)
            .unwrap_err();
        assert!(e.to_string().starts_with(NOT_REGISTERED), "{e}");
        // Another session, mid-turn: while c1 is mid-turn too, a call naming no session can't be handed its key.
        assert!(d.hook(call("c2", "prompt", &[])).await.unwrap().address.is_some());
        assert_eq!(d.attach("cursor", "/work/api").unwrap_err().to_string(), BUSY_OFF);
        assert!(d.hook(call("c1", "stop", &["/work/private"])).await.is_err());
        assert_eq!(d.attach("cursor", "/work/api").unwrap().as_deref(), Some("cursor:c2"));
        // Once its folders are all in registered projects, it is a session like any other.
        assert!(d.hook(call("c1", "prompt", &[])).await.unwrap().address.is_some());
        assert!(d.inner.lock().unwrap().live.contains_key("cursor:c1"));
    }

    #[tokio::test]
    async fn a_codex_session_reason_network_didnt_know_sends_from_its_shell_as_itself() {
        let d = Arc::new(super::super::test_daemon(registered(&["/work/api"])));
        let to = d.register(Some(1), reg("codex:other", "codex", "/work/api"), GitInfo::default()).unwrap().address;
        // Open since before setup: no MCP server, no hooks. Its shell says which thread it is, and where it works.
        let Request::Hook(call) = crate::codex_registration("t9".into(), "/work/api/src".into(), None) else {
            unreachable!("a hook call")
        };
        let me = d.hook(call).await.unwrap().address.unwrap();
        let sent = d.send("codex:t9".into(), &to, "hi", None, true, false, None, Vec::new()).await.unwrap();
        {
            let g = d.inner.lock().unwrap();
            assert_eq!(g.store.message(&sent.ids[0]).unwrap().unwrap().from, me);
            assert_ne!(me, format!("{}/terminal", d.person));
            let l = &g.live["codex:t9"];
            assert_eq!((l.reg.agent_session_id.as_deref(), l.reg.cwd.as_str()), (Some("t9"), "/work/api/src"));
            // Between turns as far as anyone knows, so no call naming no session is taken for it.
            assert_eq!(l.status.as_ref().map(|(s, _)| s.as_str()), Some("idle"));
            // Registered by its shell, not by hooks of its own: nothing hands it what waits for a pause.
            assert!(!l.hooked);
        }
        let fyi = d.send("codex:other".into(), &me, "fyi", None, false, false, None, Vec::new()).await.unwrap();
        let note = &fyi.recipients[0].note;
        assert!(note.ends_with("it only sees it when it checks its inbox (it has no Starling hooks)"), "{note}");
        let method = d.inner.lock().unwrap().store.record_by_id(&fyi.ids[0]).unwrap().unwrap().delivery_method;
        assert_eq!(method.as_deref(), Some("pull"));
        // Outside the registered projects, it isn't let on.
        let Request::Hook(call) = crate::codex_registration("t10".into(), "/work/private".into(), None) else {
            unreachable!("a hook call")
        };
        assert!(d.hook(call).await.is_err());
    }

    fn cursor_hook(id: &str, event: &str, cwd: &str, pid: Option<u32>) -> HookCall {
        HookCall {
            agent: "cursor".into(),
            event: event.into(),
            session_id: id.into(),
            cwd: Some(cwd.into()),
            pid,
            mail: true,
            transcript: None,
            doing: None,
            name: None,
            dirs: Vec::new(),
            from_host: true,
            bubbles: Vec::new(),
            typed: false,
        }
    }

    #[tokio::test]
    async fn a_cursor_chat_that_a_stop_hook_hands_mail_to_calls_its_tools_as_itself() {
        let d = Arc::new(super::super::test_daemon(registered(&["/work/api"])));
        let chat = d.hook(cursor_hook("c1", "start", "/work/api", None)).await.unwrap().address.unwrap();
        let mcp = || d.attach("cursor", "/work/api").unwrap();
        // A message while it answers without tools: it waits for the turn to end.
        d.hook(cursor_hook("c1", "prompt", "/work/api", None)).await.unwrap();
        let other = d.register(Some(1), reg("codex:x", "codex", "/work/api"), GitInfo::default()).unwrap().address;
        d.send("codex:x".into(), &chat, "reply to me", None, true, false, None, Vec::new()).await.unwrap();
        // The stop hook hands it over as a follow-up: Cursor carries on, and the MCP call it makes there (no session
        // id in it) is the chat's, not a new session of its own.
        let stop = d.hook(cursor_hook("c1", "stop", "/work/api", None)).await.unwrap();
        assert_eq!(stop.ids.len(), 1);
        assert_eq!(mcp().as_deref(), Some("cursor:c1"));
        let sent = d.send(mcp().unwrap(), &other, "done", None, true, false, None, Vec::new()).await.unwrap();
        {
            let g = d.inner.lock().unwrap();
            let reply = g.store.record_by_id(&sent.ids[0]).unwrap().unwrap();
            assert_eq!(reply.message.from, chat);
        }
        // That turn ends with nothing more to hand over: idle, as before.
        assert!(d.hook(cursor_hook("c1", "stop", "/work/api", None)).await.unwrap().ids.is_empty());
        assert_eq!(mcp(), None);
        // An agent whose turn doesn't go on with what its stop hook hands it stays idle.
        let devin = HookCall { agent: "devin".into(), ..cursor_hook("d1", "stop", "/work/api", None) };
        let to = d.hook(devin.clone()).await.unwrap().address.unwrap();
        d.send("codex:x".into(), &to, "for later", None, true, false, None, Vec::new()).await.unwrap();
        assert_eq!(d.hook(devin).await.unwrap().ids.len(), 1);
        let g = d.inner.lock().unwrap();
        assert_eq!(g.live["devin:d1"].status.as_ref().map(|(s, _)| s.as_str()), Some("idle"));
    }

    /// A daemon on the store at `db`, for the machine `key`, as one started after another stopped there.
    fn started(db: &std::path::Path, key: &iroh::SecretKey, cfg: Config) -> Arc<Daemon> {
        let store = crate::store::Store::open(db, db.with_extension("inbox")).unwrap();
        let d = Arc::new(Daemon::with(cfg, store, key.clone()).unwrap());
        d.restore_sessions();
        d
    }

    #[tokio::test]
    async fn a_restart_keeps_the_sessions_hooks_vouch_for_with_their_names_reach_and_turn() {
        let dir = std::env::temp_dir().join(format!("reason-network-restart-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let (db, key) = (dir.join("network.db"), iroh::SecretKey::generate());
        let cfg = registered(&["/work/api", "/work/web"]);
        let me = Some(std::process::id());
        // An agent that quits once its chat is on.
        let mut quitting = util::running_child();
        let quit = quitting.id();
        let first = started(&db, &key, cfg.clone());
        // An idle Cursor chat; a Codex thread mid-turn, its MCP server connected too; a chat whose agent has quit; one
        // that ended.
        let chat = first.hook(cursor_hook("c1", "start", "/work/api", me)).await.unwrap().address.unwrap();
        let codex = HookCall { agent: "codex".into(), ..cursor_hook("t1", "prompt", "/work/web", me) };
        let thread = first.hook(codex).await.unwrap().address.unwrap();
        first.register(Some(7), reg("codex:t1", "codex", "/work/web"), GitInfo::default()).unwrap();
        let tier = first.inner.lock().unwrap().live["codex:t1"].reg.tier;
        first.hook(cursor_hook("quit", "start", "/work/web", Some(quit))).await.unwrap();
        quitting.kill().unwrap();
        quitting.wait().unwrap();
        // And an old Codex session put on from its shell: alive, but no hooks of its agent's.
        let Request::Hook(shell) = crate::codex_registration("t9".into(), "/work/web/src".into(), me) else {
            unreachable!("a hook call")
        };
        first.hook(shell).await.unwrap();
        first.hook(cursor_hook("ended", "start", "/work/web", me)).await.unwrap();
        first.hook(cursor_hook("ended", "end", "/work/web", me)).await.unwrap();
        drop(first);

        let d = started(&db, &key, cfg);
        {
            let g = d.inner.lock().unwrap();
            let mut keys: Vec<&str> = g.live.keys().map(String::as_str).collect();
            keys.sort();
            assert_eq!(keys, ["codex:t1", "codex:t9", "cursor:c1"]);
            let (c, t) = (&g.live["cursor:c1"], &g.live["codex:t1"]);
            assert_eq!((d.addr(&c.name), d.addr(&t.name)), (chat.clone(), thread.clone()));
            let status = |l: &Live| l.status.as_ref().map(|(s, _)| s.clone());
            assert_eq!((status(c).as_deref(), status(t).as_deref()), (Some("idle"), Some("busy")));
            // Reached as before: Codex still by `codex queue` where it was, never only when it checks its inbox.
            assert_eq!(t.reg.tier, tier);
            assert!(c.last_hook.is_some() && c.conn.is_none());
            // Handed what waits at a pause by its hooks as before; the one from the shell only when it asks.
            assert!(c.hooked && t.hooked && !g.live["codex:t9"].hooked);
        }
        // Its MCP server comes back: the same session, reached as before, and the turn it is in is its own.
        d.register(Some(8), reg("codex:t1", "codex", "/work/web"), GitInfo::default()).unwrap();
        assert_eq!(d.inner.lock().unwrap().live["codex:t1"].reg.tier, tier);
        assert_eq!(d.attach("codex", "/work/web").unwrap().as_deref(), Some("codex:t1"));
        // The chat takes its project's mail, for its next tool call or its turn's end, not the inbox.
        let to_api = format!("{}/api", d.person);
        let sent =
            d.send("codex:t1".into(), &to_api, "still there?", None, true, false, None, Vec::new()).await.unwrap();
        assert_eq!(sent.recipients[0].address, chat);
        let method = d.inner.lock().unwrap().store.record_by_id(&sent.ids[0]).unwrap().unwrap().delivery_method;
        assert_eq!(method.as_deref(), Some("hooks"));
        // The chat's MCP server, registering on its own for a call no hook vouched for: never under the chat's name.
        let ghost = d.register(Some(9), reg("proc:4242", "cursor", "/work/api"), GitInfo::default()).unwrap();
        assert_ne!(ghost.address, chat);
        drop(d);
        // A project no longer registered keeps its sessions off.
        let d = started(&db, &key, registered(&["/work/api"]));
        assert_eq!(d.inner.lock().unwrap().live.keys().collect::<Vec<_>>(), ["cursor:c1"]);
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_restart_keeps_a_listen_mailbox_its_projects_mail_goes_to_as_while_it_ran() {
        let dir = std::env::temp_dir().join(format!("reason-network-restart-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let (db, key) = (dir.join("network.db"), iroh::SecretKey::generate());
        let cfg = registered(&["/work/api", "/work/web"]);
        // `listen --as m` in the project: a mailbox with no process of its own; and the person's plain terminal.
        let listen = |id: &str| HookCall {
            agent: "cli".into(),
            event: "stop".into(),
            session_id: id.into(),
            cwd: Some("/work/api".into()),
            pid: None,
            mail: false,
            transcript: None,
            doing: None,
            name: Some(id.into()),
            dirs: Vec::new(),
            from_host: false,
            bubbles: Vec::new(),
            typed: false,
        };
        let first = started(&db, &key, cfg.clone());
        let mailbox = first.hook(listen("m")).await.unwrap().address.unwrap();
        first.hook(listen("terminal")).await.unwrap();
        drop(first);

        // Restarted (an update, say): still there, as it was, and its project's mail goes to it, not the inbox.
        let d = started(&db, &key, cfg.clone());
        {
            let g = d.inner.lock().unwrap();
            assert_eq!(g.live.keys().collect::<Vec<_>>(), ["cli:m"]);
            let l = &g.live["cli:m"];
            assert_eq!((d.addr(&l.name), l.reg.pid, l.last_hook.is_some()), (mailbox.clone(), None, true));
        }
        d.register(Some(1), reg("codex:x", "codex", "/work/web"), GitInfo::default()).unwrap();
        let to_api = format!("{}/api", d.person);
        let sent =
            d.send("codex:x".into(), &to_api, "still there?", None, true, false, None, Vec::new()).await.unwrap();
        assert_eq!(sent.recipients[0].address, mailbox);
        let r = d.inner.lock().unwrap().store.record_by_id(&sent.ids[0]).unwrap().unwrap();
        assert_eq!((r.status.as_str(), r.selection.as_deref()), ("received", Some("only_session")));
        // Past its hooks' time (6 hours with no `listen`): gone, as it would have been had the daemon run on.
        let name = d.inner.lock().unwrap().live["cli:m"].name.clone();
        d.inner.lock().unwrap().store.hooked(&name, None, util::now_ms() - HOOK_TTL_MS - 1, false, false).unwrap();
        drop(d);
        let d = started(&db, &key, cfg);
        assert!(!d.inner.lock().unwrap().live.contains_key("cli:m"));
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_restart_never_takes_a_call_from_a_session_kept_off_for_one_that_is_on() {
        let dir = std::env::temp_dir().join(format!("reason-network-restart-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let (db, key) = (dir.join("network.db"), iroh::SecretKey::generate());
        let me = Some(std::process::id());
        let first = started(&db, &key, registered(&["/work/api"]));
        // A works outside the projects, B in one; both mid-turn. A call naming no session may be A's: never B's.
        assert!(first.hook(cursor_hook("a", "prompt", "/work/private", me)).await.is_err());
        first.hook(cursor_hook("b", "prompt", "/work/api", me)).await.unwrap();
        assert_eq!(first.attach("cursor", "/work/api").unwrap_err().to_string(), BUSY_OFF);
        drop(first);
        let d = started(&db, &key, registered(&["/work/api"]));
        assert_eq!(d.inner.lock().unwrap().live["cursor:b"].status.as_ref().unwrap().0, "busy");
        assert_eq!(d.attach("cursor", "/work/api").unwrap_err().to_string(), BUSY_OFF);
        // Its turn over, B's calls are B's again.
        assert!(d.hook(cursor_hook("a", "stop", "/work/private", me)).await.is_err());
        drop(d);
        let d = started(&db, &key, registered(&["/work/api"]));
        assert_eq!(d.attach("cursor", "/work/api").unwrap().as_deref(), Some("cursor:b"));
        // Saved before turns were, a session kept off counts as mid-turn: whose a call is isn't known.
        d.inner.lock().unwrap().store.set("sessions-off", r#"{"cursor:a":["/work/private"]}"#).unwrap();
        drop(d);
        let d = started(&db, &key, registered(&["/work/api"]));
        assert_eq!(d.attach("cursor", "/work/api").unwrap_err().to_string(), BUSY_OFF);
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_session_that_ends_while_its_project_is_off_doesnt_come_back_when_the_project_does() {
        let dir = std::env::temp_dir().join(format!("reason-network-restart-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let (db, key) = (dir.join("network.db"), iroh::SecretKey::generate());
        let me = Some(std::process::id());
        let first = started(&db, &key, registered(&["/work/api"]));
        first.hook(cursor_hook("c", "prompt", "/work/api", me)).await.unwrap();
        drop(first);
        // Its project taken off while no daemon ran: not put back, and it ends meanwhile.
        let d = started(&db, &key, registered(&[]));
        assert!(d.inner.lock().unwrap().live.is_empty());
        assert!(d.hook(cursor_hook("c", "end", "/work/api", me)).await.is_err());
        drop(d);
        // Registered again, its agent still running: it ended, so it stays gone.
        let d = started(&db, &key, registered(&["/work/api"]));
        assert!(d.inner.lock().unwrap().live.is_empty());
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_session_that_ended_doesnt_come_back_with_a_restart_though_its_mcp_server_is_still_connected() {
        let dir = std::env::temp_dir().join(format!("reason-network-restart-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let (db, key) = (dir.join("network.db"), iroh::SecretKey::generate());
        let me = Some(std::process::id());
        let first = started(&db, &key, registered(&["/work/api"]));
        first.hook(cursor_hook("c", "prompt", "/work/api", me)).await.unwrap();
        first.register(Some(3), reg("cursor:c", "cursor", "/work/api"), GitInfo::default()).unwrap();
        first.hook(cursor_hook("c", "end", "/work/api", me)).await.unwrap();
        // Still there by its connection, but nothing takes it for mid-turn.
        assert!(first.inner.lock().unwrap().live.contains_key("cursor:c"));
        assert_eq!(first.attach("cursor", "/work/api").unwrap(), None);
        drop(first);
        // Its agent still runs, its MCP server was connected: still, it ended.
        let d = started(&db, &key, registered(&["/work/api"]));
        assert!(d.inner.lock().unwrap().live.is_empty());
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_shared_mcp_server_outside_the_projects_still_serves_a_session_its_hooks_brought_in() {
        let d = Arc::new(super::super::test_daemon(registered(&["/work/api"])));
        let call = HookCall {
            agent: "codex".into(),
            event: "prompt".into(),
            session_id: "t1".into(),
            cwd: Some("/work/api".into()),
            pid: None,
            mail: true,
            transcript: None,
            doing: None,
            name: None,
            dirs: Vec::new(),
            from_host: true,
            bubbles: Vec::new(),
            typed: false,
        };
        assert!(d.hook(call).await.unwrap().address.is_some());
        // Codex's app-server runs its MCP server from some other folder: its hooks say where the session works.
        let (r, _) = d.register_quiet(Some(1), reg("codex:t1", "codex", "/"), GitInfo::default(), Said::Guess).unwrap();
        assert_eq!(r.name, "api-codex");
        assert_eq!(d.inner.lock().unwrap().live["codex:t1"].reg.cwd, "/work/api");
        // A session its hooks don't know goes by that folder.
        assert!(d.register_quiet(Some(1), reg("codex:t2", "codex", "/"), GitInfo::default(), Said::Guess).is_err());
    }

    #[test]
    fn unanswered_holds_agy_sidecar_handed_messages_across_stop_until_next_turn() {
        let d = Arc::new(super::super::test_daemon(registered(&["/work/api"])));
        let bob = super::super::test_team(&d);
        let agy_id = "11111111-1111-4111-8111-111111111111";
        let key = format!("{}:{agy_id}", agent::AGY);
        let reg = SessionReg {
            agent: agent::AGY.into(),
            agent_session_id: Some(agy_id.into()),
            pid: Some(std::process::id()),
            tier: Tier::Turn,
            ..SessionReg::at(&key, "/work/api")
        };
        let to = d.register(None, reg, GitInfo::default()).unwrap().address;
        d.inner.lock().unwrap().live.get_mut(&key).unwrap().last_hook = Some(util::now_ms());
        let msg = Message { wake: true, ..Message::plain("bob/web", &to, "check this") };
        d.receive(bob.public(), msg.clone()).unwrap();

        let mut g = d.inner.lock().unwrap();
        d.owe(&mut g, &key, std::slice::from_ref(&msg.id));
        d.delivered(&mut g, &key, std::slice::from_ref(&msg.id), Some("agy_sidecar")).unwrap();
        // Current turn's Stop hook: handed via agy_sidecar is held, not returned.
        assert!(d.unanswered(&mut g, &key).is_empty());
        assert_eq!(g.owed.get(&key), Some(&vec![(msg.id.clone(), to.clone())]));
        // Once the model has seen it, the next Stop reminds once.
        g.store
            .status(&msg.id, "seen_by_model", util::now_ms(), &Why::new("seen_in_transcript", "seen in transcript"))
            .unwrap();
        let reminded = d.unanswered(&mut g, &key);
        assert_eq!(reminded.len(), 1);
        assert_eq!(reminded[0].id, msg.id);
        assert!(!g.owed.contains_key(&key));
    }

    #[test]
    fn register_quiet_with_initializes_last_hook_atomically_against_prune() {
        let d = super::super::test_daemon(registered(&["/work/api"]));
        let now = util::now_ms();
        // Plain `register_quiet(None, ...)` leaves `last_hook: None`, so an immediate `prune()` evicts it.
        d.register_quiet(None, reg("codex:unvouched", "codex", "/work/api"), GitInfo::default(), Said::Guess).unwrap();
        d.prune(&mut d.lock_inner());
        assert!(!d.lock_inner().live.contains_key("codex:unvouched"));

        // `register_quiet_with` sets `last_hook` inside the same `inner` lock, so `prune()` cannot evict it.
        d.register_quiet_with(
            None,
            reg("codex:vouched", "codex", "/work/api"),
            GitInfo::default(),
            Said::Guess,
            |g, k| {
                g.live.get_mut(k).unwrap().last_hook = Some(now);
            },
        )
        .unwrap();
        d.prune(&mut d.lock_inner());
        let g = d.lock_inner();
        let l = g.live.get("codex:vouched").expect("vouched session survives immediate prune");
        assert_eq!(l.last_hook, Some(now));
    }
}
