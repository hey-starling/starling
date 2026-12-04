//! Which sessions are a project's: those working in its folder, in the main checkout or in any of the repository's
//! worktrees (`config::project_for` decides, as it does for messages), and in worktrees removed since. Those last ones
//! `project_for` can no longer place (there is no `.git` left to read), so the worktrees seen are kept, each with the
//! main checkout it belonged to, in a file of their own: a session in one of them still goes where that folder would
//! be in the main checkout. A folder no record places is in no project: never guessed into one by its name.

use super::Roots;
use crate::{
    config::{self, Config, Project},
    git, util,
};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    ffi::OsString,
    path::{Path, PathBuf},
};

/// A project's history: what of it is where.
pub struct Scope {
    pub project: Project,
    /// The first associated folder, links followed.
    pub root: PathBuf,
    /// The project's folder in each worktree of the repository: the main checkout's first, then the others git lists,
    /// then ones removed since that were seen before.
    pub worktrees: Vec<Worktree>,
    remembered: Remembered,
    /// Where each folder a session worked in goes: the worktree it is in, if it is the project's.
    placed: HashMap<String, Option<usize>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: Option<String>,
    /// Still there: a removed worktree's sessions are kept, and say so.
    pub exists: bool,
}

/// Linked worktrees seen, with the main checkout each belongs to: `worktrees.json` in the history folder.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Remembered {
    #[serde(default)]
    worktrees: Vec<Seen>,
    #[serde(skip)]
    changed: bool,
    #[serde(skip)]
    file: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Seen {
    /// The worktree's top folder, links followed when it was seen.
    path: PathBuf,
    /// The main checkout's top folder.
    main: PathBuf,
    #[serde(default)]
    branch: Option<String>,
    /// When it was first seen (ms).
    seen: i64,
}

impl Remembered {
    fn load(roots: &Roots) -> Self {
        let file = roots.state.join("worktrees.json");
        let r: Remembered = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Remembered { file, ..r }
    }

    /// Writes what changed. Failing only costs the record of a worktree seen now, so it says nothing.
    fn save(&mut self) {
        if self.changed && super::write_atomic(&self.file, &serde_json::to_vec_pretty(self).unwrap_or_default()).is_ok()
        {
            self.changed = false;
        }
    }

    fn note(&mut self, path: PathBuf, main: PathBuf, branch: Option<String>) {
        if same(&path, &main) {
            return;
        }
        match self.worktrees.iter_mut().find(|s| same(&s.path, &path)) {
            Some(s) if same(&s.main, &main) => {
                if branch.is_some() && s.branch != branch {
                    s.branch = branch;
                    self.changed = true;
                }
            }
            // The folder is another repository's worktree now.
            Some(s) => {
                *s = Seen { path, main, branch, seen: util::now_ms() };
                self.changed = true;
            }
            None => {
                self.worktrees.push(Seen { path, main, branch, seen: util::now_ms() });
                self.changed = true;
            }
        }
    }

    /// The worktree seen that holds `dir` (the deepest, should one be in another).
    fn holding(&self, dir: &Path) -> Option<&Seen> {
        self.worktrees.iter().filter(|s| util::within(dir, &s.path)).max_by_key(|s| util::compared(&s.path).len())
    }
}

/// Whether two paths name the same folder, as `util::compared` has them.
fn same(a: &Path, b: &Path) -> bool {
    util::compared(a) == util::compared(b)
}

/// `dir`, in the worktree `w` is, as it would be in `w`'s main checkout.
fn in_main(w: &Seen, dir: &Path) -> PathBuf {
    let rest: Vec<OsString> = util::compared(dir).split_off(util::compared(&w.path).len());
    rest.iter().fold(w.main.clone(), |p, n| p.join(n))
}

/// The registered project a session working in `cwd` belongs to, a removed worktree's folder too.
fn project_at<'a>(cfg: &'a Config, remembered: &Remembered, cwd: &str) -> Option<&'a Project> {
    let dir = config::real(Path::new(&config::expand_home(cwd)));
    let seen = remembered.holding(&dir);
    let by_record = |s: &Seen| cfg.project_for(&in_main(s, &dir).display().to_string());
    match seen {
        // Gone: only the record knows where it was. (The folder may be inside another project's.)
        Some(s) if !s.path.exists() => by_record(s),
        _ => cfg.project_for(cwd).or_else(|| seen.and_then(by_record)),
    }
}

fn is(a: &Project, b: &Project) -> bool {
    a.path == b.path
}

/// Notes the worktrees of every registered project now, so that one removed later still has its project: the daemon
/// does it every few minutes (worktrees come and go between looks at a history).
pub fn remember_worktrees(cfg: &Config, roots: &Roots) {
    let mut remembered = Remembered::load(roots);
    for p in &cfg.projects {
        for folder in p.folder_paths() {
            let root = config::real(Path::new(&config::expand_home(folder)));
            let Some(c) = git::checkout(&root) else { continue };
            for (top, branch) in git::worktrees(&root) {
                let top = std::fs::canonicalize(&top).unwrap_or(top);
                remembered.note(top, c.main.clone(), branch);
            }
        }
    }
    remembered.save();
}

impl Scope {
    /// The project a session working in `cwd` belongs to.
    pub fn at(cfg: &Config, cwd: &str, roots: &Roots) -> Result<Scope> {
        let p = project_at(cfg, &Remembered::load(roots), cwd).ok_or_else(|| anyhow!(config::not_registered()))?;
        Ok(Scope::project(p, roots))
    }

    /// A registered project, by its name or a folder in it: for the person at a terminal.
    pub fn named(cfg: &Config, what: &str, roots: &Roots) -> Result<Scope> {
        let remembered = Remembered::load(roots);
        let by_name = cfg.projects.iter().find(|p| p.name() == util::slug(what));
        let identity = config::real(Path::new(&config::expand_home(what)));
        let by_identity =
            cfg.projects.iter().find(|p| same(&config::real(Path::new(&config::expand_home(&p.path))), &identity));
        let pathlike = what.contains(['/', '\\']) || what.starts_with(['~', '.']);
        let p = match by_name {
            Some(p) if !pathlike => Some(p),
            _ => {
                let abs = std::path::absolute(config::expand_home(what)).map(|p| p.display().to_string());
                by_identity.or_else(|| abs.ok().and_then(|a| project_at(cfg, &remembered, &a))).or(by_name)
            }
        };
        let p = p.ok_or_else(|| {
            anyhow!("no registered project is called or holds {what} (`{} project list`)", crate::ENGINE)
        })?;
        Ok(Scope::project(p, roots))
    }

    /// A registered project's, as the daemon names it (Lead, a reception's first search).
    pub fn project(project: &Project, roots: &Roots) -> Scope {
        Scope::of(project, Remembered::load(roots))
    }

    /// The project a session's history tools read: the one the daemon bound it to (`bound`, the project's folder or
    /// name: a reception session's, from `Request::HistoryScope`), else the one its folder `cwd` is in. Never another
    /// one: a session bound to one project, working in another's folder, gets neither.
    pub fn for_session(cfg: &Config, cwd: &str, bound: Option<&str>, roots: &Roots) -> Result<Scope> {
        let Some(bound) = bound.map(str::trim).filter(|b| !b.is_empty()) else { return Scope::at(cfg, cwd, roots) };
        let scope = Scope::named(cfg, bound, roots)?;
        let remembered = Remembered::load(roots);
        if let Some(here) = project_at(cfg, &remembered, cwd)
            && !is(here, &scope.project)
        {
            bail!(
                "this session was started for the project {} but works in {}, another project's folder: its history \
                 isn't available here",
                scope.project.name(),
                here.name()
            );
        }
        Ok(scope)
    }

    fn of(project: &Project, mut remembered: Remembered) -> Scope {
        let root = config::real(Path::new(&config::expand_home(project.working_directory())));
        let mut worktrees = Vec::new();
        for folder in project.folder_paths() {
            let folder = config::real(Path::new(&config::expand_home(folder)));
            let first = worktrees.len();
            let checkout = git::checkout(&folder);
            if let Some(c) = &checkout {
                // The project may be a folder inside the repository: it is that folder in each worktree.
                let rel: Vec<OsString> =
                    util::compared(&folder).split_off(util::compared(&c.top).len().min(util::compared(&folder).len()));
                let at = |top: &Path| rel.iter().fold(top.to_path_buf(), |p, n| p.join(n));
                for (top, branch) in git::worktrees(&folder) {
                    let top = std::fs::canonicalize(&top).unwrap_or(top);
                    remembered.note(top.clone(), c.main.clone(), branch.clone());
                    let path = at(&top);
                    if !worktrees.iter().any(|w: &Worktree| same(&w.path, &path)) {
                        worktrees.push(Worktree { exists: path.exists(), path, branch });
                    }
                }
                let gone: Vec<Seen> = remembered.worktrees.iter().filter(|s| same(&s.main, &c.main)).cloned().collect();
                for s in gone {
                    let path = at(&s.path);
                    if !worktrees.iter().any(|w| same(&w.path, &path)) {
                        worktrees.push(Worktree { exists: path.exists(), path, branch: s.branch });
                    }
                }
            }
            if !worktrees.iter().any(|w| same(&w.path, &folder)) {
                let branch = git::lookup(&folder.display().to_string()).branch;
                worktrees.insert(first, Worktree { exists: folder.exists(), path: folder, branch });
            }
        }
        remembered.save();
        Scope { project: project.clone(), root, worktrees, remembered, placed: HashMap::new() }
    }

    /// Where a session that worked in `cwd` goes: the worktree of this project it is in (by index in `worktrees`), or
    /// `None`: it isn't this project's. Linked worktrees met on the way are remembered (`finish` keeps them).
    pub fn place(&mut self, cfg: &Config, cwd: &str) -> Option<usize> {
        if let Some(p) = self.placed.get(cwd) {
            return *p;
        }
        let dir = config::real(Path::new(&config::expand_home(cwd)));
        if let Some(c) = git::checkout(&dir)
            && c.main != c.top
        {
            self.remembered.note(c.top, c.main, None);
        }
        let ours = project_at(cfg, &self.remembered, cwd).is_some_and(|p| is(p, &self.project));
        let at = ours.then(|| self.worktree_of(&dir).unwrap_or(0));
        self.placed.insert(cwd.to_string(), at);
        at
    }

    /// The worktree (the deepest) that holds `dir`.
    fn worktree_of(&self, dir: &Path) -> Option<usize> {
        let mut best: Option<(usize, usize)> = None;
        for (i, w) in self.worktrees.iter().enumerate() {
            let depth = util::compared(&w.path).len();
            if util::within(dir, &w.path) && best.is_none_or(|(_, d)| depth > d) {
                best = Some((i, depth));
            }
        }
        if let Some((i, _)) = best {
            return Some(i);
        }
        // A removed worktree git no longer lists, met only now.
        let s = self.remembered.holding(dir)?;
        self.worktrees.iter().position(|w| util::within(&w.path, &s.path))
    }

    /// Keeps the worktrees seen.
    pub fn finish(&mut self) {
        self.remembered.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_removed_worktree_is_found_by_its_record_and_only_its_main_checkouts_project_has_it() {
        let mut r = Remembered::default();
        let (wt, main) = (PathBuf::from("/nowhere/gone/wt"), PathBuf::from("/nowhere/repo"));
        r.note(wt.clone(), main.clone(), Some("fix".into()));
        r.note(wt.clone(), main.clone(), None);
        assert_eq!(r.worktrees.len(), 1);
        assert_eq!(r.worktrees[0].branch.as_deref(), Some("fix"), "a later look without the branch keeps it");
        r.note(main.clone(), main.clone(), None);
        assert_eq!(r.worktrees.len(), 1, "the main checkout isn't a worktree of its own");
        let s = r.holding(Path::new("/nowhere/gone/wt/src/lib")).unwrap();
        assert_eq!(in_main(s, Path::new("/nowhere/gone/wt/src/lib")), PathBuf::from("/nowhere/repo/src/lib"));
        assert!(r.holding(Path::new("/nowhere/gone/wt2")).is_none(), "a sibling with a longer name isn't in it");
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_compare_however_they_are_written() {
        let mut r = Remembered::default();
        r.note(PathBuf::from(r"\\?\C:\w\api-fix"), PathBuf::from(r"\\?\C:\w\api"), None);
        let dir = Path::new(r"C:\w\api-fix\src");
        let s = r.holding(dir).unwrap();
        assert_eq!(util::compared(&in_main(s, dir)), util::compared(Path::new(r"C:\w\api\src")));
        // A name that differs only in what Windows' ordinary form would drop is another folder.
        assert!(r.holding(Path::new(r"\\?\C:\w\api-fix.\src")).is_none());
    }
}
