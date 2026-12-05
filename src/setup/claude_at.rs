//! Whether Claude Code's own `@` finds teammates, a row a person, as each of its hosts searches.
//!
//! Its terminal asks its engine, which lists, beside a project's files, the `.md` files in a folder of Claude Code's
//! skills folder: where the daemon keeps the address files (`address_files`). That is no promise of Claude Code's, so
//! `doctor` asks the engine each time, as a host asks it (a `file_suggestions` request), in its barest mode: no hooks,
//! MCP servers or plugins, no session kept, its API somewhere unreachable, from an empty folder. Nothing goes to a
//! model, and nothing of the person's is written.
//!
//! Claude's desktop app doesn't ask the engine for one of its own conversations: it lists, itself, the files git tracks
//! in the conversation's folder and in the git repositories one level below it (outside git, the folder's files), and
//! nothing else. Teammates aren't in its list, and that is how it is, not a fault: typed out, `@person` (or
//! `@person/project`) leads a send there all the same (`desktop_report`).

use crate::{address_files, util};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

/// How long the engine is given to start and list the files (it lists them in the background once started).
const WAIT: Duration = Duration::from_secs(8);

/// What `doctor` says of the `@` of the Claude Code at `bin`, in the terminal.
pub fn report(bin: &Path) -> Vec<String> {
    let skills = address_files::claude_skills();
    let Some((dir, names)) = address_files::claude_placed(&address_files::manifest_path()) else {
        return vec![format!(
            "  - its @ doesn't list teammates yet: their address files go in {} while this machine is in a \
             team and Claude Code runs our prompt hook or plugin (the daemon writes them)",
            util::tilde(&skills.join(crate::AGENT_NAME).display().to_string())
        )];
    };
    let shown = util::tilde(&dir.display().to_string());
    if !same_dir(dir.parent(), &skills) {
        return vec![format!(
            "  ! the address files are in {shown}; this one searches {} instead",
            util::tilde(&skills.display().to_string())
        )];
    }
    let Some(name) = names.first() else {
        return vec![format!("  - its @ lists no teammates: none to list yet ({shown} is empty)")];
    };
    let query = name.strip_suffix(address_files::MD).unwrap_or(name);
    match finds(bin, query, &dir.join(name)) {
        Ok(true) => vec![format!(
            "  ✓ its @ finds teammates: {} address files in {shown}, a row a person (asked it for @{query}: found)",
            names.len()
        )],
        Ok(false) => vec![format!(
            "  ✗ its @ doesn't find teammates: asked for @{query}, it didn't list {shown}/{name} (this version may \
             search differently); type @ and the name in full at the start of a prompt instead"
        )],
        Err(why) => vec![format!("  ! couldn't ask it whether its @ finds teammates ({why})")],
    }
}

/// Whether `a` is the folder `b`, however each is written.
fn same_dir(a: Option<&Path>, b: &Path) -> bool {
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    a.is_some_and(|a| real(a) == real(b))
}

/// Whether the engine at `bin` lists `want` for `@` and `query`.
fn finds(bin: &Path, query: &str, want: &Path) -> Result<bool, String> {
    // An empty folder to start in: in one that isn't a repository it would read every file under it to list them.
    let here =
        std::env::temp_dir().join(format!("reason-network-at-{}-{}", std::process::id(), ulid::Ulid::generate()));
    std::fs::create_dir_all(&here).map_err(|e| e.to_string())?;
    let found = ask(bin, &here, query, want);
    let _ = std::fs::remove_dir_all(&here);
    found
}

fn ask(bin: &Path, here: &Path, query: &str, want: &Path) -> Result<bool, String> {
    let mut cmd = Command::new(bin);
    cmd.args(["-p", "--bare", "--verbose", "--no-session-persistence", "--strict-mcp-config"])
        .args([
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ])
        .current_dir(here)
        .env("ANTHROPIC_API_KEY", "unused")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("DISABLE_AUTOUPDATER", "1")
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_ENTRYPOINT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| format!("{}: {e}", bin.display()))?;
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        return Err("no pipe to it".into());
    };
    let (tx, rx) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && v["type"] == "control_response"
                && tx.send(v["response"].clone()).is_err()
            {
                break;
            }
        }
    });
    let deadline = Instant::now() + WAIT;
    let mut said = |id: &str, request: Value| -> Result<Option<Value>, String> {
        let line = json!({ "type": "control_request", "request_id": id, "request": request }).to_string() + "\n";
        stdin.write_all(line.as_bytes()).and_then(|()| stdin.flush()).map_err(|e| e.to_string())?;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(r) if r["request_id"] == id => return Ok(Some(r)),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        Ok(None)
    };
    let mut found = Err(format!("it didn't answer in {}s", WAIT.as_secs()));
    if said("init", json!({ "subtype": "initialize" }))?.is_some() {
        // It lists the files in the background once started: an empty answer may only mean not yet.
        for n in 0.. {
            let Some(r) = said(&format!("q{n}"), json!({ "subtype": "file_suggestions", "query": query }))? else {
                break;
            };
            let paths = r["response"]["suggestions"].as_array().cloned().unwrap_or_default();
            if paths.iter().any(|s| s["path"].as_str().is_some_and(|p| is_want(p, want))) {
                found = Ok(true);
                break;
            }
            found = Ok(false);
            if Instant::now() + Duration::from_millis(300) >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    found
}

/// Whether a path the engine listed is `want`: its folder and name, however the folders above them are written (it
/// writes the config folder as it was given, not as its real path).
fn is_want(path: &str, want: &Path) -> bool {
    let tail = |p: &Path| -> Option<PathBuf> {
        let name = p.file_name()?;
        Some(Path::new(p.parent()?.file_name()?).join(name))
    };
    tail(Path::new(path))
        .zip(tail(want))
        .is_some_and(|(a, b)| util::nfc(&a.to_string_lossy()) == util::nfc(&b.to_string_lossy()))
}

/// What `doctor` says of the `@` of Claude's desktop app: how it is, not a fault. Its list in a conversation shows what
/// git tracks in the project and in a repository just below it, so teammates, a row a person, where this machine placed
/// its folder for the app in the projects (`.rnc`, or `.rn-claude`): a person's name or nickname finds them, and the one
/// picked, at the start of a prompt, is sent to. Without that folder no teammate; typed out, `@person` (or
/// `@person/project`, `@person/session`) at the start of a prompt is sent as typed; and, where Codex's address folders are in the projects
/// (`.rn`, or `.rnet` where a project has a `.rn` of its own), `@` and the folder lists their files, which it goes
/// through.
pub fn desktop_report() -> Vec<String> {
    vec![desktop_line(&address_files::load(&address_files::manifest_path()))]
}

fn desktop_line(m: &address_files::Manifest) -> String {
    let placed = |d: &&PathBuf| d.parent().is_some_and(|p| m.folders.iter().any(|f| f == p));
    let typed = "type @person (or @person/project for the session working on it) at the start of a prompt, and it is sent \
                 as typed";
    // Kept apart from the others (in `dirs` by engines before that).
    if m.desktop_dirs.iter().chain(&m.dirs).filter(placed).any(|d| address_files::for_desktop(d)) {
        return format!(
            "  - its @ list shows teammates, a row a person: type @ and a name or nickname, pick one at the start of \
             a prompt and write the message after it; or {typed}"
        );
    }
    let mut dirs: Vec<String> =
        m.dirs.iter().filter(placed).filter_map(|d| Some(format!("@{}/", d.file_name()?.to_string_lossy()))).collect();
    dirs.sort();
    dirs.dedup();
    let line = format!("  - its @ list doesn't show teammates (it lists only what git tracks in the project): {typed}");
    if dirs.is_empty() {
        return line;
    }
    format!("{line}; or {} to pick an address file", dirs.join(" or "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listed_path_is_ours_by_its_folder_and_name() {
        let want = Path::new("/private/tmp/h/.claude/skills/reason-network/alex-api.md");
        assert!(is_want("/tmp/h/.claude/skills/reason-network/alex-api.md", want));
        assert!(!is_want("/tmp/h/.claude/skills/other/alex-api.md", want));
        assert!(!is_want("docs/alex-api.md", want));
    }

    /// The desktop app's line says how to send there: picked from its list where the folder for it is in the projects;
    /// else naming `@.rn/` (or `@.rnet/`) only where Codex's address folders are, and with Claude Code alone, the
    /// handle typed out.
    #[test]
    fn the_desktop_apps_line_names_only_address_folders_that_are_there() {
        let skills = PathBuf::from("/h/.claude/skills/reason-network");
        let (a, b) = (PathBuf::from("/w/a"), PathBuf::from("/w/b"));
        let typed = "type @person (or @person/project for the session working on it) at the start of a prompt, and it is \
                     sent as typed";
        let claude_only = address_files::Manifest { dirs: vec![skills.clone()], ..Default::default() };
        let line = desktop_line(&claude_only);
        assert!(line.starts_with("  - its @ list doesn't show teammates") && line.ends_with(typed), "{line}");
        assert!(!line.contains('✗') && !line.contains(".rn"), "{line}");
        let codex = address_files::Manifest {
            folders: vec![a.clone(), b.clone()],
            dirs: vec![a.join(".rn"), b.join(".rn"), skills.clone()],
            ..Default::default()
        };
        assert!(desktop_line(&codex).ends_with(&format!("{typed}; or @.rn/ to pick an address file")));
        let both = address_files::Manifest {
            folders: vec![a.clone(), b.clone()],
            dirs: vec![a.join(".rn"), b.join(".rnet"), skills],
            ..Default::default()
        };
        assert!(desktop_line(&both).ends_with("; or @.rn/ or @.rnet/ to pick an address file"));
        // With the folder for the app in the projects, its own list has them.
        let desktop = address_files::Manifest {
            folders: vec![a.clone(), b.clone()],
            dirs: vec![a.join(".rn")],
            desktop_dirs: vec![a.join(".rnc"), b.join(".rn-claude")],
            ..Default::default()
        };
        let line = desktop_line(&desktop);
        assert!(line.starts_with("  - its @ list shows teammates, a row a person") && line.ends_with(typed), "{line}");
        assert!(!line.contains(".rn"), "{line}");
    }
}
