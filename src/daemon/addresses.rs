//! Keeps the address files (`crate::address_files`) in step with the picks: added, taken out and renamed as teammates,
//! their machines (those that take messages as a whole, `crate::device`), projects and sessions come and go; gone from every project's folder for Codex when Codex no longer runs our prompt
//! hook, from every project's folder for Claude's desktop app when the app isn't on this machine (only macOS's is
//! looked for), from those and Claude Code's skills folder when Claude Code runs neither our prompt hook nor our
//! plugin, and from all of them when this machine leaves the team.

use super::{Daemon, log};
use crate::{address_files, at::Pick};
use std::{sync::Arc, time::Duration};

/// How often the picks are looked at again. Codex lists files as they were when its search started, Claude Code looks
/// at its skills folder again when something in it changes, and Claude's desktop app at what git tracks every so
/// often, so a little later is as good as at once.
const EVERY: Duration = Duration::from_secs(15);
/// How long which folders get Codex's files (`address_files::for_codex`, which walks each folder for its links) is
/// gone by, while the folders are the same ones.
const CODEX_FOLDERS_FOR: Duration = Duration::from_secs(300);

impl Daemon {
    pub(super) async fn address_files_loop(self: Arc<Self>) {
        let mut said: Vec<String> = Vec::new();
        // The folders last looked at, when, and those of them that got Codex's files.
        let mut codex_folders: Option<(Vec<std::path::PathBuf>, std::time::Instant, Vec<std::path::PathBuf>)> = None;
        // (Kept only while Codex wants its files: none then, and looked at afresh when it does again.)
        loop {
            tokio::select! {
                _ = tokio::time::sleep(EVERY) => {}
                _ = self.address_notify.notified() => {}
            }
            let Some((picks, codex, claude, agy)) = self.address_picks().await else { continue };
            let cfg = self.cfg();
            let cached = codex_folders.take();
            let done = tokio::task::spawn_blocking(move || {
                let all =
                    if picks.is_empty() || !(codex || claude) { Vec::new() } else { address_files::folders(&cfg) };
                // Claude's desktop app's folders only where the app is: Claude Code in a terminal alone lists the
                // skills folder's. Ones placed before go when it isn't (`address_files::sync`).
                let app = claude && crate::setup::desktop::app(&["Claude.app"]).is_some();
                // Codex's, never one another reaches (`for_codex`): a person is one row in its `@`. Looked at again
                // when the folders change, and every few minutes (a link made meanwhile).
                let chosen = match cached {
                    _ if !codex => None,
                    Some((was, at, chosen)) if was == all && at.elapsed() < CODEX_FOLDERS_FOR => {
                        Some((was, at, chosen))
                    }
                    _ => Some((all.clone(), std::time::Instant::now(), address_files::for_codex(&all))),
                };
                let folders = chosen.as_ref().map(|(.., c)| c.clone()).unwrap_or_default();
                let desktop = if app { all } else { Vec::new() };
                let skills = claude.then(address_files::claude_skills);
                let seen = crate::at::Seen::new();
                let manifest = address_files::manifest_path();
                let s = address_files::sync_for(
                    &manifest,
                    &folders,
                    &desktop,
                    skills.as_deref(),
                    !agy,
                    &picks,
                    &seen.files(),
                );
                // Their names, so one that goes is told to be gone when a prompt names it, and isn't given to another
                // address for a while (`at::Seen`).
                seen.note(&picks);
                let claude =
                    if skills.is_some() && !picks.is_empty() { " and in Claude Code's skills folder" } else { "" };
                let projects = match (folders.is_empty(), desktop.is_empty()) {
                    (false, false) => "Codex's and Claude's desktop app's",
                    (false, true) => "Codex's",
                    _ => "Claude's desktop app's",
                };
                (s, picks.len(), folders.len().max(desktop.len()), projects, claude, chosen)
            })
            .await;
            let Ok((s, picks, folders, projects, claude, chosen)) = done else { continue };
            codex_folders = chosen;
            if s.changed {
                log(&format!(
                    "address files for @: {picks}, in each of {folders} project folders ({projects}){claude}"
                ));
            }
            // A problem that stays is said once.
            if s.problems != said {
                for p in &s.problems {
                    log(p);
                }
                said = s.problems;
            }
        }
    }

    /// The picks to keep address files for, and whether Codex/AGY (`codex`), Claude Code (`claude`), or AGY (`agy`)
    /// want them (each runs our prompt hook, or for Claude Code our plugin, which is what sends a prompt naming one):
    /// none outside a team, or while none does. Unknown while the network, which says what teammates have, isn't up.
    async fn address_picks(self: &Arc<Self>) -> Option<(Vec<Pick>, bool, bool, bool)> {
        let wanted = || (address_files::wanted(), address_files::claude_wanted(), address_files::agy_wanted());
        let (codex, claude, agy) = tokio::task::spawn_blocking(wanted).await.unwrap_or((false, false, false));
        if !(codex || claude) || self.team_state().is_none() {
            return Some((Vec::new(), codex, claude, agy));
        }
        self.net()?;
        let dir = self.who(None, None, true).await.ok()?;
        Some((crate::at::picks(&dir), codex, claude, agy))
    }
}
