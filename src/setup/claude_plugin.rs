//! Claude Code's mod: a prompt that starts with a teammate (picked from `@`, a row a person, or typed out, a project or
//! session too) is sent as typed, with no turn of the model (`at`); a name that finds nobody says why. A plugin in a marketplace of its own: a
//! folder here, which Claude Code (the terminal's and the desktop app's) loads in place: an update of this binary
//! rewrites it, and sessions started after load it (one open from before, at `/reload-plugins`). Claude Code also keeps
//! a record of the plugin, and a copy, under the version it had when it was installed or last updated
//! (`installed_plugins.json`, its plugin cache): what its `/plugin` list shows, not what it loads. `claude plugin
//! update` brings that record up to this one, at setup and when the daemon starts.

use super::{read_json, write_json};
use crate::{AGENT_NAME, paths};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// The plugin as Claude Code knows it: `<plugin>@<marketplace>`, both ours.
pub const PLUGIN: &str = "reason-network@reason-network";

/// How long a `claude …` command may take: one that hangs doesn't hold up setup, doctor or the daemon for good.
const CLAUDE_WAIT: Duration = Duration::from_secs(20);

/// What Claude Code sessions open from before a change of the plugin need to take it.
pub const RELOAD: &str = "Claude Code sessions open from before take it with /reload-plugins, or when they start again";

/// The marketplace folder.
pub fn dir() -> PathBuf {
    paths::home().join("claude-plugin")
}

/// The Claude Code to run `claude …` with: the terminal's, else the one Claude's desktop app downloaded for itself (the
/// newest it keeps), which takes the same commands and reads the same settings (`~/.claude`).
pub fn cli() -> Option<PathBuf> {
    crate::hosts::agent::find_bin("claude").or_else(desktop_cli)
}

/// The Claude Code the desktop app runs: `~/Library/Application Support/Claude/claude-code/<version>/<build>/claude.app`
/// (macOS; the app downloads it, a version a folder, and may keep an older one a while).
fn desktop_cli() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    desktop_cli_in(&paths::user_home().join("Library/Application Support/Claude/claude-code"))
}

fn desktop_cli_in(kept: &Path) -> Option<PathBuf> {
    let versions: Vec<String> = std::fs::read_dir(kept)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(String::from))
        .filter(|n| n.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .collect();
    super::desktop::newest_first(versions).into_iter().find_map(|v| super::desktop::engine_in(&kept.join(v)))
}

/// Its files, by their path under `dir()`: the marketplace, the plugin's manifest, and its hooks module (which runs
/// this binary).
pub fn files(exe: &Path) -> Vec<(PathBuf, String)> {
    let about = "Type @ at the start of a prompt to pick a teammate's project; the prompt is sent to it as typed";
    let marketplace = json!({
        "name": AGENT_NAME,
        "owner": { "name": crate::BRAND },
        "plugins": [{ "name": AGENT_NAME, "source": format!("./{AGENT_NAME}"), "description": about }],
    });
    let manifest = json!({ "name": AGENT_NAME, "version": VERSION, "description": about });
    let brand_lit = serde_json::to_string(crate::BRAND).expect("brand JSON string");
    let module = include_str!("../hosts/claude-plugin/register.ts")
        .replace("__ENGINE_EXE__", &exe.display().to_string().replace('\\', "\\\\").replace('"', "\\\""))
        .replace("export const BRAND = \"Peerly\"", &format!("export const BRAND = {brand_lit}"));
    let plugin = PathBuf::from(AGENT_NAME);
    let pretty = |v: Value| serde_json::to_string_pretty(&v).expect("plain JSON") + "\n";
    vec![
        (PathBuf::from(".claude-plugin/marketplace.json"), pretty(marketplace)),
        (plugin.join(".claude-plugin/plugin.json"), pretty(manifest)),
        (plugin.join("hooks/hooks.json"), pretty(json!({ "modules": ["./register.ts"] }))),
        (plugin.join("hooks/register.ts"), module),
    ]
}

/// The plugin's version: this release's.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Runs Claude Code (`bin`) with `args`, for at most `CLAUDE_WAIT`: stopped past it, which is an error.
pub fn run<S: AsRef<std::ffi::OsStr>>(bin: &Path, args: &[S]) -> Result<std::process::Output> {
    run_for(bin, args, CLAUDE_WAIT)
}

fn run_for<S: AsRef<std::ffi::OsStr>>(bin: &Path, args: &[S], wait: Duration) -> Result<std::process::Output> {
    let mut child =
        Command::new(bin).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    // Read as it writes, so a full pipe never holds it up.
    let take = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out = take(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = take(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let until = Instant::now() + wait;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            let said: Vec<String> = args.iter().map(|a| a.as_ref().to_string_lossy().into_owned()).collect();
            bail!("`claude {}` didn't finish within {} seconds", said.join(" "), wait.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Ok(std::process::Output { status, stdout: out.join().unwrap_or_default(), stderr: err.join().unwrap_or_default() })
}

/// What `claude plugin … --json` said: its outcome (`ok`, `failed`) and why, if it failed.
fn claude(bin: &Path, args: &[&str]) -> Result<(bool, String)> {
    let mut args = args.to_vec();
    args.push("--json");
    let out = run(bin, &args)?;
    let text = String::from_utf8_lossy(&out.stdout);
    let said: Value = text.lines().rev().find_map(|l| serde_json::from_str(l).ok()).unwrap_or(Value::Null);
    let why = said["failureCode"]
        .as_str()
        .or(said["message"].as_str())
        .map(String::from)
        .unwrap_or_else(|| String::from_utf8_lossy(&out.stderr).trim().to_string());
    Ok((out.status.success() && said["outcome"] == "ok", why))
}

/// The plugin as Claude Code has it installed: the version of its record, and whether it is on.
#[derive(Debug, Clone, PartialEq)]
pub struct Installed {
    pub version: String,
    pub enabled: bool,
}

/// What `claude plugin list --json` says of ours: none when it isn't installed.
pub fn listed(bin: &Path) -> Result<Option<Installed>> {
    let out = run(bin, &["plugin", "list", "--json"])?;
    if !out.status.success() {
        bail!("`claude plugin list` failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(of_list(&serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)))
}

fn of_list(list: &Value) -> Option<Installed> {
    let p = list.as_array()?.iter().find(|p| p["id"] == PLUGIN)?;
    Some(Installed { version: p["version"].as_str().unwrap_or_default().to_string(), enabled: p["enabled"] == true })
}

/// Whether Claude Code has the plugin installed and on.
pub fn installed(bin: &Path) -> bool {
    listed(bin).ok().flatten().is_some_and(|p| p.enabled)
}

/// Writes our files that differ from what they should be (whole: nobody else's are there). Returns whether any did.
fn write_files(exe: &Path, dry: bool) -> Result<bool> {
    let mut changed = false;
    for (path, content) in files(exe) {
        let path = dir().join(path);
        if std::fs::read_to_string(&path).ok().as_deref() == Some(content.as_str()) {
            continue;
        }
        changed = true;
        if dry {
            continue;
        }
        std::fs::create_dir_all(path.parent().expect("under dir()"))?;
        let tmp = PathBuf::from(format!("{}.tmp-reason", path.display()));
        std::fs::write(&tmp, content)?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(changed)
}

/// What bringing the plugin up to this binary's did: its files, what sessions load, and Claude Code's record of it
/// apart. Only the files failing is an error; the record failing leaves the plugin working, as it was.
#[derive(Debug, Clone, PartialEq)]
pub struct Synced {
    /// Its files were rewritten: what sessions load changed (or would, in a dry run).
    pub files: bool,
    pub record: Record,
}

/// Claude Code's record of the plugin (its `/plugin` list), after `sync`.
#[derive(Debug, Clone, PartialEq)]
pub enum Record {
    /// Claude Code doesn't have it installed.
    NotInstalled,
    /// It says this version.
    Current,
    /// It said `from`, and now says this version (or would, in a dry run).
    Updated { from: String },
    /// It couldn't be brought up to this version, or asked (`has`: what it says, when Claude Code said): why.
    Failed { has: Option<String>, why: String },
}

/// Writes the plugin's files for this binary, points Claude Code's marketplace at them if it has it in another folder
/// (`marketplace_elsewhere`) and, when Claude Code's record of the plugin says another version (an older release's: its
/// `/plugin` list shows that), brings the record up to this one with `claude plugin update`, and checks it then says
/// this one. Nobody else's plugins or settings are touched.
pub fn sync(bin: &Path, exe: &Path, dry: bool) -> Result<Synced> {
    let mut files = write_files(exe, dry)?;
    if marketplace_elsewhere().is_some() {
        files = true;
        if !dry {
            let (ok, why) = claude(bin, &["plugin", "marketplace", "add", &dir().display().to_string()])?;
            if !ok {
                bail!("claude plugin marketplace add failed: {why}");
            }
        }
    }
    Ok(Synced { files, record: record(bin, dry) })
}

/// The folder Claude Code has our marketplace in, when it isn't `dir()`: the state folder's from before it moved.
/// Sessions load the plugin from there, so `sync` points the marketplace here (adding it again from here does).
pub fn marketplace_elsewhere() -> Option<PathBuf> {
    elsewhere_in(&paths::claude_dir(), &dir())
}

/// Where Claude Code (its folder `claude`) has our marketplace, if not in `ours`: in its user settings, or in its own
/// list of marketplaces.
fn elsewhere_in(claude: &Path, ours: &Path) -> Option<PathBuf> {
    let settings = read_json(&claude.join("settings.json")).unwrap_or_default();
    let known = read_json(&claude.join("plugins/known_marketplaces.json")).unwrap_or_default();
    [&settings["extraKnownMarketplaces"][AGENT_NAME], &known[AGENT_NAME]]
        .into_iter()
        .filter(|m| m["source"]["source"] == "directory")
        .filter_map(|m| m["source"]["path"].as_str().map(PathBuf::from))
        .find(|p| p != ours)
}

fn record(bin: &Path, dry: bool) -> Record {
    let had = match listed(bin) {
        Ok(Some(had)) => had,
        Ok(None) => return Record::NotInstalled,
        Err(e) => return Record::Failed { has: None, why: format!("{e:#}") },
    };
    if had.version == VERSION {
        return Record::Current;
    }
    let failed = |why: String| Record::Failed { has: Some(had.version.clone()), why };
    if !dry {
        match claude(bin, &["plugin", "update", PLUGIN]) {
            Ok((true, _)) => {}
            Ok((false, why)) => return failed(format!("`claude plugin update` failed: {why}")),
            Err(e) => return failed(format!("{e:#}")),
        }
        match listed(bin) {
            Ok(Some(now)) if now.version == VERSION => {}
            Ok(now) => {
                let now = now.map_or_else(|| "none".to_string(), |p| p.version);
                return failed(format!("`claude plugin update` left it at {now}"));
            }
            Err(e) => return failed(format!("{e:#}")),
        }
    }
    Record::Updated { from: had.version }
}

/// What `sync` did, as setup and the daemon say it (none when nothing changed).
fn said(s: &Synced, dry: bool) -> Option<String> {
    let record = match &s.record {
        Record::NotInstalled | Record::Current => None,
        Record::Updated { from } if dry => {
            Some(format!("Claude Code's record of it would go from {from} to {VERSION}"))
        }
        Record::Updated { from } => Some(format!("Claude Code's record of it updated from {from}")),
        Record::Failed { has: Some(has), why } => Some(format!(
            "couldn't update Claude Code's record of it ({why}): its /plugin list still says {has}, sessions load \
             {VERSION} all the same"
        )),
        Record::Failed { has: None, why } => Some(format!(
            "couldn't ask Claude Code about its record of it ({why}); sessions load {VERSION} all the same"
        )),
    };
    match (s.files, record) {
        (false, None) => None,
        (true, None) if dry => Some(format!("plugin would be updated to {VERSION}")),
        (true, None) => Some(format!("plugin updated to {VERSION} ({RELOAD})")),
        (true, Some(r)) if dry => Some(format!("plugin would be updated to {VERSION}; {r}")),
        (true, Some(r)) => Some(format!("plugin updated to {VERSION}; {r} ({RELOAD})")),
        (false, Some(r)) => Some(format!("plugin {VERSION} set; {r}")),
    }
}

/// Present once Reason Network added the plugin (setup, or the daemon on a machine set up before it): it isn't added
/// again after its user took it out.
fn marker() -> PathBuf {
    paths::home().join("claude-plugin-added")
}

fn mark(added: bool) -> Result<()> {
    if added {
        paths::ensure_home()?;
        std::fs::write(marker(), "added\n")?;
    } else if marker().exists() {
        std::fs::remove_file(marker())?;
    }
    Ok(())
}

/// When the daemon starts (after an update too): keeps the plugin's files this binary's and Claude Code's record of it
/// at this version (`sync`). On a machine set up before setup added it, with Claude Code on Reason Network, adds it,
/// once (not again after its user took it out). Returns what it did, for the log. In the background: a `claude` that
/// fails or doesn't answer holds nothing up; the next start, or setup, tries again.
pub fn upgrade() -> Option<String> {
    let exe = super::exe().ok()?;
    let bin = cli();
    if dir().exists() {
        let Some(bin) = &bin else {
            let _ = write_files(&exe, false);
            return None;
        };
        match sync(bin, &exe, false) {
            Ok(s) if s.record != Record::NotInstalled => {
                return said(&s, false).map(|d| format!("Claude Code's {AGENT_NAME} {d}"));
            }
            Ok(_) => {}
            Err(e) => return Some(format!("couldn't write Claude Code's {AGENT_NAME} plugin: {e:#}")),
        }
    }
    if !crate::hosts::claude::wired() || marker().exists() {
        return None;
    }
    match apply(&bin?, &exe, false, false) {
        Ok(_) => Some(format!(
            "added Claude Code's {AGENT_NAME} plugin: @ at the start of a prompt picks a teammate's project or computer"
        )),
        Err(e) => Some(format!("couldn't add Claude Code's {AGENT_NAME} plugin: {e:#}")),
    }
}

/// Installs the plugin, or brings the one installed up to this binary's (`remove`: takes it out, and its folder).
/// Returns what it did, for the report.
pub fn apply(bin: &Path, exe: &Path, remove: bool, dry: bool) -> Result<String> {
    if remove {
        return take_out(bin, dry);
    }
    if installed(bin) {
        let s = sync(bin, exe, dry)?;
        if !dry {
            mark(true)?;
        }
        return Ok(said(&s, dry).unwrap_or_else(|| format!("plugin {VERSION} already set")));
    }
    write_files(exe, dry)?;
    if dry {
        return Ok(format!("would add the {AGENT_NAME} plugin {VERSION}"));
    }
    let dir = dir().display().to_string();
    let (ok, why) = claude(bin, &["plugin", "marketplace", "add", &dir])?;
    if !ok {
        return Err(anyhow!("claude plugin marketplace add failed: {why}"));
    }
    let (ok, why) = claude(bin, &["plugin", "install", PLUGIN, "--scope", "user"])?;
    if !ok {
        return Err(anyhow!("claude plugin install failed: {why}"));
    }
    // Added, whatever comes next: not added again after its user takes it out.
    mark(true)?;
    let added = format!(
        "added the {AGENT_NAME} plugin {VERSION} (@ at the start of a prompt picks a teammate's project or computer)"
    );
    // Installed before at another version, and only off: on again now, its record brought up to this one. That
    // failing leaves it added, and working: said as a note.
    Ok(match record(bin, false) {
        Record::Failed { has, why } => {
            let has = has.map_or_else(String::new, |h| format!(": its /plugin list still says {h}"));
            format!("{added}; couldn't update Claude Code's record of it ({why}){has}")
        }
        _ => added,
    })
}

fn take_out(bin: &Path, dry: bool) -> Result<String> {
    if !dry {
        mark(false)?;
    }
    let was = installed(bin);
    let files = dir().exists();
    if !was && !files {
        return Ok("no plugin to remove".into());
    }
    if !dry {
        if was {
            let (ok, why) = claude(bin, &["plugin", "uninstall", PLUGIN, "--scope", "user"])?;
            if !ok && why != "not_installed" {
                return Err(anyhow!("claude plugin uninstall failed: {why}"));
            }
        }
        let (ok, why) = claude(bin, &["plugin", "marketplace", "remove", AGENT_NAME])?;
        if !ok && why != "not_configured" {
            return Err(anyhow!("claude plugin marketplace remove failed: {why}"));
        }
        // Claude Code's copy of it, which it would only mark as left behind.
        let _ = std::fs::remove_dir_all(paths::claude_dir().join("plugins").join("cache").join(AGENT_NAME));
        if files {
            std::fs::remove_dir_all(dir())?;
        }
        let settings = paths::claude_dir().join("settings.json");
        let mut v = read_json(&settings)?;
        if tidy(&mut v) {
            write_json(&settings, &v, false)?;
        }
    }
    Ok(format!("removed the {AGENT_NAME} plugin"))
}

/// For `doctor`, when the plugin's files in `dir` (what sessions load) aren't what this binary writes: another build's
/// (the daemon running from before an update, say), with the version its manifest says. Missing files are
/// `wiring::plugin_problems`'.
pub fn folder_behind(dir: &Path, exe: &Path) -> Option<String> {
    let mut differ = files(exe)
        .into_iter()
        .filter(|(p, text)| std::fs::read_to_string(dir.join(p)).is_ok_and(|there| there != *text));
    differ.next()?;
    let manifest = read_json(&dir.join(AGENT_NAME).join(".claude-plugin/plugin.json")).unwrap_or_default();
    let theirs = manifest["version"].as_str().unwrap_or("another version").to_string();
    Some(format!(
        "! Claude Code loads the {AGENT_NAME} plugin from {}, whose files are another build's ({theirs}), not this one's \
         ({VERSION}): the daemon writes this one's when it starts, or `{} setup` now; then {}",
        crate::util::tilde(&dir.display().to_string()),
        crate::CLI,
        RELOAD.replacen("Claude Code sessions", "sessions", 1)
    ))
}

/// For `doctor`, when Claude Code's record of the plugin (`has`, its `/plugin` list) isn't this version: sessions load
/// the folder all the same, this version; the record is brought up to it at setup and when the daemon starts.
pub fn record_behind(has: &str) -> Option<String> {
    (has != VERSION).then(|| {
        format!(
            "  - Claude Code's record of the plugin (its /plugin list) still says {has}: sessions load {} all the \
             same, which is {VERSION}; the daemon brings the record up to date when it starts, or `{} setup` now",
            crate::util::tilde(&dir().display().to_string()),
            crate::CLI
        )
    })
}

/// Takes out the lists of plugins and marketplaces that removing ours left empty. Returns whether it did.
fn tidy(v: &mut Value) -> bool {
    let Some(o) = v.as_object_mut() else { return false };
    let before = o.len();
    o.retain(|k, x| !(matches!(k.as_str(), "enabledPlugins" | "extraKnownMarketplaces") && x == &json!({})));
    o.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marketplace_left_in_the_state_folder_from_before_it_moved_is_elsewhere() {
        let claude = std::env::temp_dir().join(format!("rn-market-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(claude.join("plugins")).unwrap();
        let (old, ours) =
            (PathBuf::from("/u/.reason/network/claude-plugin"), PathBuf::from("/u/.peerly/claude-plugin"));
        let at = |p: &Path| json!({ "source": { "source": "directory", "path": p } });
        let settings = |p: &Path| json!({ "extraKnownMarketplaces": { AGENT_NAME: at(p) } }).to_string();
        assert_eq!(elsewhere_in(&claude, &ours), None, "Claude Code without it");
        std::fs::write(claude.join("settings.json"), settings(&old)).unwrap();
        std::fs::write(claude.join("plugins/known_marketplaces.json"), json!({ AGENT_NAME: at(&ours) }).to_string())
            .unwrap();
        assert_eq!(elsewhere_in(&claude, &ours), Some(old));
        std::fs::write(claude.join("settings.json"), settings(&ours)).unwrap();
        assert_eq!(elsewhere_in(&claude, &ours), None, "both say ours");
        let _ = std::fs::remove_dir_all(&claude);
    }

    #[test]
    fn the_plugin_runs_this_binary_and_is_a_marketplace_of_its_own() {
        let files = files(Path::new("/opt/rn/reason-network"));
        let get = |p: &str| files.iter().find(|(path, _)| path == Path::new(p)).map(|(_, c)| c.clone()).unwrap();
        let market: Value = serde_json::from_str(&get(".claude-plugin/marketplace.json")).unwrap();
        assert_eq!(
            format!("{}@{}", market["plugins"][0]["name"].as_str().unwrap(), market["name"]).replace('"', ""),
            PLUGIN
        );
        assert_eq!(market["plugins"][0]["source"], "./reason-network");
        let manifest: Value = serde_json::from_str(&get("reason-network/.claude-plugin/plugin.json")).unwrap();
        assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));
        let hooks: Value = serde_json::from_str(&get("reason-network/hooks/hooks.json")).unwrap();
        assert_eq!(hooks["modules"], json!(["./register.ts"]));
        let module = get("reason-network/hooks/register.ts");
        assert!(module.contains(r#"const ENGINE = "/opt/rn/reason-network""#) && !module.contains("__ENGINE_EXE__"));
        // A Windows path, quoted for the module's string.
        let win = super::files(Path::new(r#"C:\Users\a "b"\rn.exe"#));
        assert!(win[3].1.contains(r#"const ENGINE = "C:\\Users\\a \"b\"\\rn.exe""#));
    }

    #[test]
    fn what_claude_code_lists_of_the_plugin() {
        let list = json!([
            { "id": "other@theirs", "version": "2.0.0", "enabled": true },
            { "id": PLUGIN, "version": "1.0.9", "enabled": true, "folderVersion": "1.0.13" },
        ]);
        assert_eq!(of_list(&list), Some(Installed { version: "1.0.9".into(), enabled: true }));
        assert_eq!(of_list(&json!([{ "id": "other@theirs", "version": "2.0.0", "enabled": true }])), None);
        assert_eq!(of_list(&json!({ "error": "no" })), None);
    }

    /// Setup says what it did as it is: the files sessions load, and Claude Code's record of the plugin, apart.
    #[test]
    fn setup_says_what_changed_and_nothing_else() {
        let s = |files, record| Synced { files, record };
        let updated = || Record::Updated { from: "1.0.9".into() };
        assert_eq!(said(&s(false, Record::Current), false), None);
        assert_eq!(said(&s(false, Record::NotInstalled), false), None);
        let files = said(&s(true, Record::Current), false).unwrap();
        assert_eq!(files, format!("plugin updated to {VERSION} ({RELOAD})"));
        let record = said(&s(false, updated()), false).unwrap();
        assert_eq!(record, format!("plugin {VERSION} set; Claude Code's record of it updated from 1.0.9"));
        let both = said(&s(true, updated()), false).unwrap();
        assert!(
            both.starts_with(&format!("plugin updated to {VERSION}; Claude Code's record of it updated from 1.0.9"))
        );
        assert!(said(&s(true, updated()), true).unwrap().contains("would go from 1.0.9"));
        // Only the record failed: the plugin is set, and sessions load this one; said as it is, no error.
        let failed =
            Record::Failed { has: Some("1.0.9".into()), why: "`claude plugin list --json` didn't finish".into() };
        assert_eq!(
            said(&s(false, failed), false).unwrap(),
            format!(
                "plugin {VERSION} set; couldn't update Claude Code's record of it (`claude plugin list --json` didn't \
                 finish): its /plugin list still says 1.0.9, sessions load {VERSION} all the same"
            )
        );
        let unasked = said(&s(true, Record::Failed { has: None, why: "no answer".into() }), false).unwrap();
        assert!(unasked.contains(&format!(
            "couldn't ask Claude Code about its record of it (no answer); sessions load {VERSION}"
        )));
    }

    /// A Claude Code whose `plugin update` fails: the files are written, the plugin is marked added, and setup reports
    /// the record as it stands rather than an error.
    #[cfg(unix)]
    #[test]
    fn a_record_that_cant_be_updated_isnt_a_failed_setup() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("rn-plugin-record-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&d).unwrap();
        let bin = d.join("claude");
        std::fs::write(
            &bin,
            "#!/bin/sh\n[ \"$1\" = --warm ] && exit 0\ncase \"$1 $2\" in\n  \"plugin list\") echo '[{\"id\":\"reason-network@reason-network\",\"version\":\"1.0.9\",\"enabled\":true}]' ;;\n  \"plugin update\") echo '{\"outcome\":\"failed\",\"failureCode\":\"marketplace_unreachable\"}'; exit 1 ;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Run once before it is timed: macOS checks a new program the first time it runs, which can take longer than
        // `CLAUDE_WAIT` while many are (as `daemon::first_run` does for the daemon's tests).
        let warm = std::process::Command::new(&bin).arg("--warm").status();
        assert!(warm.as_ref().is_ok_and(|s| s.success()), "{warm:?}");
        assert_eq!(
            record(&bin, false),
            Record::Failed {
                has: Some("1.0.9".into()),
                why: "`claude plugin update` failed: marketplace_unreachable".into()
            }
        );
        let _ = std::fs::remove_dir_all(d);
    }

    /// What sessions load is the folder: doctor goes by its files, not by Claude Code's record.
    #[test]
    fn doctor_says_when_the_folder_isnt_this_builds() {
        let dir = std::env::temp_dir().join(format!("rn-plugin-folder-{}", ulid::Ulid::generate()));
        let exe = Path::new("/opt/rn/reason-network");
        for (p, text) in files(exe) {
            std::fs::create_dir_all(dir.join(&p).parent().unwrap()).unwrap();
            std::fs::write(dir.join(&p), text).unwrap();
        }
        assert_eq!(folder_behind(&dir, exe), None);
        let manifest = dir.join("reason-network/.claude-plugin/plugin.json");
        std::fs::write(&manifest, r#"{ "name": "reason-network", "version": "1.0.9" }"#).unwrap();
        let line = folder_behind(&dir, exe).unwrap();
        assert!(line.contains("whose files are another build's (1.0.9), not this one's"), "{line}");
        assert!(line.ends_with("/reload-plugins, or when they start again"), "{line}");
        // Written for an engine elsewhere: another build's too.
        assert!(folder_behind(&dir, Path::new("/elsewhere/reason-network")).is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn doctor_says_when_claude_codes_record_of_the_plugin_is_behind() {
        assert_eq!(record_behind(VERSION), None);
        let line = record_behind("1.0.9").unwrap();
        assert!(
            line.contains("still says 1.0.9: sessions load") && line.contains(&format!("which is {VERSION}")),
            "{line}"
        );
        assert!(line.ends_with("`reason-network setup` now"), "{line}");
    }

    /// The desktop app's own Claude Code, the newest it keeps, when the terminal has none.
    #[test]
    fn the_desktop_apps_claude_code_is_found() {
        let kept = std::env::temp_dir().join(format!("rn-desktop-cli-{}", ulid::Ulid::generate()));
        assert_eq!(desktop_cli_in(&kept), None);
        for (v, build) in [("2.1.304", "a1"), ("2.1.308", "b2"), ("2.1.310", "c3")] {
            let bin = kept.join(v).join(build).join("claude.app/Contents/MacOS");
            std::fs::create_dir_all(&bin).unwrap();
            // The newest folder without its binary yet (a download under way) is passed over.
            if v != "2.1.310" {
                std::fs::write(bin.join("claude"), "").unwrap();
            }
        }
        let found = desktop_cli_in(&kept).unwrap();
        assert!(found.ends_with("2.1.308/b2/claude.app/Contents/MacOS/claude"), "{}", found.display());
        let _ = std::fs::remove_dir_all(kept);
    }

    /// A `claude` that doesn't answer is stopped, and said to be; one that does comes back with what it said.
    #[cfg(unix)]
    #[test]
    fn a_claude_that_hangs_is_stopped() {
        let started = Instant::now();
        let err = run_for(Path::new("/bin/sleep"), &["30"], Duration::from_millis(300)).unwrap_err();
        assert!(format!("{err}").contains("`claude 30` didn't finish within"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
        let out = run(Path::new("/bin/echo"), &["ok"]).unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n");
    }

    #[test]
    fn removing_the_plugin_leaves_no_empty_lists_behind_but_keeps_the_users() {
        let mut v = json!({ "enabledPlugins": {}, "extraKnownMarketplaces": {}, "model": "opus" });
        assert!(tidy(&mut v));
        assert_eq!(v, json!({ "model": "opus" }));
        let mut theirs = json!({ "enabledPlugins": { "x@y": true }, "extraKnownMarketplaces": {} });
        assert!(tidy(&mut theirs));
        assert_eq!(theirs, json!({ "enabledPlugins": { "x@y": true } }));
        assert!(!tidy(&mut theirs));
    }
}
