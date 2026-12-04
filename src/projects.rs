//! Candidate projects: the folders this machine's agents have worked in, from what they keep anyway (Claude Code's
//! `.claude.json`, Codex's `config.toml`, Cursor's workspace records), only read. Taken as projects: a repository's
//! worktrees go with its main checkout; the home folder, scratch folders, tools' own folders and folders gone since are
//! left out; the most recently used come first.

use crate::{
    CLI,
    config::{self, Config, Project},
    paths, util,
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

/// A folder that could be registered.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub path: PathBuf,
    /// The agents that worked in it.
    pub agents: Vec<&'static str>,
    /// When one last did, where its records say (ms).
    pub last_used: Option<i64>,
    /// How many of the folders they worked in it holds (its worktrees, folders in it).
    pub folders: usize,
}

/// A folder an agent worked in, by its records.
#[derive(Debug, Clone)]
struct Seen {
    dir: String,
    agent: &'static str,
    at: Option<i64>,
}

/// The folders this machine's agents worked in that no registered project holds, as projects, the most recent first.
pub fn candidates(cfg: &Config) -> Vec<Candidate> {
    let home = paths::user_home();
    let seen = [claude(), codex(), cursor(&home), agy()].concat();
    gather(seen, cfg, &home, &temp_dirs())
}

fn temp_dirs() -> Vec<PathBuf> {
    [std::env::temp_dir(), "/tmp".into(), "/var/tmp".into(), "/var/folders".into()]
        .into_iter()
        .flat_map(|t| [std::fs::canonicalize(&t).ok(), Some(t)])
        .flatten()
        .collect()
}

/// A project an agent's desktop app keeps, of one or more folders, that could be registered as it is: a Codex app
/// project, or a Claude app one (a session preset: its folder and its added ones).
#[derive(Debug, Clone, PartialEq)]
pub struct Imported {
    /// Its name there, as a project is named here.
    pub name: String,
    pub folders: Vec<PathBuf>,
    /// Of its folders, those a registered project has too, with that project's name: a folder may be in several.
    pub shared: Vec<(PathBuf, String)>,
    /// The apps that keep it.
    pub agents: Vec<&'static str>,
    /// When it was last used, where the app says (ms).
    pub last_used: Option<i64>,
}

/// A project as an app keeps it.
#[derive(Debug, Clone)]
struct Kept {
    name: String,
    folders: Vec<String>,
    agent: &'static str,
    at: Option<i64>,
}

/// The projects this machine's agents' desktop apps keep, as projects here would be: their folders that are there, a
/// worktree as its repository, not a scratch folder; one a registered project has too is said to be (`shared`). One
/// whose folders are all a single registered project's is that project already, and not offered; two left with the
/// same folders are one. The apps' own files, not interfaces they offer, only read: what
/// doesn't read as expected is left out. The most recently used first.
pub fn imports(cfg: &Config) -> Vec<Imported> {
    let read = |path: PathBuf| std::fs::read_to_string(path).unwrap_or_default();
    let kept = [
        codex_app_projects(&read(crate::hosts::codex::home().join(".codex-global-state.json"))),
        claude_app_projects(&read(paths::claude_desktop_presets())),
        agy_app_projects(&paths::agy_config_dir().join("projects")),
    ]
    .concat();
    gather_imports(kept, cfg, &paths::user_home(), &temp_dirs())
}

fn gather_imports(kept: Vec<Kept>, cfg: &Config, home: &Path, temp: &[PathBuf]) -> Vec<Imported> {
    let home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    let mut out: Vec<Imported> = Vec::new();
    for k in kept {
        let mut folders: Vec<PathBuf> = Vec::new();
        let mut shared: Vec<(PathBuf, String)> = Vec::new();
        for dir in &k.folders {
            let Ok(dir) = std::fs::canonicalize(dir) else { continue };
            if !dir.is_dir() {
                continue;
            }
            let project = config::project_root(&dir);
            if scratch(&project, &home, temp) || folders.contains(&project) {
                continue;
            }
            let at = project.display().to_string();
            if let Some(other) = cfg.projects.iter().find(|p| cfg.holds(p, &at)) {
                shared.push((project.clone(), other.name()));
            }
            folders.push(project);
        }
        let mut owners = shared.iter().map(|(_, o)| o);
        if shared.len() == folders.len() && owners.next().is_some_and(|first| owners.all(|o| o == first)) {
            continue;
        }
        let Some(first) = folders.first() else { continue };
        if let Some(same) = out.iter_mut().find(|i| i.folders == folders) {
            if !same.agents.contains(&k.agent) {
                same.agents.push(k.agent);
            }
            same.last_used = same.last_used.max(k.at);
            continue;
        }
        let named = util::slug(&k.name);
        let name = if named.is_empty() {
            util::slug(&first.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
        } else {
            named
        };
        out.push(Imported { name, folders, shared, agents: vec![k.agent], last_used: k.at });
    }
    out.sort_by_key(|i| std::cmp::Reverse(i.last_used));
    out
}

/// Codex's desktop app's projects (`local-projects` in its state file): each its name and folders (`rootPaths`).
fn codex_app_projects(text: &str) -> Vec<Kept> {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return Vec::new() };
    let Some(projects) = v["local-projects"].as_object() else { return Vec::new() };
    projects
        .values()
        .filter_map(|p| {
            let folders: Vec<String> =
                p["rootPaths"].as_array()?.iter().filter_map(|f| f.as_str().map(String::from)).collect();
            let name = p["name"].as_str().unwrap_or_default().to_string();
            Some(Kept { name, folders, agent: "Codex", at: p["updatedAt"].as_i64() })
        })
        .collect()
}

/// Claude's desktop app's projects, its session presets on this machine (`kind = local`), of every account signed in
/// there: each its name, folder (`cwd`) and added ones (`additionalFolders`).
fn claude_app_projects(text: &str) -> Vec<Kept> {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return Vec::new() };
    let Some(accounts) = v["byAccount"].as_object() else { return Vec::new() };
    accounts
        .values()
        .filter_map(|a| a["presets"].as_array())
        .flatten()
        .filter_map(|p| {
            let target = &p["target"];
            if target["kind"] != "local" {
                return None;
            }
            let mut folders = vec![target["cwd"].as_str()?.to_string()];
            if let Some(more) = target["additionalFolders"].as_array() {
                folders.extend(more.iter().filter_map(|f| f.as_str().map(String::from)));
            }
            let name = p["name"].as_str().unwrap_or_default().to_string();
            Some(Kept { name, folders, agent: "Claude Code", at: p["lastUsedAt"].as_i64() })
        })
        .collect()
}

fn gather(seen: Vec<Seen>, cfg: &Config, home: &Path, temp: &[PathBuf]) -> Vec<Candidate> {
    let home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    let mut out: Vec<Candidate> = Vec::new();
    let mut held: Vec<HashSet<PathBuf>> = Vec::new();
    let mut at: HashMap<PathBuf, usize> = HashMap::new();
    for s in seen {
        // Gone since (a worktree that was removed, say), or not a folder.
        let Ok(dir) = std::fs::canonicalize(&s.dir) else { continue };
        if !dir.is_dir() {
            continue;
        }
        // A worktree kept with a tool's things is still its repository's.
        let project = config::project_root(&dir);
        if scratch(&project, &home, temp) || !cfg.unregistered(&project.display().to_string()) {
            continue;
        }
        let i = *at.entry(project.clone()).or_insert_with(|| {
            out.push(Candidate { path: project, agents: Vec::new(), last_used: None, folders: 0 });
            held.push(HashSet::new());
            out.len() - 1
        });
        let c = &mut out[i];
        if !c.agents.contains(&s.agent) {
            c.agents.push(s.agent);
        }
        c.last_used = c.last_used.max(s.at);
        held[i].insert(dir);
        c.folders = held[i].len();
    }
    // Those with no time keep the order they were seen in, the newest first.
    out.sort_by_key(|c| std::cmp::Reverse(c.last_used));
    out
}

/// Not a project: the home folder or one holding it, a temporary folder, one in a hidden folder in the home folder or in
/// `~/Library` or `~/AppData` (tools keep their own things there; Windows its temporary folder), or a chat Codex started
/// outside a project (`~/Documents/Codex/<day>/<name>`).
fn scratch(dir: &Path, home: &Path, temp: &[PathBuf]) -> bool {
    if home.starts_with(dir) {
        return true;
    }
    let Ok(rest) = dir.strip_prefix(home) else { return temp.iter().any(|t| dir.starts_with(t)) };
    let names: Vec<String> = rest.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    let first = names.first().map_or("", String::as_str);
    first.starts_with('.')
        || matches!(first, "Library" | "AppData")
        || (names.len() > 2 && first == "Documents" && names[1] == "Codex" && is_day(&names[2]))
}

/// `2026-08-14`.
fn is_day(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10 && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
}

/// Claude Code's projects, the folders it was started in: the newest first, each with when it last started there.
fn claude() -> Vec<Seen> {
    claude_projects(&std::fs::read_to_string(paths::claude_json()).unwrap_or_default())
}

fn claude_projects(text: &str) -> Vec<Seen> {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return Vec::new() };
    let Some(projects) = v["projects"].as_object() else { return Vec::new() };
    projects
        .iter()
        .rev()
        .map(|(dir, p)| Seen { dir: dir.clone(), agent: "Claude Code", at: p["lastStartTime"].as_i64() })
        .collect()
}

/// Codex's projects (`[projects."<folder>"]`, the folders it was trusted in), the newest first. It keeps no time.
fn codex() -> Vec<Seen> {
    codex_projects(&std::fs::read_to_string(crate::hosts::codex::home().join("config.toml")).unwrap_or_default())
}

fn codex_projects(text: &str) -> Vec<Seen> {
    let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else { return Vec::new() };
    let Some(projects) = doc.get("projects").and_then(|p| p.as_table_like()) else { return Vec::new() };
    let mut seen: Vec<Seen> =
        projects.iter().map(|(dir, _)| Seen { dir: dir.into(), agent: "Codex", at: None }).collect();
    seen.reverse();
    seen
}

/// The folders Cursor opened: one workspace record each (`User/workspaceStorage/<id>/workspace.json`), used last when
/// its state was last saved.
fn cursor(home: &Path) -> Vec<Seen> {
    let Some(user) = cursor_user_dir(home) else { return Vec::new() };
    let Ok(records) = std::fs::read_dir(user.join("workspaceStorage")) else { return Vec::new() };
    records
        .flatten()
        .filter_map(|r| {
            let dir = cursor_folder(&std::fs::read_to_string(r.path().join("workspace.json")).ok()?)?;
            let at = ["state.vscdb", "workspace.json"]
                .iter()
                .filter_map(|f| std::fs::metadata(r.path().join(f)).ok()?.modified().ok())
                .max()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64);
            Some(Seen { dir, agent: "Cursor", at })
        })
        .collect()
}

/// Where Cursor keeps its user data, where VS Code does: `~/Library/Application Support` on macOS, `%APPDATA%` on
/// Windows, `~/.config` elsewhere.
fn cursor_user_dir(home: &Path) -> Option<PathBuf> {
    let base = if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support")
    } else if cfg!(windows) {
        PathBuf::from(std::env::var_os("APPDATA")?)
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"))
    };
    Some(base.join("Cursor").join("User"))
}

/// The folder a workspace record opens, `{"folder": "file:///…"}`. A workspace of several folders (`"workspace"`) and
/// a remote one aren't one folder here.
fn cursor_folder(text: &str) -> Option<String> {
    let v: Value = serde_json::from_str(text).ok()?;
    file_path(v["folder"].as_str()?)
}

/// Antigravity's registered projects (`~/.gemini/config/projects/*.json`), newest modified first.
struct AgyRecord {
    name: String,
    folders: Vec<String>,
    at: Option<i64>,
}

fn agy_records(dir: &Path) -> Vec<AgyRecord> {
    let Ok(records) = std::fs::read_dir(dir) else { return Vec::new() };
    records
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|e| {
            let path = e.path();
            let text = std::fs::read_to_string(&path).ok()?;
            let v: Value = serde_json::from_str(&text).ok()?;
            let resources = v["projectResources"]["resources"].as_array()?;
            let folders: Vec<String> = resources
                .iter()
                .filter_map(|r| {
                    r["gitFolder"]["folderUri"].as_str().or_else(|| r["folderUri"].as_str()).and_then(file_path)
                })
                .collect();
            if folders.is_empty() {
                return None;
            }
            let at = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|d| i64::try_from(d.as_millis()).ok());
            let name = v["name"].as_str().unwrap_or_default().to_string();
            Some(AgyRecord { name, folders, at })
        })
        .collect()
}

fn agy() -> Vec<Seen> {
    agy_projects(&paths::agy_config_dir().join("projects"))
}

fn agy_projects(dir: &Path) -> Vec<Seen> {
    let mut found: Vec<Seen> = agy_records(dir)
        .into_iter()
        .flat_map(|r| {
            let at = r.at;
            r.folders.into_iter().map(move |dir| Seen { dir, agent: "AGY", at })
        })
        .collect();
    found.sort_by_key(|a| std::cmp::Reverse(a.at));
    found
}

fn agy_app_projects(dir: &Path) -> Vec<Kept> {
    agy_records(dir).into_iter().map(|r| Kept { name: r.name, folders: r.folders, agent: "AGY", at: r.at }).collect()
}

/// `file:///Users/a/my%20app` → `/Users/a/my app`; `file:///c%3A/src` → `c:/src`. None for another machine's file.
pub(crate) fn file_path(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file://")?;
    if !rest.starts_with('/') {
        return None;
    }
    let mut bytes = Vec::with_capacity(rest.len());
    let mut it = rest.bytes();
    while let Some(b) = it.next() {
        if b == b'%' {
            let hex = [it.next()?, it.next()?];
            bytes.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            bytes.push(b);
        }
    }
    let path = String::from_utf8(bytes).ok()?;
    let b = path.as_bytes();
    let drive = b.len() > 2 && b[1].is_ascii_alphabetic() && b[2] == b':';
    Some(if drive { path[1..].to_string() } else { path })
}

/// Encodes a local path as a `file:///` URI (`file:///Users/a/my%20app` or `file:///C:/a/my%20app`).
#[cfg(test)]
pub(crate) fn file_uri(path: &Path) -> String {
    let raw = path.display().to_string();
    let plain = crate::util::ordinary_path(&raw).unwrap_or(raw);
    let slashed = plain.replace('\\', "/");
    let mut out = String::from("file://");
    if !slashed.starts_with('/') {
        out.push('/');
    }
    for &b in slashed.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b':' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `project list`: the registered projects.
pub fn list(cfg: &Config) -> String {
    let brand = crate::BRAND;
    if cfg.projects.is_empty() {
        return format!(
            "No project is registered, so none of this machine's agent sessions is on {brand}: register one with \
             `{CLI} project add <folder>` (`{CLI} project candidates` lists the folders your agents worked in).\n"
        );
    }
    let mut out = format!("On {brand} (the agent sessions in these folders, and in their worktrees):\n");
    let width = cfg.projects.iter().map(|p| p.name().len()).max().unwrap_or(0);
    for p in &cfg.projects {
        out.push_str(&format!(
            "  {:width$}  {}{}\n",
            p.name(),
            p.folder_paths().collect::<Vec<_>>().join(", "),
            about(p)
        ));
    }
    for p in cfg.odd_projects() {
        out.push_str(&format!("  ! {} is ignored: not a full path\n", p.path));
    }
    out
}

/// A project's description, and the settings that aren't the usual.
fn about(p: &Project) -> String {
    let mut bits: Vec<String> = p.description_summary().into_iter().collect();
    if let Some(s) = &p.senders {
        bits.push(match s.as_slice() {
            [] => "no teammate may message it".into(),
            s => format!("only {} may message it", s.join(", ")),
        });
    }
    if !p.wake {
        bits.push("doesn't wake idle sessions".into());
    }
    if bits.is_empty() { String::new() } else { format!("  ({})", bits.join("; ")) }
}

/// `project candidates`: what `candidates` found, with the command that registers each.
pub fn shown_candidates(found: &[Candidate], now: i64) -> String {
    if found.is_empty() {
        return format!(
            "No other folder your agents worked in (Claude Code, Codex, Cursor). Register one with `{CLI} project add \
             <folder>`.\n"
        );
    }
    let mut out =
        format!("Folders your agents worked in, the most recent first; `{CLI} project add <folder>` registers one:\n");
    for c in found {
        out.push_str(&format!("  {}  ({})\n", util::tilde(&c.path.display().to_string()), c.about(now)));
    }
    out
}

impl Candidate {
    /// Who worked in it, when last, and how many folders it gathers: `Claude Code, Codex, 2d ago, 3 folders`.
    pub fn about(&self, now: i64) -> String {
        let when = self.last_used.map_or(String::new(), |t| format!(", {} ago", util::ago(t, now)));
        let more = if self.folders > 1 { format!(", {} folders", self.folders) } else { String::new() };
        format!("{}{when}{more}", self.agents.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("reason-network-candidates-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// As candidates name folders: links followed (and on Windows, `\\?\C:\…`, which git doesn't take).
    fn real(p: &Path) -> PathBuf {
        std::fs::canonicalize(p).unwrap()
    }

    fn seen(dir: &Path, agent: &'static str, at: Option<i64>) -> Seen {
        Seen { dir: dir.display().to_string(), agent, at }
    }

    #[test]
    fn records_are_read_as_their_agents_write_them() {
        let claude = r#"{"projects": {"/a": {"lastStartTime": 5}, "/b": {"hasTrustDialogAccepted": true}}}"#;
        let got: Vec<(String, Option<i64>)> = claude_projects(claude).into_iter().map(|s| (s.dir, s.at)).collect();
        assert_eq!(got, [("/b".into(), None), ("/a".into(), Some(5))]);
        let codex =
            "model = \"x\"\n[projects.\"/a\"]\ntrust_level = \"trusted\"\n[projects.\"/c d\"]\n[mcp_servers.x]\n";
        let got: Vec<String> = codex_projects(codex).into_iter().map(|s| s.dir).collect();
        assert_eq!(got, ["/c d", "/a"]);
        assert!(claude_projects("not json").is_empty() && codex_projects("[[").is_empty());
        assert_eq!(
            cursor_folder(r#"{"folder": "file:///Users/a/my%20app/%E5%86%85"}"#).as_deref(),
            Some("/Users/a/my app/内")
        );
        assert_eq!(cursor_folder(r#"{"folder": "file:///c%3A/src/api"}"#).as_deref(), Some("c:/src/api"));
        assert_eq!(cursor_folder(r#"{"workspace": "file:///Users/a/x.code-workspace"}"#), None);
        assert_eq!(cursor_folder(r#"{"folder": "vscode-remote://ssh-remote%2Bbox/srv"}"#), None);
        assert_eq!(file_path("file://server/share"), None);
        assert!(is_day("2026-08-14") && !is_day("2026-8-14") && !is_day("notes"));
    }

    #[test]
    fn worktrees_go_with_their_main_checkout_and_scratch_is_left_out() {
        let d = temp();
        let home = d.join("home");
        let (repo, wt, notes) =
            (home.join("src").join("api"), home.join(".codex").join("worktrees").join("wt"), home.join("notes"));
        let tmp = d.join("tmp");
        for f in [&repo, &notes, &home.join(".cache").join("x"), &home.join("Documents/Codex/2026-08-14/ban"), &tmp] {
            std::fs::create_dir_all(f).unwrap();
        }
        let git = |dir: &Path, args: &[&str]| {
            assert!(std::process::Command::new("git").arg("-C").arg(dir).args(args).status().unwrap().success())
        };
        git(&repo, &["init", "-q"]);
        git(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "x"]);
        git(&repo, &["worktree", "add", "-q", &wt.display().to_string()]);
        let found = gather(
            vec![
                seen(&notes, "Codex", None),
                seen(&wt, "Codex", None),
                seen(&repo.join("sub-gone"), "Codex", None),
                seen(&repo, "Claude Code", Some(10)),
                seen(&wt, "Cursor", Some(20)),
                seen(&home, "Claude Code", Some(30)),
                seen(&home.join(".cache").join("x"), "Claude Code", Some(30)),
                seen(&home.join("Documents/Codex/2026-08-14/ban"), "Codex", None),
                seen(&tmp, "Codex", None),
                seen(&d, "Codex", None),
            ],
            &Config::default(),
            &home,
            &[real(&tmp)],
        );
        let want = vec![
            Candidate {
                path: real(&repo),
                agents: vec!["Codex", "Claude Code", "Cursor"],
                last_used: Some(20),
                folders: 2,
            },
            Candidate { path: real(&notes), agents: vec!["Codex"], last_used: None, folders: 1 },
        ];
        assert_eq!(found, want);
        // One a registered project holds isn't a candidate.
        let cfg = Config { projects: vec![Project::at(repo.display().to_string())], ..Config::default() };
        let found = gather(vec![seen(&wt, "Codex", None), seen(&notes, "Codex", None)], &cfg, &home, &[]);
        assert_eq!(found.iter().map(|c| c.path.clone()).collect::<Vec<_>>(), [real(&notes)]);
        let text = shown_candidates(&want, 20 + 2 * 86_400_000);
        assert!(text.contains("Codex, Claude Code, Cursor, 2d ago, 2 folders"), "{text}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn agy_project_files_yield_folder_candidates() {
        let d = temp();
        let proj_dir = d.join("projects");
        std::fs::create_dir_all(&proj_dir).unwrap();
        let repo = d.join("my repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            proj_dir.join("p1.json"),
            serde_json::json!({
                "id": "p1",
                "name": "my repo",
                "projectResources": {
                    "resources": [{
                        "gitFolder": {
                            "folderUri": file_uri(&repo),
                            "defaultBranch": "main"
                        }
                    }]
                }
            })
            .to_string(),
        )
        .unwrap();
        // Sidecar / resource-less records are skipped without failing.
        std::fs::write(proj_dir.join("sidecar.json"), r#"{"id":"s1","projectResources":{}}"#).unwrap();
        let seen = agy_projects(&proj_dir);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].agent, "AGY");
        assert_eq!(Path::new(&seen[0].dir), repo.as_path());
        let imported = agy_app_projects(&proj_dir);
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].name, "my repo");
        assert_eq!(imported[0].agent, "AGY");
        assert_eq!(imported[0].folders.len(), 1);
        assert_eq!(Path::new(&imported[0].folders[0]), repo.as_path());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The desktop apps' projects are read as they keep them, and offered as projects here would be: several folders
    /// each, those gone or a registered project holds left out, and one kept by both apps offered once.
    #[test]
    fn the_desktop_apps_projects_are_offered_as_projects_of_their_folders() {
        let d = temp();
        let home = d.join("home");
        let (app, docs, infra) = (home.join("app"), home.join("docs"), home.join("infra"));
        for f in [&app, &docs, &infra] {
            std::fs::create_dir_all(f).unwrap();
        }
        let path = |p: &Path| p.display().to_string();
        let codex = serde_json::json!({ "local-projects": {
            "a": { "name": "Distinct", "rootPaths": [path(&app), path(&docs), path(&home.join("gone"))], "updatedAt": 2 },
            "b": { "name": "剪辑视频", "rootPaths": [path(&infra)], "updatedAt": 1 },
            "c": { "name": "nothing", "rootPaths": "not a list" }
        }})
        .to_string();
        let claude = serde_json::json!({ "byAccount": { "acct": { "presets": [
            { "name": "same", "target": { "kind": "local", "cwd": path(&app), "additionalFolders": [path(&docs)] },
              "lastUsedAt": 5 },
            { "name": "remote", "target": { "kind": "ssh", "cwd": path(&infra) } }
        ]}}})
        .to_string();
        let kept = [codex_app_projects(&codex), claude_app_projects(&claude)].concat();
        assert!(codex_app_projects("not json").is_empty() && claude_app_projects("{}").is_empty());
        let found = gather_imports(kept.clone(), &Config::default(), &d, &[]);
        let real = |p: &Path| std::fs::canonicalize(p).unwrap();
        let want = vec![
            Imported {
                name: "distinct".into(),
                folders: vec![real(&app), real(&docs)],
                shared: vec![],
                agents: vec!["Codex", "Claude Code"],
                last_used: Some(5),
            },
            Imported {
                name: "jian-ji-shi-pin".into(),
                folders: vec![real(&infra)],
                shared: vec![],
                agents: vec!["Codex"],
                last_used: Some(1),
            },
        ];
        assert_eq!(found, want);
        // A folder a registered project has too is offered all the same, said to be shared; a project whose folders
        // are all one registered project's is that one, not offered.
        let cfg = Config {
            projects: vec![Project::at(path(&real(&app))), Project::at(path(&real(&infra)))],
            ..Config::default()
        };
        let found = gather_imports(kept, &cfg, &d, &[]);
        assert_eq!(found.iter().map(|i| i.folders.clone()).collect::<Vec<_>>(), [vec![real(&app), real(&docs)]]);
        assert_eq!(found[0].shared, [(real(&app), "app".to_string())]);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
