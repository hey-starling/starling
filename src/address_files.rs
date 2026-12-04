//! Address files, for Codex's `@`, which lists files (and its own things) but takes no candidates from anyone else: in
//! each registered project, a hidden folder of ours (`.rn`, or `.rnet` where the project has a `.rn` of its own) with
//! a file per row an `@` list shows (`at::shown`): a teammate as a whole (`春林（chunlin）`), or a project of a machine
//! that doesn't take messages so (`chunlin-maxgent`), so typing a person's or a project's name finds it. And for Claude Code's `@` (its terminal's and its desktop app's alike),
//! which lists a project's files as git has them and, beside them, the files in Claude Code's own skills folder: one
//! folder of ours there (`~/.claude/skills/reason-network`) with the same files as `.md`. A prompt that starts with
//! one's path, a message after it, is a send (`at::read`), to the address this machine's manifest keeps for the file,
//! never to anything the file or its name says; and only from a folder of ours: a file in a folder of that name that
//! isn't (someone's own) is theirs.
//!
//! Git doesn't see the folder: a block of ours in the repository's `info/exclude` leaves its files out. An `.ignore` in
//! the folder lets them back in for Codex's search, which takes `.ignore` files over git's rules, and says the folder
//! is ours. Claude Code's `@` goes by git's alone, so it doesn't list them beside its own picks. Nothing of the
//! person's is changed: their own `.ignore`, `.gitignore`, the rest of `info/exclude`, and a `.rn` of their own (which
//! neither our exclude line nor our `.ignore` reaches) stay as they are.
//!
//! Claude's desktop app's `@` lists what git tracks in the project and in each folder just below it that is a git
//! repository of its own, and nothing else. So for it, a second folder of ours in each project (`.rnc`, or `.rn-claude`
//! where the project has a `.rnc` of its own) is such a repository, the same files in its index and never committed:
//! typing a person's or a project's name finds them there. A block of its own in `info/exclude` leaves that whole
//! folder out, and with it out of Codex's search, which has them in `.rn` already. It is kept apart from the rest, in
//! the exclude file and in the manifest, as engines before it don't know it: they rewrite our first block with their
//! own lines alone, and take out what the manifest's `dirs` has that they don't place, which would leave the folder's
//! repository there for git to see. Apart, they leave the folder whole and out of git. Git there takes none of the
//! person's own hooks, templates or file watcher (`git_in`). Only where the app is (`daemon::addresses`).

use crate::{at::Pick, config::Config, paths};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    io,
    path::{Path, PathBuf},
};

/// The folder's name, in each project: short, as Codex puts a picked file in by its path (`.rn/chunlin-maxgent`); the
/// second where the project has a folder of the first name of its own.
const DIRS: [&str; 2] = [".rn", ".rnet"];
/// The folder's name for Claude's desktop app, in each project: a git repository of ours, which its `@` looks in; the
/// second where the project has a folder of the first name of its own.
const DESKTOP_DIRS: [&str; 2] = [".rnc", ".rn-claude"];
/// Claude Code's `@` lists, beside a project's files, those under each folder in its skills folder, `.md` ones alone.
/// One with no `SKILL.md` in it is no skill: nothing of it reaches the model, and Claude Code says nothing of it. Ours
/// is the first of these that isn't someone else's.
const CLAUDE_DIRS: [&str; 2] = ["reason-network", "reason-network-addresses"];
const SKILLS: &str = "skills";
pub const MD: &str = ".md";
/// The folder engines before it used, whose files' names all start with `rn--`: what is left of it goes.
const OLD_DIR: &str = ".reason-addresses";
const OLD_PREFIX: &str = "rn--";
// TODO(brand): internal ownership comments in `.ignore`, `.rgignore`, `.git/description` and `.git/info/exclude` stay
// `# Reason Network: ...` so existing project folders recognize and clean up their own files without leaving orphans.
/// In the folder: lets the address files in, and leaves itself (and `RGIGNORE`) out of Codex's search. Its first line
/// says the folder is ours (`OURS`).
const IGNORE: &str = "# Reason Network: lets Codex's @ find these address files, which git leaves out (info/exclude).\n\
                      !/*\n/.ignore\n/.rgignore\n";
/// Beside it: leaves the folder out of what ripgrep lists, as Claude Code's `@` does where it isn't in git (from a
/// folder holding projects, say), while Codex's search doesn't read it. Claude Code has the same files as its own
/// (`CLAUDE_DIRS`): these would be a second row a person.
const RGIGNORE: &str =
    "# Reason Network: these address files are Codex's; Claude Code's @ has them in its skills folder.\n*\n";
const RGIGNORE_FILE: &str = ".rgignore";
/// How ours says so on its first line: one that doesn't is someone's own, wherever it is, and kept as it is.
const RG_OURS: &str = "# Reason Network: these address files are Codex's";
const OURS: &str = "# Reason Network: lets Codex's @ find these address files";
/// In the folder for Claude's desktop app, which its `@` lists from the folder's own git index: leaves it all out of
/// Codex's search where git's rules don't (outside a git checkout), and says the folder is ours (`DESKTOP_OURS`).
const DESKTOP_IGNORE: &str = "# Reason Network: address files for the @ of Claude's desktop app, which lists them from \
                              this folder's own git index.\n*\n";
const DESKTOP_OURS: &str = "# Reason Network: address files for the @ of Claude's desktop app";
/// The `description` of that index's repository: how ours is told from a `.git` of anyone else's.
const DESCRIPTION: &str = "Reason Network: address files for the @ of Claude's desktop app, in the index alone. Reason \
                           Network takes this repository out when it is done with them.\n";
/// What every address file says first: how one of ours is told from anything else in the folder.
const MARK: &str = concat!(crate::brand!(), " 地址 ");
const BEGIN: &str =
    "# >>> Reason Network address files (Reason Network takes this block out when it is done with them)";
const END: &str = "# <<< Reason Network address files";
/// A block of ours in an exclude file, by its first and last lines.
#[derive(Debug, Clone, Copy)]
struct Block {
    begin: &'static str,
    end: &'static str,
}
/// Codex's address folders' block, the one engines before Claude's desktop app's folder know.
const FILES: Block = Block { begin: BEGIN, end: END };
/// The block for Claude's desktop app's folders. Neither of its lines has the first block's in it, so engines that
/// know only that never take this one for it.
const DESKTOP: Block = Block {
    begin: "# >>> Reason Network: Claude's desktop app's address files (Reason Network takes this block out when it is \
            done with them)",
    end: "# <<< Reason Network: Claude's desktop app's address files",
};
/// Where git in Claude's desktop app's folder looks for hooks, relative to the folder: nowhere there is any, so none of
/// the person's runs (their `core.hooksPath`).
const NO_HOOKS: &str = ".git/reason-network-no-hooks";
/// What our repository's own settings say, after git's: whatever runs git there (the app listing it, an editor) takes
/// none of the person's hooks, and starts no file watcher for it (their `core.fsmonitor`), one more process for each.
fn own_config() -> String {
    format!(
        "# Reason Network: none of the person's own hooks or file watchers here.\n[core]\n\thooksPath = {NO_HOOKS}\n\t\
         fsmonitor = false\n\tuntrackedCache = false\n"
    )
}

/// What an address file stands for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Its pick's handle when the file was written: what a receipt calls it.
    pub handle: String,
    /// The exact address a message goes to (`person@machine/name`).
    pub address: String,
}

/// What this machine placed: the project folders with the files, the address folders in them (`dirs`), the exclude
/// files with our block, and what each file stands for. A prompt naming a file goes by this alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Manifest {
    pub folders: Vec<PathBuf>,
    /// The address folders themselves, by their real paths: a file is an address file only in one of these (or in
    /// `desktop_dirs`).
    pub dirs: Vec<PathBuf>,
    pub excludes: Vec<PathBuf>,
    pub files: BTreeMap<String, Entry>,
    /// Claude's desktop app's address folders, apart from `dirs`, which engines before them would take them out of
    /// half (see the top).
    pub desktop_dirs: Vec<PathBuf>,
    /// The exclude files with the block for those (`DESKTOP`).
    pub desktop_excludes: Vec<PathBuf>,
}

pub fn manifest_path() -> PathBuf {
    paths::home().join("address-files.json")
}

/// The manifest at `path`; an empty one if there is none (or it doesn't read).
pub fn load(path: &Path) -> Manifest {
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// A file for a pick and the line in it.
#[derive(Clone)]
struct Named {
    entry: Entry,
    line: String,
}

/// A file for each row an `@` list shows (`at::shown`): one per teammate's machine that takes messages as a whole, and
/// the projects of a machine that doesn't (an engine from before, or this one). A machine as a whole, what picking its
/// person sends to, is named as its person is shown: their nickname, then what follows `@` for it in brackets
/// (`春林（chunlin）`, `春林（chunlin@xps）` where they have several), or that alone where they have no nickname
/// (`chunlin`); typing either finds it. A project's file is named as the pick is (its handle: `chunlin-maxgent`,
/// `chunlin-maxgent@laptop` where the person has the project on more than one machine), `/` as `+` where that is an
/// exact address; then, where its project's name is known as written, that (`chun-lin-cang-ku-仓库`): never its
/// person's nickname, which finds their own row alone (`at::shown`).
/// One whose name stood for another address lately (`lately`, name → address: a project moved to another machine)
/// goes by its machine meanwhile, or else its exact address: Codex's list doesn't refresh while it is open, so a name
/// never comes to stand for another while it may still be picked as what it was.
fn named(picks: &[Pick], lately: &BTreeMap<String, String>) -> BTreeMap<String, Named> {
    let mut out: BTreeMap<String, Named> = BTreeMap::new();
    // What a name may hold: letters, digits, `@` and `-`; `/` as `+`.
    let plain = |name: &str| -> String {
        name.chars()
            .map(|c| match c {
                '/' => '+',
                c if c.is_ascii_alphanumeric() || matches!(c, '@' | '-') => c,
                _ => '-',
            })
            .collect()
    };
    for p in crate::at::shown(picks) {
        let names: Vec<String> = match &p.device {
            Some(_) => {
                let nick: String =
                    p.person_name.iter().flat_map(|n| n.chars().filter(|c| c.is_alphanumeric())).take(16).collect();
                let as_shown = |h: &str| {
                    crate::util::nfc(&if nick.is_empty() { plain(h) } else { format!("{nick}（{}）", plain(h)) })
                };
                vec![as_shown(&p.handle), as_shown(&crate::at::on_machine(&p)), as_shown(&p.address)]
            }
            None => {
                let written: String = [&p.person_name, &p.project_name, &p.label]
                    .into_iter()
                    .flatten()
                    .flat_map(|n| n.chars().filter(|c| c.is_alphanumeric()))
                    .take(16)
                    .collect();
                let file = |name: &str| {
                    let name = plain(name);
                    crate::util::nfc(&if written.is_empty() { name } else { format!("{name}-{written}") })
                };
                vec![file(&p.handle), file(&crate::at::on_machine(&p)), file(&p.address)]
            }
        };
        let taken = |name: &String| out.contains_key(name) || lately.get(name).is_some_and(|a| *a != p.address);
        let name = names.iter().find(|n| !taken(n)).unwrap_or(&names[2]).clone();
        let entry = Entry { handle: p.handle.clone(), address: p.address.clone() };
        out.insert(name, Named { entry, line: line(&p) });
    }
    out
}

/// Each pick's address file's name, and the address it is for, given what the names stood for lately (see `named`).
pub fn names(picks: &[Pick], lately: &BTreeMap<String, String>) -> Vec<(String, String)> {
    named(picks, lately).into_iter().map(|(name, n)| (name, n.entry.address)).collect()
}

/// What the file says, for whoever opens it: whose it is. Only what doesn't change while the file stands, so it is
/// written once.
fn line(p: &Pick) -> String {
    let written = |name: &str, as_written: &Option<String>| match as_written {
        Some(w) => format!("{w}（{name}）"),
        None => name.to_string(),
    };
    let (person, project) = (written(&p.person, &p.person_name), written(&p.project, &p.project_name));
    let what = match (&p.device, &p.session) {
        (Some(_), _) => format!("{person} 的电脑 {}（由它选项目，开新会话接待）", p.machine),
        (None, None) => format!("{person} 在 {} 上的项目 {project}", p.machine),
        (None, Some(s)) => format!("{person} 在 {} 上的项目 {project} 里的会话 {s}", p.machine),
    };
    format!(
        "{MARK}{}：{what}。在 Codex 或 AGY 里用 @ 选中这个文件放在开头，后面写消息，回车就直接发出；收件人以 {} \
         自己的记录为准，不看这个文件的内容。\n",
        p.address,
        crate::BRAND
    )
}

/// Where address files go: each associated project folder, and in a git repository its linked worktrees as well,
/// where its sessions work too. Real paths, of folders that are there, each once. Not the home folder (or one holding
/// it), registered for sessions started anywhere: a folder of ours there would be in everything the person has.
pub fn folders(cfg: &Config) -> Vec<PathBuf> {
    let odd = cfg.odd_projects();
    let mut out: Vec<PathBuf> = Vec::new();
    for p in cfg.projects.iter().filter(|p| !odd.contains(p)) {
        for folder in p.folder_paths() {
            let Ok(dir) = std::fs::canonicalize(crate::config::expand_home(folder)) else { continue };
            if !dir.is_dir() || crate::config::holds_home(&dir) {
                continue;
            }
            let mut found = worktrees(&dir);
            found.insert(0, dir);
            for f in found {
                if !out.contains(&f) {
                    out.push(f);
                }
            }
        }
    }
    out
}

/// Of `folders` (`folders`), those to have Codex's address files: Codex's `@` searches every folder its search reaches
/// from the session's, so a folder of them it reaches from another one of them (inside it: a worktree in the checkout,
/// as Claude Code puts its own in `.claude/worktrees`, or a project in another's folder; or by a link in it, to it or
/// to a folder holding it) would show each person twice from the other one. Each is left out, so a person is one row
/// from the other one; a Codex session working in the one left out finds none, and types the name. Unless Codex's
/// search doesn't go there (`codex_reaches`: git ignores it, say, and no `.ignore` lets it back in): then it keeps its
/// own. Of those that reach each other (linking round, two or more of them), the first keeps its own, never none.
pub fn for_codex(folders: &[PathBuf]) -> Vec<PathBuf> {
    let links: Vec<Vec<(PathBuf, PathBuf)>> = folders.iter().map(|o| followed_links(o)).collect();
    let reaches = |i: usize, j: usize| {
        let (outer, inner) = (&folders[i], &folders[j]);
        // Below it as written, or through a link in it to it (or a folder holding it), however that way is written.
        let mut ways: Vec<PathBuf> = Vec::new();
        if inner.starts_with(outer) {
            ways.push(inner.clone());
        }
        for (link, target) in &links[i] {
            if let Ok(rest) = inner.strip_prefix(target) {
                ways.push(link.join(rest));
            }
        }
        ways.iter().any(|way| codex_reaches(outer, way))
    };
    let n = folders.len();
    let mut reached: Vec<Vec<bool>> = (0..n).map(|i| (0..n).map(|j| i != j && reaches(i, j)).collect()).collect();
    // Codex's search goes on through the links of a folder it came to: what that one reaches, so does it.
    for k in 0..n {
        for i in 0..n {
            if reached[i][k] {
                for j in (0..n).filter(|&j| j != i) {
                    reached[i][j] |= reached[k][j];
                }
            }
        }
    }
    // Folders reaching each other (linking round, two or more) are one: its first keeps its own. Any of them reached
    // from a folder that isn't one of them goes without. Some folder always keeps its own: one not reached from
    // outside its own.
    let one = |i: usize, j: usize| i == j || (reached[i][j] && reached[j][i]);
    (0..n)
        .filter(|&j| (0..n).find(|&i| one(i, j)) == Some(j) && !(0..n).any(|i| !one(i, j) && reached[i][j]))
        .map(|j| folders[j].clone())
        .collect()
}

/// The links to folders Codex's search from `outer` comes to and follows (as `codex_reaches` walks: never one in a
/// folder it leaves out), each with where it really goes: those in the folders it comes to through links too (a link to
/// a folder that isn't ours, with a link in it to one of ours), as its search follows them; a link round to where it
/// was is followed once. A few hundred thousand entries at most.
fn followed_links(outer: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut walk = ignore::WalkBuilder::new(outer);
    walk.hidden(false).follow_links(true).require_git(true);
    walk.build()
        .flatten()
        .take(200_000)
        .filter(|e| e.path_is_symlink())
        .filter_map(|e| {
            let target = std::fs::canonicalize(e.path()).ok().filter(|t| t.is_dir())?;
            Some((e.path().to_path_buf(), target))
        })
        .collect()
}

/// Whether Codex's search from `outer` comes to `inner`, written as a way below it (through links it follows, maybe),
/// by the rules it goes by itself: `codex-file-search` walks with the `ignore` crate, hidden files in, links followed,
/// git's rules (`.gitignore`, the checkout's exclude file, the global one) only in a git checkout, and `.ignore` files
/// over them. Walked along that way alone.
fn codex_reaches(outer: &Path, inner: &Path) -> bool {
    let Ok(rel) = inner.strip_prefix(outer) else { return false };
    let (want, along) = (inner.to_path_buf(), inner.to_path_buf());
    let mut walk = ignore::WalkBuilder::new(outer);
    walk.hidden(false)
        .follow_links(true)
        .require_git(true)
        .max_depth(Some(rel.components().count()))
        .filter_entry(move |e| along.starts_with(e.path()));
    walk.build().flatten().any(|e| e.path() == want)
}

/// The linked worktrees of the repository whose main checkout is `top`, as its git folder lists them.
fn worktrees(top: &Path) -> Vec<PathBuf> {
    if !top.join(".git").exists() {
        return Vec::new();
    }
    let Some(common) = common_dir(top) else { return Vec::new() };
    let Ok(listed) = std::fs::read_dir(common.join("worktrees")) else { return Vec::new() };
    listed
        .flatten()
        .filter_map(|w| {
            // `<worktree>/.git`, from where its record is when it is written relative to that.
            let dotgit = std::fs::read_to_string(w.path().join("gitdir")).ok()?;
            let wt = std::fs::canonicalize(w.path().join(dotgit.trim()).parent()?).ok()?;
            (wt.is_dir() && wt != top && wt.join(".git").is_file()).then_some(wt)
        })
        .collect()
}

/// The repository's own git folder for the checkout at `top`: `.git`, or for a linked worktree (or a submodule, whose
/// `.git` names its folder in the superproject's) the one its `.git` file leads to.
fn common_dir(top: &Path) -> Option<PathBuf> {
    let dotgit = top.join(".git");
    if dotgit.is_dir() {
        return Some(dotgit);
    }
    let text = std::fs::read_to_string(&dotgit).ok()?;
    let gitdir = top.join(text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim());
    let common = match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(c) => gitdir.join(c.trim()),
        Err(_) => gitdir,
    };
    std::fs::canonicalize(common).ok()
}

/// The exclude file that keeps the address files in `dir` (in `folder`) from git, and the line in it that does: none
/// outside a git checkout. Worktrees share their repository's. `whole`: the folder itself, not only what is in it, as
/// git would otherwise list a repository of ours there as a folder it doesn't track.
fn exclude_for(folder: &Path, dir: &Path, whole: bool) -> Option<(PathBuf, String)> {
    let top = folder.ancestors().find(|d| d.join(".git").exists())?;
    let common = common_dir(top)?;
    let mut line = String::from("/");
    for c in folder.strip_prefix(top).ok()?.components() {
        line += &glob_escaped(&c.as_os_str().to_string_lossy());
        line.push('/');
    }
    line += &glob_escaped(&dir.file_name()?.to_string_lossy());
    line += if whole { "/" } else { "/*" };
    Some((common.join("info").join("exclude"), line))
}

/// A folder's name in a gitignore pattern, as itself.
fn glob_escaped(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if matches!(c, '\\' | '*' | '?' | '[' | ']' | ' ' | '!' | '#') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `text` with our block `b` holding `lines`, in place of the one it has (or at the end), or with no such block when
/// `lines` is empty. Everything else stays as it is.
fn with_block(text: &str, b: Block, lines: &[String]) -> String {
    let (before, after) = match block_at(text, b) {
        Some((s, e)) => (&text[..s], &text[e..]),
        None => (text, ""),
    };
    let mut out = before.to_string();
    if !lines.is_empty() {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out += b.begin;
        out.push('\n');
        for l in lines {
            out += l;
            out.push('\n');
        }
        out += b.end;
        out.push('\n');
    }
    out + after
}

/// Where our block `b` starts and ends (past its last line's end), when it is whole.
fn block_at(text: &str, b: Block) -> Option<(usize, usize)> {
    let mut at = 0;
    let begin = loop {
        let i = at + text[at..].find(b.begin)?;
        if i == 0 || text.as_bytes()[i - 1] == b'\n' {
            break i;
        }
        at = i + b.begin.len();
    };
    let end_line = begin + text[begin..].find(&format!("\n{}", b.end))? + 1;
    let mut end = end_line + b.end.len();
    for nl in ["\r\n", "\n"] {
        if text[end..].starts_with(nl) {
            end += nl.len();
            break;
        }
    }
    Some((begin, end))
}

/// The lines our block `b` in `text` holds.
fn block_lines(text: &str, b: Block) -> Vec<String> {
    let Some((s, e)) = block_at(text, b) else { return Vec::new() };
    let mut lines: Vec<String> = text[s..e].lines().skip(1).map(String::from).collect();
    lines.pop();
    lines
}

/// Puts our blocks in the exclude file at `path`, each holding its lines, or (none) takes it out; `adding`: each keeps
/// the lines it has as well, while what they leave out may still be there. Writes only a change, all at once.
fn set_blocks(path: &Path, blocks: &[(Block, &[String])], adding: bool) -> io::Result<bool> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut new = text.clone();
    for (b, lines) in blocks {
        let mut lines = lines.to_vec();
        if adding {
            let had = block_lines(&new, *b);
            lines.retain(|l| !had.contains(l));
            lines = had.into_iter().chain(lines).collect();
        }
        new = with_block(&new, *b, &lines);
    }
    if new == text {
        return Ok(false);
    }
    if new.is_empty() {
        std::fs::remove_file(path)?;
    } else {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        replace(path, &new)?;
    }
    Ok(true)
}

/// Writes `text` to `path` whole: git (or anything else) reading it meanwhile sees it before or after, never half of
/// it. Through a file beside it, put in its place with its permissions; one that is a link is written where it points.
fn replace(path: &Path, text: &str) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path).ok();
    if meta.as_ref().is_some_and(|m| m.file_type().is_symlink()) {
        return std::fs::write(path, text);
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.{}.{}.reason-tmp", std::process::id(), ulid::Ulid::generate()));
    let written = std::fs::write(&tmp, text)
        .and_then(|()| meta.map_or(Ok(()), |m| std::fs::set_permissions(&tmp, m.permissions())))
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Writes `text` to `path` unless it has it already; a link there is replaced, not followed.
fn put(path: &Path, text: &str) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && std::fs::read(path)? == text.as_bytes() => return Ok(false),
        Ok(m) if !m.is_dir() => std::fs::remove_file(path)?,
        _ => {}
    }
    std::fs::write(path, text)?;
    Ok(true)
}

/// The address folder of `kind` for `folder`: for Codex `.rn`, unless a `.rn` is there that isn't ours (the project's
/// own, or a link), then `.rnet`; for Claude's desktop app `.rnc`, then `.rn-claude`. One is ours when it says so (our
/// `.ignore`) or this machine placed it (`placed`).
fn address_dir(folder: &Path, kind: Kind, placed: &[PathBuf]) -> io::Result<PathBuf> {
    let (names, mark) = match kind {
        Kind::Desktop => (DESKTOP_DIRS, DESKTOP_OURS),
        _ => (DIRS, OURS),
    };
    for name in names {
        let dir = folder.join(name);
        match std::fs::symlink_metadata(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(dir),
            Err(e) => return Err(e),
            Ok(m) if m.is_dir() && (says_ours(&dir, mark) || placed.contains(&dir)) => return Ok(dir),
            Ok(_) => {}
        }
    }
    Err(io::Error::other(format!("{} has a {} of its own", folder.display(), names.join(" and a "))))
}

/// Our folder in Claude Code's skills folder `skills`: the first of `CLAUDE_DIRS` that is ours (this machine placed it,
/// `placed`) or holds nothing but files of ours (or isn't there yet). Never a skill of someone's, nor a link.
fn claude_dir(skills: &Path, placed: &[PathBuf]) -> io::Result<PathBuf> {
    for name in CLAUDE_DIRS {
        let dir = skills.join(name);
        match std::fs::symlink_metadata(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(dir),
            Err(e) => return Err(e),
            Ok(m)
                if m.is_dir()
                    && (placed.contains(&dir) || std::fs::read_dir(&dir)?.flatten().all(|f| ours(&f.path()))) =>
            {
                return Ok(dir);
            }
            Ok(_) => {}
        }
    }
    Err(io::Error::other(format!("{} has a {} of its own", skills.display(), CLAUDE_DIRS.join(" and a "))))
}

/// Claude Code's skills folder, where our folder of address files for its `@` goes.
pub fn claude_skills() -> PathBuf {
    paths::claude_dir().join(SKILLS)
}

/// Whether the address files are wanted in Claude Code's skills folder: it sends a prompt that names one, through our
/// prompt hook or our plugin.
pub fn claude_wanted() -> bool {
    let settings = std::fs::read_to_string(paths::claude_dir().join("settings.json")).ok();
    settings.and_then(|s| serde_json::from_str(&s).ok()).is_some_and(|v| crate::setup::claude_sends(&v))
}

/// Our folder in Claude Code's skills folder, as the manifest at `manifest` has it, and the address files of ours in it
/// now, by name.
pub fn claude_placed(manifest: &Path) -> Option<(PathBuf, Vec<String>)> {
    let m = load(manifest);
    let claudes = |d: &PathBuf| {
        d.file_name().is_some_and(|n| CLAUDE_DIRS.iter().any(|c| n == *c))
            && d.parent().and_then(Path::file_name).is_some_and(|n| n == SKILLS)
    };
    let dir = m.dirs.into_iter().find(claudes)?;
    let names = m.files.into_keys().filter(|n| n.ends_with(MD) && ours(&dir.join(n))).collect();
    Some((dir, names))
}

/// Whether the folder `dir` says it is ours: our `.ignore`, starting with `mark`, is in it.
fn says_ours(dir: &Path, mark: &str) -> bool {
    std::fs::read_to_string(dir.join(".ignore")).is_ok_and(|t| t.starts_with(mark))
}

/// Whether the `.git` in `dir` is a repository of ours (`index`), by its description: never anyone else's.
fn our_git(dir: &Path) -> bool {
    let dotgit = dir.join(".git");
    std::fs::symlink_metadata(&dotgit).is_ok_and(|m| m.is_dir())
        && std::fs::read_to_string(dotgit.join("description")).is_ok_and(|t| t == DESCRIPTION)
}

/// Git, in `dir` and in it alone: whatever the daemon was started with that would take it elsewhere goes. And none of
/// the person's own hooks (their `core.hooksPath`), nor a file watcher started for it (their `core.fsmonitor`).
fn git_in(dir: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C").arg(typed(dir));
    for c in [&format!("core.hooksPath={NO_HOOKS}"), "core.fsmonitor=false", "core.untrackedCache=false"] {
        cmd.arg("-c").arg(c);
    }
    for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_CEILING_DIRECTORIES"] {
        cmd.env_remove(var);
    }
    cmd.stdin(std::process::Stdio::null());
    // CREATE_NO_WINDOW: the daemon has no console, and git would flash one.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
    cmd
}

/// `path` as git takes it: not in Windows' verbatim form (`\\?\C:\…`), which canonicalizing gives
/// (`util::ordinary_path`).
fn typed(path: &Path) -> PathBuf {
    path.to_str().and_then(crate::util::ordinary_path).map_or_else(|| path.to_path_buf(), PathBuf::from)
}

/// Runs `cmd`; what git said when it failed.
fn ran(mut cmd: std::process::Command) -> io::Result<()> {
    let out = cmd.output()?;
    if out.status.success() {
        return Ok(());
    }
    Err(io::Error::other(format!("git: {}", String::from_utf8_lossy(&out.stderr).trim())))
}

/// Puts the address files `names` in the git index of `dir`, the folder for Claude's desktop app, which its `@` lists
/// from: a repository made there for that, which nothing is ever committed to, and which has those files alone (not
/// our `.ignore`). Only when they changed (`changed`) or there is no index yet. The index is written beside the one
/// there and put in its place, so the app reading it meanwhile lists the files from before or from after. A `.git`
/// there that isn't ours is left alone. Made with none of the person's templates (their `init.templateDir`), and with
/// settings of its own (`own_config`), which one made before them gets as well.
fn index<'a>(dir: &Path, names: impl Iterator<Item = &'a String>, changed: bool) -> io::Result<bool> {
    let dotgit = dir.join(".git");
    let mut made = false;
    match std::fs::symlink_metadata(&dotgit) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let mut init = git_in(dir);
            init.args(["init", "-q", "--template="]);
            ran(init)?;
            std::fs::write(dotgit.join("description"), DESCRIPTION)?;
            made = true;
        }
        Err(e) => return Err(e),
        Ok(_) if !our_git(dir) => {
            return Err(io::Error::other(format!("{} is a repository of its own", dir.display())));
        }
        Ok(_) => {}
    }
    let config = dotgit.join("config");
    let had = match std::fs::read_to_string(&config) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        had => had?,
    };
    let own = own_config();
    let configured = !had.contains(&own);
    if configured {
        let sep = if had.is_empty() || had.ends_with('\n') { "" } else { "\n" };
        replace(&config, &format!("{had}{sep}{own}"))?;
    }
    if !changed && !made && dotgit.join("index").is_file() {
        return Ok(configured);
    }
    let fresh = dotgit.join("index.reason-tmp");
    let _ = std::fs::remove_file(&fresh);
    let mut add = git_in(dir);
    // Our repository named outright: git never looks for one above it, which would be the project's, whatever became
    // of ours meanwhile. `-f`: the person's own ignore rules (their global ones reach here) don't keep a name out.
    let (mut git_dir, mut work_tree) =
        (std::ffi::OsString::from("--git-dir="), std::ffi::OsString::from("--work-tree="));
    git_dir.push(typed(&dotgit));
    work_tree.push(typed(dir));
    add.env("GIT_INDEX_FILE", typed(&fresh)).arg(git_dir).arg(work_tree);
    add.args(["--literal-pathspecs", "add", "-f", "--"]).args(names);
    let added = ran(add).and_then(|()| std::fs::rename(&fresh, dotgit.join("index")));
    if added.is_err() {
        let _ = std::fs::remove_file(&fresh);
    }
    added.map(|()| true)
}

/// Whether the file at `path` is an address file of ours: one that says first what they all do.
fn ours(path: &Path) -> bool {
    crate::brand::has_address_mark(path)
}

/// Whether the `.rgignore` at `path` is ours: a file (not a link) whose first line says so (`RG_OURS`).
fn rg_ours(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
        && std::fs::read_to_string(path).is_ok_and(|t| t.starts_with(RG_OURS))
}

/// Whether Codex's address folder `dir` has a `.rgignore` of someone else's, which ours doesn't take the place of:
/// Claude Code may then list these files from a folder holding the project, beside its own.
fn rg_theirs(dir: &Path) -> bool {
    let rg = dir.join(RGIGNORE_FILE);
    std::fs::symlink_metadata(&rg).is_ok() && !rg_ours(&rg)
}

/// Puts `files` in the address folder `dir`, with our `ignore` where it has one, and takes out those of ours it has
/// that aren't among them. Names are compared composed (`util::nfc`), as a file system may give them back otherwise.
fn place(dir: &Path, files: &BTreeMap<String, Named>, ignore: Option<&str>, hide_from_rg: bool) -> io::Result<bool> {
    let mut changed = false;
    // Only the address folder itself: its project (or worktree) may have gone meanwhile, and isn't made again.
    if std::fs::symlink_metadata(dir).is_err() {
        std::fs::create_dir(dir)?;
        changed = true;
    }
    if let Some(ignore) = ignore {
        changed |= put(&dir.join(".ignore"), ignore)?;
    }
    // Codex's: never Claude Code's too (`RGIGNORE`) unless Antigravity is wired (whose `@` uses ripgrep). Ours, or
    // where there is none: someone's own stays as it is (`rg_theirs`, which `sync_for` tells of).
    let rg = dir.join(RGIGNORE_FILE);
    if ignore == Some(IGNORE) {
        if hide_from_rg {
            if std::fs::symlink_metadata(&rg).is_err() || rg_ours(&rg) {
                changed |= put(&rg, RGIGNORE)?;
            }
        } else if rg_ours(&rg) {
            std::fs::remove_file(&rg)?;
            changed = true;
        }
    }
    for (name, n) in files {
        changed |= put(&dir.join(name), &n.line)?;
    }
    for f in std::fs::read_dir(dir)?.flatten() {
        let name = crate::util::nfc(&f.file_name().to_string_lossy());
        if !files.contains_key(&name) && ours(&f.path()) {
            std::fs::remove_file(f.path())?;
            changed = true;
        }
    }
    Ok(changed)
}

/// Takes our files out of the address folder `dir` (`legacy`: one engines before this one placed, whose files are
/// `rn--…`), with our repository in it (Claude's desktop app's), and the folder too once nothing else is in it. A
/// folder that isn't one, or a link, is left alone.
fn unplace(dir: &Path, legacy: bool) -> io::Result<bool> {
    match std::fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    }
    let ignore_ours = legacy || says_ours(dir, OURS) || says_ours(dir, DESKTOP_OURS);
    let mut changed = false;
    if our_git(dir) {
        std::fs::remove_dir_all(dir.join(".git"))?;
        changed = true;
    }
    for f in std::fs::read_dir(dir)?.flatten() {
        let file = f.file_name().to_string_lossy().into_owned();
        // Our `.rgignore` by what it says itself, whoever's the folder is.
        let mine = if file == RGIGNORE_FILE {
            rg_ours(&f.path())
        } else {
            (file == ".ignore" && ignore_ours) || if legacy { file.starts_with(OLD_PREFIX) } else { ours(&f.path()) }
        };
        if mine {
            std::fs::remove_file(f.path())?;
            changed = true;
        }
    }
    if std::fs::remove_dir(dir).is_ok() {
        changed = true;
    }
    Ok(changed)
}

/// Writes the manifest at `path` atomically, and only when it changed; none at all for an empty one.
fn save(path: &Path, m: &Manifest) -> io::Result<bool> {
    if *m == Manifest::default() {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        };
    }
    let text = serde_json::to_string_pretty(m).map_err(io::Error::other)? + "\n";
    if std::fs::read_to_string(path).is_ok_and(|t| t == text) {
        return Ok(false);
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
        .map(|()| true)
}

/// What a pass did: whether anything changed, and what couldn't be done.
#[derive(Debug, Default)]
pub struct Synced {
    pub changed: bool,
    pub problems: Vec<String>,
}

/// What an address folder is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Codex's `@`, in a project (`.rn`).
    Codex,
    /// Claude's desktop app's `@`, in a project: a repository of ours, the files in its index (`.rnc`).
    Desktop,
    /// Claude Code's `@`, in its skills folder, the files as `.md`.
    Skills,
}

/// Places a file for each of `picks` in each of `folders` (Codex's/AGY's) and of `desktop` (Claude's desktop app's), and
/// as `.md` in our folder in Claude Code's skills folder `claude` (when it is wanted), takes out what this machine
/// placed before and no longer wants, and writes the manifest at `manifest` to match. With no picks there are none
/// anywhere. Only what differs is written. `lately`: what each file name stood for lately (`at::Seen::files`), which is
/// kept to (see `named`), as is what the manifest has now.
pub fn sync(
    manifest: &Path,
    folders: &[PathBuf],
    desktop: &[PathBuf],
    claude: Option<&Path>,
    picks: &[Pick],
    lately: &BTreeMap<String, String>,
) -> Synced {
    sync_for(manifest, folders, desktop, claude, true, picks, lately)
}

/// Same as `sync`, with explicit `hide_from_rg` control so hosts whose `@` search uses ripgrep (AGY) can list `.rn/`.
pub fn sync_for(
    manifest: &Path,
    folders: &[PathBuf],
    desktop: &[PathBuf],
    claude: Option<&Path>,
    hide_from_rg: bool,
    picks: &[Pick],
    lately: &BTreeMap<String, String>,
) -> Synced {
    let mut s = Synced::default();
    if let Some(dir) = manifest.parent()
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        s.problems.push(format!("address files: {}: {e}", dir.display()));
        return s;
    }
    // One pass at a time (the daemon's, `setup --remove`'s), each over in a moment. Not waiting on the lock as such:
    // on Windows that waits for the process holding it to end.
    let lock = manifest.with_extension("lock");
    let mut held = None;
    for _ in 0..100 {
        match crate::util::lock(&lock, false) {
            Ok(Some(l)) => {
                held = Some(l);
                break;
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
            Err(e) => {
                s.problems.push(format!("address files: {}: {e}", lock.display()));
                return s;
            }
        }
    }
    let Some(_held) = held else {
        s.problems.push("address files: another process kept updating them".into());
        return s;
    };
    let before = load(manifest);
    let mut lately = lately.clone();
    lately.extend(before.files.iter().map(|(name, e)| (name.clone(), e.address.clone())));
    let files = named(picks, &lately);
    // Claude Code's, the same as `.md`, which its `@` lists there.
    let claude_files: BTreeMap<String, Named> =
        files.iter().map(|(name, n)| (format!("{name}{MD}"), n.clone())).collect();
    // By their real paths, which a prompt's path is checked against.
    let real = |f: &Path| std::fs::canonicalize(f).unwrap_or_else(|_| f.to_path_buf());
    let reals = |folders: &[PathBuf]| -> Vec<PathBuf> {
        if files.is_empty() { Vec::new() } else { folders.iter().map(|f| real(f)).collect() }
    };
    let (folders, desktop) = (reals(folders), reals(desktop));
    // Every project folder this machine knows of now or placed in before.
    let mut all = before.folders.clone();
    for f in folders.iter().chain(&desktop) {
        if !all.contains(f) {
            all.push(f.clone());
        }
    }
    // Claude's desktop app's folders placed before, and the exclude files with their block: as the manifest has them,
    // or (from engines before it kept them apart) in `dirs`, and any of ours in a project folder it doesn't have (an
    // engine before them wrote it without).
    let (mut desktop_before, mut desktop_excludes_before) =
        (before.desktop_dirs.clone(), before.desktop_excludes.clone());
    for f in &all {
        for dir in DESKTOP_DIRS.iter().map(|n| f.join(n)).filter(|d| says_ours(d, DESKTOP_OURS)) {
            if let Some((exclude, _)) = exclude_for(f, &dir, true).filter(|(e, _)| !desktop_excludes_before.contains(e))
            {
                desktop_excludes_before.push(exclude);
            }
            if !desktop_before.contains(&dir) {
                desktop_before.push(dir);
            }
        }
    }
    let placed_before: Vec<PathBuf> = before.dirs.iter().chain(&desktop_before).cloned().collect();
    // Each folder's address folders: ours, never one of the project's own; and what each is for.
    let mut chosen: Vec<(PathBuf, PathBuf, Kind)> = Vec::new();
    for (f, kind) in folders.iter().map(|f| (f, Kind::Codex)).chain(desktop.iter().map(|f| (f, Kind::Desktop))) {
        match address_dir(f, kind, &placed_before) {
            Ok(dir) => chosen.push((f.clone(), dir, kind)),
            Err(e) => s.problems.push(format!("address files: {e}")),
        }
    }
    if let Some(skills) = claude.filter(|_| !files.is_empty()) {
        let made = std::fs::create_dir_all(skills).map(|()| real(skills));
        match made.and_then(|skills| Ok((claude_dir(&skills, &before.dirs)?, skills))) {
            Ok((dir, skills)) => chosen.push((skills, dir, Kind::Skills)),
            Err(e) => s.problems.push(format!("address files: {}: {e}", skills.display())),
        }
    }
    // Git is told first, so it never sees the files: each exclude file's lines, in our first block and (Claude's
    // desktop app's folders) in the other. Lines no longer wanted go once what they leave out has gone.
    let mut wanted: BTreeMap<PathBuf, [Vec<String>; 2]> = BTreeMap::new();
    let mut exclude_of: HashMap<&Path, PathBuf> = HashMap::new();
    for (f, dir, kind) in &chosen {
        if let Some((exclude, line)) = exclude_for(f, dir, *kind == Kind::Desktop) {
            let lines = &mut wanted.entry(exclude.clone()).or_default()[usize::from(*kind == Kind::Desktop)];
            if !lines.contains(&line) {
                lines.push(line);
            }
            exclude_of.insert(f, exclude);
        }
    }
    let mut told = Vec::new();
    for (exclude, [codex, desktop]) in &wanted {
        match set_blocks(exclude, &[(FILES, codex), (DESKTOP, desktop)], true) {
            Ok(changed) => {
                s.changed |= changed;
                told.push(exclude.clone());
            }
            Err(e) => s.problems.push(format!("address files: {}: {e}", exclude.display())),
        }
    }
    let (mut placed, mut dirs, mut desktop_dirs) = (Vec::new(), Vec::new(), Vec::new());
    let (mut projects, mut claude) = (false, false);
    for (f, dir, kind) in &chosen {
        if exclude_of.get(f.as_path()).is_some_and(|e| !told.contains(e)) {
            continue;
        }
        let done = match kind {
            Kind::Codex => place(dir, &files, Some(IGNORE), hide_from_rg).inspect(|_| {
                if rg_theirs(dir) {
                    let note = if hide_from_rg {
                        "Claude Code may list the address files beside it from a folder holding the project"
                    } else {
                        "Antigravity's @ may not list the address files beside it"
                    };
                    s.problems.push(format!(
                        "address files: {} isn't {}'s, so it is left as it is; {note}",
                        dir.join(RGIGNORE_FILE).display(),
                        crate::BRAND
                    ));
                }
            }),
            // Its index only in a git checkout, whose `@` lists only what git tracks: elsewhere it lists the folder.
            // The files are placed (and kept track of, to be taken out) when the index can't be written.
            Kind::Desktop => place(dir, &files, Some(DESKTOP_IGNORE), false).map(|changed| {
                if !exclude_of.contains_key(f.as_path()) {
                    return changed;
                }
                index(dir, files.keys(), changed).unwrap_or_else(|e| {
                    s.problems.push(format!("address files: {}: {e}", dir.display()));
                    false
                }) | changed
            }),
            Kind::Skills => place(dir, &claude_files, None, false),
        };
        match done {
            Ok(changed) => {
                s.changed |= changed;
                if *kind == Kind::Skills {
                    claude = true;
                } else {
                    projects = true;
                    if !placed.contains(f) {
                        placed.push(f.clone());
                    }
                }
                if *kind == Kind::Desktop { &mut desktop_dirs } else { &mut dirs }.push(dir.clone());
            }
            Err(e) => s.problems.push(format!("address files: {}: {e}", dir.display())),
        }
    }
    let entries = |files: BTreeMap<String, Named>, kept: bool| {
        files.into_iter().filter(move |_| kept).map(|(name, n)| (name, n.entry))
    };
    let files = entries(files, projects).chain(entries(claude_files, claude)).collect();
    let with = |i: usize| told.iter().filter(|e| !wanted[*e][i].is_empty()).cloned().collect();
    let (excludes, desktop_excludes) = (with(0), with(1));
    let after = Manifest { folders: placed, dirs, excludes, files, desktop_dirs, desktop_excludes };
    match save(manifest, &after) {
        Ok(changed) => s.changed |= changed,
        Err(e) => s.problems.push(format!("address files: {}: {e}", manifest.display())),
    }
    // What should go only now that the manifest no longer has it.
    let mut gone: Vec<&PathBuf> = Vec::new();
    for dir in placed_before.iter().filter(|d| !after.dirs.contains(d) && !after.desktop_dirs.contains(d)) {
        if !gone.contains(&dir) {
            gone.push(dir);
        }
    }
    for dir in gone {
        match unplace(dir, false) {
            Ok(changed) => s.changed |= changed,
            Err(e) => s.problems.push(format!("address files: {}: {e}", dir.display())),
        }
    }
    // What engines before this one placed, in the folder they used, goes; their names are still known (`at::Seen`).
    for f in &all {
        match unplace(&f.join(OLD_DIR), true) {
            Ok(changed) => s.changed |= changed,
            Err(e) => s.problems.push(format!("address files: {}: {e}", f.display())),
        }
    }
    // Each exclude file's blocks as they are wanted now, with what they left out gone: none where nothing is.
    let mut known: Vec<&PathBuf> = Vec::new();
    for e in before.excludes.iter().chain(&desktop_excludes_before).chain(&told) {
        if !known.contains(&e) && (told.contains(e) || !wanted.contains_key(e)) {
            known.push(e);
        }
    }
    for e in known {
        let [codex, desktop] = wanted.get(e).cloned().unwrap_or_default();
        match set_blocks(e, &[(FILES, &codex), (DESKTOP, &desktop)], false) {
            Ok(changed) => s.changed |= changed,
            Err(err) => s.problems.push(format!("address files: {}: {err}", e.display())),
        }
    }
    s
}

/// Takes every address file this machine placed out again, with the manifest and our blocks (`setup --remove`).
pub fn clean(manifest: &Path) -> Synced {
    sync(manifest, &[], &[], None, &[], &BTreeMap::new())
}

/// Whether the address files are wanted: Codex or AGY runs Reason Network's prompt hook, which sends what names one.
pub fn wanted() -> bool {
    std::fs::read_to_string(crate::hosts::codex::home().join("hooks.json"))
        .is_ok_and(|s| s.contains("hook codex user-prompt-submit"))
        || crate::setup::agy_sends()
}

/// Whether Antigravity runs Reason Network's `PreInvocation` hook so `.rn/` should stay searchable by ripgrep.
pub fn agy_wanted() -> bool {
    crate::setup::agy_sends()
}

/// The path a prompt starts with, as a host puts a picked file in, and the rest of the prompt; when it may be an
/// address file, by the name of the folder it is in (`DIRS`, `DESKTOP_DIRS`, `CLAUDE_DIRS` in a `skills` folder for a
/// `.md`, or `rn--…` in `OLD_DIR`): which folder it is, is `lead`'s to say. Codex's terminal puts the path in from the
/// folder it works in, in double quotes when it has a space; Claude Code and AGY `@` and the path (desktop apps or AGY
/// `@[path]`, `@[name](path)`, or `file://` / `codex-file-mention://` links).
fn leading(prompt: &str) -> Option<(String, &str)> {
    let trimmed = prompt.trim_start();
    let had_at = trimmed.starts_with('@');
    let text = trimmed.strip_prefix('@').unwrap_or(trimmed);
    let (path, rest) = if text.starts_with('[') {
        link(text).or_else(|| had_at.then(|| at_bracket(text)).flatten())?
    } else if let Some(quoted) = text.strip_prefix('"') {
        let end = quoted.find('"')?;
        (quoted[..end].to_string(), &quoted[end + 1..])
    } else {
        let (path, rest) = text.split_at(text.find(char::is_whitespace).unwrap_or(text.len()));
        (path.to_string(), rest)
    };
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let p = Path::new(&path);
    let (name, dir) = (p.file_name()?.to_str()?, p.parent()?.file_name()?);
    let claudes = || {
        CLAUDE_DIRS.iter().any(|d| dir == *d)
            && name.ends_with(MD)
            && p.parent().and_then(Path::parent).and_then(Path::file_name).is_some_and(|s| s == SKILLS)
    };
    let ours = (DIRS.iter().chain(&DESKTOP_DIRS).any(|d| dir == *d) || claudes()) && !name.starts_with('.')
        || (dir == OLD_DIR && name.starts_with(OLD_PREFIX));
    ours.then_some((path, rest))
}

/// A Markdown link that `text` starts with: the path it goes to, and what follows it. As Codex's desktop app writes a
/// file it was given (`\\`, `\[`, `\]` escaped in the name, `\\` and `\)` in the link), optionally in `<…>` or with a
/// title; a `codex-file-mention://` or `file://` link is percent-encoded.
fn link(text: &str) -> Option<(String, &str)> {
    let mut chars = text.char_indices().skip(1);
    let close = loop {
        match chars.next()? {
            (_, '\\') => {
                chars.next()?;
            }
            (i, ']') => break i,
            _ => {}
        }
    };
    let target = text[close + 1..].strip_prefix('(')?;
    let mut href = String::new();
    let mut end = None;
    let mut it = target.char_indices();
    while let Some((i, c)) = it.next() {
        match c {
            '\\' => href.push(it.next()?.1),
            ')' => {
                end = Some(i);
                break;
            }
            c => href.push(c),
        }
    }
    let rest = &target[end? + 1..];
    let mut href = href.trim();
    if let Some(angled) = href.strip_prefix('<') {
        href = angled.split_once('>')?.0;
    } else if let Some((path, title)) = href.split_once(char::is_whitespace)
        && title.trim_start().starts_with(['"', '\'', '('])
    {
        href = path;
    }
    let path = if href.starts_with("file://") {
        crate::projects::file_path(href)?
    } else if let Some(encoded) = href.strip_prefix("codex-file-mention://") {
        percent_decoded(encoded)?
    } else {
        href.to_string()
    };
    Some((path, rest))
}

/// Antigravity's `@[path]` mention syntax when not followed by `(href)`.
fn at_bracket(text: &str) -> Option<(String, &str)> {
    let mut inner = String::new();
    let mut end = None;
    let mut chars = text.char_indices().skip(1);
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => inner.push(chars.next()?.1),
            ']' => {
                end = Some(i);
                break;
            }
            c => inner.push(c),
        }
    }
    let rest = &text[end? + 1..];
    let href = inner.trim();
    let path = if href.starts_with("file://") { crate::projects::file_path(href)? } else { href.to_string() };
    Some((path, rest))
}

/// `%XX` decoded, as a link's path is; none when it doesn't decode to text.
fn percent_decoded(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Whether the address folder `dir` is one for Claude's desktop app, by its name.
pub fn for_desktop(dir: &Path) -> bool {
    dir.file_name().is_some_and(|n| DESKTOP_DIRS.iter().any(|d| n == *d))
}

/// Whether a prompt starts with what may be an address file's path: what is checked before reading the manifest.
pub fn may_lead(prompt: &str) -> bool {
    leading(prompt).is_some()
}

/// What a prompt that starts with an address file's path names, by the manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Led<'a> {
    /// A file this machine placed, what it stands for, and the rest of the prompt (the message).
    File(Entry, &'a str),
    /// A file in an address folder of ours (or `rn--…` in the folder engines before this one used, which is gone since)
    /// that this machine doesn't keep (any more): the pick it was for is gone (a project or session taken off,
    /// renamed). Never a prompt for the model: it was picked to be sent. And the rest of the prompt.
    Gone(String, &'a str),
    /// A file in a folder with the name ours have that isn't one of ours (someone's own, or one of ours that is gone
    /// with its project): theirs, unless its name is one an address file of ours had (`at::Seen`). And the rest of
    /// the prompt.
    Elsewhere(String, &'a str),
    /// Followed by another: a message to two is no send to the first.
    Two,
}

/// The address file a prompt starts with, `cwd` being the folder the session works in (where the host's `@` searched,
/// or below it), by the manifest at `manifest`. None when it doesn't start with one's path, or with a file of
/// someone's own in a folder of ours.
pub fn lead<'a>(prompt: &'a str, cwd: &Path, manifest: &Path) -> Option<Led<'a>> {
    let (path, rest) = leading(prompt)?;
    let p = Path::new(&path);
    let name = crate::util::nfc(p.file_name()?.to_str()?);
    let parent = p.parent()?;
    if parent.file_name()? != OLD_DIR {
        // The folder it is in, really (a path from somewhere else, through links or `..`, that comes to the same), from
        // where the session works or a folder above it: one this machine placed, or someone's own.
        let m = load(manifest);
        let found = cwd.ancestors().find_map(|base| std::fs::canonicalize(base.join(parent)).ok());
        let placed = |d: &PathBuf| m.dirs.contains(d) || m.desktop_dirs.contains(d);
        let Some(dir) = found.filter(placed) else { return Some(Led::Elsewhere(name, rest)) };
        let file = dir.join(&name);
        if std::fs::symlink_metadata(&file).is_ok() && !ours(&file) {
            return None;
        }
        if may_lead(rest) {
            return Some(Led::Two);
        }
        return Some(match m.files.get(&name) {
            Some(entry) => Led::File(entry.clone(), rest),
            None => Led::Gone(name, rest),
        });
    }
    if may_lead(rest) {
        return Some(Led::Two);
    }
    Some(Led::Gone(name, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(person: &str, machine: &str, project: &str, session: Option<&str>) -> Pick {
        let name = session.unwrap_or(project);
        Pick {
            handle: match session {
                None => format!("{person}-{project}"),
                Some(s) => format!("{person}-{project}-{s}"),
            },
            address: format!("{person}@{machine}/{name}"),
            person: person.into(),
            machine: machine.into(),
            project: project.into(),
            session: session.map(String::from),
            agent: None,
            status: "idle".into(),
            online: true,
            sessions: 1,
            mine: false,
            description: String::new(),
            person_name: None,
            project_name: None,
            spellings: Vec::new(),
            device: None,
            label: None,
            // As this machine's own project: a file of its own (`at::shown`), whatever the test is of files.
            here: true,
        }
    }

    fn temp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("reason-network-addresses-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::canonicalize(d).unwrap()
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git").arg("-C").arg(as_typed(dir)).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// `path` as a host, a person or git writes it: not in Windows' verbatim form (`\\?\C:\…`), which canonicalizing
    /// gives, in which `/` is no separator and git can't work. The folders here have plain names, which the ordinary
    /// form names the same (`util::ordinary_path`).
    fn as_typed(path: &Path) -> PathBuf {
        path.to_str().and_then(crate::util::ordinary_path).map_or_else(|| path.to_path_buf(), PathBuf::from)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut n: Vec<String> = std::fs::read_dir(dir.join(DIRS[0]))
            .map(|r| r.flatten().map(|f| f.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        n.sort();
        n
    }

    /// `p`, with the handle `at::picks` gives it among the others.
    fn handled(p: Pick, handle: &str) -> Pick {
        Pick { handle: handle.into(), ..p }
    }

    /// A project's file is named as its pick is in Claude Code's list, its handle (`/` as `+`); the line in it says whose
    /// it is.
    #[test]
    fn every_pick_gets_a_file_named_by_its_handle_none_shared() {
        let none = BTreeMap::new();
        let picks = vec![
            pick("chunlin", "laptop", "maxgent", None),
            // A session gets none: Codex would list dozens for a person's name.
            handled(pick("chunlin", "laptop", "warehouse", Some("warehouse-claude")), "chunlin-warehouse-claude"),
            // On two machines: by the machine as well.
            handled(pick("chunlin", "laptop", "warehouse", None), "chunlin-warehouse@laptop"),
            handled(pick("chunlin", "desktop", "warehouse", None), "chunlin-warehouse@desktop"),
            // Names that read alike on the same machine: by the exact address.
            handled(pick("a-b", "m", "c", None), "a-b@m/c"),
            handled(pick("a", "m", "b-c", None), "a@m/b-c"),
        ];
        let files = named(&picks, &none);
        let got: Vec<(&str, &str)> = files.iter().map(|(n, f)| (n.as_str(), f.entry.address.as_str())).collect();
        assert_eq!(
            got,
            vec![
                ("a-b@m+c", "a-b@m/c"),
                ("a@m+b-c", "a@m/b-c"),
                ("chunlin-maxgent", "chunlin@laptop/maxgent"),
                ("chunlin-warehouse@desktop", "chunlin@desktop/warehouse"),
                ("chunlin-warehouse@laptop", "chunlin@laptop/warehouse"),
            ]
        );
        assert_eq!(files["chunlin-maxgent"].entry.handle, "chunlin-maxgent");
        assert!(files["chunlin-maxgent"].line.starts_with("Starling 地址 chunlin@laptop/maxgent："));
        assert!(files.values().all(|f| f.line.ends_with('\n') && f.line.matches('\n').count() == 1));
    }

    /// Where its person's or project's name is known as written, that follows the handle, so typing either finds it.
    /// A name that stood for another address lately isn't given to this one.
    #[test]
    fn a_name_as_written_follows_the_handle_and_a_name_never_goes_to_another_than_lately() {
        let none = BTreeMap::new();
        let mut wh = handled(pick("chun-lin", "laptop", "cang-ku", None), "chun-lin-cang-ku");
        (wh.person_name, wh.project_name) = (Some("春林".into()), Some("仓库".into()));
        let session = Pick {
            handle: "chun-lin-cang-ku-claude".into(),
            session: Some("cang-ku-claude".into()),
            address: "chun-lin@laptop/cang-ku-claude".into(),
            ..wh.clone()
        };
        let mut maxgent = pick("chunlin", "2014demacbook-pro", "maxgent", None);
        maxgent.person_name = Some("春 林!".into());
        let named_ = |n: &str, a: &str| (n.to_string(), a.to_string());
        assert_eq!(
            super::names(&[wh.clone(), session, maxgent], &none),
            vec![
                named_("chun-lin-cang-ku-仓库", "chun-lin@laptop/cang-ku"),
                named_("chunlin-maxgent", "chunlin@2014demacbook-pro/maxgent"),
            ]
        );
        // A project's row says the project as written, and its person by account alone (`at::shown`).
        let line = &named(std::slice::from_ref(&wh), &none)["chun-lin-cang-ku-仓库"].line;
        assert!(!line.contains("春林") && line.contains("chun-lin 在 laptop 上的项目 仓库（cang-ku）"), "{line}");
        // Moved to the desktop: the laptop's name isn't the desktop's while a list may still show it as the laptop's.
        let moved = Pick { machine: "desktop".into(), address: "chun-lin@desktop/cang-ku".into(), ..wh.clone() };
        let lately = BTreeMap::from([("chun-lin-cang-ku-仓库".to_string(), wh.address.clone())]);
        assert_eq!(super::names(std::slice::from_ref(&moved), &lately)[0].0, "chun-lin-cang-ku@desktop-仓库");
        assert_eq!(super::names(std::slice::from_ref(&moved), &none)[0].0, "chun-lin-cang-ku-仓库");
        assert_eq!(super::names(std::slice::from_ref(&wh), &lately)[0].0, "chun-lin-cang-ku-仓库");
    }

    /// A row a person: each machine of theirs that takes messages as a whole has one file, named as they are shown
    /// (`春林（chunlin）`), what follows `@` for it in brackets, so two of the same nickname never meet; their projects
    /// have none. Machines without a desk (a headless cloud node, an engine without a desk, or this machine itself)
    /// have one file per project, named by account and project alone.
    #[test]
    fn a_file_a_person_named_as_they_are_shown() {
        let none = BTreeMap::new();
        let device = |person: &str, machine: &str, nick: Option<&str>| Pick {
            handle: person.into(),
            address: format!("{person}@{machine}"),
            project: String::new(),
            device: Some(person.into()),
            person_name: nick.map(Into::into),
            ..pick(person, machine, "", None)
        };
        let project = |person: &str, machine: &str, name: &str| Pick {
            person_name: Some("春林".into()),
            here: false,
            ..handled(pick(person, machine, name, None), &format!("{person}-{name}"))
        };
        let session = Pick { session: Some("api-claude".into()), ..project("alice", "air", "api") };
        let mine = Pick { here: true, ..project("me", "mine", "notes") };
        let picks = [
            device("alice", "air", Some("春林")),
            device("chunlin", "xps", Some("春林")),
            device("max", "pc", None),
            project("alice", "air", "api"),
            session,
            project("chunlin", "xps", "api"),
            // A machine without a desk (cloud node or older engine): listed by account and project alone.
            project("older", "box", "web"),
            mine,
        ];
        let named_ = |n: &str, a: &str| (n.to_string(), a.to_string());
        assert_eq!(
            super::names(&picks, &none),
            vec![
                named_("max", "max@pc"),
                // This machine's own project: by account and project alone, never the nickname.
                named_("me-notes", "me@mine/notes"),
                named_("older-web", "older@box/web"),
                named_("春林（alice）", "alice@air"),
                named_("春林（chunlin）", "chunlin@xps"),
            ]
        );
        let files = named(&picks, &none);
        assert!(files["春林（alice）"].line.contains("春林（alice） 的电脑 air"), "{}", files["春林（alice）"].line);
        // Two machines of one person's: each by its own, in brackets.
        let two = [
            Pick { handle: "chunlin@xps".into(), ..device("chunlin", "xps", Some("春林")) },
            Pick { handle: "chunlin@air".into(), ..device("chunlin", "air", Some("春林")) },
        ];
        let names: Vec<String> = super::names(&two, &none).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["春林（chunlin@air）", "春林（chunlin@xps）"]);
    }

    /// Codex's `@` searches every folder under the session's: a folder of ours inside another (a worktree in the
    /// checkout) gets no files of Codex's, so a person is one row from the outer one; unless the outer one's git
    /// ignores it, which Codex's search then doesn't go into.
    #[test]
    fn a_folder_inside_another_gets_no_files_of_codexs_unless_ignored_there() {
        let d = temp();
        let main = d.join("main");
        std::fs::create_dir_all(&main).unwrap();
        git(&main, &["init", "-q"]);
        std::fs::write(main.join("a"), "a").unwrap();
        git(&main, &["add", "a"]);
        git(&main, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "a"]);
        let (inside, beside) = (main.join(".claude/worktrees/x"), d.join("beside"));
        git(&main, &["worktree", "add", "-q", &as_typed(&inside).display().to_string(), "-b", "x"]);
        git(&main, &["worktree", "add", "-q", &as_typed(&beside).display().to_string(), "-b", "y"]);
        let all = [main.clone(), inside.clone(), beside.clone()];
        assert_eq!(for_codex(&all), [main.clone(), beside.clone()]);
        std::fs::write(main.join(".gitignore"), ".claude/worktrees/\n").unwrap();
        assert_eq!(for_codex(&all), all);
        // Git ignores a project inside it, and a `.ignore` lets it back in, which Codex's search goes by over git's
        // rules: reached, so left out.
        let inner = main.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(main.join(".gitignore"), ".claude/worktrees/\ninner/\n").unwrap();
        let both = [main.clone(), inner.clone()];
        assert_eq!(for_codex(&both), both, "ignored by git alone");
        std::fs::write(main.join(".ignore"), "!inner/\n!inner/**\n").unwrap();
        assert_eq!(for_codex(&both), std::slice::from_ref(&main));
        // Outside a git checkout git's rules don't count: a `.gitignore` there leaves nothing out of its search.
        let plain = d.join("plain");
        let under = plain.join("sub");
        std::fs::create_dir_all(&under).unwrap();
        std::fs::write(plain.join(".gitignore"), "sub/\n").unwrap();
        assert_eq!(for_codex(&[plain.clone(), under.clone()]), std::slice::from_ref(&plain));
        std::fs::write(plain.join(".ignore"), "sub/\n").unwrap();
        assert_eq!(for_codex(&[plain.clone(), under.clone()]), [plain, under]);
        let _ = std::fs::remove_dir_all(d);
    }

    /// A `.rgignore` is ours only where it says so itself. Codex's folder from an engine before it has none: ours goes
    /// in; ours of an older text is brought up to date. One of someone's own there is never written over, and is said;
    /// one of someone's own in Claude's desktop app's folder, where Reason Network never puts one, stays too when our
    /// files go, as does theirs in Codex's.
    #[test]
    fn a_rgignore_is_ours_only_where_it_says_so() {
        let d = temp();
        let (proj, manifest) = (d.join("proj"), d.join("home").join("address-files.json"));
        std::fs::create_dir_all(proj.join(DIRS[0])).unwrap();
        let none = BTreeMap::new();
        let picks = [pick("alex", "mbp", "api", None)];
        let rn = proj.join(DIRS[0]);
        // An engine before it: its `.ignore` (without the `.rgignore` line), no `.rgignore`.
        std::fs::write(rn.join(".ignore"), format!("{OURS}, which git leaves out (info/exclude).\n!/*\n/.ignore\n"))
            .unwrap();
        let s = sync(&manifest, std::slice::from_ref(&proj), &[], None, &picks, &none);
        let all = |p: &Path| std::fs::read_dir(p).map(|r| r.flatten().map(|e| e.path()).collect::<Vec<_>>());
        assert!(s.problems.is_empty() && rn.join("alex-api").is_file(), "{s:?} {:?} {:?}", all(&proj), all(&rn));
        let read = |f: &str| std::fs::read_to_string(rn.join(f)).unwrap();
        assert_eq!((read(".ignore"), read(RGIGNORE_FILE)), (IGNORE.to_string(), RGIGNORE.to_string()));
        std::fs::write(rn.join(RGIGNORE_FILE), format!("{RG_OURS} (an older text)\n*\n")).unwrap();
        sync(&manifest, std::slice::from_ref(&proj), &[], None, &picks, &none);
        assert_eq!(read(RGIGNORE_FILE), RGIGNORE);
        // Someone's own: kept, and said.
        std::fs::write(rn.join(RGIGNORE_FILE), "my-sensitive-files/**\n").unwrap();
        let s = sync(&manifest, std::slice::from_ref(&proj), &[], None, &picks, &none);
        assert_eq!(read(RGIGNORE_FILE), "my-sensitive-files/**\n");
        assert!(s.problems.iter().any(|p| p.contains(".rgignore isn't Starling's")), "{s:?}");
        // Claude's desktop app's folder: ours, then someone puts a `.rgignore` of their own in it.
        sync(&manifest, std::slice::from_ref(&proj), std::slice::from_ref(&proj), None, &picks, &none);
        let rnc = proj.join(DESKTOP_DIRS[0]);
        assert!(rnc.join("alex-api").is_file() && !rnc.join(RGIGNORE_FILE).exists());
        std::fs::write(rnc.join(RGIGNORE_FILE), "theirs\n").unwrap();
        // Cleaned up: our files go, theirs stay, and so do the folders holding them.
        assert!(clean(&manifest).changed);
        assert_eq!(read(RGIGNORE_FILE), "my-sensitive-files/**\n");
        assert_eq!(std::fs::read_to_string(rnc.join(RGIGNORE_FILE)).unwrap(), "theirs\n");
        assert!(!rn.join("alex-api").exists() && !rnc.join("alex-api").exists());
        // Ours alone: it goes with the folder. (The `.rn` left holding theirs is theirs now: taken out first.)
        std::fs::remove_dir_all(&rn).unwrap();
        sync(&manifest, std::slice::from_ref(&proj), &[], None, &picks, &none);
        assert_eq!(read(RGIGNORE_FILE), RGIGNORE);
        assert!(clean(&manifest).changed);
        assert!(!rn.exists(), "{:?}", std::fs::read_dir(&rn).map(|r| r.count()));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn agy_address_files_omit_and_remove_our_rgignore_while_keeping_theirs() {
        let d = temp();
        let (proj, manifest) = (d.join("proj"), d.join("home").join("address-files.json"));
        std::fs::create_dir_all(&proj).unwrap();
        let none = BTreeMap::new();
        let picks = [pick("alex", "mbp", "api", None)];
        let rn = proj.join(DIRS[0]);

        // Initial Codex sync writes RGIGNORE; switching to hide_from_rg = false removes only ours.
        sync(&manifest, std::slice::from_ref(&proj), &[], None, &picks, &none);
        assert!(rn.join(RGIGNORE_FILE).is_file());
        let s = sync_for(&manifest, std::slice::from_ref(&proj), &[], None, false, &picks, &none);
        assert!(s.changed && s.problems.is_empty(), "{s:?}");
        assert!(!rn.join(RGIGNORE_FILE).exists());
        assert!(rn.join(".ignore").is_file() && rn.join("alex-api").is_file());

        // Custom .rgignore stays intact and surfaces the AGY notice.
        std::fs::write(rn.join(RGIGNORE_FILE), "my-sensitive-files/**\n").unwrap();
        let s = sync_for(&manifest, std::slice::from_ref(&proj), &[], None, false, &picks, &none);
        assert_eq!(std::fs::read_to_string(rn.join(RGIGNORE_FILE)).unwrap(), "my-sensitive-files/**\n");
        assert!(s.problems.iter().any(|p| p.contains("Antigravity's @ may not list")), "{s:?}");
        let _ = std::fs::remove_dir_all(d);
    }

    /// Codex's search follows links: a folder of ours that a link in another of ours comes to (inside it and ignored
    /// by git there, or outside it altogether) is reached all the same, and gets none of Codex's files; a link git
    /// ignores there isn't followed, and one through a folder that isn't ours is. Of those linking round (two, three),
    /// the first keeps its own, never none.
    #[cfg(unix)]
    #[test]
    fn a_folder_a_link_comes_to_is_reached_and_of_those_linking_round_one_keeps_its_own() {
        use std::os::unix::fs::symlink;
        let d = temp();
        let (outer, outside) = (d.join("outer"), d.join("outside"));
        let inner = outer.join("inner");
        for dir in [&inner, &outside] {
            std::fs::create_dir_all(dir).unwrap();
        }
        git(&outer, &["init", "-q"]);
        std::fs::write(outer.join(".gitignore"), "inner/\n").unwrap();
        let (with_inner, with_outside) = ([outer.clone(), inner.clone()], [outer.clone(), outside.clone()]);
        assert_eq!(for_codex(&with_inner), with_inner, "ignored, and no way in");
        assert_eq!(for_codex(&with_outside), with_outside);
        symlink(&inner, outer.join("link")).unwrap();
        symlink(&outside, outer.join("away")).unwrap();
        assert_eq!(for_codex(&with_inner), std::slice::from_ref(&outer));
        assert_eq!(for_codex(&with_outside), std::slice::from_ref(&outer));
        // Links git ignores: Codex's search doesn't go through them.
        std::fs::write(outer.join(".gitignore"), "inner/\nlink\naway\n").unwrap();
        assert_eq!(for_codex(&with_inner), with_inner);
        assert_eq!(for_codex(&with_outside), with_outside);
        // Two that link to each other: the first keeps its own.
        let (a, b) = (d.join("a"), d.join("b"));
        for dir in [&a, &b] {
            std::fs::create_dir_all(dir).unwrap();
        }
        symlink(&b, a.join("to-b")).unwrap();
        symlink(&a, b.join("to-a")).unwrap();
        assert_eq!(for_codex(&[a.clone(), b.clone()]), std::slice::from_ref(&a));
        assert_eq!(for_codex(&[b.clone(), a.clone()]), std::slice::from_ref(&b));
        // Three linking round (x to y, y to z, z to x): Codex's search goes on through each link, so each reaches
        // all; the first keeps its own, never none.
        let (x, y, z) = (d.join("x"), d.join("y"), d.join("z"));
        for dir in [&x, &y, &z] {
            std::fs::create_dir_all(dir).unwrap();
        }
        symlink(&y, x.join("to-y")).unwrap();
        symlink(&z, y.join("to-z")).unwrap();
        symlink(&x, z.join("to-x")).unwrap();
        assert_eq!(for_codex(&[x.clone(), y.clone(), z.clone()]), std::slice::from_ref(&x));
        assert_eq!(for_codex(&[z.clone(), x.clone(), y.clone()]), std::slice::from_ref(&z));
        // A link to a folder that isn't ours, with a link in it to one of ours: Codex's search goes on through both.
        let (from, bridge, to) = (d.join("from"), d.join("bridge"), d.join("to"));
        for dir in [&from, &bridge, &to] {
            std::fs::create_dir_all(dir).unwrap();
        }
        symlink(&bridge, from.join("next")).unwrap();
        symlink(&to, bridge.join("next")).unwrap();
        assert_eq!(for_codex(&[from.clone(), to.clone()]), std::slice::from_ref(&from));
        // A folder linking into the round from outside it reaches them all: it alone keeps its own.
        let w = d.join("w");
        std::fs::create_dir_all(&w).unwrap();
        symlink(&y, w.join("to-y")).unwrap();
        assert_eq!(for_codex(&[x.clone(), y.clone(), z.clone(), w.clone()]), std::slice::from_ref(&w));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn our_block_goes_in_and_out_leaving_the_rest_as_it_was() {
        let lines = vec!["/.rn/*".to_string()];
        for text in ["", "# git's own\n*.log\n", "no newline at the end", "a\r\nb\r\n"] {
            let with = with_block(text, FILES, &lines);
            assert!(with.contains("\n/.rn/*\n") && with.starts_with(text.trim_end_matches('\n')));
            assert_eq!(with_block(&with, FILES, &lines), with, "once only");
            let without = with_block(&with, FILES, &[]);
            match text {
                "no newline at the end" => assert_eq!(without, "no newline at the end\n"),
                _ => assert_eq!(without, text),
            }
        }
        // In the middle, as someone moved it: replaced where it is, taken out from there.
        let text = format!("top\n{BEGIN}\nold\n{END}\nbottom\n");
        assert_eq!(with_block(&text, FILES, &lines), format!("top\n{BEGIN}\n/.rn/*\n{END}\nbottom\n"));
        assert_eq!(with_block(&text, FILES, &[]), "top\nbottom\n");
        // Only a whole block of ours counts; a line merely mentioning it is someone else's.
        let mentioned = format!("x {BEGIN}\nkeep\n");
        assert_eq!(with_block(&mentioned, FILES, &[]), mentioned);
        let unended = format!("{BEGIN}\nkeep\n");
        assert_eq!(with_block(&unended, FILES, &[]), unended);
        // The block for Claude's desktop app's folders is another, before or after the first: each goes in and out
        // leaving the other as it is. Engines before it know only the first, by its lines, which this one's don't have.
        let desktop = vec!["/.rnc/".to_string()];
        for both in [
            with_block(&with_block("x\n", FILES, &lines), DESKTOP, &desktop),
            with_block(&with_block("x\n", DESKTOP, &desktop), FILES, &lines),
        ] {
            assert_eq!((block_lines(&both, FILES), block_lines(&both, DESKTOP)), (lines.clone(), desktop.clone()));
            assert_eq!(with_block(&both, FILES, &[]), with_block("x\n", DESKTOP, &desktop));
            assert_eq!(with_block(&both, DESKTOP, &[]), with_block("x\n", FILES, &lines));
        }
        assert!(![BEGIN, END].iter().any(|old| DESKTOP.begin.contains(old) || DESKTOP.end.contains(old)));
        // Written whole, with its permissions, and nothing left beside it.
        let d = temp();
        let exclude = d.join("info").join("exclude");
        std::fs::create_dir_all(d.join("info")).unwrap();
        std::fs::write(&exclude, "# git's own\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&exclude, std::os::unix::fs::PermissionsExt::from_mode(0o640)).unwrap();
        assert!(set_blocks(&exclude, &[(FILES, &lines)], false).unwrap());
        assert!(std::fs::read_to_string(&exclude).unwrap().starts_with("# git's own\n"));
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&exclude).unwrap().permissions()) & 0o777,
            0o640
        );
        let beside: Vec<_> = std::fs::read_dir(d.join("info")).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(beside, [std::ffi::OsString::from("exclude")]);
        // Adding keeps the lines a block has; then it holds those wanted alone.
        let more = vec!["/b/.rn/*".to_string()];
        assert!(set_blocks(&exclude, &[(FILES, &more), (DESKTOP, &desktop)], true).unwrap());
        let text = std::fs::read_to_string(&exclude).unwrap();
        assert_eq!(block_lines(&text, FILES), ["/.rn/*", "/b/.rn/*"]);
        assert!(!set_blocks(&exclude, &[(FILES, &lines), (DESKTOP, &desktop)], true).unwrap(), "nothing to add");
        assert!(set_blocks(&exclude, &[(FILES, &more), (DESKTOP, &[])], false).unwrap());
        let text = std::fs::read_to_string(&exclude).unwrap();
        assert_eq!((block_lines(&text, FILES), block_lines(&text, DESKTOP)), (more, Vec::new()));
        assert!(text.starts_with("# git's own\n") && !text.contains(DESKTOP.begin));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn associated_folders_receive_addresses_after_the_original_folder_is_removed() {
        let d = temp();
        let original = d.join("original");
        let notes = d.join("notes");
        std::fs::create_dir_all(&notes).unwrap();
        let notes = std::fs::canonicalize(notes).unwrap();
        let cfg = Config {
            projects: vec![crate::config::Project {
                folders: vec![notes.display().to_string()],
                ..crate::config::Project::at(original.display().to_string())
            }],
            ..Default::default()
        };
        let associated = folders(&cfg);
        assert_eq!(associated.as_slice(), std::slice::from_ref(&notes));
        let manifest = d.join("state/addresses.json");
        let s = sync(&manifest, &associated, &[], None, &[pick("alex", "mbp", "api", None)], &BTreeMap::new());
        assert!(s.problems.is_empty(), "{s:?}");
        assert!(names(&notes).contains(&"alex-api".to_string()));
        assert!(!original.exists());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn git_doesnt_see_the_files_and_codexs_search_does() {
        let d = temp();
        let (repo, wt) = (d.join("repo"), d.join("wt"));
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "x"]);
        git(&repo, &["worktree", "add", "-q", &as_typed(&wt).display().to_string()]);
        // The person's own `.ignore`, tracked, and exclude lines stay theirs.
        std::fs::write(repo.join(".ignore"), "target/\n").unwrap();
        git(&repo, &["add", ".ignore"]);
        git(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "ignore"]);
        let exclude = repo.join(".git/info/exclude");
        let theirs = std::fs::read_to_string(&exclude).unwrap_or_default() + "*.mine\n";
        std::fs::write(&exclude, &theirs).unwrap();

        let cfg = format!("[[project]]\npath = {:?}\n[[project]]\npath = \"~\"\n", repo.display().to_string());
        // The home folder isn't one.
        let folders = folders(&toml::from_str::<Config>(&cfg).unwrap());
        let (repo, wt) = (std::fs::canonicalize(&repo).unwrap(), std::fs::canonicalize(&wt).unwrap());
        assert_eq!(folders, vec![repo.clone(), wt.clone()]);
        let manifest = d.join("home").join("address-files.json");
        let none = BTreeMap::new();
        let picks = vec![pick("chunlin", "laptop", "warehouse", None), pick("alex", "mbp", "api", None)];
        let s = sync(&manifest, &folders, &[], None, &picks, &none);
        assert!(s.changed && s.problems.is_empty(), "{s:?}");
        let ours = vec![".ignore", ".rgignore", "alex-api", "chunlin-warehouse"];
        assert_eq!(names(&repo), ours);
        assert_eq!(names(&wt), ours);
        for dir in [&repo, &wt] {
            assert_eq!(git(dir, &["status", "--porcelain", "--untracked-files=all"]), "", "{}", dir.display());
        }
        let m = load(&manifest);
        assert_eq!((m.folders.clone(), m.excludes.clone()), (vec![repo.clone(), wt.clone()], vec![exclude.clone()]));
        assert_eq!(m.files["alex-api"].address, "alex@mbp/api");
        // Nothing changed, nothing written.
        let stamp = std::fs::metadata(&manifest).unwrap().modified().unwrap();
        assert!(!sync(&manifest, &folders, &[], None, &picks, &none).changed);
        assert_eq!(std::fs::metadata(&manifest).unwrap().modified().unwrap(), stamp);
        // A pick gone takes its file with it; one deleted by hand comes back.
        std::fs::remove_file(repo.join(DIRS[0]).join("alex-api")).unwrap();
        let s = sync(&manifest, &folders, &[], None, &picks[1..], &none);
        assert!(s.changed);
        assert_eq!(names(&repo), vec![".ignore", ".rgignore", "alex-api"]);
        assert_eq!(load(&manifest).files.len(), 1);

        // Cleaned up, everything is as it was.
        assert!(clean(&manifest).changed);
        assert!(!repo.join(DIRS[0]).exists() && !wt.join(DIRS[0]).exists() && !manifest.exists());
        assert_eq!(std::fs::read_to_string(&exclude).unwrap(), theirs);
        assert_eq!(std::fs::read_to_string(repo.join(".ignore")).unwrap(), "target/\n");
        assert_eq!(git(&repo, &["status", "--porcelain", "--untracked-files=all"]), "");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Claude's desktop app's `@` lists what git tracks in the project and in each folder just below it with a `.git`
    /// of its own: the files are in the index of a repository of ours there, which the project's git doesn't see, and
    /// a prompt that starts with one's path is a send.
    #[test]
    fn claude_desktops_list_has_the_files_from_a_repository_git_doesnt_see() {
        let d = temp();
        let repo = d.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        std::fs::write(repo.join("main.rs"), "").unwrap();
        git(&repo, &["add", "main.rs"]);
        git(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "x"]);
        let exclude = repo.join(".git/info/exclude");
        let theirs = std::fs::read_to_string(&exclude).unwrap_or_default();
        let manifest = d.join("home").join("address-files.json");
        let none = BTreeMap::new();
        let picks = vec![pick("chunlin", "laptop", "warehouse", None), pick("alex", "mbp", "api", None)];
        let folders = vec![repo.clone()];
        let dir = repo.join(DESKTOP_DIRS[0]);
        // As the app lists: the project's own files, then those of the repository just below it.
        let listed = |repo: &Path| {
            let mut all: Vec<String> =
                git(repo, &["ls-files", "--recurse-submodules"]).lines().map(String::from).collect();
            if repo.join(DESKTOP_DIRS[0]).join(".git").exists() {
                let below = git(&repo.join(DESKTOP_DIRS[0]), &["ls-files", "--recurse-submodules"]);
                all.extend(below.lines().map(|l| format!("{}/{l}", DESKTOP_DIRS[0])));
            }
            all
        };

        let s = sync(&manifest, &folders, &folders, None, &picks, &none);
        assert!(s.changed && s.problems.is_empty(), "{s:?}");
        assert_eq!(listed(&repo), ["main.rs", ".rnc/alex-api", ".rnc/chunlin-warehouse"]);
        assert_eq!(git(&repo, &["status", "--porcelain", "--untracked-files=all"]), "");
        assert_eq!(git(&dir, &["log", "--oneline", "--all"]), "", "nothing committed");
        // Its folder in a block of its own, and in the manifest apart from Codex's.
        let text = std::fs::read_to_string(&exclude).unwrap();
        assert_eq!(
            (block_lines(&text, FILES), block_lines(&text, DESKTOP)),
            (vec!["/.rn/*".into()], vec!["/.rnc/".into()])
        );
        let m = load(&manifest);
        assert_eq!((m.dirs, m.desktop_dirs), (vec![repo.join(DIRS[0])], vec![dir.clone()]));
        assert_eq!((m.excludes, m.desktop_excludes), (vec![exclude.clone()], vec![exclude.clone()]));
        // None of the person's templates or hooks in our repository; its own settings say so to whatever runs git there.
        assert!(!dir.join(".git/hooks").exists() && !dir.join(".git/info").exists());
        assert!(std::fs::read_to_string(dir.join(".git/config")).unwrap().ends_with(&own_config()));
        assert_eq!(git(&dir, &["config", "core.fsmonitor"]), "false\n");
        assert_eq!(git(&dir, &["config", "core.hooksPath"]), format!("{NO_HOOKS}\n"));
        // Codex's are in `.rn` still, and its search doesn't go into the other.
        assert_eq!(names(&repo), [".ignore", ".rgignore", "alex-api", "chunlin-warehouse"]);
        assert_eq!(std::fs::read_to_string(dir.join(".ignore")).unwrap(), DESKTOP_IGNORE);
        for prompt in ["@.rnc/alex-api hi", ".rnc/alex-api hi", &format!("@{}/alex-api hi", as_typed(&dir).display())] {
            match lead(prompt, &repo, &manifest) {
                Some(Led::File(e, rest)) => assert_eq!((e.address.as_str(), rest), ("alex@mbp/api", " hi"), "{prompt}"),
                other => panic!("{prompt}: {other:?}"),
            }
        }

        // Nothing changed, the index isn't written again; a pick gone goes from it; an index gone comes back.
        let stamp = std::fs::metadata(dir.join(".git/index")).unwrap().modified().unwrap();
        assert!(!sync(&manifest, &folders, &folders, None, &picks, &none).changed);
        assert_eq!(std::fs::metadata(dir.join(".git/index")).unwrap().modified().unwrap(), stamp);
        assert!(sync(&manifest, &folders, &folders, None, &picks[1..], &none).changed);
        assert_eq!(listed(&repo), ["main.rs", ".rnc/alex-api"]);
        std::fs::remove_file(dir.join(".git/index")).unwrap();
        assert!(sync(&manifest, &folders, &folders, None, &picks[1..], &none).changed);
        assert_eq!(listed(&repo), ["main.rs", ".rnc/alex-api"]);
        // Without Codex, no `.rn`; the desktop app's stay.
        let s = sync(&manifest, &[], &folders, None, &picks, &none);
        assert!(s.problems.is_empty() && !repo.join(DIRS[0]).exists(), "{s:?}");
        assert_eq!(listed(&repo), ["main.rs", ".rnc/alex-api", ".rnc/chunlin-warehouse"]);
        assert_eq!(git(&repo, &["status", "--porcelain", "--untracked-files=all"]), "");

        // Cleaned up, everything is as it was.
        assert!(clean(&manifest).changed);
        assert!(!dir.exists() && !manifest.exists());
        assert_eq!(std::fs::read_to_string(&exclude).unwrap_or_default(), theirs);
        assert_eq!(listed(&repo), ["main.rs"]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A project with a commit, a file in it, and the person's own exclude file as git made it.
    fn project(d: &Path) -> (PathBuf, PathBuf, String) {
        let repo = d.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        std::fs::write(repo.join("main.rs"), "").unwrap();
        git(&repo, &["add", "main.rs"]);
        git(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "x"]);
        let exclude = repo.join(".git/info/exclude");
        let theirs = std::fs::read_to_string(&exclude).unwrap_or_default();
        (repo, exclude, theirs)
    }

    /// Nothing for git to see in `repo`, and nothing of ours for `git add -A` to add.
    fn clean_for_git(repo: &Path) {
        assert_eq!(git(repo, &["status", "--porcelain", "--untracked-files=all"]), "");
        git(repo, &["add", "-A"]);
        assert_eq!(git(repo, &["diff", "--cached", "--name-only"]), "");
    }

    /// Engines before Claude's desktop app's folder was kept apart know only our first block and the manifest's `dirs`:
    /// going back to one, it rewrites that block with its own lines alone, takes out what `dirs` has that it doesn't
    /// place, and writes the manifest without what it doesn't know. The app's folder stays whole and out of git. Back
    /// on this one, it is ours again; and where the app is no longer, it goes, with its block.
    #[test]
    fn going_back_to_an_engine_before_leaves_the_desktop_apps_folder_whole_and_out_of_git() {
        let d = temp();
        let (repo, exclude, theirs) = project(&d);
        let manifest = d.join("home").join("address-files.json");
        let (picks, none) = (vec![pick("alex", "mbp", "api", None)], BTreeMap::new());
        let folders = vec![repo.clone()];
        assert!(sync(&manifest, &folders, &folders, None, &picks, &none).problems.is_empty());
        let rnc = repo.join(DESKTOP_DIRS[0]);
        let whole = |rnc: &Path| {
            assert_eq!(git(rnc, &["ls-files"]), "alex-api\n");
            assert!(rnc.join("alex-api").is_file() && says_ours(rnc, DESKTOP_OURS));
        };
        // An engine before, with Codex's folders still wanted, then not.
        for codex in [true, false] {
            let m = load(&manifest);
            let lines: Vec<String> = if codex { vec!["/.rn/*".into()] } else { Vec::new() };
            let text = std::fs::read_to_string(&exclude).unwrap();
            std::fs::write(&exclude, with_block(&text, FILES, &lines)).unwrap();
            if !codex {
                m.dirs.iter().for_each(|dir| assert!(unplace(dir, false).unwrap()));
            }
            let old = if codex {
                Manifest {
                    folders: m.folders,
                    dirs: m.dirs,
                    excludes: m.excludes,
                    files: m.files,
                    ..Default::default()
                }
            } else {
                Manifest::default()
            };
            save(&manifest, &old).unwrap();
            clean_for_git(&repo);
            whole(&rnc);
        }
        // Back on this one: the folder is ours, kept track of again.
        assert!(sync(&manifest, &folders, &folders, None, &picks, &none).problems.is_empty());
        assert_eq!(load(&manifest).desktop_dirs, vec![rnc.clone()]);
        whole(&rnc);
        clean_for_git(&repo);
        // Gone back once more, then on this one where the app is no longer: it goes, its block with it, though the
        // manifest no longer has either.
        save(&manifest, &Manifest { desktop_dirs: Vec::new(), desktop_excludes: Vec::new(), ..load(&manifest) })
            .unwrap();
        let s = sync(&manifest, &folders, &[], None, &picks, &none);
        assert!(s.changed && s.problems.is_empty(), "{s:?}");
        assert!(!rnc.exists());
        let text = std::fs::read_to_string(&exclude).unwrap();
        assert_eq!((block_lines(&text, FILES), text.contains(DESKTOP.begin)), (vec!["/.rn/*".into()], false));
        clean_for_git(&repo);
        assert!(clean(&manifest).changed);
        assert_eq!(std::fs::read_to_string(&exclude).unwrap_or_default(), theirs);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// What the engine before this one placed for Claude's desktop app (its folder in `dirs`, its line in our first
    /// block, its repository without settings of its own) is kept apart from then on, the folder as it was; and where
    /// the app isn't, it goes.
    #[test]
    fn the_desktop_apps_folder_from_the_engine_before_is_kept_apart_or_goes() {
        for app in [true, false] {
            let d = temp();
            let (repo, exclude, theirs) = project(&d);
            let manifest = d.join("home").join("address-files.json");
            let (picks, none) = (vec![pick("alex", "mbp", "api", None)], BTreeMap::new());
            let folders = vec![repo.clone()];
            assert!(sync(&manifest, &folders, &folders, None, &picks, &none).problems.is_empty());
            let rnc = repo.join(DESKTOP_DIRS[0]);
            // As that engine had them.
            let m = load(&manifest);
            let dirs = m.dirs.iter().chain(&m.desktop_dirs).cloned().collect();
            save(&manifest, &Manifest { dirs, desktop_dirs: Vec::new(), desktop_excludes: Vec::new(), ..m }).unwrap();
            let text = with_block(&theirs, FILES, &["/.rn/*".into(), "/.rnc/".into()]);
            std::fs::write(&exclude, &text).unwrap();
            std::fs::write(rnc.join(".git/config"), "[core]\n\trepositoryformatversion = 0\n\tbare = false\n").unwrap();
            let stamp = std::fs::metadata(rnc.join(".git/index")).unwrap().modified().unwrap();
            let desktop = if app { folders.clone() } else { Vec::new() };
            let s = sync(&manifest, &folders, &desktop, None, &picks, &none);
            assert!(s.changed && s.problems.is_empty(), "{s:?}");
            let (m, text) = (load(&manifest), std::fs::read_to_string(&exclude).unwrap());
            assert_eq!((m.dirs, block_lines(&text, FILES)), (vec![repo.join(DIRS[0])], vec!["/.rn/*".into()]));
            if app {
                assert_eq!((m.desktop_dirs, block_lines(&text, DESKTOP)), (vec![rnc.clone()], vec!["/.rnc/".into()]));
                assert_eq!(std::fs::metadata(rnc.join(".git/index")).unwrap().modified().unwrap(), stamp);
                assert_eq!(git(&rnc, &["ls-files"]), "alex-api\n");
                assert!(std::fs::read_to_string(rnc.join(".git/config")).unwrap().ends_with(&own_config()));
            } else {
                assert!(m.desktop_dirs.is_empty() && !text.contains(DESKTOP.begin) && !rnc.exists());
            }
            clean_for_git(&repo);
            std::fs::remove_dir_all(&d).unwrap();
        }
    }

    /// A project's own `.rnc`, or a repository in it that isn't ours, stays theirs: the files go in `.rn-claude`.
    /// Outside a git checkout the app lists the folder as it is, and there is no repository of ours.
    #[test]
    fn a_projects_own_rnc_stays_its_own_and_outside_git_there_is_no_repository() {
        let d = temp();
        let (repo, plain) = (d.join("repo"), d.join("plain"));
        std::fs::create_dir_all(repo.join(DESKTOP_DIRS[0])).unwrap();
        std::fs::create_dir_all(&plain).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo.join(DESKTOP_DIRS[0]), &["init", "-q"]);
        let manifest = d.join("home").join("address-files.json");
        let picks = [pick("alex", "mbp", "api", None)];
        let s = sync(&manifest, &[], &[repo.clone(), plain.clone()], None, &picks, &BTreeMap::new());
        assert!(s.problems.is_empty(), "{s:?}");
        let ours = repo.join(DESKTOP_DIRS[1]);
        assert_eq!(git(&ours, &["ls-files"]), "alex-api\n");
        assert_eq!(git(&repo.join(DESKTOP_DIRS[0]), &["ls-files"]), "");
        assert!(!our_git(&repo.join(DESKTOP_DIRS[0])));
        assert!(
            plain.join(DESKTOP_DIRS[0]).join("alex-api").is_file()
                && !plain.join(DESKTOP_DIRS[0]).join(".git").exists()
        );
        assert!(matches!(lead(".rn-claude/alex-api hi", &repo, &manifest), Some(Led::File(..))));
        assert!(matches!(lead(".rnc/alex-api hi", &repo, &manifest), Some(Led::Elsewhere(..))));
        assert!(clean(&manifest).changed);
        assert!(!ours.exists() && repo.join(DESKTOP_DIRS[0]).join(".git").is_dir());
        assert!(!plain.join(DESKTOP_DIRS[0]).exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// What engines before this one placed (`.reason-addresses/rn--…`, and their line in our exclude block) goes at the
    /// first pass, for the files in `.rn`.
    #[test]
    fn what_engines_before_placed_goes_for_the_new_folder() {
        let d = temp();
        let repo = d.join("repo");
        std::fs::create_dir_all(repo.join(OLD_DIR)).unwrap();
        git(&repo, &["init", "-q"]);
        let exclude = repo.join(".git/info/exclude");
        let theirs = std::fs::read_to_string(&exclude).unwrap_or_default();
        std::fs::write(&exclude, with_block(&theirs, FILES, &["/.reason-addresses/*".into()])).unwrap();
        std::fs::write(repo.join(OLD_DIR).join("rn--alex--api--mbp"), "Reason Network 地址 alex@mbp/api：…\n").unwrap();
        std::fs::write(repo.join(OLD_DIR).join(".ignore"), "/.ignore\n!/rn--*\n").unwrap();
        let manifest = d.join("address-files.json");
        let old = Manifest {
            folders: vec![repo.clone()],
            dirs: Vec::new(),
            excludes: vec![exclude.clone()],
            files: BTreeMap::from([(
                "rn--alex--api--mbp".to_string(),
                Entry { handle: "alex-api".into(), address: "alex@mbp/api".into() },
            )]),
            ..Default::default()
        };
        save(&manifest, &old).unwrap();
        let s = sync(
            &manifest,
            std::slice::from_ref(&repo),
            &[],
            None,
            &[pick("alex", "mbp", "api", None)],
            &BTreeMap::new(),
        );
        assert!(s.changed && s.problems.is_empty(), "{s:?}");
        assert!(!repo.join(OLD_DIR).exists());
        assert_eq!(names(&repo), vec![".ignore", ".rgignore", "alex-api"]);
        let block = std::fs::read_to_string(&exclude).unwrap();
        assert!(block.contains("\n/.rn/*\n") && !block.contains("reason-addresses"), "{block}");
        assert_eq!(load(&manifest).files.keys().collect::<Vec<_>>(), ["alex-api"]);
        assert_eq!(git(&repo, &["status", "--porcelain", "--untracked-files=all"]), "");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A project in a folder whose name ends in a dot or a space (which only Windows' verbatim form names) gets the
    /// files there, not in the folder next to it without them, and they go from there again.
    #[cfg(windows)]
    #[test]
    fn a_folder_named_with_a_trailing_dot_or_space_gets_the_files_itself() {
        let d = temp();
        let sibling = d.join("repo");
        std::fs::create_dir_all(&sibling).unwrap();
        // `temp()` is canonical, so in the verbatim form, which keeps the names as they are.
        assert!(d.to_string_lossy().starts_with(r"\\?\"), "{}", d.display());
        let dotted: Vec<PathBuf> = ["repo.", "repo "].iter().map(|n| d.join(n)).collect();
        let mut cfg = String::new();
        for dir in &dotted {
            std::fs::create_dir(dir).unwrap();
            cfg += &format!("[[project]]\npath = '{}'\n", dir.display());
        }
        let folders = folders(&toml::from_str::<Config>(&cfg).unwrap());
        assert_eq!(folders, dotted);
        let manifest = d.join("address-files.json");
        let s = sync(&manifest, &folders, &[], None, &[pick("alex", "mbp", "api", None)], &BTreeMap::new());
        assert!(s.changed && s.problems.is_empty(), "{s:?}");
        for dir in &dotted {
            assert_eq!(names(dir), vec![".ignore", ".rgignore", "alex-api"], "{}", dir.display());
        }
        assert!(names(&sibling).is_empty());
        assert_eq!(load(&manifest).folders, dotted);
        assert!(clean(&manifest).changed);
        assert!(dotted.iter().all(|dir| !dir.join(DIRS[0]).exists()));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_folder_outside_git_gets_the_files_alone_and_one_left_out_loses_them() {
        let d = temp();
        let (a, b) = (d.join("a"), d.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let manifest = d.join("address-files.json");
        let none = BTreeMap::new();
        let picks = vec![pick("alex", "mbp", "api", None)];
        assert!(sync(&manifest, &[a.clone(), b.clone()], &[], None, &picks, &none).problems.is_empty());
        assert_eq!(names(&a), vec![".ignore", ".rgignore", "alex-api"]);
        assert!(load(&manifest).excludes.is_empty());
        // Something of the person's in the folder stays, and the folder with it.
        std::fs::write(b.join(DIRS[0]).join("notes"), "mine").unwrap();
        sync(&manifest, std::slice::from_ref(&a), &[], None, &picks, &none);
        assert_eq!(names(&b), vec!["notes"]);
        assert_eq!(load(&manifest).folders, vec![a.clone()]);
        // No picks (no team, or Codex not set up): nothing anywhere.
        sync(&manifest, std::slice::from_ref(&a), &[], None, &[], &none);
        assert!(!a.join(DIRS[0]).exists() && !manifest.exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn listed(dir: &Path) -> Vec<String> {
        let mut n: Vec<String> = std::fs::read_dir(dir)
            .map(|r| r.flatten().map(|f| f.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        n.sort();
        n
    }

    /// Claude Code's skills folder gets a folder of ours with the same files as `.md` (and no `SKILL.md`, nor
    /// `.ignore`): a prompt led by one's full path, as its `@` puts one in, goes where the manifest says. Someone's own
    /// skill of that name is left alone (ours goes beside it), and ours go when Claude Code no longer wants them.
    #[test]
    fn claude_codes_skills_folder_gets_the_files_as_md_and_a_prompt_led_by_one_is_a_send() {
        let d = temp();
        let (skills, project) = (d.join("claude").join(SKILLS), d.join("project"));
        std::fs::create_dir_all(&project).unwrap();
        let manifest = d.join("address-files.json");
        let none = BTreeMap::new();
        let mut wh = pick("chun-lin", "laptop", "cang-ku", None);
        (wh.person_name, wh.project_name) = (Some("春林".into()), Some("仓库".into()));
        let picks = vec![wh, pick("alex", "mbp", "api", None)];
        // Claude Code alone (no Codex): its folder, none in the project.
        let s = sync(&manifest, &[], &[], Some(&skills), &picks, &none);
        assert!(s.changed && s.problems.is_empty(), "{s:?}");
        let ours = std::fs::canonicalize(&skills).unwrap().join(CLAUDE_DIRS[0]);
        assert_eq!(listed(&ours), ["alex-api.md", "chun-lin-cang-ku-仓库.md"]);
        assert!(std::fs::read_to_string(ours.join("alex-api.md")).unwrap().starts_with(MARK));
        let m = load(&manifest);
        assert_eq!(m.dirs, vec![ours.clone()]);
        assert!(m.folders.is_empty() && m.excludes.is_empty());
        assert_eq!(m.files.keys().collect::<Vec<_>>(), ["alex-api.md", "chun-lin-cang-ku-仓库.md"]);
        assert!(!sync(&manifest, &[], &[], Some(&skills), &picks, &none).changed);
        // Picked from Claude Code's list, from any folder: its full path, then the message.
        let path = ours.join("chun-lin-cang-ku-仓库.md");
        let prompt = format!("@{}  hi", path.display());
        match lead(&prompt, &project, &manifest) {
            Some(Led::File(e, rest)) => assert_eq!((e.address.as_str(), rest), ("chun-lin@laptop/cang-ku", "  hi")),
            other => panic!("{other:?}"),
        }
        assert!(may_lead(&prompt));
        // Not ours: a file of the person's own there, a `.md` elsewhere, a file of ours without `.md`.
        std::fs::write(ours.join("notes.md"), "mine").unwrap();
        assert_eq!(lead(&format!("@{} hi", ours.join("notes.md").display()), &project, &manifest), None);
        for other in
            ["/x/skills/other/alex-api.md", "/x/reason-network/alex-api.md", "/x/skills/reason-network/alex-api"]
        {
            assert!(!may_lead(&format!("@{other} hi")), "{other}");
        }
        // Gone since (a project taken off): refused, never the model's.
        sync(&manifest, &[], &[], Some(&skills), &picks[1..], &none);
        assert_eq!(listed(&ours), ["alex-api.md", "notes.md"]);
        assert!(matches!(lead(&prompt, &project, &manifest), Some(Led::Gone(..))));
        // Codex too: the project gets its own, the manifest keeps both.
        sync(&manifest, std::slice::from_ref(&project), &[], Some(&skills), &picks, &none);
        assert_eq!(names(&project), [".ignore", ".rgignore", "alex-api", "chun-lin-cang-ku-仓库"]);
        assert_eq!(load(&manifest).files.len(), 4);
        // Claude Code no longer wants them: ours go, the person's stays (and so does the folder).
        sync(&manifest, std::slice::from_ref(&project), &[], None, &picks, &none);
        assert_eq!(listed(&ours), ["notes.md"]);
        assert_eq!(load(&manifest).files.len(), 2);
        std::fs::remove_file(ours.join("notes.md")).unwrap();
        // A skill of someone's by our folder's name: ours goes beside it, and theirs is left as it is.
        std::fs::write(ours.join("SKILL.md"), "---\nname: reason-network\n---\n").unwrap();
        let s = sync(&manifest, &[], &[], Some(&skills), &picks, &none);
        assert!(s.problems.is_empty(), "{s:?}");
        assert_eq!(listed(&ours), ["SKILL.md"]);
        let beside = ours.with_file_name(CLAUDE_DIRS[1]);
        assert_eq!(listed(&beside), ["alex-api.md", "chun-lin-cang-ku-仓库.md"]);
        assert!(clean(&manifest).changed);
        assert!(!beside.exists() && listed(&ours) == ["SKILL.md"] && !manifest.exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn a_link_where_the_folder_would_be_is_left_alone() {
        let d = temp();
        let (project, elsewhere) = (d.join("p"), d.join("elsewhere"));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, project.join(DIRS[0])).unwrap();
        let manifest = d.join("address-files.json");
        let none = BTreeMap::new();
        let s = sync(&manifest, std::slice::from_ref(&project), &[], None, &[pick("alex", "mbp", "api", None)], &none);
        assert!(s.problems.is_empty(), "{s:?}");
        // Nothing through the link: the files go in the second name's folder.
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        assert_eq!(load(&manifest).dirs, [project.join(DIRS[1])]);
        // With that one someone's own as well, none.
        clean(&manifest);
        std::fs::create_dir(project.join(DIRS[1])).unwrap();
        let s = sync(&manifest, std::slice::from_ref(&project), &[], None, &[pick("alex", "mbp", "api", None)], &none);
        assert_eq!(s.problems.len(), 1, "{s:?}");
        assert!(load(&manifest).folders.is_empty() && std::fs::read_dir(project.join(DIRS[1])).unwrap().count() == 0);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A project's own `.rn` stays its own: the files go in `.rnet`, and neither our exclude line nor our `.ignore`
    /// reaches the project's folder; a prompt naming a file in it goes on as it is.
    #[test]
    fn a_projects_own_rn_folder_is_left_its_own() {
        let d = temp();
        let repo = d.join("repo");
        std::fs::create_dir_all(repo.join(".rn")).unwrap();
        git(&repo, &["init", "-q"]);
        std::fs::write(repo.join(".rn/notes.md"), "mine\n").unwrap();
        let manifest = d.join("address-files.json");
        let none = BTreeMap::new();
        let s = sync(&manifest, std::slice::from_ref(&repo), &[], None, &[pick("alex", "mbp", "api", None)], &none);
        assert!(s.problems.is_empty(), "{s:?}");
        assert_eq!(std::fs::read_dir(repo.join(".rn")).unwrap().count(), 1);
        assert!(repo.join(".rnet/alex-api").is_file() && repo.join(".rnet/.ignore").is_file());
        let block = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
        assert!(block.contains("\n/.rnet/*\n") && !block.contains("/.rn/"), "{block}");
        // Git still sees the project's own file, and nothing of ours.
        assert_eq!(git(&repo, &["status", "--porcelain", "--untracked-files=all"]), "?? .rn/notes.md\n");
        assert!(matches!(lead(".rn/notes.md what does it say", &repo, &manifest), Some(Led::Elsewhere(..))));
        assert!(matches!(lead(".rnet/alex-api hi", &repo, &manifest), Some(Led::File(..))));
        // Ours stays ours on the next pass, the project's own `.rn` or not.
        sync(&manifest, std::slice::from_ref(&repo), &[], None, &[pick("alex", "mbp", "api", None)], &none);
        assert_eq!(load(&manifest).dirs, [std::fs::canonicalize(repo.join(".rnet")).unwrap()]);
        clean(&manifest);
        assert!(!repo.join(".rnet").exists() && repo.join(".rn/notes.md").is_file());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Codex's desktop app puts a picked file in as a Markdown link (its name escaped, its link too, or percent-encoded
    /// under its own scheme); Claude Code's desktop app as `@` and the path. Each is the same address file.
    #[test]
    fn a_desktop_apps_picked_file_is_read_as_its_path() {
        let file = ".reason-addresses/rn--chunlin--warehouse--laptop";
        let path = |prompt: &str| leading(prompt).map(|(p, rest)| (p, rest.trim().to_string()));
        let want = Some((file.to_string(), "hi there".to_string()));
        for prompt in [
            format!("[rn--chunlin--warehouse--laptop]({file}) hi there"),
            format!("[rn--chunlin--warehouse--laptop](codex-file-mention://{file}) hi there"),
            format!("[rn--chunlin--warehouse--laptop](<{file}>) hi there"),
            format!("[rn--chunlin--warehouse--laptop]({file} \"title\") hi there"),
            format!("@{file} hi there"),
            format!("  {file}\thi there"),
        ] {
            assert_eq!(path(&prompt), want, "{prompt}");
        }
        // Escapes and percent-encoding undone; spaces and Chinese in the folders kept.
        let spaced = "my repo/子/.reason-addresses/rn--chunlin--warehouse--laptop";
        assert_eq!(path(&format!("[a \\[b\\] c]({}) hi", spaced.replace(')', "\\)"))).unwrap().0, spaced);
        let encoded =
            "codex-file-mention:///Users/a/my%20repo/%E5%AD%90/.reason-addresses/rn--chunlin--warehouse--laptop";
        assert_eq!(path(&format!("[x]({encoded}) hi")).unwrap().0, format!("/Users/a/{spaced}"));
        let file_url = "file:///Users/a/my%20repo/.reason-addresses/rn--x";
        assert_eq!(path(&format!("[x]({file_url}) hi")).unwrap().0, "/Users/a/my repo/.reason-addresses/rn--x");
        assert_eq!(
            path("[x](file:///c%3A/my%20repo/.rn/chunlin-warehouse) hi").unwrap().0,
            "c:/my repo/.rn/chunlin-warehouse"
        );
        assert_eq!(
            path("@[file:///c%3A/my%20repo/.rn/chunlin-warehouse] hi").unwrap().0,
            "c:/my repo/.rn/chunlin-warehouse"
        );
        // Not an address file, not standing alone, or not a link at all.
        for prompt in [
            "[readme](README.md) hi".to_string(),
            format!("[x]({file})hi"),
            format!("[x]({file} hi"),
            "[x] (.reason-addresses/rn--a) hi".into(),
            "[x](src/.rn) hi".into(),
            "[x](codex-file-mention://%ZZ/.reason-addresses/rn--a) hi".into(),
        ] {
            assert_eq!(path(&prompt), None, "{prompt}");
        }
        // In `.rn` or `.rnet` a file may be an address file whatever its name (which folder it is, and where it goes,
        // is the manifest's to say); in `.reason-addresses`, as earlier builds wrote it, only one named as they did.
        for (prompt, want) in [
            ("[chunlin-maxgent](.rn/chunlin-maxgent) hi", ".rn/chunlin-maxgent"),
            ("@.rn/chunlin-maxgent-春林 hi", ".rn/chunlin-maxgent-春林"),
            (".rn/anything hi", ".rn/anything"),
            (".rnet/anything hi", ".rnet/anything"),
        ] {
            assert_eq!(path(prompt).map(|(p, _)| p).as_deref(), Some(want), "{prompt}");
        }
        assert_eq!(path("[x](.reason-addresses/notours) hi"), None);
    }

    #[test]
    fn a_prompt_leads_with_an_address_file_as_codex_or_claude_puts_it_in() {
        let d = temp();
        let (repo, sub) = (d.join("my repo"), d.join("my repo").join("sub"));
        std::fs::create_dir_all(&sub).unwrap();
        let manifest = d.join("address-files.json");
        let none = BTreeMap::new();
        sync(&manifest, std::slice::from_ref(&repo), &[], None, &[pick("chunlin", "laptop", "warehouse", None)], &none);
        let file = ".rn/chunlin-warehouse";
        let lead = |prompt: &str, cwd: &Path| match lead(prompt, cwd, &manifest) {
            Some(Led::File(e, rest)) => Some((e.address, rest.trim().to_string())),
            Some(other) => panic!("{prompt}: {other:?}"),
            None => None,
        };
        // What leads it, but for the message.
        let gone = |prompt: &str, cwd: &Path| -> Option<Led<'static>> {
            super::lead(prompt, cwd, &manifest).map(|l| match l {
                Led::File(e, _) => Led::File(e, ""),
                Led::Gone(name, _) => Led::Gone(name, ""),
                Led::Elsewhere(name, _) => Led::Elsewhere(name, ""),
                Led::Two => Led::Two,
            })
        };
        let to = "chunlin@laptop/warehouse".to_string();
        // Codex: the path from where it works, then a space; Claude Code: with `@`.
        assert_eq!(lead(&format!("{file} 接口更新了\n请看"), &repo), Some((to.clone(), "接口更新了\n请看".into())));
        assert_eq!(lead(&format!("@{file} hi"), &repo), Some((to.clone(), "hi".into())));
        // In double quotes when it has a space; from a folder below; the path alone (an empty message is `at`'s).
        let quoted = format!("\"{}/{file}\"  hi", as_typed(&repo).display());
        assert_eq!(lead(&quoted, &sub), Some((to.clone(), "hi".into())));
        assert_eq!(lead(&format!("../{file} hi"), &sub), Some((to.clone(), "hi".into())));
        // From the project's folder, as a desktop app gives it, where the session works below it.
        assert_eq!(lead(&format!("{file} hi"), &sub), Some((to.clone(), "hi".into())));
        assert_eq!(lead(file, &repo), Some((to, String::new())));
        assert!(may_lead(&format!("  {file} hi")) && may_lead(&quoted));
        // Anything else is not one.
        for prompt in [format!("please send {file} hi"), "src/main.rs explain".into(), format!("\"{file} hi")] {
            assert_eq!(lead(&prompt, &repo), None, "{prompt}");
        }
        // A file in a folder of ours this machine doesn't keep (any more): picked to be sent, so said to be gone, never
        // handed to the model. And a message to two is no send to the first.
        assert_eq!(gone(".rn/nobody-x hi", &repo), Some(Led::Gone("nobody-x".into(), "")));
        assert_eq!(gone(&format!("{file}x hi"), &repo), Some(Led::Gone("chunlin-warehousex".into(), "")));
        assert_eq!(gone(&format!("{file}hi"), &repo), Some(Led::Gone("chunlin-warehousehi".into(), "")));
        // In a folder of that name that isn't ours, or of someone's own in ours: theirs.
        let elsewhere = d.join("elsewhere");
        std::fs::create_dir_all(elsewhere.join(".rn")).unwrap();
        assert_eq!(gone(&format!("{file} hi"), &elsewhere), Some(Led::Elsewhere("chunlin-warehouse".into(), "")));
        std::fs::write(repo.join(".rn/mine.txt"), "mine").unwrap();
        assert_eq!(lead(".rn/mine.txt hi", &repo), None);
        // From one outside every project, a path is none of this machine's; a folder of the same name of someone's own
        // (`.rn/notes.md`, `docs/.rn/x`), here or anywhere, however a host puts it in: theirs, not an address file.
        std::fs::create_dir_all(repo.join("docs/.rn")).unwrap();
        for prompt in ["@.rn/notes.md hi", ".rn/notes.md hi", "@docs/.rn/x hi", "[notes](.rn/notes.md) hi"] {
            assert!(matches!(gone(prompt, &d), Some(Led::Elsewhere(..))), "{prompt}");
        }
        assert!(matches!(gone("@docs/.rn/x hi", &repo), Some(Led::Elsewhere(..))));
        assert!(matches!(gone("@.rnet/notes.md hi", &repo), Some(Led::Elsewhere(..))));
        assert_eq!(lead("@.rn-old/notes.md hi", &repo), None);
        // As a file system that decomposes names gives a name back: the same file.
        let mut jose = pick("jose", "laptop", "api", None);
        jose.project_name = Some("José".into());
        sync(&manifest, std::slice::from_ref(&repo), &[], None, &[jose], &none);
        assert!(repo.join(".rn/jose-api-José").is_file());
        assert_eq!(lead(".rn/jose-api-Jose\u{301} hi", &repo).map(|(a, _)| a), Some("jose@laptop/api".to_string()));
        sync(&manifest, std::slice::from_ref(&repo), &[], None, &[pick("chunlin", "laptop", "warehouse", None)], &none);
        // One in the folder engines before this one used, by its name then: what it stood for is `at`'s to say.
        let old = ".reason-addresses/rn--chunlin--warehouse--laptop";
        assert_eq!(gone(&format!("{old} hi"), &repo), Some(Led::Gone("rn--chunlin--warehouse--laptop".into(), "")));
        for prompt in [".rn/.ignore hi", ".reason-addresses/notes hi", ".rnx/chunlin-warehouse hi"] {
            assert_eq!(lead(prompt, &repo), None, "{prompt}");
        }
        assert_eq!(gone(&format!("{file} {file} to both"), &repo), Some(Led::Two));
        // Once its project is gone, the file a list still showed is too.
        sync(&manifest, std::slice::from_ref(&repo), &[], None, &[pick("chunlin", "laptop", "api", None)], &none);
        assert_eq!(gone(&format!("{file} hi"), &repo), Some(Led::Gone("chunlin-warehouse".into(), "")));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn agy_at_bracket_mentions_resolve_to_the_placed_entry() {
        let d = temp();
        let (manifest, repo) = (d.join("address-files.json"), d.join("repo"));
        std::fs::create_dir_all(&repo).unwrap();
        let none = BTreeMap::new();
        let p = pick("chunlin", "laptop", "warehouse", None);
        sync(&manifest, std::slice::from_ref(&repo), &[], None, &[p], &none);

        assert_eq!(
            lead("@[.rn/chunlin-warehouse] hello", &repo, &manifest),
            Some(Led::File(
                Entry { handle: "chunlin-warehouse".into(), address: "chunlin@laptop/warehouse".into() },
                " hello"
            ))
        );
        assert_eq!(
            lead(
                &format!(
                    "@[chunlin-warehouse]({}) hello",
                    crate::projects::file_uri(&repo.join(".rn/chunlin-warehouse"))
                ),
                &repo,
                &manifest
            ),
            Some(Led::File(
                Entry { handle: "chunlin-warehouse".into(), address: "chunlin@laptop/warehouse".into() },
                " hello"
            ))
        );
        std::fs::remove_dir_all(&d).unwrap();
    }
}
