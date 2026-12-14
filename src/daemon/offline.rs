//! Mail for a session here that is offline: known here, its person's, not on now. Nothing waits for one that may never
//! come back. A Codex thread is resumed to take it: put back on (`wake_offline`), and what waits for it queued into it
//! with `codex queue --resume`, which runs it whether or not anything has it open, as its person would go on in it.
//! One Codex won't queue into (archived), or whose folder is gone, can't be: a session is started in its place, in its
//! project and agent, told what was said before in the exchange (`stand_in`). When neither can be done, what waits for
//! it is in its person's inbox at once, and they hear so. Its card says which it was.
//!
//! A Codex thread is resumed so whoever started it: its person, or this machine for a message (`resume_route`), and
//! whoever asks for it: mail for it, or its person from their inbox (`start_by_person`).
//!
//! Whether the project lets a teammate's message wake its sessions isn't asked, nor how often this is done: the loop
//! guard (`check_loop`) bounds two agents answering each other. An FYI still waits for its session to be back, as a
//! session that is on gets it at its next pause. Mail for any other agent's session waits for it too, but for one
//! started here for a message, which is run here again for it (`resume_route`).

use super::{Daemon, Inner, log, mail::offline_note, route::Route, sessions::Said, spawn::Started};
use crate::{
    git::GitInfo,
    hosts::agent,
    hosts::seen,
    proto::{Message, SessionReg, Tier},
    store::{MessageRoute, Remembered, Why},
    util,
};
use anyhow::{Result, anyhow};
use std::sync::Arc;

/// What Codex says, refusing to queue into a thread, when its person archived it.
const ARCHIVED: &str = "is archived";

/// Whether the session `key` uses a custom queue resume command (currently Codex threads: `codex:<uuid>`):
/// offline, it is resumed for its mail by what is queued into it (`wake_offline`), whoever started it.
pub(super) fn queued_into(key: &str) -> bool {
    let Some((agent, id)) = key.split_once(':') else { return false };
    crate::hosts::registry::get(agent)
        .and_then(|h| h.runner())
        .is_some_and(|r| r.offline_resume_mode() == crate::hosts::registry::OfflineResume::CustomQueue)
        && crate::hosts::codex::uuid(id)
}

impl Daemon {
    /// Whether an offline session `key` (user-started or daemon-started alike) is resumed through `to_offline`
    /// (`codex queue --resume` or Antigravity desktop sidecar push) rather than spawning a CLI subprocess in `run_later`.
    pub(super) fn resumes_via_offline(&self, g: &Inner, key: &str) -> bool {
        queued_into(key)
            || (!self.headless
                && key
                    .strip_prefix(&format!("{}:", agent::AGY))
                    .is_some_and(|id| self.agy_desktop_pushable(g, id, false).is_some()))
    }

    /// Where `msg`, kept already in the mailbox of the session `r` here, which is offline, goes: sent it by name, as an
    /// answer to what it sent, or more in the exchange it was started for. A Codex thread (`queued_into`) is resumed for
    /// it (`wake_offline`); an FYI, or mail for any other agent's session, waits for it to be back. Returns the state
    /// and a note for its sender.
    pub(super) fn to_offline(
        self: &Arc<Self>,
        g: &mut Inner,
        msg: &Message,
        r: Option<&Remembered>,
    ) -> Result<(String, String)> {
        let ids = std::slice::from_ref(&msg.id);
        let agy_id = r.and_then(|r| r.key.strip_prefix(&format!("{}:", agent::AGY)));
        let agy_push =
            !self.headless && msg.wake && agy_id.is_some_and(|id| self.agy_desktop_pushable(g, id, false).is_some());
        let agy_cli = !self.headless && msg.wake && !agy_push && agy_id.is_some_and(crate::hosts::agy::owned_by_cli);
        let Some(r) = r.filter(|r| !self.headless && msg.wake && (queued_into(&r.key) || agy_push || agy_cli)) else {
            g.store.set_expect(ids, "next_activity")?;
            return Ok(("queued".into(), offline_note(r, util::now_ms())));
        };
        let why = Why::new("session_resumed", format!("{} is offline: it is resumed to take it", r.name))
            .with("session", &r.name);
        let route = MessageRoute {
            delivered_session: Some(msg.to.clone()),
            selection: g.store.selection(&msg.id)?,
            reason: Some(why),
            ..Default::default()
        };
        g.store.route_message(&msg.id, &route)?;
        g.store.set_expect(ids, "woken")?;
        if agy_push {
            self.wake_offline_agy(g, r.clone());
        } else if agy_cli {
            self.wake_offline_agy_cli(g, r.clone());
        } else {
            self.wake_offline(g, r.clone());
        }
        Ok(("queued".into(), format!("queued: {} is offline; it is resumed to take it", r.name)))
    }

    /// Resumes an offline `agy-cli` conversation (`r`, whose local state lives in `antigravity-cli`) via
    /// `agy -p "" --input-format stream-json --output-format stream-json --conversation <id>`, matching the same
    /// archived/folder-gone `stand_in` rules used for Codex and Desktop AGY sessions.
    pub(super) fn wake_offline_agy_cli(self: &Arc<Self>, g: &mut Inner, r: Remembered) {
        self.wake_offline_agy_cli_in(g, r, crate::hosts::agy::data_dirs());
    }

    pub(super) fn wake_offline_agy_cli_in(
        self: &Arc<Self>,
        g: &mut Inner,
        r: Remembered,
        agy_dirs: Vec<std::path::PathBuf>,
    ) {
        if self.ensure_active().is_err() {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        if g.live.contains_key(&r.key) {
            self.hand_waiting(g, &r.key);
            return;
        }
        if g.starting.contains_key(&r.key) || !g.waking_offline.insert(r.key.clone()) {
            return;
        }
        let guard = WakeGuard { daemon: self.clone(), key: r.key.clone() };
        let this = self.clone();
        rt.spawn(async move {
            let _guard = guard;
            if this.ensure_active().is_err() {
                return;
            }
            {
                let mut g = this.lock_inner();
                if g.live.contains_key(&r.key) {
                    this.hand_waiting(&mut g, &r.key);
                    g.waking_offline.remove(&r.key);
                    return;
                }
                if g.starting.contains_key(&r.key) {
                    g.waking_offline.remove(&r.key);
                    return;
                }
            }
            let id = r.key.strip_prefix(&format!("{}:", agent::AGY)).unwrap_or_default().to_string();
            let cwd = crate::config::expand_home(&r.cwd);
            if !std::path::Path::new(&cwd).is_dir() && this.is_no_project_path(&cwd) {
                let _ = this.ensure_no_project_dir();
            }
            if !std::path::Path::new(&cwd).is_dir() {
                let mut g = this.lock_inner();
                if this.ensure_active().is_ok() {
                    let why = Why::new("session_folder_gone", format!("{}'s folder ({}) is gone", r.name, r.cwd));
                    this.stand_in(&mut g, &r, why);
                }
                g.waking_offline.remove(&r.key);
                return;
            }
            let id_check = id.clone();
            let inactive = tokio::task::spawn_blocking(move || {
                crate::hosts::agy::archived_in(&agy_dirs, &id_check)
                    || crate::hosts::agy::killed_in(&agy_dirs, &id_check)
            })
            .await
            .unwrap_or(false);
            if inactive {
                let mut g = this.lock_inner();
                if this.ensure_active().is_ok() {
                    let why = Why::new("agy_archived", format!("{} is archived in AGY", r.name));
                    this.stand_in(&mut g, &r, why);
                }
                g.waking_offline.remove(&r.key);
                return;
            }
            let mut g = this.lock_inner();
            if this.ensure_active().is_err() {
                return;
            }
            if g.live.contains_key(&r.key) {
                this.hand_waiting(&mut g, &r.key);
                g.waking_offline.remove(&r.key);
                return;
            }
            if g.starting.contains_key(&r.key) {
                g.waking_offline.remove(&r.key);
                return;
            }
            let Some(project) = this.project_for_cwd(&r.cwd, &r.dirs).and_then(|p| this.resolve_project(&p.name()))
            else {
                let why = Why::new("session_resume_failed", format!("{} is in no project here now", r.name));
                this.offline_to_inbox(&g, &r, why);
                g.waking_offline.remove(&r.key);
                return;
            };
            let Ok((_, bin)) = this.agent_for(&project.name(), Some(super::spawn::Agent::Agy)) else {
                let why = Why::new(
                    "session_resume_unsupported",
                    format!("{} is offline, and AGY CLI isn't installed and set up here to resume it", r.name),
                );
                this.offline_to_inbox(&g, &r, why);
                g.waking_offline.remove(&r.key);
                return;
            };
            let address = this.addr(&r.name);
            let waiting: Vec<Message> =
                g.pending(&address).unwrap_or_default().into_iter().filter(|m| m.wake).collect();
            if !waiting.is_empty() {
                log(&format!("session {} is offline: resuming AGY CLI session for its mail", address));
                this.resume_offline_agy_cli(&mut g, &project, &r, bin, waiting);
            }
            g.waking_offline.remove(&r.key);
        });
    }

    fn wake_offline_agy(self: &Arc<Self>, g: &mut Inner, r: Remembered) {
        if self.ensure_active().is_err() {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        if g.live.contains_key(&r.key) {
            self.hand_waiting(g, &r.key);
            return;
        }
        if !g.waking_offline.insert(r.key.clone()) {
            return;
        }
        let guard = WakeGuard { daemon: self.clone(), key: r.key.clone() };
        let this = self.clone();
        rt.spawn(async move {
            let _guard = guard;
            if this.ensure_active().is_err() {
                return;
            }
            {
                let mut g = this.lock_inner();
                if g.live.contains_key(&r.key) {
                    this.hand_waiting(&mut g, &r.key);
                    g.waking_offline.remove(&r.key);
                    return;
                }
            }
            let id = r.key.strip_prefix(&format!("{}:", agent::AGY)).unwrap_or_default().to_string();
            let cwd = crate::config::expand_home(&r.cwd);
            if !std::path::Path::new(&cwd).is_dir() && this.is_no_project_path(&cwd) {
                let _ = this.ensure_no_project_dir();
            }
            if !std::path::Path::new(&cwd).is_dir() {
                let mut g = this.lock_inner();
                if this.ensure_active().is_ok() {
                    let why = Why::new("session_folder_gone", format!("{}'s folder ({}) is gone", r.name, r.cwd));
                    this.stand_in(&mut g, &r, why);
                }
                g.waking_offline.remove(&r.key);
                return;
            }
            let reg = SessionReg {
                key: r.key.clone(),
                agent: r.agent.clone(),
                cwd,
                agent_session_id: Some(id),
                pid: None,
                tier: Tier::Push,
                name: Some(r.name.clone()),
            };
            let git = GitInfo { root: None, repo: r.repo.clone(), branch: r.branch.clone() };
            if let Err(e) = this.register_quiet_with(None, reg, git, Said::Hooks(r.dirs.clone()), |g, key| {
                if let Some(l) = g.live.get_mut(key) {
                    l.last_hook = l.last_hook.or(Some(util::now_ms()));
                    l.reg.tier = Tier::Push;
                }
            }) {
                let mut g = this.lock_inner();
                if this.ensure_active().is_ok() {
                    let text = format!("{} is offline and couldn't be put back on: {e:#}", r.name);
                    this.offline_to_inbox(&g, &r, Why::new("session_resume_failed", text));
                }
                g.waking_offline.remove(&r.key);
                return;
            }
            let mut g = this.lock_inner();
            if this.ensure_active().is_ok() && g.live.contains_key(&r.key) {
                log(&format!("session {} is offline: pushing via AGY sidecar", this.addr(&r.name)));
                this.hand_waiting(&mut g, &r.key);
            }
            g.waking_offline.remove(&r.key);
        });
    }

    /// Puts the Codex thread `r` back on here, though nothing has it open, and hands it what waits for it (which resumes
    /// it: `Live::resuming`), in the background. Its folder gone, or a one-off run (`codex exec`), a session is started
    /// in its place; no Codex here that can resume it, or its project gone, what waits for it is in the inbox.
    pub(super) fn wake_offline(self: &Arc<Self>, g: &mut Inner, r: Remembered) {
        if self.ensure_active().is_err() {
            return;
        }
        // Not on a runtime (a test calling in from outside one): it waits for its session, as it did.
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        // Back meanwhile (by itself, or for the mail before this): what waits for it goes the way it is.
        if g.live.contains_key(&r.key) {
            self.hand_waiting(g, &r.key);
            return;
        }
        if !g.waking_offline.insert(r.key.clone()) {
            return;
        }
        let guard = WakeGuard { daemon: self.clone(), key: r.key.clone() };
        let this = self.clone();
        rt.spawn(async move {
            let _guard = guard;
            if this.ensure_active().is_err() {
                return;
            }
            {
                let mut g = this.lock_inner();
                if g.live.contains_key(&r.key) {
                    this.hand_waiting(&mut g, &r.key);
                    g.waking_offline.remove(&r.key);
                    return;
                }
            }
            let id = r.key.strip_prefix("codex:").unwrap_or_default().to_string();
            let cwd = crate::config::expand_home(&r.cwd);
            if !std::path::Path::new(&cwd).is_dir() && this.is_no_project_path(&cwd) {
                let _ = this.ensure_no_project_dir();
            }
            if !std::path::Path::new(&cwd).is_dir() {
                let mut g = this.lock_inner();
                if this.ensure_active().is_ok() {
                    let why = Why::new("session_folder_gone", format!("{}'s folder ({}) is gone", r.name, r.cwd));
                    this.stand_in(&mut g, &r, why);
                }
                g.waking_offline.remove(&r.key);
                return;
            }
            if seen::codex_exec(&id) {
                let mut g = this.lock_inner();
                if this.ensure_active().is_ok() {
                    let why = Why::new("session_not_resumable", format!("{} was a one-off Codex run", r.name));
                    this.stand_in(&mut g, &r, why);
                }
                g.waking_offline.remove(&r.key);
                return;
            }
            let id_check = id.clone();
            let account_changed = tokio::task::spawn_blocking(move || {
                seen::transcript_now("codex", &id_check)
                    .is_some_and(|p| crate::hosts::codex::account_mismatch_in(&crate::hosts::codex::home(), &p))
            })
            .await
            .unwrap_or(false);
            if account_changed {
                let mut g = this.lock_inner();
                if this.ensure_active().is_ok() {
                    let why = Why::new(
                        "codex_account_changed",
                        format!("{} was created under another Codex account", r.name),
                    );
                    this.stand_in(&mut g, &r, why);
                }
                g.waking_offline.remove(&r.key);
                return;
            }
            let given = this.cfg().new_session.codex.clone();
            let Ok(Some(bin)) = tokio::task::spawn_blocking(move || resuming_codex(given)).await else {
                let mut g = this.lock_inner();
                if this.ensure_active().is_ok() {
                    let why = Why::new(
                        "session_resume_unsupported",
                        format!(
                            "{} is offline, and the Codex here can't resume a session nothing has open (codex queue \
                             --resume, Codex 0.166 or later)",
                            r.name
                        ),
                    );
                    this.offline_to_inbox(&g, &r, why);
                }
                g.waking_offline.remove(&r.key);
                return;
            };
            if this.ensure_active().is_err() {
                return;
            }
            let reg = SessionReg {
                key: r.key.clone(),
                agent: r.agent.clone(),
                cwd,
                agent_session_id: Some(id),
                pid: None,
                tier: Tier::Push,
                // Back by the name what waits for it was sent to, though this machine kept none for it (one started
                // here whose daemon stopped before it was: `kept`).
                name: Some(r.name.clone()),
            };
            let git = GitInfo { root: None, repo: r.repo.clone(), branch: r.branch.clone() };
            if let Err(e) = this.register_quiet_with(None, reg, git, Said::Hooks(r.dirs.clone()), move |g, key| {
                let hooked = g.store.had_codex_hooks(key).unwrap_or(false);
                if let Some(l) = g.live.get_mut(key) {
                    // Its hooks run in whichever Codex resumes it, as they ran before: its mail is framed for them.
                    l.hooked |= hooked;
                    l.last_hook = l.last_hook.or(Some(util::now_ms()));
                    l.reg.tier = Tier::Push;
                    l.resuming = Some(bin);
                }
            }) {
                let mut g = this.lock_inner();
                if this.ensure_active().is_ok() {
                    let text = format!("{} is offline and couldn't be put back on: {e:#}", r.name);
                    this.offline_to_inbox(&g, &r, Why::new("session_resume_failed", text));
                }
                g.waking_offline.remove(&r.key);
                return;
            }
            let mut g = this.lock_inner();
            if this.ensure_active().is_ok() && g.live.contains_key(&r.key) {
                log(&format!("session {} is offline: resuming it for its mail", this.addr(&r.name)));
                this.hand_waiting(&mut g, &r.key);
            }
            g.waking_offline.remove(&r.key);
        });
    }

    /// What waits in the inbox for the Codex thread `s`, started here for its exchange (`msgs`, oldest first), its mail
    /// again, as its person resumes it from there (`reason`; `start_by_person`, `reception_by_person`): resumed for it
    /// as for any mail (`to_offline`), or a session started in its place.
    pub(super) fn resume_by_person(
        self: &Arc<Self>,
        g: &mut Inner,
        msgs: &[Message],
        project: &str,
        s: &Started,
        reason: Why,
    ) -> Result<()> {
        let r = self.kept(g, s).ok_or_else(|| anyhow!("{project} 已不是本机注册的项目，没法恢复 {}", s.name))?;
        let address = self.addr(&r.name);
        for msg in msgs {
            g.store.unread_again(&msg.id)?;
            self.placed_late(g, msg, project, Route::Away { address: address.clone(), reason: reason.clone() })?;
        }
        Ok(())
    }

    /// Hands the session `key`, on here to be resumed for its mail, what waits for it and isn't an FYI: as it was sent,
    /// whether or not its project lets a teammate's message wake it (`to_offline`).
    fn hand_waiting(self: &Arc<Self>, g: &mut Inner, key: &str) {
        let Some(address) = g.live.get(key).map(|l| self.addr(&l.name)) else { return };
        let waiting: Vec<Message> = g.pending(&address).unwrap_or_default().into_iter().filter(|m| m.wake).collect();
        if !waiting.is_empty() {
            self.deliver(g, key, waiting, true);
        }
    }

    /// The queue that was to resume the session `key` (on here for its mail: `wake_offline`) failed, saying `why`: it is
    /// off again, and what waits for it goes on without it: to a session started in its place if Codex says it is
    /// archived, else to its person's inbox.
    pub(super) fn resume_failed(self: &Arc<Self>, g: &mut Inner, key: &str, why: &str) {
        let Some(l) = g.live.remove(key) else { return };
        let now = util::now_ms();
        let _ = g.store.touch_session(&l.name, now);
        self.presence_changed();
        let r = super::sessions::remembered(&l, now);
        let said = util::one_line(why, 300);
        log(&format!("resuming session {} for its mail failed: {said}", self.addr(&r.name)));
        if r.agent == agent::AGY
            && (r.key.strip_prefix("agy:").is_some_and(crate::hosts::agy::archived)
                || why.to_ascii_lowercase().contains("archived"))
        {
            self.stand_in(g, &r, Why::new("agy_archived", format!("{} is archived in AGY", r.name)));
        } else if why.contains(ARCHIVED) {
            self.stand_in(g, &r, Why::new("codex_archived", format!("{} is archived in Codex", r.name)));
        } else {
            let text = format!("{} is offline and couldn't be resumed: {said}", r.name);
            self.offline_to_inbox(g, &r, Why::new("session_resume_failed", text));
        }
    }

    /// What waits for the session `r` here (but its FYIs), which can't take it (`cause`), goes on, oldest first: to the
    /// session started here for its exchange, if one was (`followed`), else to one session started in `r`'s place
    /// (`launch_instead`). When none can be, all of it is in the person's inbox, saying why.
    fn stand_in(self: &Arc<Self>, g: &mut Inner, r: &Remembered, cause: Why) {
        let cause = cause.with("session", &r.name);
        let waiting: Vec<Message> =
            g.pending(&self.addr(&r.name)).unwrap_or_default().into_iter().filter(|m| m.wake).collect();
        if waiting.is_empty() {
            return;
        }
        let started = match self.project_for_cwd(&r.cwd, &r.dirs).and_then(|p| self.resolve_project(&p.name())) {
            None => Err(Why { text: format!("{}; it is in no project here now", cause.text), ..cause.clone() }),
            Some(p) => self.launch_instead(&p, r, &cause.text).map(|launch| (p.name(), launch)).map_err(|not| Why {
                text: format!("{}; no session is started in its place: {}", cause.text, not.text),
                ..not.with("because", cause.code)
            }),
        };
        let (project, launch) = match started {
            Ok(started) => started,
            Err(why) => return self.offline_to_inbox(g, r, why),
        };
        let mut rest = Vec::new();
        for msg in waiting {
            // Its exchange went on in a session started for it already (in place of this one, before): there. Never `r`
            // itself, though it was started for the exchange too: it can't take it.
            let Ok(Some(s)) = self.followed_but(g, &msg, Some(&r.key)) else {
                rest.push(msg);
                continue;
            };
            let route = match g.live.get(&s.key).filter(|_| !g.starting.contains_key(&s.key)) {
                Some(l) => Route::Session {
                    key: s.key.clone(),
                    address: self.addr(&l.name),
                    selection: "thread",
                    reason: Why::new("thread", format!("more in the exchange {} was started for", l.name))
                        .with("session", &l.name),
                    answers: None,
                },
                None => self.resumed(g, &msg, &s),
            };
            if let Err(e) = self.place(g, &msg, &s.project, route) {
                log(&format!("placing {} for {}: {e:#}", msg.id, self.addr(&s.name)));
            }
        }
        if rest.is_empty() {
            return;
        }
        let text = format!("{}; a new {} session is started in its place", cause.text, launch.agent.shown());
        // Its `session` is the one started (set as it starts, as for any session started for a message), not `r`.
        let reason = Why::new("session_instead", text)
            .with("because", cause.code)
            .with("agent", launch.agent.cli())
            .with("project", &project);
        log(&format!("{}: starting a session in its place for {} message(s)", cause.text, rest.len()));
        if let Err(e) = self.start_instead(g, &project, rest, launch, reason) {
            log(&format!("starting a session in place of {}: {e:#}", self.addr(&r.name)));
        }
    }

    /// All unread mail of the session `r` here, which can't take it (`why`), in its person's inbox, and they hear so.
    fn offline_to_inbox(&self, g: &Inner, r: &Remembered, why: Why) {
        let project = self.project_for_cwd(&r.cwd, &r.dirs).map(|p| p.name());
        match g.store.unread_to_inbox(
            &self.addr(&r.name),
            g.team.as_ref().map(|t| t.id.as_str()),
            project.as_deref(),
            &why.with("session", &r.name),
        ) {
            Ok(moved) => self.tell_moved(g, &moved),
            Err(e) => log(&format!("leaving {}'s mail in the inbox: {e:#}", self.addr(&r.name))),
        }
    }
}

/// Keeps `key` in `Inner::waking_offline` while an offline wake task is in flight, preventing duplicate concurrent
/// wakes and ensuring cleanup on early return, panic, or task cancellation.
struct WakeGuard {
    daemon: Arc<Daemon>,
    key: String,
}

impl Drop for WakeGuard {
    fn drop(&mut self) {
        self.daemon.lock_inner().waking_offline.remove(&self.key);
    }
}

/// A `codex` here that can resume a thread nothing has open (`agent::codex_queue_resumes`): the one `[new_session]`
/// names (`given`), else the one Reason Network runs Codex with (the desktop app's, which updates with it), else the one
/// on the `PATH` or in the usual places. Tests' is the one they name.
pub(super) fn resuming_codex(given: Option<String>) -> Option<std::path::PathBuf> {
    let given = given.filter(|c| !c.trim().is_empty()).map(std::path::PathBuf::from);
    let found = if cfg!(test) { [None, None] } else { [crate::setup::desktop::codex_cli(), agent::find_bin("codex")] };
    given.into_iter().chain(found.into_iter().flatten()).find(|b| agent::executable(b) && agent::codex_queue_resumes(b))
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::spawn::tests::{
        ANNOUNCE, ANNOUNCE_AGY, QUEUES, THREAD, agy, codex, daemon, ended, from, from_bob, given, lab, queued_with,
        runs_with,
    };
    use super::super::{Daemon, once};
    use crate::{
        config::NewSession,
        proto::{Direction, Message, MessageRecord, SessionReg, Tier},
        store::Remembered,
        util,
    };
    use iroh::SecretKey;
    use std::{path::Path, sync::Arc, time::Duration};

    /// A Codex whose `codex queue` can resume a thread (`codex_queue_resumes`), and takes what is queued.
    const RESUMES: &str = "[ \"$1 $2\" = 'queue --help' ] && printf 'Usage: codex queue [OPTIONS] --thread <THREAD> \
                           --message <TEXT>\\n      --resume\\n'\nexit 0";
    /// One that refuses to queue into the thread, which its person archived; started for a message, it runs one.
    const ARCHIVED: &str = "if [ \"$1\" = queue ]; then\n[ \"$2\" = --help ] && { printf 'Usage: codex queue \
                            --thread <THREAD>\\n      --resume\\n'; exit 0; }\necho \"Error: failed to queue session \
                            message: thread/queue/add failed: session $3 is archived. (code -32600)\" >&2\nexit 1\nfi";

    /// One that refuses to run a thread again (`codex-turn --resume`), which its person archived.
    const RUN_ARCHIVED: &str = "for a; do [ \"$a\" = --resume ] && { echo 'Error: thread/resume: session is \
                                archived.' >&2; exit 1; }; done";

    /// A Codex session started here for bob's message (`first`, waiting in the inbox first if `from_inbox`, which its
    /// person starts it for), which asked bob something before it ended: its address and key, and what it asked.
    async fn started_asking(d: &Arc<Daemon>, bob: &SecretKey, from_inbox: bool) -> (String, String, Message) {
        let first = from_bob("look at the token format", None);
        d.receive(bob.public(), first.clone()).unwrap();
        if from_inbox {
            d.inbox_start(&first.id).await.unwrap();
        }
        let address = once(d, &first.id, |r| r.status == "handed_to_session").await.delivered_session.unwrap();
        ended(d).await;
        let key = d.started_with(&d.lock_inner(), &first.id).expect("started for it").key;
        let mut asked = Message {
            from: address.clone(),
            to: "bob/web-codex".into(),
            sent_at: util::now_ms(),
            ..from_bob("which expiry do we use?", None)
        };
        let g = d.inner.lock().unwrap();
        let context = d.message_context(
            &g,
            &asked,
            Direction::Outgoing,
            Some(d.machine.clone()),
            Some("xps".into()),
            asked.to.clone(),
        );
        g.store.record(&mut asked, false, false, &context).unwrap();
        g.store.sent_from_session(&asked.id, &key).unwrap();
        d.note_sent(&g, &asked.id, &key);
        drop(g);
        (address, key, asked)
    }

    /// An answer to what a session started here for a message asked, once it has ended, resumes it as any offline Codex
    /// thread is: queued into it (`codex queue --resume`), rather than run again here, so with no slot for a run here
    /// to wait for.
    #[tokio::test]
    async fn an_answer_for_a_thread_started_here_resumes_it_by_queueing_into_it() {
        let (project, runs, bin) = lab(&format!("{QUEUES}\n{ANNOUNCE}"));
        let (d, bob) = daemon(&project, codex(&bin));
        let (address, key, asked) = started_asking(&d, &bob, false).await;
        for n in 0.. {
            if d.slots_full().is_some() {
                break;
            }
            d.spawned.lock().unwrap().insert(format!("occupied-{n}"), 0);
        }
        let answer = from("bob", address.strip_prefix("alex/").unwrap(), "30 days", Some(&asked.id));
        d.receive(bob.public(), answer.clone()).unwrap();
        let r = once(&d, &answer.id, |r| r.status == "handed_to_session").await;
        let how = (r.route_reason_code.as_deref(), r.delivery_method.as_deref());
        assert_eq!(how, (Some("session_resumed"), Some("codex_queue")), "{:?}", r.timeline);
        assert_eq!(r.delivered_session.as_deref(), Some(address.as_str()));
        let queued = queued_with(&runs);
        let thread = key.strip_prefix("codex:").unwrap();
        assert_eq!(queued.expect("codex queue ran")[..4], ["queue", "--thread", thread, "--resume"]);
        assert!(runs_with(&runs).iter().all(|a| a[0] == "queue" || !a.contains(&"--resume".to_string())));
    }

    /// An answer to what a session started here for a message asked, its Codex thread archived since: as for any thread,
    /// Codex won't queue into it, and a session is started in its place, rather than the archived one run again here,
    /// refused, and its answer left in the inbox as a failure.
    #[tokio::test]
    async fn an_answer_for_an_archived_thread_started_here_starts_a_session_in_its_place() {
        let (project, runs, bin) = lab(&format!("{ARCHIVED}\n{RUN_ARCHIVED}\n{ANNOUNCE}"));
        let (d, bob) = daemon(&project, codex(&bin));
        let (address, key, asked) = started_asking(&d, &bob, false).await;
        let name = address.strip_prefix("alex/").unwrap();
        let answer = from("bob", name, "30 days", Some(&asked.id));
        d.receive(bob.public(), answer.clone()).unwrap();
        let instead = |r: &MessageRecord| r.route_reason_code.as_deref() == Some("session_instead");
        let r = once(&d, &answer.id, |r| r.status == "inbox" || (r.status == "handed_to_session" && instead(r))).await;
        ended(&d).await;
        let how = (r.status.as_str(), r.route_reason_code.as_deref());
        assert_eq!(how, ("handed_to_session", Some("session_instead")), "{:?}", r.timeline);
        assert_eq!(r.route_reason_args.get("because").map(String::as_str), Some("codex_archived"));
        assert_ne!(r.delivered_session.as_deref(), Some(address.as_str()));
        assert!(!d.lock_inner().live.contains_key(&key));
        let prompt = (0..12).map(|n| given(&runs, n)).find(|p| p.contains(&format!("in place of {name}")));
        assert!(prompt.expect("started in its place").contains("30 days"));
    }

    /// Its person starting a session from their inbox for an answer its exchange's archived thread couldn't take (its
    /// project starting none of itself, none was started in its place): a new one, as they chose, rather than the
    /// archived one run again here and refused.
    #[tokio::test]
    async fn starting_a_session_for_what_an_archived_thread_couldnt_take_starts_a_new_one() {
        let (project, _runs, bin) = lab(&format!("{ARCHIVED}\n{RUN_ARCHIVED}\n{ANNOUNCE}"));
        let (d, bob) = daemon(&project, NewSession { off: vec!["api".into()], ..codex(&bin) });
        let (address, _key, asked) = started_asking(&d, &bob, true).await;
        let answer = from("bob", address.strip_prefix("alex/").unwrap(), "30 days", Some(&asked.id));
        d.receive(bob.public(), answer.clone()).unwrap();
        once(&d, &answer.id, |r| r.status == "inbox").await;
        d.inbox_start(&answer.id).await.unwrap();
        let new = |r: &MessageRecord| r.route_reason_code.as_deref() == Some("manual_new_session");
        let r = once(&d, &answer.id, |r| r.status == "handed_to_session" && new(r) || r.status == "inbox").await;
        ended(&d).await;
        let how = (r.status.as_str(), r.route_reason_code.as_deref());
        assert_eq!(how, ("handed_to_session", Some("manual_new_session")), "{:?}", r.timeline);
        assert_ne!(r.delivered_session.as_deref(), Some(address.as_str()));
    }

    /// The Codex thread `THREAD`, working in `cwd`, as alex's machine remembers it once it went offline: `api-codex`.
    fn offline(d: &Daemon, cwd: &Path) -> String {
        let key = format!("codex:{THREAD}");
        let r = Remembered {
            name: "api-codex".into(),
            key: key.clone(),
            agent: "codex".into(),
            cwd: cwd.display().to_string(),
            repo: None,
            branch: None,
            doing: None,
            tier: Tier::Push,
            last_seen: util::now_ms(),
            dirs: Vec::new(),
        };
        d.inner.lock().unwrap().store.upsert_session(&r).unwrap();
        key
    }

    /// Mail for a Codex thread of its person's that went offline, not archived: queued into it, which resumes it, rather
    /// than waiting for it a day. Whether its project lets a teammate's message wake it isn't asked.
    #[tokio::test]
    async fn mail_for_an_offline_codex_thread_resumes_it() {
        let (project, runs, bin) = lab(RESUMES);
        let (d, bob) = daemon(&project, codex(&bin));
        let key = offline(&d, &project);
        let msg = from("bob", "api-codex", "still there?", None);
        let (state, note) = d.receive(bob.public(), msg.clone()).unwrap();
        assert!(state == "queued" && note.contains("resumed"), "{state}: {note}");
        let r = once(&d, &msg.id, |r| r.status == "handed_to_session").await;
        assert_eq!(r.delivery_method.as_deref(), Some("codex_queue"));
        assert_eq!(r.route_reason_code.as_deref(), Some("session_resumed"));
        let queued = queued_with(&runs);
        let queued = queued.expect("codex queue ran");
        assert_eq!(queued[..5], ["queue", "--thread", THREAD, "--resume", "--message"]);
        assert!(queued[5..].join("\n").contains("still there?"));
        // On again till what resumed it has it open, or its turn ends and it leaves as any session does.
        assert!(d.lock_inner().live.get(&key).is_some_and(|l| l.resuming.is_some()));
    }

    /// An FYI waits for its session to be back, as an online session gets one at its next pause: it resumes none.
    #[tokio::test]
    async fn an_fyi_for_an_offline_codex_thread_waits_for_it() {
        let (project, runs, bin) = lab(RESUMES);
        let (d, bob) = daemon(&project, codex(&bin));
        let key = offline(&d, &project);
        let msg = Message { wake: false, ..from("bob", "api-codex", "fyi: deployed", None) };
        let (state, note) = d.receive(bob.public(), msg.clone()).unwrap();
        assert!(state == "queued" && note.contains("it gets it when it is back"), "{state}: {note}");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!d.lock_inner().live.contains_key(&key));
        assert!(runs_with(&runs).iter().all(|a| a.first().is_none_or(|a| a != "queue")));
    }

    /// An answer to what a Codex thread asked, the thread archived since: Codex won't queue into it, so a session is
    /// started in its place, in its project and agent, told what was said before and where to read the rest. The
    /// archived one stays off.
    #[tokio::test]
    async fn an_answer_for_an_archived_codex_thread_starts_a_session_in_its_place() {
        let (project, runs, bin) = lab(&format!("{ARCHIVED}\n{ANNOUNCE}"));
        let (d, bob) = daemon(&project, codex(&bin));
        let key = offline(&d, &project);
        // It asked bob's session something before it went offline.
        let mut asked = Message {
            from: "alex/api-codex".into(),
            to: "bob/web-codex".into(),
            sent_at: util::now_ms(),
            ..from_bob("which expiry do we use?", None)
        };
        {
            let g = d.inner.lock().unwrap();
            let context = d.message_context(
                &g,
                &asked,
                Direction::Outgoing,
                Some(d.machine.clone()),
                Some("xps".into()),
                asked.to.clone(),
            );
            g.store.record(&mut asked, false, false, &context).unwrap();
            g.store.sent_from_session(&asked.id, &key).unwrap();
        }
        let answer = from_bob("30 days", Some(&asked.id));
        d.receive(bob.public(), answer.clone()).unwrap();
        let r = once(&d, &answer.id, |r| r.status == "handed_to_session").await;
        ended(&d).await;
        assert_eq!(r.route_reason_code.as_deref(), Some("session_instead"));
        assert_eq!(r.route_reason_args.get("because").map(String::as_str), Some("codex_archived"));
        assert_ne!(r.delivered_session.as_deref(), Some("alex/api-codex"));
        assert!(!d.lock_inner().live.contains_key(&key));
        let prompt = (0..8).map(|n| given(&runs, n)).find(|p| p.contains("in place of api-codex")).expect("started");
        assert!(prompt.contains(&format!("history_read with the ref codex:{THREAD}")), "{prompt}");
        assert!(prompt.contains("Earlier in this exchange") && prompt.contains("which expiry do we use?"), "{prompt}");
        assert!(prompt.contains("30 days"), "{prompt}");
    }

    /// Mail for a Codex thread whose folder is gone: nothing to resume it in, so a session is started in its place, in
    /// the project the folder was in.
    #[tokio::test]
    async fn mail_for_an_offline_codex_thread_whose_folder_is_gone_starts_a_session_in_its_place() {
        let (project, runs, bin) = lab(ANNOUNCE);
        let (d, bob) = daemon(&project, codex(&bin));
        offline(&d, &project.join("worktree-removed"));
        let msg = from("bob", "api-codex", "still there?", None);
        d.receive(bob.public(), msg.clone()).unwrap();
        let r = once(&d, &msg.id, |r| r.status == "handed_to_session").await;
        ended(&d).await;
        assert_eq!(r.route_reason_code.as_deref(), Some("session_instead"));
        assert_eq!(r.route_reason_args.get("because").map(String::as_str), Some("session_folder_gone"));
        assert!(runs_with(&runs).iter().all(|a| a.first().is_none_or(|a| a != "queue")));
    }

    /// Codex queued it, but couldn't resume the thread (it only warns): nothing would run it till its person opens it, so
    /// it is in their inbox at once, and the thread is off again.
    #[tokio::test]
    async fn mail_codex_queued_but_couldnt_resume_its_thread_for_goes_to_the_inbox_at_once() {
        let warns = "[ \"$1 $2\" = 'queue --help' ] && { printf 'codex queue\\n  --resume\\n'; exit 0; }\necho \"Warning: \
                     message was queued, but could not resume thread $3: daemon unavailable\" >&2\nexit 0";
        let (project, _runs, bin) = lab(warns);
        let (d, bob) = daemon(&project, codex(&bin));
        let key = offline(&d, &project);
        let msg = from("bob", "api-codex", "still there?", None);
        d.receive(bob.public(), msg.clone()).unwrap();
        let r = once(&d, &msg.id, |r| r.status == "inbox").await;
        assert_eq!(r.route_reason_code.as_deref(), Some("session_resume_failed"));
        assert!(!d.lock_inner().live.contains_key(&key));
    }

    /// No Codex here can resume a thread nothing has open (one older than `codex queue --resume`): its mail is in its
    /// person's inbox at once, rather than waiting for it a day.
    #[tokio::test]
    async fn mail_for_an_offline_codex_thread_no_codex_here_can_resume_goes_to_the_inbox_at_once() {
        let (project, _runs, bin) = lab("[ \"$1\" = queue ] && echo 'Usage: codex [OPTIONS] [PROMPT]'\nexit 0");
        let (d, bob) = daemon(&project, codex(&bin));
        offline(&d, &project);
        let msg = from("bob", "api-codex", "still there?", None);
        d.receive(bob.public(), msg.clone()).unwrap();
        let r = once(&d, &msg.id, |r| r.status == "inbox").await;
        assert_eq!(r.route_reason_code.as_deref(), Some("session_resume_unsupported"));
    }

    #[tokio::test]
    async fn resume_failed_for_an_archived_agy_session_starts_a_session_in_its_place() {
        let (project, _runs, bin) = lab(ANNOUNCE_AGY);
        let (d, bob) = daemon(&project, agy(&bin));
        let key = format!("{}:{THREAD}", super::agent::AGY);
        let reg = SessionReg {
            agent: super::agent::AGY.into(),
            agent_session_id: Some(THREAD.into()),
            pid: None,
            tier: Tier::Push,
            name: Some("api-agy".into()),
            ..SessionReg::at(&key, project.display().to_string())
        };
        d.register(None, reg, super::GitInfo::default()).unwrap();
        d.inner.lock().unwrap().live.get_mut(&key).unwrap().last_hook = Some(util::now_ms());
        let msg = Message { wake: true, ..from("bob", "api-agy", "still there?", None) };
        d.receive(bob.public(), msg.clone()).unwrap();
        d.resume_failed(&mut d.lock_inner(), &key, "conversation is archived");
        let r = once(&d, &msg.id, |r| r.status == "handed_to_session").await;
        ended(&d).await;
        assert_eq!(r.route_reason_code.as_deref(), Some("session_instead"));
        assert_eq!(r.route_reason_args.get("because").map(String::as_str), Some("agy_archived"));
        assert!(!d.lock_inner().live.contains_key(&key));

        // Also when `why` doesn't say "archived", if Antigravity's DB marks the conversation archived.
        let agy_dir = project.parent().unwrap().join("agy-state");
        std::fs::create_dir_all(&agy_dir).unwrap();
        crate::hosts::agy::init_test_db(&agy_dir, &[(THREAD, "Archived", "[]", "", 0, 0, true)]);
        let reg2 = SessionReg {
            agent: super::agent::AGY.into(),
            agent_session_id: Some(THREAD.into()),
            pid: None,
            tier: Tier::Push,
            name: Some("api-agy".into()),
            ..SessionReg::at(&key, project.display().to_string())
        };
        d.register(None, reg2, super::GitInfo::default()).unwrap();
        d.inner.lock().unwrap().live.get_mut(&key).unwrap().last_hook = Some(util::now_ms());
        let msg2 = Message { wake: true, ..from("bob", "api-agy", "try again?", None) };
        d.receive(bob.public(), msg2.clone()).unwrap();
        crate::hosts::agy::with_data_dirs(std::slice::from_ref(&agy_dir), || {
            d.resume_failed(&mut d.lock_inner(), &key, "transient error");
        });
        let r2 = once(&d, &msg2.id, |r| r.status == "handed_to_session").await;
        ended(&d).await;
        assert_eq!(r2.route_reason_code.as_deref(), Some("session_instead"));
        assert_eq!(r2.route_reason_args.get("because").map(String::as_str), Some("agy_archived"));
        assert!(!d.lock_inner().live.contains_key(&key));
    }

    /// Concurrent waking messages for the same offline Codex thread only trigger one background wake (deduplicated),
    /// and a retired daemon refuses to start an offline wake.
    #[tokio::test]
    async fn wake_offline_deduplicates_concurrent_wakes_and_respects_retired_and_tilde_cwd() {
        let slow_resumes = format!("sleep 0.15\n{RESUMES}");
        let (project, runs, bin) = lab(&slow_resumes);
        let (d, bob) = daemon(&project, codex(&bin));
        let key = offline(&d, &project);
        let m1 = from("bob", "api-codex", "first wake", None);
        let m2 = from("bob", "api-codex", "second wake", None);
        d.receive(bob.public(), m1.clone()).unwrap();
        d.receive(bob.public(), m2.clone()).unwrap();
        // Second message must be deduplicated while the first wake is in flight.
        assert!(d.lock_inner().waking_offline.contains(&key));
        let r1 = once(&d, &m1.id, |r| r.status == "handed_to_session").await;
        let r2 = once(&d, &m2.id, |r| r.status == "handed_to_session").await;
        assert_eq!(r1.delivery_method.as_deref(), Some("codex_queue"));
        assert_eq!(r2.delivery_method.as_deref(), Some("codex_queue"));
        // Only one `queue --help` probe ran because the second wake was deduplicated.
        let help_runs =
            runs_with(&runs).into_iter().filter(|a| a.starts_with(&["queue".into(), "--help".into()])).count();
        assert_eq!(help_runs, 1, "expected deduplicated single wake, got {help_runs} probes");
        assert!(!d.lock_inner().waking_offline.contains(&key));

        // Tilde `r.cwd` ("~") must expand via `config::expand_home` and be recognized as a real directory rather than
        // failing with `session_folder_gone`.
        let (tilde_project, _truns, tbin) = lab(RESUMES);
        let mut tcfg = crate::config::Config {
            person: Some("alex".into()),
            projects: vec![crate::config::Project::at("~")],
            new_session: codex(&tbin),
            ..Default::default()
        };
        tcfg.new_session.codex = Some(tbin.display().to_string());
        let td = Arc::new(super::super::test_daemon(tcfg));
        let tbob = super::super::test_team(&td);
        let tkey = format!("codex:{THREAD}");
        td.lock_inner()
            .store
            .upsert_session(&Remembered {
                name: "home-codex".into(),
                key: tkey.clone(),
                agent: "codex".into(),
                cwd: "~".into(),
                repo: None,
                branch: None,
                doing: None,
                tier: Tier::Push,
                last_seen: util::now_ms(),
                dirs: Vec::new(),
            })
            .unwrap();
        let tm = from("bob", "home-codex", "tilde check", None);
        td.receive(tbob.public(), tm.clone()).unwrap();
        let tr = once(&td, &tm.id, |r| r.status == "handed_to_session" || r.status == "inbox").await;
        assert_eq!(tr.status, "handed_to_session", "tilde cwd should resume, not fail as gone: {:?}", tr.timeline);
        assert_eq!(tr.route_reason_code.as_deref(), Some("session_resumed"));

        // Retired daemon must ignore `wake_offline`.
        let (rproject, _rruns, rbin) = lab(RESUMES);
        let (rd, _) = daemon(&rproject, codex(&rbin));
        let rkey = offline(&rd, &rproject);
        let remembered = rd.lock_inner().store.session_by_key(&rkey).unwrap().unwrap();
        rd.retired.store(true, std::sync::atomic::Ordering::SeqCst);
        {
            let mut g = rd.lock_inner();
            rd.wake_offline(&mut g, remembered);
            assert!(!g.waking_offline.contains(&rkey));
            assert!(!g.live.contains_key(&rkey));
        }
        let _ = std::fs::remove_dir_all(project.parent().unwrap());
        let _ = std::fs::remove_dir_all(tilde_project.parent().unwrap());
        let _ = std::fs::remove_dir_all(rproject.parent().unwrap());
    }

    /// Creates `[desktop, cli]` AGY roots where `cli_id` is owned by `agy-cli` (and mirrored in Desktop's DB).
    fn agy_cli_roots(
        root: &Path,
        cli_id: &str,
        archived: bool,
        killed: i64,
        desk_id: Option<&str>,
    ) -> Vec<std::path::PathBuf> {
        let desktop = root.join("antigravity");
        let cli = root.join("antigravity-cli");
        std::fs::create_dir_all(desktop.join("brain")).unwrap();
        std::fs::create_dir_all(cli.join("conversations")).unwrap();
        let mut desk_rows = vec![(cli_id, "", "[]", "", 0, 0, false)];
        if let Some(did) = desk_id {
            std::fs::create_dir_all(desktop.join("brain").join(did)).unwrap();
            desk_rows.push((did, "Desktop chat", "[]", "", 0, 0, false));
        }
        crate::hosts::agy::init_test_db(&desktop, &desk_rows);
        crate::hosts::agy::init_test_db(&cli, &[(cli_id, "CLI chat", "[]", "", 0, killed, archived)]);
        std::fs::write(cli.join("conversations").join(format!("{cli_id}.db")), "").unwrap();
        vec![desktop, cli]
    }

    fn offline_agy(d: &Daemon, cwd: &Path, id: &str, name: &str) -> String {
        let key = format!("{}:{id}", super::agent::AGY);
        let r = Remembered {
            name: name.into(),
            key: key.clone(),
            agent: super::agent::AGY.into(),
            cwd: cwd.display().to_string(),
            repo: None,
            branch: None,
            doing: None,
            tier: Tier::Turn,
            last_seen: util::now_ms(),
            dirs: Vec::new(),
        };
        d.inner.lock().unwrap().store.upsert_session(&r).unwrap();
        key
    }

    /// Mail for a user-started offline `agy-cli` session resumes it via `agy --conversation <id>` without tagging it
    /// as a daemon-started (`STARTED`) session; FYIs wait for it, and Desktop-owned sessions without a sidecar are not
    /// hijacked by CLI resume.
    #[tokio::test]
    async fn mail_for_an_offline_agy_cli_session_resumes_it_via_conversation_without_marking_started() {
        let (project, runs, bin) = lab(ANNOUNCE_AGY);
        let (d, bob) = daemon(&project, agy(&bin));
        let desk_id = "22222222-2222-4222-8222-222222222222";
        let dirs = agy_cli_roots(project.parent().unwrap(), THREAD, false, 0, Some(desk_id));
        let key = offline_agy(&d, &project, THREAD, "api-agy");
        let desk_key = offline_agy(&d, &project, desk_id, "api-agy-desk");

        // Waking mail to offline user-started `agy-cli` resumes via `--conversation <THREAD>`.
        let msg = from("bob", "api-agy", "still there on cli?", None);
        let (state, note) = crate::hosts::agy::with_data_dirs(&dirs, || d.receive(bob.public(), msg.clone()).unwrap());
        assert!(state == "queued" && note.contains("resumed"), "{state}: {note}");
        let r = once(&d, &msg.id, |r| r.status == "handed_to_session" || r.status == "inbox").await;
        ended(&d).await;
        assert_eq!(r.status, "handed_to_session", "{:?}", r.timeline);
        assert_eq!(r.delivery_method.as_deref(), Some("resumed_session"));
        assert_eq!(r.route_reason_code.as_deref(), Some("session_resumed"));
        assert_eq!(r.delivered_session.as_deref(), Some("alex/api-agy"));
        assert!(!d.is_started(&d.lock_inner(), &key), "offline user session must not be marked STARTED");
        let ran = runs_with(&runs);
        assert_eq!(
            ran.first().map(Vec::as_slice),
            Some(
                [
                    "-p".to_string(),
                    "".into(),
                    "--input-format".into(),
                    "stream-json".into(),
                    "--output-format".into(),
                    "stream-json".into(),
                    "--conversation".into(),
                    THREAD.into(),
                ]
                .as_slice()
            )
        );
        assert!(given(&runs, 0).contains("still there on cli?"));

        // FYI waits for the offline `agy-cli` session instead of resuming it.
        let fyi = Message { wake: false, ..from("bob", "api-agy", "fyi: deployed", None) };
        let (fstate, fnote) =
            crate::hosts::agy::with_data_dirs(&dirs, || d.receive(bob.public(), fyi.clone()).unwrap());
        assert!(fstate == "queued" && fnote.contains("it gets it when it is back"), "{fstate}: {fnote}");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(runs_with(&runs).len(), 1, "FYI must not spawn a resume");

        // Desktop-owned AGY session without a sidecar must NOT be resumed via `agy-cli`.
        let dmsg = from("bob", "api-agy-desk", "ping desktop without sidecar", None);
        let (dstate, dnote) =
            crate::hosts::agy::with_data_dirs(&dirs, || d.receive(bob.public(), dmsg.clone()).unwrap());
        assert!(dstate == "queued" && dnote.contains("it gets it when it is back"), "{dstate}: {dnote}");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!d.lock_inner().live.contains_key(&desk_key));
        assert_eq!(runs_with(&runs).len(), 1, "Desktop session without sidecar must not spawn CLI");

        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// Archived or folder-gone offline `agy-cli` sessions start a fresh AGY stand-in session instead of resuming.
    #[tokio::test]
    async fn mail_for_archived_or_folder_gone_offline_agy_cli_session_starts_stand_in() {
        // 1) Archived `agy-cli` session -> stand-in with `because = agy_archived`.
        let (project, runs, bin) = lab(ANNOUNCE_AGY);
        let (d, bob) = daemon(&project, agy(&bin));
        let dirs = agy_cli_roots(project.parent().unwrap(), THREAD, true, 0, None);
        offline_agy(&d, &project, THREAD, "api-agy");
        let msg = from("bob", "api-agy", "wake archived cli", None);
        crate::hosts::agy::with_data_dirs(&dirs, || d.receive(bob.public(), msg.clone()).unwrap());
        let r = once(&d, &msg.id, |r| {
            (r.status == "handed_to_session" && r.route_reason_code.as_deref() == Some("session_instead"))
                || r.status == "inbox"
        })
        .await;
        ended(&d).await;
        assert_eq!(r.status, "handed_to_session", "{:?}", r.timeline);
        assert_eq!(r.route_reason_code.as_deref(), Some("session_instead"));
        assert_eq!(r.route_reason_args.get("because").map(String::as_str), Some("agy_archived"));
        assert!(!runs_with(&runs)[0].iter().any(|a| a == "--conversation"), "stand-in must be a fresh session");
        let _ = std::fs::remove_dir_all(project.parent().unwrap());

        // 2) Folder-gone `agy-cli` session -> stand-in with `because = session_folder_gone`.
        let (project2, runs2, bin2) = lab(ANNOUNCE_AGY);
        let (d2, bob2) = daemon(&project2, agy(&bin2));
        let dirs2 = agy_cli_roots(project2.parent().unwrap(), THREAD, false, 0, None);
        offline_agy(&d2, &project2.join("gone-worktree"), THREAD, "api-agy");
        let msg2 = from("bob", "api-agy", "wake gone folder cli", None);
        crate::hosts::agy::with_data_dirs(&dirs2, || d2.receive(bob2.public(), msg2.clone()).unwrap());
        let r2 = once(&d2, &msg2.id, |r| {
            (r.status == "handed_to_session" && r.route_reason_code.as_deref() == Some("session_instead"))
                || r.status == "inbox"
        })
        .await;
        ended(&d2).await;
        assert_eq!(r2.status, "handed_to_session", "{:?}", r2.timeline);
        assert_eq!(r2.route_reason_code.as_deref(), Some("session_instead"));
        assert_eq!(r2.route_reason_args.get("because").map(String::as_str), Some("session_folder_gone"));
        assert!(!runs_with(&runs2)[0].iter().any(|a| a == "--conversation"));
        let _ = std::fs::remove_dir_all(project2.parent().unwrap());
    }

    /// When a live idle `agy-cli` session has queued waking mail and its process exits before handling it, `prune` +
    /// `see_to_left` automatically resumes the offline `agy-cli` session via `--conversation <id>`.
    #[tokio::test]
    async fn leaving_idle_agy_cli_session_with_unread_waking_mail_wakes_offline() {
        let (project, runs, bin) = lab(ANNOUNCE_AGY);
        let (d, bob) = daemon(&project, agy(&bin));
        let dirs = agy_cli_roots(project.parent().unwrap(), THREAD, false, 0, None);
        let key = format!("{}:{THREAD}", super::agent::AGY);

        // Register a live idle `agy-cli` session with an exited child PID.
        let mut child = std::process::Command::new("sh").args(["-c", "exit 0"]).spawn().unwrap();
        let dead_pid = child.id();
        let _ = child.wait();
        let reg = SessionReg {
            agent: super::agent::AGY.into(),
            agent_session_id: Some(THREAD.into()),
            pid: Some(std::process::id()),
            tier: Tier::Turn,
            name: Some("api-agy".into()),
            ..SessionReg::at(&key, project.display().to_string())
        };
        d.register(None, reg, super::GitInfo::default()).unwrap();
        {
            let mut g = d.lock_inner();
            let l = g.live.get_mut(&key).unwrap();
            l.hooked = true;
            l.last_hook = Some(util::now_ms());
        }

        // Mail arrives while the session is live & idle (queued in hooks, not yet read).
        let msg = from("bob", "api-agy", "queued while idle before exit", None);
        d.receive(bob.public(), msg.clone()).unwrap();
        assert!(runs_with(&runs).is_empty(), "must not spawn while TUI is still alive");

        // Now the `agy-cli` process exits -> `prune` removes it and `see_to_left` wakes it offline.
        d.lock_inner().live.get_mut(&key).unwrap().reg.pid = Some(dead_pid);
        crate::hosts::agy::with_data_dirs(&dirs, || {
            d.prune(&mut d.lock_inner());
            d.see_to_left();
        });
        let r = once(&d, &msg.id, |r| r.status == "handed_to_session" || r.status == "inbox").await;
        ended(&d).await;
        assert_eq!(r.status, "handed_to_session", "{:?}", r.timeline);
        assert_eq!(r.delivery_method.as_deref(), Some("resumed_session"));
        let ran = runs_with(&runs);
        assert_eq!(ran.len(), 1);
        assert!(ran[0].windows(2).any(|w| w == ["--conversation", THREAD]), "{ran:?}");
        assert!(given(&runs, 0).contains("queued while idle before exit"));

        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }

    /// When `wake_offline` resumes a Codex thread on Codex's background `app-server --managed-daemon`, its shared MCP
    /// server registers the thread under the managed-daemon PID while `{THREAD}.lock` remains cached for ~1-2 minutes
    /// after the turn finishes. Follow-up wake mail arriving during that cache window must still pass `--resume` to
    /// `codex queue` so the headless thread actually runs another turn instead of stranding the message in the queue.
    #[tokio::test]
    async fn follow_up_mail_while_managed_daemon_caches_resumed_thread_keeps_resume_flag() {
        struct ChildGuard(std::process::Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let (project, runs, bin) = lab(RESUMES);
        let root = project.parent().unwrap();
        let codex_home = root.join("codex-home");
        std::fs::create_dir_all(codex_home.join("thread-writer-locks")).unwrap();
        std::fs::create_dir_all(codex_home.join("app-server-daemon")).unwrap();
        std::fs::write(codex_home.join("thread-writer-locks").join(format!("{THREAD}.lock")), "").unwrap();

        let daemon_bin_dir = root.join("managed-bin");
        std::fs::create_dir_all(&daemon_bin_dir).unwrap();
        let codex_exe = daemon_bin_dir.join("codex");
        crate::util::copy_test_exe(&std::env::current_exe().unwrap(), &codex_exe);
        let managed = ChildGuard(
            std::process::Command::new(&codex_exe)
                .args(["--ignored", "--exact", "util::tests::runs_until_killed"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let managed_pid = managed.0.id();
        std::fs::write(codex_home.join("app-server-daemon").join("daemon.pid"), format!("{{\"pid\":{managed_pid}}}"))
            .unwrap();

        let (d, bob) = daemon(&project, codex(&bin));
        let key = offline(&d, &project);

        // 1. First message wakes the offline thread via `codex queue --resume`.
        let first = from("bob", "api-codex", "stage-1 done", None);
        d.receive(bob.public(), first.clone()).unwrap();
        once(&d, &first.id, |r| r.status == "handed_to_session").await;

        // 2. During that turn, Codex's managed-daemon MCP connection registers the session with `pid = managed_pid`.
        let mcp_reg = SessionReg {
            agent: "codex".into(),
            agent_session_id: Some(THREAD.into()),
            pid: Some(managed_pid),
            tier: Tier::Push,
            name: None,
            ..SessionReg::at(&key, project.display().to_string())
        };
        d.register(Some(77), mcp_reg, super::GitInfo::default()).unwrap();

        // 3. Within the idle cache window (still in `g.live`, `{THREAD}.lock` still held by `managed_pid`), a second
        //    wake message arrives (`stage-2 done`). Delivery must STILL pass `--resume`.
        let second = from("bob", "api-codex", "stage-2 done", None);
        crate::hosts::codex::with_home(&codex_home, || {
            d.receive(bob.public(), second.clone()).unwrap();
        });
        once(&d, &second.id, |r| r.status == "handed_to_session").await;

        let queue_calls: Vec<Vec<String>> = runs_with(&runs)
            .into_iter()
            .filter(|a| {
                a.first().map(String::as_str) == Some("queue") && a.get(1).map(String::as_str) == Some("--thread")
            })
            .collect();
        assert_eq!(queue_calls.len(), 2, "expected 2 codex queue deliveries: {queue_calls:?}");
        assert_eq!(queue_calls[1][..5], ["queue", "--thread", THREAD, "--resume", "--message"]);
        assert!(queue_calls[1][5..].join("\n").contains("stage-2 done"));

        drop(managed);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn daemon_started_offline_desktop_agy_session_resumes_via_sidecar_and_never_via_cli() {
        use crate::proto::Event;

        let (project, runs, bin) = lab(ANNOUNCE_AGY);
        let (d, bob) = daemon(&project, agy(&bin));
        let desk_id = "33333333-3333-4333-8333-333333333333";
        let dirs = agy_cli_roots(project.parent().unwrap(), THREAD, false, 0, Some(desk_id));
        let _dirs_guard = crate::hosts::agy::set_test_data_dirs(&dirs);

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        d.conns.lock().unwrap().insert(99, tx);
        d.register_agy_sidecar(99);

        // 1. Daemon starts a new AGY session via desktop sidecar (`Event::AgyStart` -> `finish_agy_start`).
        let first = from_bob("draft stage-1 design", None);
        d.receive(bob.public(), first.clone()).unwrap();
        let start_frame = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
        let Event::AgyStart { req_id, .. } = serde_json::from_str(&start_frame).unwrap() else {
            panic!("expected Event::AgyStart, got {start_frame}");
        };
        d.finish_agy_start(&req_id, Some(desk_id.into()), None);
        let first_rec = once(&d, &first.id, |r| r.status == "handed_to_session").await;
        ended(&d).await;
        let desk_addr = first_rec.delivered_session.clone().expect("delivered desktop agy session");
        let desk_name = desk_addr.split_once('/').unwrap().1.to_string();
        let desk_key = format!("{}:{desk_id}", super::agent::AGY);
        assert!(d.is_started(&d.lock_inner(), &desk_key));
        assert!(runs_with(&runs).is_empty(), "desktop start must not spawn agy CLI");

        // 2. Simulate the desktop conversation going offline (idle pruning removes it from `live`, keeping `sessions`).
        {
            let mut g = d.lock_inner();
            let l = g.live.remove(&desk_key).expect("was live");
            let r = super::super::sessions::remembered(&l, util::now_ms());
            g.store.upsert_session(&r).unwrap();
        }

        // 3. With sidecar connected, a direct stage revision message to the offline daemon-started Desktop AGY session
        //    must wake it via `Event::AgyDeliver` rather than spawning `agy --conversation <desk_id>`.
        let rev1 = from("bob", &desk_name, "revise stage-1 after decision", None);
        d.receive(bob.public(), rev1.clone()).unwrap();
        let deliver_frame = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
        let Event::AgyDeliver { conversation_id, ids, text, .. } = serde_json::from_str(&deliver_frame).unwrap() else {
            panic!("expected Event::AgyDeliver, got {deliver_frame}");
        };
        assert_eq!(conversation_id, desk_id);
        assert_eq!(ids, std::slice::from_ref(&rev1.id));
        assert!(text.contains("revise stage-1 after decision"), "{text}");
        assert!(runs_with(&runs).is_empty(), "offline desktop AGY resume must not spawn agy CLI");

        // 4. With sidecar disconnected, a follow-up to the offline Desktop-owned AGY session lands cleanly in `inbox`
        //    without spawning `agy --conversation <desk_id>`, and manual `inbox_start` starts a fresh CLI session.
        {
            let mut g = d.lock_inner();
            g.live.remove(&desk_key);
            g.agy_sidecar = None;
        }
        d.conns.lock().unwrap().remove(&99);

        let rev2 = from("bob", &desk_name, "revise while desktop is closed", Some(&first.id));
        d.receive(bob.public(), rev2.clone()).unwrap();
        let in_inbox = once(&d, &rev2.id, |r| r.status == "inbox").await;
        assert_eq!(in_inbox.route_reason_code.as_deref(), Some("session_resume_failed"));
        assert!(runs_with(&runs).is_empty(), "disconnected desktop AGY must not spawn doomed CLI resume");

        d.inbox_start(&rev2.id).await.unwrap();
        let handed = once(&d, &rev2.id, |r| r.status == "handed_to_session").await;
        ended(&d).await;
        assert_eq!(handed.route_reason_code.as_deref(), Some("manual_new_session"));
        let cli_runs = runs_with(&runs);
        assert_eq!(cli_runs.len(), 1);
        assert!(!cli_runs[0].iter().any(|a| a == "--conversation"), "must start fresh CLI session: {cli_runs:?}");

        let _ = std::fs::remove_dir_all(project.parent().unwrap());
    }
}
