//! Registered projects, as the daemon keeps them: the config file is read again when it changes, so registering one
//! needs no restart. Registering from an agent's shell waits for the person to approve it in a pop-up, so a teammate's
//! message can't talk an agent into putting a folder on the network.

use super::{
    Daemon, Inner, Live, Off, ask, log,
    sessions::{Said, remembered},
};
use crate::{
    CLI,
    config::{self, Config, Project},
    hosts::agent,
    proto::{CONFIRM_SECS, ProjectSaved},
    store::Remembered,
    util,
};
use anyhow::{Result, anyhow, bail};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, SystemTime},
};

/// How often the config file is checked for changes.
const CONFIG_EVERY: Duration = Duration::from_secs(2);

/// The person's own terminal (`<you>/terminal`): projects are about agent sessions, and outside them it goes by no folder.
pub(super) fn is_terminal(key: &str) -> bool {
    key == "cli:terminal"
}

/// Where the sessions kept off the network are kept, with their folders: a restart forgets none of them.
const OFF_KEY: &str = "sessions-off";

/// A session kept off as saved: as it was, or (saved before turns were) only its folders.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Saved {
    Off(Off),
    Folders(Vec<String>),
}

/// The sessions kept off when this daemon last ran, as `cfg` still keeps them (a folder of theirs outside its projects),
/// mid-turn as they were: until a turn is over, no call naming no session is taken for another session (`attach`).
pub(super) fn saved_off(
    store: &crate::store::Store,
    cfg: &Config,
    no_project: Option<&std::path::Path>,
) -> HashMap<String, Off> {
    let saved: HashMap<String, Saved> =
        store.get(OFF_KEY).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let now = util::now_ms();
    let no_project = no_project.map(config::real);
    let outside = |d: &str| {
        cfg.unregistered(d)
            && no_project.as_ref().is_none_or(|np| config::real(std::path::Path::new(&config::expand_home(d))) != *np)
    };
    saved
        .into_iter()
        .map(|(k, s)| match s {
            Saved::Off(o) => (k, o),
            // Whether it is mid-turn isn't known: as if it were.
            Saved::Folders(folders) => (k, Off { busy: true, at: now, folders }),
        })
        .filter(|(_, o)| o.folders.is_empty() || o.folders.iter().any(|d| outside(d)))
        .collect()
}

/// Keeps the sessions kept off now, and their turns, for the next start.
pub(super) fn save_off(g: &Inner) {
    if let Err(e) = g.store.set(OFF_KEY, &serde_json::to_string(&g.off).expect("sessions off serialize")) {
        log(&format!("keeping the sessions kept off the network: {e:#}"));
    }
}

impl Daemon {
    /// The config as it is now.
    pub(super) fn cfg(&self) -> Arc<Config> {
        self.cfg.read().unwrap().clone()
    }

    /// The isolated empty workspace folder for projectless desk receptions on this machine.
    pub(super) fn no_project_dir(&self) -> std::path::PathBuf {
        self.state.no_project()
    }

    /// Whether `path` points to this machine's built-in projectless workspace folder.
    pub(super) fn is_no_project_path(&self, path: &str) -> bool {
        let expanded = config::expand_home(path);
        config::real(std::path::Path::new(&expanded)) == config::real(&self.no_project_dir())
    }

    /// The built-in projectless workspace represented as a synthetic project (never saved to config or advertised).
    pub(super) fn no_project(&self) -> Project {
        let path = config::real(&self.no_project_dir()).to_string_lossy().into_owned();
        Project::no_project(path)
    }

    /// Ensures the built-in projectless workspace folder exists with private permissions and returns its canonical path.
    pub(super) fn ensure_no_project_dir(&self) -> Result<String> {
        let dir = self.no_project_dir();
        crate::paths::ensure_private_dir(&dir)?;
        Ok(config::real(&dir).to_string_lossy().into_owned())
    }

    /// Whether this machine has at least one valid registered project.
    pub(super) fn has_registered_projects(&self) -> bool {
        let cfg = self.cfg();
        let odd = cfg.odd_projects();
        cfg.projects.iter().any(|p| !odd.contains(&p))
    }

    /// Whether a session working in `cwd` is admitted on the network: inside a registered project, or inside this
    /// machine's built-in projectless workspace (never on a headless node).
    pub(super) fn folder_admitted(&self, cwd: &str) -> bool {
        !self.cfg().unregistered(cwd) || (!self.headless && self.is_no_project_path(cwd))
    }

    /// Whether `dir` belongs to `p`: registered project folders, or the built-in projectless folder for `NO_PROJECT_NAME`.
    pub(super) fn holds_project(&self, p: &Project, dir: &str) -> bool {
        if p.is_no_project() { !self.headless && self.is_no_project_path(dir) } else { self.cfg().holds(p, dir) }
    }

    /// The project a session working in `cwd` (with extra `dirs`) belongs to: its registered project, or the built-in
    /// projectless workspace when all of its folders are that workspace.
    pub(super) fn project_for_cwd(&self, cwd: &str, dirs: &[String]) -> Option<Project> {
        if let Some(p) = self.cfg().project_of(cwd, dirs) {
            return Some(p.clone());
        }
        (!self.headless && self.is_no_project_path(cwd) && dirs.iter().all(|d| self.is_no_project_path(d)))
            .then(|| self.no_project())
    }

    /// Whether the session `key`, working in `cwd`, stays off the network: no registered project holds its folder.
    pub(super) fn off_network(&self, key: &str, cwd: &str) -> bool {
        !is_terminal(key) && !self.folder_admitted(cwd)
    }

    /// The one rule for who is on the network: the person's terminal; any other session only while nothing keeps it
    /// off (its hooks, or its project going while it was connected) and every folder it works in, `cwd` and `dirs`, is
    /// in a registered project (or this machine's built-in projectless workspace).
    pub(super) fn admits(&self, g: &Inner, key: &str, cwd: &str, dirs: &[String]) -> bool {
        if is_terminal(key) {
            return true;
        }
        !g.off.contains_key(key)
            && !g.parked.contains_key(key)
            && std::iter::once(cwd).chain(dirs.iter().map(String::as_str)).all(|d| self.folder_admitted(d))
    }

    /// Whether the session `key` is one this machine keeps off the network: live ones aren't; any other is by `admits`
    /// with what this machine last knew of it. One never heard of isn't (an agent's shell Reason Network doesn't know
    /// goes by its folder, as the CLI checks).
    pub(super) fn left_out(&self, key: &str) -> Result<bool> {
        let g = self.lock_inner();
        if g.live.contains_key(key) {
            return Ok(false);
        }
        if g.off.contains_key(key) || g.parked.contains_key(key) {
            return Ok(true);
        }
        Ok(g.store.session_by_key(key)?.is_some_and(|r| self.kept_off(&g, &r)))
    }

    /// Whether a session this machine remembers (gone for now) stays off the network, by `admits` with its saved
    /// folders.
    pub(super) fn kept_off(&self, g: &Inner, r: &Remembered) -> bool {
        !self.admits(g, &r.key, &r.cwd, &r.dirs)
    }

    /// Reads the config file again whenever it changes. What is read per call (the projects, `inbound`, `share_paths`)
    /// applies at once; the rest at the next start.
    pub(super) async fn config_loop(self: Arc<Self>) {
        let mut seen = stamp(&self.state.config());
        loop {
            tokio::time::sleep(CONFIG_EVERY).await;
            if self.retired.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let now = stamp(&self.state.config());
            if now != seen {
                seen = now;
                self.reload_config();
            }
        }
    }

    /// Takes up the config file as it is. One that doesn't parse puts no project on the network until it is fixed.
    pub(super) fn reload_config(&self) {
        let read = Config::load_at(&self.state.config());
        let valid = read.is_ok();
        let cfg = read.unwrap_or_else(|e| {
            log(&format!(
                "{} doesn't parse, so no project is on the network until it is fixed: {e}",
                self.state.config().display()
            ));
            Config::closed()
        });
        self.set_config_from_disk(cfg, valid);
    }

    /// Puts `cfg` in place. Sessions with a folder no registered project holds any more leave the network at once;
    /// connected ones come back when all of theirs are registered again (others with their next hook or tool call).
    pub(super) fn set_config(&self, cfg: Config) {
        self.set_config_from_disk(cfg, true);
    }

    fn set_config_from_disk(&self, mut cfg: Config, valid: bool) {
        cfg.headless = self.headless;
        let cfg = cfg.for_daemon();
        let mut g = self.lock_inner();
        if self.ensure_active().is_err() {
            return;
        }
        if valid
            && !self.headless
            && let Err(e) = self.sync_lead_projects(&cfg)
        {
            log(&format!("Lead project view could not be updated: {e:#}"));
        }
        *self.cfg.write().unwrap() = Arc::new(cfg);
        let outside = |l: &Live| std::iter::once(&l.reg.cwd).chain(&l.dirs).any(|d| !self.folder_admitted(d));
        let now = util::now_ms();
        let out: Vec<String> =
            g.live.iter().filter(|(k, l)| !is_terminal(k) && outside(l)).map(|(k, _)| k.clone()).collect();
        for key in out {
            let Some(l) = g.live.remove(&key) else { continue };
            let _ = g.store.touch_session(&l.name, now);
            log(&format!("session {} left: a folder of its isn't registered any more", self.addr(&l.name)));
            // A session of an agent that shares its MCP server is kept out as its hooks would keep it, mid-turn if it
            // was busy, so a call from it isn't handed another session's identity before its next hook.
            if agent::multiplexed(&l.reg.agent)
                && let Some(at) = l.last_hook
            {
                let busy = l.status.as_ref().is_some_and(|(s, _)| s == "busy");
                let folders = std::iter::once(&l.reg.cwd).chain(&l.dirs).cloned().collect();
                g.off.insert(key.clone(), Off { busy, at, folders });
            }
            // Its MCP server takes it for registered, and won't register it again.
            if l.conn.is_some() {
                g.parked.insert(key, l);
            }
        }
        // Kept off only while a folder of theirs is outside the projects.
        g.off.retain(|_, o| o.folders.is_empty() || o.folders.iter().any(|d| !self.folder_admitted(d)));
        save_off(&g);
        let back: Vec<String> = g.parked.iter().filter(|(_, l)| !outside(l)).map(|(k, _)| k.clone()).collect();
        let back: Vec<(String, Live)> = back.into_iter().filter_map(|k| g.parked.remove(&k).map(|l| (k, l))).collect();
        drop(g);
        for (key, l) in back {
            match self.register_quiet(l.conn, l.reg.clone(), l.git.clone(), Said::Hooks(l.dirs.clone())) {
                // As it was: what its hooks said.
                Ok(_) => {
                    let mut g = self.lock_inner();
                    let g = &mut *g;
                    if let Some(n) = g.live.get_mut(&key) {
                        (n.last_hook, n.hooked, n.status, n.transcript) =
                            (l.last_hook, l.hooked, l.status, l.transcript);
                        (n.doing, n.push_failed) = (l.doing, l.push_failed);
                        let _ = g.store.upsert_session(&remembered(n, util::now_ms()));
                    }
                }
                // Set aside still, while its connection lasts.
                Err(e) => {
                    log(&format!("session {key} not back on the network: {e:#}"));
                    let mut g = self.lock_inner();
                    if l.conn.is_some_and(|c| self.conns.lock().unwrap().contains_key(&c)) {
                        g.parked.insert(key, l);
                    }
                }
            }
        }
        self.presence_changed();
    }

    /// Registers the project folder `path` is in (`project add`), or gives one registered already the name or
    /// description given. With `confirm`, asked from an agent's shell, a new one waits for the person to approve it.
    pub(super) async fn add_project(
        &self,
        path: &str,
        name: Option<&str>,
        description: Option<&str>,
        confirm: bool,
        agent: Option<&str>,
    ) -> Result<ProjectSaved> {
        let cfg = Config::load_at(&self.state.config())
            .map_err(|e| anyhow!("fix {} first: {e}", self.state.config().display()))?;
        let (project, new) = cfg.plan_project(path, name, description, false)?;
        self.register_project(&cfg, path, project, new, confirm, agent, None, None, None, false).await
    }

    /// Saves `project`, planned from the folder `path` against `cfg` (`new`: not registered there yet), unless it is
    /// as it was: every way of registering or changing one comes here. With `confirm`, a new one waits for the person
    /// to approve it. `new_session`, `new_session_agent` and `auto_answer` (whether its receptions answer by
    /// themselves, `[lead] answer_off`), when set, are written in that same edit, so a rename and the switch land
    /// together.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn register_project(
        &self,
        cfg: &Config,
        path: &str,
        project: Project,
        new: bool,
        confirm: bool,
        agent: Option<&str>,
        new_session: Option<bool>,
        new_session_agent: Option<&str>,
        auto_answer: Option<bool>,
        create_only: bool,
    ) -> Result<ProjectSaved> {
        if cfg.projects.contains(&project) {
            // No rename. The switches, when this call sets them, are the only writes.
            if new_session.is_some() || new_session_agent.is_some() {
                config::set_project_new_session_at(
                    &self.state.config(),
                    &project.name(),
                    None,
                    new_session,
                    new_session_agent,
                )?;
            }
            if let Some(answers) = auto_answer {
                config::set_project_answer_at(&self.state.config(), &project.name(), answers)?;
            }
            self.reload_config();
            return Ok(ProjectSaved {
                project,
                state: "unchanged".into(),
                new_session: None,
                new_session_agent: None,
                auto_answer: None,
                note: None,
                revision: None,
            });
        }
        // Another machine of mine may have one of the same name: both are on the network, told apart by their machines.
        let note = self.same_name_note(&project.name());
        if new && confirm {
            let wide = config::project_folder(path).is_ok_and(|f| config::holds_home(&f));
            self.confirm_project(&project, wide, agent).await?;
        }
        // One write either way: a rename moves `[new_session]` and `[lead] answer_off` with the project, and a switch
        // set here goes with it.
        if new_session.is_none() && new_session_agent.is_none() && auto_answer.is_none() && !create_only {
            config::save_project_at(&self.state.config(), &project)?;
        } else {
            config::save_project_with_at(
                &self.state.config(),
                &project,
                new_session,
                new_session_agent,
                auto_answer,
                create_only,
            )?;
        }
        self.reload_config();
        if !cfg!(test) {
            let dirs: Vec<String> = project.folder_paths().map(str::to_string).collect();
            if let Err(e) = crate::setup::ensure_codex_trusted_dirs(&dirs) {
                super::log(&format!("syncing Codex trusted dirs for {}: {e:#}", project.name()));
            }
        }
        Ok(ProjectSaved {
            project,
            state: if new { "added" } else { "updated" }.into(),
            new_session: None,
            new_session_agent: None,
            auto_answer: None,
            note,
            revision: None,
        })
    }

    /// What to tell the person registering a project called `name` where another machine of theirs has one of that
    /// name: teammates see each with its machine now (`person-name@machine`), the other machine's too, and the name
    /// alone names neither (a send by it is refused, listing both). None where no other machine of theirs has one.
    pub(super) fn same_name_note(&self, name: &str) -> Option<String> {
        let mut machines: Vec<String> =
            self.my_projects_elsewhere().into_iter().filter(|(n, _)| n == name).map(|(_, m)| m).collect();
        machines.sort();
        machines.dedup();
        if machines.is_empty() {
            return None;
        }
        let (person, here) = (&self.person, &self.machine);
        let there: Vec<String> = machines.iter().map(|m| format!("@{person}-{name}@{m}")).collect();
        Some(self.lang().pick(
            format!(
                "你在 {} 上也有项目 {name}：这台电脑上的这个会显示成 @{person}-{name}@{here}，那边的也跟着带上机器名（{}）；\
                 原来的 @{person}-{name} 不再只指一个项目，再用它发送会提示从中选一个",
                machines.join("、"),
                there.join("、")
            ),
            format!(
                "You also have project {name} on {}: this machine's appears as @{person}-{name}@{here} and the other(s) include their machine name ({}). \
                 @{person}-{name} is now ambiguous and will prompt to pick one.",
                machines.join(", "),
                there.join(", ")
            ),
        ))
    }

    /// The projects my other machines show teammates: their names, and each one's machine.
    fn my_projects_elsewhere(&self) -> Vec<(String, String)> {
        #[cfg(test)]
        if let Some(theirs) = self.elsewhere.lock().unwrap().clone() {
            return theirs;
        }
        let (Some(net), Some(team)) = (self.net(), self.team_state()) else { return Vec::new() };
        net.remotes()
            .into_iter()
            .filter_map(|(id, r)| team.member(&id).filter(|m| m.person == self.person).map(|m| (m.machine.clone(), r)))
            .flat_map(|(machine, r)| {
                r.presence.sessions.into_iter().filter(|s| s.sessions.is_some()).map(move |s| (s.name, machine.clone()))
            })
            .collect()
    }

    /// Takes the project off the network. Desktop, CLI and hosted callers hold `project_actions` for the edit.
    pub(super) fn remove_project(&self, what: &str) -> Result<Project> {
        let p = config::remove_project_at(&self.state.config(), what)?;
        self.reload_config();
        Ok(p)
    }

    /// Asks the person, with a pop-up, to approve registering `p` (`wide`: it holds the home folder); an error unless
    /// they do.
    async fn confirm_project(&self, p: &Project, wide: bool, agent: Option<&str>) -> Result<()> {
        let who = match agent.map(|a| util::one_line(a, 40)).filter(|a| !a.is_empty()) {
            Some(a) => format!("Your agent ({a})"),
            None => "An agent".into(),
        };
        let mut question = format!(
            "{who} asks to put {} on {} as {}: teammates will see it, and their agents can message its \
             sessions.",
            p.path,
            crate::BRAND,
            p.name()
        );
        if wide {
            question.push_str(
                " It holds your home folder: every folder in it that isn't a project of its own goes on the network too.",
            );
        }
        let in_terminal = || format!("ask your user to run `{CLI} project add` in a terminal instead");
        let cmd = ask::dialog("Register a project?", "", &question)
            .ok_or_else(|| anyhow!("{} has no screen to approve this on: {}", self.machine, in_terminal()))?;
        let answer = match tokio::time::timeout(Duration::from_secs(CONFIRM_SECS), ask::show(cmd)).await {
            Ok(Ok(out)) => ask::parse(&out).0,
            Ok(Err(e)) => bail!("couldn't ask {} with a pop-up ({e}): {}", self.person, in_terminal()),
            Err(_) => ask::Answer::Unanswered,
        };
        match answer {
            ask::Answer::Approved(_) => Ok(()),
            ask::Answer::Denied(_) => bail!("{} said no: {} stays off the network", self.person, p.path),
            _ => bail!("{} didn't answer: {} stays off the network", self.person, p.path),
        }
    }
}

/// When the config file last changed, and its size: a change to either is a change to the file.
fn stamp(path: &std::path::Path) -> Option<(Option<SystemTime>, u64)> {
    std::fs::metadata(path).ok().map(|m| (m.modified().ok(), m.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{git::GitInfo, proto::*};

    fn registered(paths: &[&str]) -> Config {
        let projects = paths.iter().map(|p| Project::at(p.to_string())).collect();
        Config { projects, ..Config::default() }
    }

    fn reg(key: &str, agent: &str, cwd: &str) -> SessionReg {
        SessionReg { agent: agent.into(), ..SessionReg::at(key, cwd) }
    }

    #[tokio::test]
    async fn a_session_leaves_when_its_project_does_and_comes_back_with_it() {
        let d = Arc::new(super::super::test_daemon(registered(&["/work/api", "/work/web"])));
        d.register(Some(1), reg("codex:1", "codex", "/work/api/src"), GitInfo::default()).unwrap();
        d.register(Some(2), reg("claude-code:2", agent::CLAUDE_CODE, "/work/web"), GitInfo::default()).unwrap();
        let call = HookCall {
            agent: "cursor".into(),
            event: "prompt".into(),
            session_id: "3".into(),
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
        assert!(d.hook(call.clone()).await.unwrap().address.is_some());
        // No restart: the config changes under it.
        d.set_config(registered(&["/work/web"]));
        let live = |d: &Daemon| {
            let mut k: Vec<String> = d.inner.lock().unwrap().live.keys().cloned().collect();
            k.sort();
            k
        };
        assert_eq!(live(&d), ["claude-code:2"]);
        // The Cursor session was mid-turn: a call naming no session can't be handed another's identity meanwhile.
        assert_eq!(d.attach("cursor", "/work/web").unwrap_err().to_string(), config::BUSY_OFF);
        assert!(d.register(Some(1), reg("codex:1", "codex", "/work/api"), GitInfo::default()).is_err());
        let listed = d.who(None, None, true).await.unwrap().sessions;
        let sessions: Vec<&str> = listed.iter().filter(|s| s.sessions.is_none()).map(|s| s.name.as_str()).collect();
        assert_eq!(sessions, ["web-claude"]);
        // Registered again: the connected one comes back at once, the one known through hooks with its next hook.
        d.set_config(registered(&["/work/web", "/work"]));
        assert_eq!(live(&d), ["claude-code:2", "codex:1"]);
        assert_eq!(d.inner.lock().unwrap().live["codex:1"].name, "src-codex");
        assert!(d.hook(call).await.unwrap().address.is_some());
        assert_eq!(live(&d), ["claude-code:2", "codex:1", "cursor:3"]);
        // A connection that closes takes its session with it, even one set aside.
        d.set_config(registered(&["/work/web"]));
        d.drop_conn(1);
        d.set_config(registered(&["/work/web", "/work"]));
        assert!(!d.inner.lock().unwrap().live.contains_key("codex:1"));
    }

    #[tokio::test]
    async fn a_session_with_several_folders_goes_with_any_of_them_and_comes_back_connected() {
        let d = Arc::new(super::super::test_daemon(registered(&["/work/a", "/work/b"])));
        // A Cursor window on two folders, its MCP server connected too.
        let call = HookCall {
            agent: "cursor".into(),
            event: "prompt".into(),
            session_id: "w".into(),
            cwd: Some("/work/a".into()),
            pid: None,
            mail: true,
            transcript: None,
            doing: None,
            name: None,
            dirs: vec!["/work/b".into()],
            from_host: true,
            bubbles: Vec::new(),
            typed: false,
        };
        assert!(d.hook(call).await.unwrap().address.is_some());
        d.register(Some(7), reg("cursor:w", "cursor", "/"), GitInfo::default()).unwrap();
        // Its second folder taken off: it goes, though it works in the first, and isn't even an offline address.
        d.set_config(registered(&["/work/a"]));
        assert!(!d.inner.lock().unwrap().live.contains_key("cursor:w"));
        let offline = |d: Arc<Daemon>| async move {
            d.who(None, None, true).await.unwrap().sessions.into_iter().any(|s| s.name == "a-cursor")
        };
        assert!(!offline(d.clone()).await);
        let bob = crate::daemon::test_team(&d);
        let to_it = Message::plain("bob/web", format!("{}/a-cursor", d.person), "still there?");
        assert_eq!(d.receive(bob.public(), to_it).unwrap().0, "refused");
        // Its folders are kept with it: nothing held in memory (gone with a restart) is needed for that.
        let (off, parked) = {
            let mut g = d.inner.lock().unwrap();
            (g.off.remove("cursor:w"), g.parked.remove("cursor:w"))
        };
        assert!(!offline(d.clone()).await && !d.who(Some("cursor:w".into()), None, false).await.is_ok());
        let mut g = d.inner.lock().unwrap();
        g.off.insert("cursor:w".into(), off.unwrap());
        g.parked.insert("cursor:w".into(), parked.unwrap());
        drop(g);
        // Both registered again: back at once, still connected, as its hooks left it.
        d.set_config(registered(&["/work/a", "/work/b"]));
        let g = d.inner.lock().unwrap();
        let l = &g.live["cursor:w"];
        assert_eq!((l.conn, l.dirs.as_slice(), l.reg.cwd.as_str()), (Some(7), &["/work/b".to_string()][..], "/work/a"));
        assert!(l.last_hook.is_some() && !g.off.contains_key("cursor:w") && g.parked.is_empty());
    }

    #[tokio::test]
    async fn a_session_goes_by_the_folder_its_hooks_give_not_the_one_its_mcp_server_ran_in() {
        let d = Arc::new(super::super::test_daemon(registered(&["/work/a", "/work/b"])));
        // Codex's shared MCP server registers the session from A before its hooks run; the first hook says B.
        d.register(Some(1), reg("codex:t", "codex", "/work/a"), GitInfo::default()).unwrap();
        let call = HookCall {
            agent: "codex".into(),
            event: "prompt".into(),
            session_id: "t".into(),
            cwd: Some("/work/b".into()),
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
        {
            let g = d.inner.lock().unwrap();
            let l = &g.live["codex:t"];
            assert_eq!((l.reg.cwd.as_str(), l.dirs.len()), ("/work/b", 0));
            assert_eq!(g.store.session_by_key("codex:t").unwrap().unwrap().cwd, "/work/b");
        }
        // A taken off: the session in B stays, and its calls go through.
        d.set_config(registered(&["/work/b"]));
        assert!(d.inner.lock().unwrap().live.contains_key("codex:t"));
        assert!(d.who(Some("codex:t".into()), None, false).await.is_ok());
    }

    fn hook_call(agent: &str, id: &str, cwd: &str, dirs: &[&str]) -> HookCall {
        HookCall {
            agent: agent.into(),
            event: "prompt".into(),
            session_id: id.into(),
            cwd: Some(cwd.into()),
            pid: None,
            mail: true,
            transcript: None,
            doing: None,
            name: None,
            dirs: dirs.iter().map(|d| d.to_string()).collect(),
            from_host: true,
            bubbles: Vec::new(),
            typed: false,
        }
    }

    /// A daemon on the database in `dir`, as one starting there would be.
    fn daemon_at(dir: &std::path::Path, cfg: Config) -> Arc<Daemon> {
        let store = crate::store::Store::open(&dir.join("network.db"), dir.join("inbox")).unwrap();
        Arc::new(Daemon::with(cfg, store, iroh::SecretKey::generate()).unwrap())
    }

    #[tokio::test]
    async fn a_restart_keeps_what_hooks_said_against_a_registration_an_mcp_server_replays() {
        let dir = std::env::temp_dir().join(format!("reason-network-restart-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let d = daemon_at(&dir, registered(&["/work/a", "/work/b", "/work/c"]));
        // Codex's MCP server registers its session from A; its hooks say it works in B, with C open too.
        let mcp = reg("codex:t", "codex", "/work/a");
        d.register(Some(1), mcp.clone(), GitInfo::default()).unwrap();
        d.hook(hook_call("codex", "t", "/work/b", &["/work/c"])).await.unwrap();
        // One its hooks moved out of the projects after it was on the network, and one they never let on.
        d.hook(hook_call("codex", "v", "/work/a", &[])).await.unwrap();
        assert!(d.hook(hook_call("codex", "v", "/work/x", &[])).await.is_err());
        assert!(d.hook(hook_call("codex", "u", "/work/x", &[])).await.is_err());
        drop(d);

        // B taken off while it was down; A and C still registered. The MCP servers reconnect and replay what they
        // registered, in A: nothing gets on by that.
        let d = daemon_at(&dir, registered(&["/work/a", "/work/c"]));
        for key in ["codex:t", "codex:v", "codex:u"] {
            let e = d.register(Some(1), reg(key, "codex", "/work/a"), GitInfo::default()).unwrap_err();
            assert!(e.to_string().starts_with(config::NOT_REGISTERED), "{key}: {e}");
            assert!(d.who(Some(key.into()), None, false).await.is_err(), "{key}");
        }
        assert!(d.who(None, None, true).await.unwrap().sessions.iter().all(|s| !s.name.ends_with("-codex")));
        let kept = d.inner.lock().unwrap().store.session_by_key("codex:t").unwrap().unwrap();
        assert_eq!((kept.cwd.as_str(), kept.dirs.as_slice()), ("/work/b", &["/work/c".to_string()][..]));
        drop(d);

        // All its folders registered again: the same replay brings it back where its hooks said, with C, not in A.
        let d = daemon_at(&dir, registered(&["/work/b", "/work/c"]));
        d.register(Some(1), mcp, GitInfo::default()).unwrap();
        let g = d.inner.lock().unwrap();
        let l = &g.live["codex:t"];
        assert_eq!((l.reg.cwd.as_str(), l.dirs.as_slice()), ("/work/b", &["/work/c".to_string()][..]));
        drop(g);
        drop(d);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_session_set_aside_comes_back_on_its_hooks_word_with_its_connection() {
        let d = Arc::new(super::super::test_daemon(registered(&["/work/a", "/work/b"])));
        // Registered by its MCP server from A, before its hooks run; A taken off sets it aside.
        d.register(Some(3), reg("codex:p", "codex", "/work/a"), GitInfo::default()).unwrap();
        d.set_config(registered(&["/work/b"]));
        assert!(d.inner.lock().unwrap().parked.contains_key("codex:p"));
        // A guess (its MCP server registering again) doesn't bring it back; its hooks saying it works in B do.
        assert!(d.register(Some(3), reg("codex:p", "codex", "/work/b"), GitInfo::default()).is_err());
        d.hook(hook_call("codex", "p", "/work/b", &[])).await.unwrap();
        let g = d.inner.lock().unwrap();
        let l = &g.live["codex:p"];
        assert_eq!((l.conn, l.reg.cwd.as_str()), (Some(3), "/work/b"));
        assert!(g.parked.is_empty());
    }

    #[tokio::test]
    async fn a_session_kept_off_sees_no_directory_even_by_the_key_its_client_kept() {
        let d = Arc::new(super::super::test_daemon(registered(&["/work/api"])));
        // Codex's MCP server registers its session before its hooks run.
        d.register(Some(1), reg("codex:t", "codex", "/work/api"), GitInfo::default()).unwrap();
        assert!(d.who(Some("codex:t".into()), None, false).await.is_ok());
        d.set_config(registered(&["/work/web"]));
        let e = d.who(Some("codex:t".into()), None, false).await.unwrap_err();
        assert!(e.to_string().starts_with(config::NOT_REGISTERED), "{e}");
        // Its connection gone too: it is remembered in a folder no project holds.
        d.drop_conn(1);
        assert!(d.who(Some("codex:t".into()), None, false).await.is_err());
        // A person's terminal names no session; one never heard of goes by its folder, which the CLI checks.
        assert!(d.who(None, None, false).await.is_ok());
        assert!(d.who(Some("claude-code:new".into()), None, false).await.is_ok());
    }

    #[tokio::test]
    async fn the_terminal_goes_by_no_project_and_reasons_cloud_sessions_by_the_home_folder() {
        let d = Arc::new(super::super::test_daemon_as_is(Config::default()));
        let terminal = SessionReg { name: Some("terminal".into()), ..reg("cli:terminal", "cli", "/") };
        let r = d.register(None, terminal, GitInfo::default()).unwrap();
        assert!(r.address.ends_with("/terminal"), "{}", r.address);
        let e = d.register(None, reg("cli:agent", "cli", "/work/api"), GitInfo::default()).unwrap_err();
        assert!(e.to_string().starts_with(config::NOT_REGISTERED), "{e}");
        assert!(d.register(None, reg("reason:abc", "reason", "~"), GitInfo::default()).is_err());
        d.set_config(registered(&["~"]));
        assert!(d.register(None, reg("reason:abc", "reason", "~"), GitInfo::default()).is_ok());
        d.set_config(Config::default());
        let g = d.inner.lock().unwrap();
        assert!(g.live.contains_key("cli:terminal") && !g.live.contains_key("reason:abc"));
    }
}
