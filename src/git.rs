use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Debug, Clone, Default)]
pub struct GitInfo {
    pub root: Option<String>,
    /// `owner/name` from the origin remote, or the checkout's directory name.
    pub repo: Option<String>,
    pub branch: Option<String>,
}

pub fn lookup(cwd: &str) -> GitInfo {
    let run = |args: &[&str]| {
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(cwd).args(args).stderr(Stdio::null());
        // CREATE_NO_WINDOW: `reason-network mcp` started by an agent without a console would flash one per lookup.
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
        let out = cmd.output().ok()?;
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && !s.is_empty()).then_some(s)
    };
    let Some(root) = run(&["rev-parse", "--show-toplevel"]) else {
        return GitInfo::default();
    };
    let branch = run(&["rev-parse", "--abbrev-ref", "HEAD"]);
    let repo = run(&["config", "--get", "remote.origin.url"])
        .as_deref()
        .and_then(repo_slug)
        .or_else(|| root.rsplit('/').next().map(str::to_string));
    GitInfo { root: Some(root), repo, branch }
}

/// A git checkout: its own top folder (`git rev-parse --show-toplevel`), and the main checkout's, the folder that holds
/// the repository (the one `git rev-parse --git-common-dir` names), which its linked worktrees all belong to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub top: PathBuf,
    pub main: PathBuf,
}

/// The checkout `dir` is in, links followed. Read from git's own files (`.git`, and in a linked worktree the folder it
/// points to and that one's `commondir`) rather than by running git: every hook and every presence asks.
pub fn checkout(dir: &Path) -> Option<Checkout> {
    let dir = std::fs::canonicalize(dir).ok()?;
    let top = dir.ancestors().find(|d| d.join(".git").exists())?.to_path_buf();
    let dotgit = top.join(".git");
    if dotgit.is_dir() {
        return Some(Checkout { main: top.clone(), top });
    }
    // A linked worktree or a submodule: `.git` is a file, `gitdir: <its git folder>`.
    let text = std::fs::read_to_string(&dotgit).ok()?;
    let gitdir = top.join(text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim());
    // A worktree's git folder names the repository's in `commondir`; a submodule's is the repository.
    let common = match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(c) => gitdir.join(c.trim()),
        Err(_) => gitdir,
    };
    let common = std::fs::canonicalize(common).ok()?;
    // A bare repository (or a submodule's, kept in the superproject's `.git`) has no main checkout: the worktree stands
    // for itself.
    let main = match (common.file_name(), common.parent()) {
        (Some(n), Some(p)) if n == ".git" => p.to_path_buf(),
        _ => top.clone(),
    };
    Some(Checkout { top, main })
}

/// The repository's worktrees, as `git worktree list --porcelain` run in `dir` gives them: each one's top folder (as
/// git wrote it: it may be gone since, `prunable`) and the branch checked out there (none when detached). The main
/// checkout first. Empty outside a repository.
pub fn worktrees(dir: &Path) -> Vec<(PathBuf, Option<String>)> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(["worktree", "list", "--porcelain"]).stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
    let Ok(out) = cmd.output() else { return Vec::new() };
    if !out.status.success() {
        return Vec::new();
    }
    parse_worktrees(&String::from_utf8_lossy(&out.stdout))
}

fn parse_worktrees(text: &str) -> Vec<(PathBuf, Option<String>)> {
    let mut out: Vec<(PathBuf, Option<String>)> = Vec::new();
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            out.push((PathBuf::from(path), None));
        } else if let (Some(branch), Some(last)) = (line.strip_prefix("branch "), out.last_mut()) {
            last.1 = Some(branch.strip_prefix("refs/heads/").unwrap_or(branch).to_string());
        }
    }
    out
}

/// `git@github.com:acme/api.git`, `https://github.com/acme/api`, `ssh://git@host:22/acme/api.git` -> `acme/api`.
pub fn repo_slug(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    let mut parts = url.rsplit(['/', ':']).filter(|p| !p.is_empty());
    let name = parts.next()?;
    match parts.next() {
        Some(owner) if !owner.contains('@') && !owner.contains('.') => Some(format!("{owner}/{name}")),
        _ => Some(name.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(repo_slug("git@github.com:acme/api.git").as_deref(), Some("acme/api"));
        assert_eq!(repo_slug("https://github.com/acme/api").as_deref(), Some("acme/api"));
        assert_eq!(repo_slug("https://github.com/acme/api.git/").as_deref(), Some("acme/api"));
        assert_eq!(repo_slug("ssh://git@host:22/acme/api.git").as_deref(), Some("acme/api"));
        assert_eq!(repo_slug("/srv/git/api.git").as_deref(), Some("git/api"));
        assert_eq!(repo_slug("git@host.com:api.git").as_deref(), Some("api"));
    }

    #[test]
    fn worktree_lists() {
        let text = "worktree /w/api\nHEAD 1\nbranch refs/heads/main\n\nworktree C:/w/api-fix\nHEAD 2\nbranch refs/heads/fix/x\n\nworktree /gone\nHEAD 3\ndetached\nprunable gitdir file points to non-existent location\n";
        assert_eq!(
            parse_worktrees(text),
            [
                (PathBuf::from("/w/api"), Some("main".into())),
                (PathBuf::from("C:/w/api-fix"), Some("fix/x".into())),
                (PathBuf::from("/gone"), None)
            ]
        );
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// What git itself says the main checkout is: the folder holding the common git folder.
    fn git_main(dir: &Path) -> PathBuf {
        let common = dir.join(git(dir, &["rev-parse", "--git-common-dir"]));
        std::fs::canonicalize(common).unwrap().parent().unwrap().to_path_buf()
    }

    #[test]
    fn a_worktree_belongs_to_the_main_checkout_as_git_says() {
        let d = std::env::temp_dir().join(format!("reason-network-git-{}", ulid::Ulid::generate()));
        let (repo, wt) = (d.join("repo"), d.join("elsewhere").join("wt"));
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(d.join("plain")).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "x"]);
        git(&repo, &["worktree", "add", "-q", &wt.display().to_string()]);
        std::fs::create_dir_all(wt.join("src")).unwrap();
        let real = |p: &Path| std::fs::canonicalize(p).unwrap();
        let c = checkout(&repo.join("src")).unwrap();
        assert_eq!((c.top.clone(), c.main.clone()), (real(&repo), real(&repo)));
        assert_eq!(c.main, git_main(&repo.join("src")));
        let c = checkout(&wt.join("src")).unwrap();
        assert_eq!((c.top, c.main.clone()), (real(&wt), real(&repo)));
        assert_eq!(c.main, git_main(&wt.join("src")));
        assert_eq!(checkout(&d.join("plain")), None);
        assert_eq!(checkout(&d.join("gone")), None);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
