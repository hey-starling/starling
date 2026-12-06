//! `setup`: wires Reason Network into every agent on this machine (MCP server, plus hooks where the agent has them) and
//! installs the daemon as a login service. `setup --remove` undoes it. Every file it edits
//! is backed up once, as `<file>.bak-reason`; what it adds that wasn't there is recorded (`Made`). Also `doctor`.
//!
//! Earlier builds wired agents in under `LEGACY_NAME`. Each step here also takes out what this binary's path put
//! there under that name, so an update moves an agent over and leaves nothing behind; another program of that name
//! (at another path) keeps its wiring.

use crate::{AGENT_NAME, CLI, LEGACY_NAME, client::Link, config::Config, hosts::agent, paths, proto::*, render};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
};

mod claude_at;
pub(crate) mod claude_plugin;
pub(crate) mod codex_allow;
pub(crate) mod desktop;
mod wiring;
mod zcode;

/// The service's name. A non-default `REASON_NETWORK_HOME` gets its own, so a second instance (or a test) can never
/// replace the real one.
fn service_name() -> String {
    service_label("com.starling.daemon")
}

/// The names this binary's service ran under before: the upstream engine's, which that engine still runs under, and
/// tincan's.
fn legacy_service_names() -> [String; 2] {
    [service_label(paths::PREVIOUS_SERVICE), service_label("dev.tincan.daemon")]
}

fn service_label(base: &str) -> String {
    match crate::paths::env_var("HOME") {
        Ok(h) => format!("{base}.{}", &blake3::hash(h.as_bytes()).to_hex()[..8]),
        Err(_) => base.into(),
    }
}

/// What happened to one agent.
struct Report {
    agent: &'static str,
    lines: Vec<String>,
    notes: Vec<String>,
}

pub fn exe() -> Result<PathBuf> {
    // Peerly's engine goes by the command line's path (a link to it), as `reason-network peerly` sets it up.
    if let Some(cli) = crate::desktop::peerly::linked_cli() {
        return Ok(cli);
    }
    let exe = crate::util::current_exe()?;
    // Windows reports it in full already; its canonical form (`\\?\C:\…`) is not for other programs' configs.
    if cfg!(windows) {
        return Ok(exe);
    }
    Ok(exe.canonicalize()?)
}

/// The command line agents run through a shell: `'/path/to/reason-network' hook codex stop`. On Windows that shell is
/// PowerShell (`& 'C:\Users\Alex Smith\…\reason-network.exe' hook codex stop`), and a path that needs no quotes also runs in
/// cmd.exe.
pub fn shell_cmd(exe: &Path, args: &str) -> String {
    let p = exe.display().to_string();
    let plain = |extra: &str| p.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c));
    let quoted = if cfg!(windows) {
        if plain(r"\:._-") { p.clone() } else { format!("& '{}'", p.replace('\'', "''")) }
    } else if plain("/._-") {
        p.clone()
    } else {
        format!("'{}'", p.replace('\'', "'\\''"))
    };
    format!("{quoted} {args}")
}

fn home() -> PathBuf {
    paths::user_home()
}

fn gemini_home() -> PathBuf {
    std::env::var_os("GEMINI_CLI_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".gemini"))
}

fn opencode_home() -> PathBuf {
    home().join(".config").join("opencode")
}

fn pi_home() -> PathBuf {
    std::env::var_os("PI_CODING_AGENT_DIR").map(PathBuf::from).unwrap_or_else(|| home().join(".pi").join("agent"))
}

fn read_json(path: &Path) -> Result<Value> {
    match std::fs::read_to_string(path) {
        Ok(s) if s.trim().is_empty() => Ok(json!({})),
        Ok(s) => serde_json::from_str(&s).with_context(|| format!("{} is not plain JSON", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e.into()),
    }
}

/// Writes `bytes` to a uniquely named temporary file beside `path` (`O_CREAT | O_EXCL` so symlinks are never followed),
/// preserving `existing_mode` on Unix from creation time, then atomically renames it into place.
fn write_atomic_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let existing_meta = std::fs::metadata(path).ok();
    let tmp = PathBuf::from(format!("{}.tmp-reason-{}-{}", path.display(), std::process::id(), ulid::Ulid::generate()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if let Some(meta) = &existing_meta {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        opts.mode(meta.permissions().mode() & 0o777);
    }
    let write_res = opts.open(&tmp).and_then(|mut f| {
        f.write_all(bytes)?;
        f.flush()
    });
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Some(meta) = existing_meta {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Copies `src` to `backup` only if `backup` does not exist (not even as a dangling symlink), refusing to follow symlinks.
fn copy_backup_once(src: &Path, backup: &Path) -> std::io::Result<()> {
    use std::io::Write;
    if std::fs::symlink_metadata(backup).is_ok() {
        return Ok(());
    }
    let bytes = std::fs::read(src)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if let Ok(meta) = std::fs::metadata(src) {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        opts.mode(meta.permissions().mode() & 0o777);
    }
    match opts.open(backup) {
        Ok(mut f) => {
            if let Err(e) = f.write_all(&bytes).and_then(|_| f.flush()) {
                let _ = std::fs::remove_file(backup);
                return Err(e);
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// Writes `content` if it differs, after backing up the original once; a file it makes is recorded as setup's (`Made`).
/// Returns whether anything changed.
fn write_file(path: &Path, content: &str, dry: bool) -> Result<bool> {
    if std::fs::read_to_string(path).ok().as_deref() == Some(content) {
        return Ok(false);
    }
    if dry {
        return Ok(true);
    }
    let making = !path.exists();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let backup = PathBuf::from(format!("{}.bak-reason", path.display()));
    // The upstream engine's backup is the same original under its old name.
    let legacy_backup = PathBuf::from(format!("{}.bak-{LEGACY_NAME}", path.display()));
    if std::fs::symlink_metadata(&backup).is_err() && legacy_backup.exists() {
        std::fs::rename(&legacy_backup, &backup)?;
    }
    // A file that setup made itself, or that already runs this binary, has no original of the user's to back up.
    let wired = exe().is_ok_and(|exe| has(path.to_path_buf(), &me(&exe)));
    if path.exists() && std::fs::symlink_metadata(&backup).is_err() && !wired && !made::of(path).file {
        copy_backup_once(path, &backup)?;
    }
    // Write then rename, so an agent never reads a half-written file.
    write_atomic_file(path, content.as_bytes())?;
    if making {
        made::note(path, true, []);
    }
    Ok(true)
}

/// Writes an agent's JSON config (`write_file`), recording the keys it adds at its top as setup's (`Made`).
fn write_json(path: &Path, v: &Value, dry: bool) -> Result<bool> {
    // Removing Reason Network from a config that never existed leaves an empty shell: don't create a file for that.
    if !path.exists() && hollow(v) {
        return Ok(false);
    }
    let there = top_keys(path);
    let did = write_file(path, &(serde_json::to_string_pretty(v)? + "\n"), dry)?;
    if did && !dry {
        let added = v.as_object().into_iter().flatten().filter(|(k, _)| !there.contains(*k));
        // A container is setup's while it holds nothing; any other value, while it is what setup set it to.
        let set = |v: &Value| if v.is_object() || v.is_array() { Value::Null } else { v.clone() };
        made::note(path, false, added.map(|(k, v)| (k.clone(), set(v))));
    }
    Ok(did)
}

/// The keys at the top of the JSON object in `path`, as it is now: none if there is none.
fn top_keys(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_object().map(|o| o.keys().cloned().collect()))
        .unwrap_or_default()
}

/// Writes an agent's JSON config with Reason Network's entries taken out (`v`), and takes out what setup added to it
/// that holds only what setup put there (`Made::ours`): keys it added, and the file itself when setup made it and
/// nothing else is left. Everything else stays as it is, the person's empty keys included; with no record of what setup
/// added (one never set up, or set up by an older version), nothing more goes. Removing adds nothing either: an empty
/// container the removal put in `v`, not finding one there, goes.
fn write_removed(path: &Path, mut v: Value, dry: bool) -> Result<bool> {
    if !path.exists() {
        if !dry {
            made::forget(path);
        }
        return Ok(false);
    }
    let made = made::of(path);
    let was = read_json(path).ok();
    let there = top_keys(path);
    if let Some(map) = v.as_object_mut() {
        // A value setup set (Cursor's `version`) in a file it made goes only with the file: what the person put in it
        // since may need it. In theirs, it goes, as their file wasn't.
        map.retain(|k, val| {
            let added = made.ours(k, val) && (hollow(val) || !made.file);
            !(added || (!there.contains(k) && hollow(val)))
        });
        if made.file && map.iter().all(|(k, val)| made.ours(k, val)) {
            if !dry {
                std::fs::remove_file(path)?;
                made::forget(path);
            }
            return Ok(true);
        }
    }
    // As it was, written as it may be: left as it is.
    let did = was.as_ref() != Some(&v) && write_file(path, &(serde_json::to_string_pretty(&v)? + "\n"), dry)?;
    if !dry {
        made::forget(path);
    }
    Ok(did)
}

/// What setup added to an agent's config that wasn't there: the file itself, if it made it, and the keys it added at
/// its top. `setup --remove` takes out only these, and only while they hold nothing but what setup put there.
#[derive(Debug, Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Made {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    file: bool,
    /// Each key with what setup set it to: `null` for a container (it is setup's while it holds nothing).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    keys: BTreeMap<String, Value>,
}

impl Made {
    /// Whether `key`, as it is now (`v`), holds only what setup put there: setup added it, and it is an empty container
    /// or still what setup set it to.
    fn ours(&self, key: &str, v: &Value) -> bool {
        self.keys.get(key).is_some_and(|set| if set.is_null() { hollow(v) } else { v == set })
    }
}

/// The record of what setup added (`Made`), by file: `setup-made.json` in Reason Network's own folder. A test's is its
/// thread's own, in memory: no test touches that folder.
mod made {
    use super::{BTreeMap, Made, Path, Value};

    type Record = BTreeMap<String, Made>;

    /// Only of files there now: one gone (removal took it, or its person did) is setup's no more, whoever makes it again,
    /// so what is recorded of it goes as soon as it is seen gone.
    fn read() -> Record {
        let stored = stored();
        let mut record = stored.clone();
        record.retain(|path, _| Path::new(path).exists());
        if record != stored {
            write(&record);
        }
        record
    }

    #[cfg(not(test))]
    fn stored() -> Record {
        std::fs::read_to_string(crate::paths::home().join("setup-made.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// Kept as well as it can be: without it, removal only leaves more of setup's behind, never takes the person's.
    #[cfg(not(test))]
    fn write(record: &Record) {
        let path = crate::paths::home().join("setup-made.json");
        let body = serde_json::to_string_pretty(record).unwrap_or_default();
        let written = crate::paths::ensure_home().and_then(|_| super::write_atomic_file(&path, body.as_bytes()));
        if let Err(e) = written {
            eprintln!("note: couldn't record what setup added to its files ({e}): setup --remove will leave it");
        }
    }

    #[cfg(test)]
    thread_local! {
        static RECORD: std::cell::RefCell<Record> = Default::default();
    }

    #[cfg(test)]
    fn stored() -> Record {
        RECORD.with(|r| r.borrow().clone())
    }

    #[cfg(test)]
    fn write(record: &Record) {
        RECORD.with(|r| *r.borrow_mut() = record.clone());
    }

    pub(super) fn of(path: &Path) -> Made {
        read().remove(&path.display().to_string()).unwrap_or_default()
    }

    /// Records that setup made `path` (`file`), and added `keys` to it: what was recorded first stands.
    pub(super) fn note(path: &Path, file: bool, keys: impl IntoIterator<Item = (String, Value)>) {
        let mut record = read();
        let before = record.clone();
        let made = record.entry(path.display().to_string()).or_default();
        made.file |= file;
        for (k, v) in keys {
            made.keys.entry(k).or_insert(v);
        }
        if record != before {
            write(&record);
        }
    }

    /// Setup's additions to `path` are out of it: nothing there is to know as setup's any more.
    pub(super) fn forget(path: &Path) {
        let mut record = read();
        if record.remove(&path.display().to_string()).is_some() {
            write(&record);
        }
    }

    /// Drops what is recorded of files that are gone (`read`).
    pub(super) fn tidy() {
        read();
    }
}

/// Only empty objects and arrays.
fn hollow(v: &Value) -> bool {
    match v {
        Value::Object(o) => o.values().all(hollow),
        Value::Array(a) => a.is_empty(),
        Value::Null => true,
        _ => false,
    }
}

/// `v` as a JSON object (creating it if absent); anything else is left alone and reported.
fn obj(v: &mut Value) -> Result<&mut Map<String, Value>> {
    if v.is_null() {
        *v = json!({});
    }
    if !v.is_object() {
        return Err(anyhow!("expected a JSON object, found {v}; not touching it"));
    }
    Ok(v.as_object_mut().expect("checked above"))
}

/// Hook groups in the Claude Code style (`{matcher, hooks: [{type, command, ...}]}`), used by Codex and Gemini.
/// Replaces any earlier groups of ours (or the upstream engine's) for `agent`, keeps everything else.
fn merge_hook_groups(hooks: &mut Map<String, Value>, agent: &str, groups: Vec<(&str, Value)>, remove: bool) {
    let mine = |v: &Value| ours_for(v, agent);
    for (_, list) in hooks.iter_mut() {
        if let Some(arr) = list.as_array_mut() {
            // In a group, drop only our handlers (someone may have added theirs to the same group).
            for g in arr.iter_mut() {
                if let Some(inner) = g.get_mut("hooks").and_then(Value::as_array_mut) {
                    inner.retain(|h| !mine(h));
                }
            }
            arr.retain(|g| match g.get("hooks").and_then(Value::as_array) {
                Some(inner) => !inner.is_empty(),
                None => !mine(g),
            });
        }
    }
    hooks.retain(|_, list| list.as_array().is_none_or(|a| !a.is_empty()));
    if remove {
        return;
    }
    for (event, group) in groups {
        let list = hooks.entry(event.to_string()).or_insert_with(|| json!([]));
        if let Some(arr) = list.as_array_mut() {
            arr.push(group);
        }
    }
}

/// Whether a hook (or, for agents with flat lists, a list entry) is ours for `agent`: a command line running
/// `… hook <agent> …`, or a program run directly with the arguments `hook <agent> …` (exec form).
fn ours_for(v: &Value, agent: &str) -> bool {
    let exec = v["args"].as_array().is_some_and(|a| a.len() > 1 && a[0] == "hook" && a[1] == agent);
    exec || v.to_string().contains(&format!(" hook {agent} "))
}

/// The tincan binary a standalone tincan install had beside this one, before its last update put this one there.
pub fn legacy_exe(exe: &Path) -> PathBuf {
    exe.with_file_name(format!("{LEGACY_NAME}{}", std::env::consts::EXE_SUFFIX))
}

/// Whether `text` (a config, or a command line) names this binary or the tincan binary it replaced.
fn ours(text: &str, exe: &Path) -> bool {
    [exe.to_path_buf(), legacy_exe(exe)]
        .iter()
        .any(|p| contains(text, &p.display().to_string()) || contains(text, &me(p)))
}

/// Takes out the server an earlier build of this binary (or the tincan it replaced) added under the upstream name.
fn drop_legacy(servers: &mut Map<String, Value>, exe: &Path) {
    if servers.get(LEGACY_NAME).is_some_and(|v| ours(&v.to_string(), exe)) {
        servers.remove(LEGACY_NAME);
    }
}

/// Removes a file this binary wrote under the upstream engine's name (a plugin, an extension, a hook file).
fn drop_legacy_file(path: &Path, exe: &Path, dry: bool, r: &mut Report) -> Result<()> {
    if std::fs::read_to_string(path).is_ok_and(|t| ours(&t, exe)) {
        if !dry {
            std::fs::remove_file(path)?;
        }
        r.lines.push(format!("removed {}", crate::util::tilde(&path.display().to_string())));
    }
    Ok(())
}

fn changed(path: &Path, did: bool) -> String {
    let p = crate::util::tilde(&path.display().to_string());
    match (did, path.exists()) {
        (true, true) => format!("updated {p}"),
        // Taken out whole: nothing was left in it but what setup had put there (`write_removed`).
        (true, false) => format!("removed {p}"),
        (false, _) => format!("{p} unchanged"),
    }
}

// ---- Claude Code ----

fn claude(exe: &Path, remove: bool, dry: bool) -> Result<Option<Report>> {
    let Some(bin) = claude_plugin::cli() else { return Ok(None) };
    let mut r = Report { agent: "Claude Code", lines: Vec::new(), notes: Vec::new() };
    // A settings file it can't read is left alone: the rest of the setup still goes ahead.
    if let Err(e) = claude_settings(exe, remove, dry, &mut r) {
        r.notes.push(format!(
            "couldn't update Claude Code's settings ({e:#}): it asks once to allow ask_user, and messages that may not \
             wake a session reach it only when it checks its inbox"
        ));
    }
    match claude_plugin::apply(&bin, exe, remove, dry) {
        Ok(line) => r.lines.push(line),
        Err(e) if remove => r.notes.push(format!("couldn't remove Claude Code's {AGENT_NAME} plugin: {e:#}")),
        Err(e) => r.notes.push(format!(
            "couldn't add Claude Code's {AGENT_NAME} plugin ({e:#}): @ at the start of a prompt doesn't list teammates' \
             projects, and sending still goes through the model"
        )),
    }
    let get = |name: &str| -> Result<(bool, bool)> {
        let out = claude_plugin::run(&bin, &["mcp", "get", name])?;
        let existing = out.status.success();
        Ok((existing, existing && contains(&String::from_utf8_lossy(&out.stdout), &exe.display().to_string())))
    };
    let drop = |name: &str| -> Result<()> {
        if !dry {
            claude_plugin::run(&bin, &["mcp", "remove", name, "--scope", "user"])?;
        }
        Ok(())
    };
    let legacy = claude_plugin::run(&bin, &["mcp", "get", LEGACY_NAME])?;
    if legacy.status.success() && ours(&String::from_utf8_lossy(&legacy.stdout), exe) {
        drop(LEGACY_NAME)?;
        r.lines.push(format!("removed the {LEGACY_NAME} MCP server"));
    }
    let (existing, current) = get(AGENT_NAME)?;
    if remove || (existing && !current) {
        if existing {
            drop(AGENT_NAME)?;
        }
        if remove {
            r.lines.push(if existing {
                format!("removed the {AGENT_NAME} MCP server")
            } else {
                "nothing to remove".into()
            });
            return Ok(Some(r));
        }
    }
    if current {
        r.lines.push(format!("{AGENT_NAME} MCP server already set"));
    } else {
        if !dry {
            let add = ["mcp", "add", "--scope", "user", AGENT_NAME, "--"].map(std::ffi::OsStr::new);
            let out = claude_plugin::run(&bin, &[&add[..], &[exe.as_os_str(), "mcp".as_ref()]].concat())?;
            if !out.status.success() {
                return Err(anyhow!("claude mcp add failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
            }
        }
        r.lines.push(format!("added the {AGENT_NAME} MCP server (user scope)"));
    }
    Ok(Some(r))
}

/// Claude Code's own settings. What Reason Network does is allowed (`claude_allowed`): a session takes a teammate's
/// message and answers it without waiting on a prompt in a terminal nobody is watching. And our hooks: they hand a
/// session, at its next pause, what waits for it without waking it (an FYI, a message its project doesn't let wake it);
/// sessions already open take them up too.
fn claude_settings(exe: &Path, remove: bool, dry: bool, r: &mut Report) -> Result<()> {
    let path = paths::claude_dir().join("settings.json");
    let mut v = read_json(&path)?;
    let allowed = allow_claude(&mut v, &path, &allowed_store(), exe, remove)?;
    let hooks = obj(obj(&mut v)?.entry("hooks").or_insert_with(|| json!({})))?;
    merge_hook_groups(hooks, agent::CLAUDE_CODE, claude_hooks(exe), remove);
    if hooks.is_empty() {
        obj(&mut v)?.remove("hooks");
    }
    let ours = inbound_marker().exists();
    let mark = if remove { cross_session_remove(obj(&mut v)?, ours) } else { cross_session_accept(obj(&mut v)?) };
    if let Some(other) = obj(&mut v)?.get(INBOUND).and_then(Value::as_str).filter(|s| *s != "accept" && !remove) {
        r.notes.push(format!(
            "Claude Code's crossSessionInbound is `{other}` (your setting, left as it is): sessions that skip permission \
             prompts don't take teammates' messages straight away"
        ));
    }
    r.lines.push(changed(&path, write_json(&path, &v, dry)?));
    if !dry {
        mark_inbound(mark)?;
        mark_allowed(&allowed_store(), &path, allowed.as_deref())?;
    }
    Ok(())
}

/// Claude Code's setting for messages from other sessions. The daemon writes a teammate's message into a session whose
/// own reason-network mcp isn't there (open since before setup, say) as another session's message; unless this says
/// `accept`, a session that skips permission prompts holds it for its user.
const INBOUND: &str = "crossSessionInbound";

/// Present while `crossSessionInbound` is ours: Reason Network set it to `accept` (and takes it out again on removal).
fn inbound_marker() -> PathBuf {
    paths::home().join("claude-cross-session-accept")
}

/// Sets `crossSessionInbound` to `accept` unless it is set: someone's own choice stays. Returns whether the marker should
/// now say it is ours (`Some(true)`), or nothing changed (`None`).
fn cross_session_accept(settings: &mut Map<String, Value>) -> Option<bool> {
    if settings.contains_key(INBOUND) {
        return None;
    }
    settings.insert(INBOUND.into(), json!("accept"));
    Some(true)
}

/// Takes `crossSessionInbound` out if Reason Network put it there (`ours`) and it still says `accept`. The marker goes
/// either way (`Some(false)`).
fn cross_session_remove(settings: &mut Map<String, Value>, ours: bool) -> Option<bool> {
    if ours && settings.get(INBOUND).and_then(Value::as_str) == Some("accept") {
        settings.remove(INBOUND);
    }
    ours.then_some(false)
}

fn mark_inbound(mark: Option<bool>) -> Result<()> {
    match mark {
        Some(true) => {
            paths::ensure_home()?;
            std::fs::write(inbound_marker(), "accept\n")?;
        }
        Some(false) => {
            let _ = std::fs::remove_file(inbound_marker());
        }
        None => {}
    }
    Ok(())
}

/// For a machine set up before setup did this: when the daemon starts with Claude Code on Reason Network, sets
/// `crossSessionInbound` to `accept` once (not again after its user took it out, nor over a value of their own), so
/// nobody has to run setup again. Returns what it did, for the log.
pub fn claude_inbound_upgrade() -> Option<String> {
    if !crate::hosts::claude::wired() || inbound_marker().exists() {
        return None;
    }
    let path = paths::claude_dir().join("settings.json");
    let mut v = read_json(&path).ok()?;
    let mark = cross_session_accept(v.as_object_mut()?)?;
    match write_json(&path, &v, false).and_then(|_| mark_inbound(Some(mark))) {
        Ok(()) => Some(format!("set crossSessionInbound to accept in {}", path.display())),
        Err(e) => Some(format!("couldn't set crossSessionInbound in {}: {e:#}", path.display())),
    }
}

/// What Claude Code may do for Reason Network without asking its user: use its tools (`ask_user` only shows them a
/// pop-up), and run its `send`, as a session may type it (the name on PATH; where install.sh puts it; the full path the
/// engine shows when the Reason CLI manages it). So whatever its permission mode, with nobody at its prompts, a session
/// takes a teammate's message and answers it. Claude Code checks each command of a compound one on its own.
fn claude_allowed(exe: &Path) -> Vec<String> {
    let mut rules: Vec<String> = ["ask_user", "send_message", "list_team", "check_inbox", "find_recipient", "board"]
        .iter()
        .chain(&HISTORY_TOOLS)
        .chain(&LOCAL_ACTION_TOOLS)
        .map(|t| format!("mcp__{AGENT_NAME}__{t}"))
        .collect();
    let mut cmds = vec![AGENT_NAME.to_string()];
    // Its shell is bash there, on Windows too, but the engine's full path is written for PowerShell.
    if cfg!(unix) {
        cmds.push(format!("~/.local/bin/{AGENT_NAME}"));
        cmds.push(home().join(".local/bin").join(AGENT_NAME).display().to_string());
        cmds.push(shell_cmd(exe, "").trim_end().to_string());
    }
    for cmd in cmds {
        let rule = format!("Bash({cmd} send:*)");
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
    rules
}

/// The project-history tools (`history`): read only, and only the project the session works in, so a session nobody
/// watches looks up what was done before it answers a teammate. Not the `history` command: a prefix rule would let
/// through its `--project` too, which reads any project (for a person at a terminal).
pub(crate) const HISTORY_TOOLS: [&str; 4] = ["history_overview", "history_sessions", "history_search", "history_read"];

/// Daemon-controlled local actions that follow this machine's execution_mode.
const LOCAL_ACTION_TOOLS: [&str; 1] = ["update_starling"];

/// Of `claude_allowed`, the rules machines set up before them didn't get: given to those once too, by
/// `claude_allow_upgrade`.
fn claude_allowed_later(exe: &Path) -> Vec<String> {
    // By what each rule is, not by what it contains: a command rule holds the binary's path, which can say anything.
    let later: Vec<String> = HISTORY_TOOLS
        .iter()
        .chain(&LOCAL_ACTION_TOOLS)
        .chain(&["find_recipient", "board"])
        .map(|t| format!("mcp__{AGENT_NAME}__{t}"))
        .collect();
    claude_allowed(exe).into_iter().filter(|r| later.contains(r)).collect()
}

/// Lets Claude Code do what `claude_allowed` says without asking, in the settings `v` read from `path`; or (`remove`)
/// takes out of them what Reason Network added there, and `ask_user`. Returns what Reason Network has added to them now
/// (`None`: nothing), to keep in `store`.
fn allow_claude(v: &mut Value, path: &Path, store: &Path, exe: &Path, remove: bool) -> Result<Option<Vec<String>>> {
    let perms = obj(obj(v)?.entry("permissions").or_insert_with(|| json!({})))?;
    let Some(allow) = perms.entry("allow").or_insert_with(|| json!([])).as_array_mut() else {
        return Err(anyhow!("{}: permissions.allow isn't a list", path.display()));
    };
    let before = allowed_in(store, path);
    let kept = if remove {
        disallow(allow, before.as_deref().unwrap_or_default());
        None
    } else {
        let mut ours = before.unwrap_or_default();
        for rule in allow_rules(allow, &claude_allowed(exe)) {
            if !ours.contains(&rule) {
                ours.push(rule);
            }
        }
        Some(ours)
    };
    // Nothing of the user's own left: no empty lists behind.
    if allow.is_empty() {
        perms.remove("allow");
    }
    if perms.is_empty() {
        obj(v)?.remove("permissions");
    }
    Ok(kept)
}

/// Where Reason Network keeps what it added to Claude Code settings' `permissions.allow`, for each settings file
/// (`CLAUDE_CONFIG_DIR` points Claude Code at another), so that removing it takes out of each only what it added there.
/// A file named there was let through once.
fn allowed_store() -> PathBuf {
    paths::home().join("claude-allowed.json")
}

/// A settings file as `allowed_store` names it, however it is reached (a link, `..`): its folder's real path.
fn settings_key(path: &Path) -> String {
    let real = path.parent().and_then(|d| std::fs::canonicalize(d).ok()).zip(path.file_name()).map(|(d, f)| d.join(f));
    real.unwrap_or_else(|| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())).display().to_string()
}

fn allowed_all(store: &Path) -> std::collections::BTreeMap<String, Vec<String>> {
    std::fs::read_to_string(store).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// What Reason Network added to the settings file `settings` (`None`: it never let Claude Code through there).
fn allowed_in(store: &Path, settings: &Path) -> Option<Vec<String>> {
    allowed_all(store).remove(&settings_key(settings))
}

/// Keeps what Reason Network added to `settings` now (`None`: nothing, any more).
fn mark_allowed(store: &Path, settings: &Path, rules: Option<&[String]>) -> Result<()> {
    let mut all = allowed_all(store);
    match rules {
        Some(rules) => all.insert(settings_key(settings), rules.to_vec()),
        None => all.remove(&settings_key(settings)),
    };
    if all.is_empty() {
        let _ = std::fs::remove_file(store);
        return Ok(());
    }
    if let Some(dir) = store.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(store, serde_json::to_string_pretty(&all)? + "\n")?;
    Ok(())
}

/// Adds those of `rules` that `allow` hasn't got. Returns them.
fn allow_rules(allow: &mut Vec<Value>, rules: &[String]) -> Vec<String> {
    let added: Vec<String> = rules.iter().filter(|r| !allow.iter().any(|x| x == *r)).cloned().collect();
    allow.extend(added.iter().map(|r| json!(r)));
    added
}

/// Takes out of `allow` the rules Reason Network added (`ours`), and `ask_user`, which setup added before it kept track.
/// Someone's own rules stay, ours among them if they were there first.
fn disallow(allow: &mut Vec<Value>, ours: &[String]) {
    let ask = format!("mcp__{AGENT_NAME}__ask_user");
    allow.retain(|x| *x != ask && !ours.iter().any(|r| x == r));
}

/// For a machine set up before setup did this: when the daemon starts with Claude Code on Reason Network, lets Claude
/// Code do what `claude_allowed` says without asking, once (not again after its user took a rule out). Returns what it
/// did, for the log.
pub fn claude_allow_upgrade() -> Option<String> {
    let (path, store) = (paths::claude_dir().join("settings.json"), allowed_store());
    if !crate::hosts::claude::wired() {
        return None;
    }
    if let Some(ours) = allowed_in(&store, &path) {
        return claude_allow_later(&path, &store, &ours, &exe().ok()?);
    }
    let mut v = read_json(&path).ok()?;
    let added = allow_claude(&mut v, &path, &store, &exe().ok()?, false).ok()?.unwrap_or_default();
    // Nothing to add: the file stays as it is, not rewritten.
    let done = if added.is_empty() { Ok(false) } else { write_json(&path, &v, false) };
    match done.and_then(|_| mark_allowed(&store, &path, Some(&added))) {
        Ok(()) if added.is_empty() => None,
        Ok(()) => Some(format!("let Claude Code {} without asking, in {}", shown_rules(&added), path.display())),
        Err(e) => Some(format!("couldn't let Claude Code {} without asking: {e:#}", shown_rules(&added))),
    }
}

/// For a machine whose Claude Code settings `path` setup let through before newer tools were added (`ours`: what it
/// added there): lets Claude Code use those without asking too, once. A rule its user took out since, it doesn't add
/// again: it is among `ours`.
fn claude_allow_later(path: &Path, store: &Path, ours: &[String], exe: &Path) -> Option<String> {
    let later: Vec<String> = claude_allowed_later(exe).into_iter().filter(|r| !ours.contains(r)).collect();
    if later.is_empty() {
        return None;
    }
    let mut v = read_json(path).ok()?;
    let allow = obj(&mut v).ok()?.entry("permissions").or_insert_with(|| json!({}));
    let allow = allow.as_object_mut()?.entry("allow").or_insert_with(|| json!([])).as_array_mut()?;
    let added = allow_rules(allow, &later);
    if added.is_empty() {
        return None;
    }
    let kept: Vec<String> = ours.iter().cloned().chain(added.iter().cloned()).collect();
    match write_json(path, &v, false).and_then(|_| mark_allowed(store, path, Some(&kept))) {
        Ok(()) => Some(format!("let Claude Code {} without asking, in {}", shown_rules(&added), path.display())),
        Err(e) => Some(format!("couldn't let Claude Code {} without asking: {e:#}", shown_rules(&added))),
    }
}

/// What Claude Code gives our prompt hook, in seconds: well over what a send from it takes (`at::BUDGET`), so a slow
/// machine's late start doesn't run it out. A hook run out is passed over: a prompt being sent would go to the model
/// as well, and both would go out.
const CLAUDE_PROMPT_HOOK_SECS: u64 = 30;

/// For a machine set up before setup gave Claude Code's prompt hook `CLAUDE_PROMPT_HOOK_SECS`: when the daemon starts,
/// gives ours that, and leaves the rest of the file as it is. Sessions started from then on take it. Returns what it
/// did, for the log.
pub fn claude_hook_time_upgrade() -> Option<String> {
    let path = paths::claude_dir().join("settings.json");
    if !crate::hosts::claude::wired() {
        return None;
    }
    let mut v = read_json(&path).ok()?;
    if !longer_prompt_hook(&mut v) {
        return None;
    }
    let secs = CLAUDE_PROMPT_HOOK_SECS;
    Some(match write_json(&path, &v, false) {
        Ok(_) => format!("gave Claude Code's prompt hook {secs} s, in {}", path.display()),
        Err(e) => format!("couldn't give Claude Code's prompt hook {secs} s: {e:#}"),
    })
}

/// What Claude Code gives our prompt hook in a session whose engine started at `started`, where that can be told: the
/// time its settings give ours, if they haven't changed since (a session keeps the hooks it started with). None: not
/// known, such as for a session started before setup gave it more.
pub fn claude_prompt_hook_time(started: std::time::SystemTime) -> Option<std::time::Duration> {
    let path = paths::claude_dir().join("settings.json");
    let changed = std::fs::metadata(&path).ok()?.modified().ok()?;
    if changed > started {
        return None;
    }
    prompt_hook_secs(&read_json(&path).ok()?).map(std::time::Duration::from_secs)
}

/// The time Claude Code's settings `v` give our prompt hook, if they say.
fn prompt_hook_secs(v: &Value) -> Option<u64> {
    let groups = v.get("hooks")?.get("UserPromptSubmit")?.as_array()?;
    let hooks = groups.iter().filter_map(|g| g.get("hooks")?.as_array()).flatten();
    hooks.filter(|h| ours_for(h, agent::CLAUDE_CODE)).find_map(|h| h.get("timeout")?.as_u64())
}

/// Gives our prompt hooks in Claude Code's settings `v` `CLAUDE_PROMPT_HOOK_SECS` where they have less (one with no
/// time of its own has Claude Code's, which is more). Whether it changed anything.
fn longer_prompt_hook(v: &mut Value) -> bool {
    let groups = v.get_mut("hooks").and_then(|h| h.get_mut("UserPromptSubmit")).and_then(Value::as_array_mut);
    let mut changed = false;
    for group in groups.into_iter().flatten() {
        let hooks = group.get_mut("hooks").and_then(Value::as_array_mut);
        for h in hooks.into_iter().flatten().filter(|h| ours_for(h, agent::CLAUDE_CODE)) {
            if let Some(h) = h.as_object_mut()
                && h.get("timeout").and_then(Value::as_u64).is_some_and(|t| t < CLAUDE_PROMPT_HOOK_SECS)
            {
                h.insert("timeout".into(), json!(CLAUDE_PROMPT_HOOK_SECS));
                changed = true;
            }
        }
    }
    changed
}

/// When the daemon starts: keeps Claude Code's plugin (the `@` list) this binary's, and its record of it at this
/// version; adds it once to a machine set up before setup added it (`claude_plugin::upgrade`).
pub fn claude_plugin_upgrade() -> Option<String> {
    claude_plugin::upgrade()
}

/// Rules as people read them: `use send_message`, `run reason-network send`.
fn shown_rules(rules: &[String]) -> String {
    let tool = |r: &str| r.strip_prefix(&format!("mcp__{AGENT_NAME}__")).map(str::to_string);
    let cmd = |r: &str| r.strip_prefix("Bash(").and_then(|r| r.strip_suffix(":*)")).map(|c| format!("`{c}`"));
    let tools: Vec<String> = rules.iter().filter_map(|r| tool(r)).collect();
    let cmds: Vec<String> = rules.iter().filter_map(|r| cmd(r)).collect();
    let mut said = Vec::new();
    if !tools.is_empty() {
        said.push(format!("use {}", tools.join(", ")));
    }
    if !cmds.is_empty() {
        said.push(format!("run {}", cmds.join(", ")));
    }
    said.join(" and ")
}

/// What doctor says of what Claude Code lets Reason Network do without asking (`missing`: the rules it hasn't got).
fn allow_status(missing: &[String]) -> String {
    if missing.is_empty() {
        return "✓ Claude Code lets sessions take teammates' messages and answer them without asking (permissions.allow)"
            .into();
    }
    format!(
        "! Claude Code asks before it may {}: a session nobody is watching can't answer a teammate (`{CLI} setup` allows \
         them)",
        shown_rules(missing)
    )
}

/// The rules of `claude_allowed` Claude Code's settings haven't got.
fn allow_missing(exe: &Path) -> Vec<String> {
    let v = read_json(&paths::claude_dir().join("settings.json")).unwrap_or_default();
    let allow = v["permissions"]["allow"].as_array().cloned().unwrap_or_default();
    claude_allowed(exe).into_iter().filter(|r| !allow.iter().any(|x| x == r)).collect()
}

/// Our groups in Claude Code's `hooks`, by event (as Codex's). Each prints what Claude Code puts in front of the model
/// as `additionalContext`, Stop's too: Claude Code then carries on with it, and shows it as hook feedback.
fn claude_hooks(exe: &Path) -> Vec<(&'static str, Value)> {
    let group = |event: &str, matcher: bool, timeout: u64| {
        let mut g = json!({ "hooks": [claude_hook(exe, event, timeout, cfg!(windows))] });
        if matcher {
            g["matcher"] = json!("*");
        }
        g
    };
    vec![
        ("SessionStart", group("session-start", false, 10)),
        ("UserPromptSubmit", group("user-prompt-submit", false, CLAUDE_PROMPT_HOOK_SECS)),
        ("PostToolUse", group("post-tool-use", true, 10)),
        ("Stop", group("stop", false, 10)),
        ("SessionEnd", group("session-end", false, 3)),
    ]
}

/// One of our Claude Code hooks. Claude Code runs a command line through Git Bash where it is installed on Windows, and
/// PowerShell where it isn't: no command line runs in both once the path has a space in it. There (`exec`) it runs ours
/// directly, with its arguments, through no shell at all.
fn claude_hook(exe: &Path, event: &str, timeout: u64, exec: bool) -> Value {
    let args = ["hook", agent::CLAUDE_CODE, event];
    if exec {
        json!({ "type": "command", "command": exe.display().to_string(), "args": args, "timeout": timeout })
    } else {
        json!({ "type": "command", "command": shell_cmd(exe, &args.join(" ")), "timeout": timeout })
    }
}

/// Whether Claude Code, by its settings (`settings.json`'s), sends a prompt led by an address file: our prompt hook is
/// there, in either form `claude_hook` writes (exec form on Windows), or our plugin is on.
pub(crate) fn claude_sends(settings: &Value) -> bool {
    let groups = settings["hooks"]["UserPromptSubmit"].as_array().into_iter().flatten();
    settings["enabledPlugins"][claude_plugin::PLUGIN] == true
        || groups.filter_map(|g| g["hooks"].as_array()).flatten().any(|h| ours_for(h, agent::CLAUDE_CODE))
}

/// Whether Claude Code's config has our MCP server (user scope, where setup adds it), read where Claude Code keeps it.
/// Not `claude mcp get`: that starts the server to say whether it connects, and with it the daemon, which `doctor`
/// doesn't start.
fn claude_mcp_set() -> bool {
    read_json(&paths::claude_json()).is_ok_and(|v| v["mcpServers"][AGENT_NAME].is_object())
}

/// Whether Claude Code's settings have our hooks.
fn claude_hooked() -> bool {
    let Ok(v) = read_json(&paths::claude_dir().join("settings.json")) else { return false };
    v["hooks"].as_object().is_some_and(|events| {
        events
            .values()
            .filter_map(Value::as_array)
            .flatten()
            .filter_map(|g| g["hooks"].as_array())
            .flatten()
            .any(|h| ours_for(h, agent::CLAUDE_CODE))
    })
}

// ---- Codex ----

fn codex_installed() -> bool {
    desktop::codex_cli().is_some() || crate::hosts::codex::home().exists()
}

fn codex(exe: &Path, remove: bool, dry: bool) -> Result<Option<Report>> {
    let dir = crate::hosts::codex::home();
    if !codex_installed() {
        return Ok(None);
    }
    let mut r = Report { agent: "Codex", lines: Vec::new(), notes: Vec::new() };

    let cfg_path = dir.join("config.toml");
    let text = std::fs::read_to_string(&cfg_path).unwrap_or_default();
    let mut doc: toml_edit::DocumentMut = text.parse().with_context(|| format!("parsing {}", cfg_path.display()))?;
    if let Some(servers) = doc.get_mut("mcp_servers").and_then(|t| t.as_table_like_mut()) {
        let ours = servers
            .get(LEGACY_NAME)
            .and_then(|t| t.as_table_like())
            .and_then(|t| t.get("command"))
            .and_then(|c| c.as_str())
            .is_some_and(|c| same_path(c, exe) || same_path(c, &legacy_exe(exe)));
        if ours {
            servers.remove(LEGACY_NAME);
        }
        if remove {
            servers.remove(AGENT_NAME);
        }
    }
    if !remove {
        let servers = doc.entry("mcp_servers").or_insert(toml_edit::table());
        if let Some(t) = servers.as_table_mut() {
            t.set_implicit(true);
        }
        let mut t = servers.get(AGENT_NAME).and_then(|t| t.as_table()).cloned().unwrap_or_default();
        // A hosted MCP entry cannot keep its HTTP transport/auth fields when setup replaces it with stdio.
        for field in [
            "url",
            "bearer_token",
            "bearer_token_env_var",
            "http_headers",
            "env_http_headers",
            "http_headers_helper",
            "auth",
            "oauth",
            "oauth_resource",
        ] {
            t.remove(field);
        }
        t["command"] = toml_edit::value(exe.display().to_string());
        t["args"] = toml_edit::value(toml_edit::Array::from_iter(["mcp"]));
        let mut env = toml_edit::InlineTable::new();
        env.insert("REASON_NETWORK_AGENT", "codex".into());
        if let Ok(h) = crate::paths::env_var("HOME") {
            env.insert("REASON_NETWORK_HOME", h.into());
        }
        t["env"] = toml_edit::value(env);
        // Room for check_inbox(wait_secs) long-polls.
        t["tool_timeout_sec"] = toml_edit::value(660);
        codex_allow::mcp(&mut t)?;
        servers[AGENT_NAME] = toml_edit::Item::Table(t);
    }
    codex_allow::rules(&dir, exe, remove, true)?;
    let text = doc.to_string();
    // A config.toml setup made, with nothing left in it, goes with it (as `write_removed` takes out a JSON one).
    let did = if remove && !cfg_path.exists() {
        // None there: removal makes none.
        false
    } else if remove && made::of(&cfg_path).file && text.trim().is_empty() {
        if !dry {
            std::fs::remove_file(&cfg_path)?;
        }
        true
    } else {
        write_file(&cfg_path, &text, dry)?
    };
    if remove && !dry {
        made::forget(&cfg_path);
    }
    r.lines.push(changed(&cfg_path, did));

    let rules = dir.join("rules/reason-network.rules");
    r.lines.push(changed(&rules, codex_allow::rules(&dir, exe, remove, dry)?));
    if !remove {
        r.notes.push("New Codex threads can send without approval; an already-open thread may ask once: allow only this binary's send command prefix.".into());
    }

    let hooks_path = dir.join("hooks.json");
    let mut v = read_json(&hooks_path)?;
    let group = |event: &str, matcher: bool, timeout: u64| {
        let mut g = json!({ "hooks": [{ "type": "command", "command": shell_cmd(exe, &format!("hook codex {event}")), "timeout": timeout }] });
        if matcher {
            g["matcher"] = json!("*");
        }
        g
    };
    let groups = vec![
        ("SessionStart", group("session-start", true, 10)),
        ("UserPromptSubmit", group("user-prompt-submit", false, 10)),
        ("PostToolUse", group("post-tool-use", true, 10)),
        ("Stop", group("stop", false, 10)),
        ("SessionEnd", group("session-end", false, 3)),
    ];
    merge_hook_groups(obj(obj(&mut v)?.entry("hooks").or_insert_with(|| json!({})))?, "codex", groups, remove);
    let did = if remove { write_removed(&hooks_path, v, dry)? } else { write_json(&hooks_path, &v, dry)? };
    r.lines.push(changed(&hooks_path, did));
    if did && !remove {
        r.notes.push(format!("Codex asks once to trust {}'s hooks: choose \"Trust all and continue\".", crate::BRAND));
    }
    Ok(Some(r))
}

// ---- Grok CLI ----

fn grok_home() -> PathBuf {
    std::env::var_os("GROK_HOME").filter(|h| !h.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".grok"))
}

/// grok reads the MCP server from `config.toml` and Claude-Code-style hook groups from `hooks/*.json` (global hook
/// files are always trusted, so no prompt).
fn grok(exe: &Path, remove: bool, dry: bool) -> Result<Option<Report>> {
    let dir = grok_home();
    if agent::find_bin("grok").is_none() && !dir.exists() {
        return Ok(None);
    }
    let mut r = Report { agent: "Grok CLI", lines: Vec::new(), notes: Vec::new() };

    let cfg_path = dir.join("config.toml");
    let text = std::fs::read_to_string(&cfg_path).unwrap_or_default();
    let mut doc: toml_edit::DocumentMut = text.parse().with_context(|| format!("parsing {}", cfg_path.display()))?;
    if remove {
        if let Some(servers) = doc.get_mut("mcp_servers").and_then(|t| t.as_table_like_mut()) {
            servers.remove(AGENT_NAME);
        }
    } else {
        let servers = doc.entry("mcp_servers").or_insert(toml_edit::table());
        if let Some(t) = servers.as_table_mut() {
            t.set_implicit(true);
        }
        let mut t = toml_edit::Table::new();
        t["command"] = toml_edit::value(exe.display().to_string());
        t["args"] = toml_edit::value(toml_edit::Array::from_iter(["mcp"]));
        let mut env = toml_edit::InlineTable::new();
        env.insert("REASON_NETWORK_AGENT", "grok".into());
        if let Ok(h) = crate::paths::env_var("HOME") {
            env.insert("REASON_NETWORK_HOME", h.into());
        }
        t["env"] = toml_edit::value(env);
        t["enabled"] = toml_edit::value(true);
        // Room for check_inbox(wait_secs) long-polls.
        t["tool_timeout_sec"] = toml_edit::value(660);
        servers[AGENT_NAME] = toml_edit::Item::Table(t);
    }
    grok_allow(&mut doc, remove);
    // None there: removal makes none.
    let did = if remove && !cfg_path.exists() { false } else { write_file(&cfg_path, &doc.to_string(), dry)? };
    r.lines.push(changed(&cfg_path, did));

    let hooks_path = dir.join(format!("hooks/{AGENT_NAME}.json"));
    let mut v = read_json(&hooks_path)?;
    // Stop and PostToolUse default to a 10 minute timeout in grok; the others to 5 seconds.
    let group = |event: &str, matcher: bool, timeout: u64| {
        let mut g = json!({ "hooks": [{ "type": "command", "command": shell_cmd(exe, &format!("hook grok {event}")), "timeout": timeout }] });
        if matcher {
            g["matcher"] = json!("*");
        }
        g
    };
    let groups = vec![
        ("SessionStart", group("session-start", false, 10)),
        ("UserPromptSubmit", group("user-prompt-submit", false, 10)),
        ("PostToolUse", group("post-tool-use", true, 10)),
        ("Stop", group("stop", false, 10)),
        ("SessionEnd", group("session-end", false, 3)),
    ];
    merge_hook_groups(obj(obj(&mut v)?.entry("hooks").or_insert_with(|| json!({})))?, "grok", groups, remove);
    if remove && hollow(&v) {
        if hooks_path.exists() {
            if !dry {
                std::fs::remove_file(&hooks_path)?;
            }
            r.lines.push(format!("removed {}", crate::util::tilde(&hooks_path.display().to_string())));
        }
    } else {
        let did = write_json(&hooks_path, &v, dry)?;
        r.lines.push(changed(&hooks_path, did));
    }
    Ok(Some(r))
}

/// grok asks before every MCP tool call unless a rule allows it.
fn grok_allow(doc: &mut toml_edit::DocumentMut, remove: bool) {
    let rule = format!("MCPTool({AGENT_NAME}__*)");
    if remove {
        if let Some(permission) = doc.get_mut("permission").and_then(|p| p.as_table_like_mut()) {
            if let Some(allow) = permission.get_mut("allow").and_then(|a| a.as_array_mut()) {
                allow.retain(|v| v.as_str() != Some(rule.as_str()));
                if allow.is_empty() {
                    permission.remove("allow");
                }
            }
            if permission.is_empty() {
                doc.remove("permission");
            }
        }
        return;
    }
    let allow = doc.entry("permission").or_insert(toml_edit::table())["allow"]
        .or_insert(toml_edit::value(toml_edit::Array::new()));
    if let Some(allow) = allow.as_array_mut()
        && !allow.iter().any(|v| v.as_str() == Some(rule.as_str()))
    {
        allow.push(rule);
    }
}

// ---- Cursor ----

fn cursor(exe: &Path, remove: bool, dry: bool) -> Result<Option<Report>> {
    let dir = home().join(".cursor");
    if !dir.exists() && crate::hosts::cursor::find_bin().is_none() {
        return Ok(None);
    }
    let mut r = Report { agent: "Cursor", lines: Vec::new(), notes: Vec::new() };
    let mcp_path = dir.join("mcp.json");
    let mut v = read_json(&mcp_path)?;
    let servers = obj(obj(&mut v)?.entry("mcpServers").or_insert_with(|| json!({})))?;
    drop_legacy(servers, exe);
    if remove {
        servers.remove(AGENT_NAME);
    } else {
        servers.insert(
            AGENT_NAME.into(),
            json!({ "type": "stdio", "command": exe.display().to_string(), "args": ["mcp"], "env": { "REASON_NETWORK_AGENT": "cursor" } }),
        );
    }
    let did = if remove { write_removed(&mcp_path, v, dry)? } else { write_json(&mcp_path, &v, dry)? };
    r.lines.push(changed(&mcp_path, did));

    let hooks_path = dir.join("hooks.json");
    let mut v = read_json(&hooks_path)?;
    obj(&mut v)?.entry("version").or_insert(json!(1));
    let hooks = obj(obj(&mut v)?.entry("hooks").or_insert_with(|| json!({})))?;
    merge_hook_groups(hooks, "cursor", cursor_hooks(exe), remove);
    let did = if remove { write_removed(&hooks_path, v, dry)? } else { write_json(&hooks_path, &v, dry)? };
    r.lines.push(changed(&hooks_path, did));
    Ok(Some(r))
}

/// Our entries in Cursor's `hooks.json`, by event.
fn cursor_hooks(exe: &Path) -> Vec<(&'static str, Value)> {
    let entry = |event: &str| json!({ "command": shell_cmd(exe, &format!("hook cursor {event}")), "timeout": 10 });
    let mut ours = vec![
        ("sessionStart", entry("session-start")),
        ("beforeSubmitPrompt", entry("user-prompt-submit")),
        ("postToolUse", entry("post-tool-use")),
        ("stop", entry("stop")),
        ("sessionEnd", entry("session-end")),
    ];
    ours[2].1["matcher"] = json!("*");
    // Cursor follows up on a stop hook's message at most 5 times a chat by default (`loop_limit`), after which mail
    // would wait for the chat's next tool call. The loop guard keeps agents that write back and forth in check.
    ours[3].1["loop_limit"] = Value::Null;
    ours
}

// ---- Gemini CLI ----

/// Whether Gemini CLI itself is installed. Antigravity (AGY) also keeps its folders under `~/.gemini`, so a `~/.gemini`
/// directory containing only AGY subdirectories (without the `gemini` binary or Gemini CLI files) does not indicate
/// Gemini CLI.
fn gemini_installed_in(dir: &Path, has_bin: bool) -> bool {
    if has_bin {
        return true;
    }
    if !dir.exists() {
        return false;
    }
    if dir.join("settings.json").is_file()
        || dir.join("oauth_creds.json").is_file()
        || dir.join("google_accounts.json").is_file()
    {
        return true;
    }
    !["antigravity", "antigravity-cli", "antigravity-ide", "config"].iter().any(|sub| dir.join(sub).exists())
}

fn gemini_installed() -> bool {
    gemini_installed_in(&gemini_home(), agent::find_bin("gemini").is_some())
}

fn gemini(exe: &Path, remove: bool, dry: bool) -> Result<Option<Report>> {
    let dir = gemini_home();
    if !gemini_installed() {
        return Ok(None);
    }
    let mut r = Report { agent: "Gemini CLI", lines: Vec::new(), notes: Vec::new() };
    let path = dir.join("settings.json");
    let mut v = read_json(&path)?;
    let servers = obj(obj(&mut v)?.entry("mcpServers").or_insert_with(|| json!({})))?;
    drop_legacy(servers, exe);
    if remove {
        servers.remove(AGENT_NAME);
    } else {
        servers.insert(
            AGENT_NAME.into(),
            json!({ "command": exe.display().to_string(), "args": ["mcp"], "env": { "REASON_NETWORK_AGENT": "gemini" }, "timeout": 660000, "trust": true }),
        );
    }
    let group = |event: &str, timeout: u64| json!({ "matcher": "*", "hooks": [{ "type": "command", "name": format!("{AGENT_NAME}-{event}"), "command": shell_cmd(exe, &format!("hook gemini {event}")), "timeout": timeout }] });
    let groups = vec![
        ("SessionStart", group("session-start", 10000)),
        ("BeforeAgent", group("user-prompt-submit", 10000)),
        ("AfterTool", group("post-tool-use", 10000)),
        ("AfterAgent", group("stop", 10000)),
        ("SessionEnd", group("session-end", 5000)),
    ];
    merge_hook_groups(obj(obj(&mut v)?.entry("hooks").or_insert_with(|| json!({})))?, "gemini", groups, remove);
    let did = if remove { write_removed(&path, v, dry)? } else { write_json(&path, &v, dry)? };
    r.lines.push(changed(&path, did));
    if did && !remove {
        r.notes.push(format!("Gemini CLI only runs {} in trusted folders (`/permissions trust`).", crate::BRAND));
    }
    Ok(Some(r))
}

// ---- Antigravity (AGY) ----

fn agy_installed() -> bool {
    paths::agy_data_dirs().iter().any(|d| d.exists())
        || paths::agy_config_dir().exists()
        || agent::find_bin("agy").is_some()
        || desktop::app(&["Antigravity.app"]).is_some()
}

pub(crate) fn agy_wired(exe: &Path) -> bool {
    let dir = paths::agy_config_dir();
    has(dir.join("mcp_config.json"), &me(exe))
        && has(dir.join("hooks.json"), &me(exe))
        && has(dir.join("sidecars").join(AGENT_NAME).join("sidecar.json"), &me(exe))
}

/// Whether Antigravity runs Reason Network's `PreInvocation` hook (`~/.gemini/config/hooks.json`).
pub(crate) fn agy_sends() -> bool {
    read_json(&paths::agy_config_dir().join("hooks.json")).is_ok_and(|v| agy_sends_in(&v))
}

pub(crate) fn agy_sends_in(hooks: &Value) -> bool {
    hooks.as_object().is_some_and(|groups| {
        groups
            .values()
            .filter_map(|g| g.get("PreInvocation").and_then(Value::as_array))
            .flatten()
            .any(|h| ours_for(h, agent::AGY))
    })
}

/// What Antigravity's `hooks.json` gives our `PreInvocation` hook, if configured.
pub fn agy_prompt_hook_time() -> Option<std::time::Duration> {
    let v = read_json(&paths::agy_config_dir().join("hooks.json")).ok()?;
    agy_prompt_hook_secs(&v).map(std::time::Duration::from_secs)
}

/// The time Antigravity's `hooks.json` `v` gives our `PreInvocation` hook, if configured.
fn agy_prompt_hook_secs(v: &Value) -> Option<u64> {
    let groups = v.as_object()?;
    for g in groups.values() {
        if g.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let Some(entries) = g.get("PreInvocation").and_then(Value::as_array) else {
            continue;
        };
        for item in entries {
            if let Some(nested) = item.get("hooks").and_then(Value::as_array) {
                if let Some(secs) =
                    nested.iter().filter(|h| ours_for(h, agent::AGY)).find_map(|h| h.get("timeout")?.as_u64())
                {
                    return Some(secs);
                }
            } else if ours_for(item, agent::AGY)
                && let Some(secs) = item.get("timeout").and_then(Value::as_u64)
            {
                return Some(secs);
            }
        }
    }
    None
}

fn agy_tool_matcher(event: &str) -> Option<&'static str> {
    match event {
        "PreToolUse" => Some("mcp_starling_.*|call_mcp_tool"),
        "PostToolUse" => Some("*"),
        _ => None,
    }
}

fn merge_agy_hooks(groups: &mut Map<String, Value>, exe: &Path, remove: bool) {
    // Strip our AGY handlers (both flat handlers and matcher-wrapped groups) first so moved binaries or legacy names
    // leave no duplicates.
    for group in groups.values_mut() {
        if let Some(events) = group.as_object_mut() {
            for list in events.values_mut() {
                if let Some(arr) = list.as_array_mut() {
                    for item in arr.iter_mut() {
                        if let Some(inner) = item.get_mut("hooks").and_then(Value::as_array_mut) {
                            inner.retain(|h| !ours_for(h, agent::AGY));
                        }
                    }
                    arr.retain(|item| {
                        !ours_for(item, agent::AGY)
                            && item.get("hooks").and_then(Value::as_array).is_none_or(|inner| !inner.is_empty())
                    });
                }
            }
            events.retain(|_, list| list.as_array().is_none_or(|a| !a.is_empty()));
        }
    }
    groups.retain(|name, group| {
        if let Some(events) = group.as_object() {
            !events.is_empty() && name != LEGACY_NAME
        } else {
            name != AGENT_NAME && name != LEGACY_NAME
        }
    });
    if remove {
        return;
    }
    let mut ours = Map::new();
    for (event, subcmd, _, timeout) in wiring::AGY_EVENTS {
        let command = shell_cmd(exe, &format!("hook {} {subcmd}", agent::AGY));
        let handler = json!({ "type": "command", "command": command, "timeout": timeout });
        let entry = match agy_tool_matcher(event) {
            Some(matcher) => json!([{ "matcher": matcher, "hooks": [handler] }]),
            None => json!([handler]),
        };
        ours.insert(event.to_string(), entry);
    }
    groups.insert(AGENT_NAME.to_string(), Value::Object(ours));
}

fn agy_skill(config_dir: &Path, exe: &Path, remove: bool, dry: bool) -> Result<String> {
    let path = config_dir.join("skills").join(AGENT_NAME).join("SKILL.md");
    if !remove {
        let did = write_file(&path, &crate::skill(), dry)?;
        return Ok(changed(&path, did));
    }
    let _ = exe;
    let is_ours = made::of(&path).file || std::fs::read_to_string(&path).is_ok_and(|s| crate::brand::is_our_skill(&s));
    if !path.exists() || !is_ours {
        if !dry {
            made::forget(&path);
        }
        return Ok(changed(&path, false));
    }
    if !dry {
        std::fs::remove_file(&path)?;
        if let Some(dir) = path.parent() {
            let _ = std::fs::remove_dir(dir);
        }
        made::forget(&path);
    }
    Ok(changed(&path, true))
}

fn agy_sidecar_file(config_dir: &Path, exe: &Path, remove: bool, dry: bool) -> Result<(String, bool)> {
    let path = config_dir.join("sidecars").join(AGENT_NAME).join("sidecar.json");
    if !remove {
        let mut spec = json!({
            "command": exe.display().to_string(),
            "args": ["agy-sidecar"],
            "restart_policy": "always",
            "display_name": crate::BRAND,
            "description": format!("Pushes incoming {} messages and replies into idle or active Antigravity Desktop conversations.", crate::BRAND),
        });
        if let Ok(h) = paths::env_var("HOME") {
            spec["env"] = json!({ "REASON_NETWORK_HOME": h });
        }
        let did = write_file(&path, &(serde_json::to_string_pretty(&spec)? + "\n"), dry)?;
        return Ok((changed(&path, did), did));
    }
    let is_ours = made::of(&path).file
        || read_json(&path).is_ok_and(|v| {
            v["args"].as_array().and_then(|a| a.first()).and_then(Value::as_str) == Some("agy-sidecar")
                || ours(&v.to_string(), exe)
        });
    if !path.exists() || !is_ours {
        if !dry {
            made::forget(&path);
        }
        return Ok((changed(&path, false), false));
    }
    if !dry {
        std::fs::remove_file(&path)?;
        if let Some(dir) = path.parent() {
            let _ = std::fs::remove_dir(dir);
            if let Some(root) = dir.parent() {
                let _ = std::fs::remove_dir(root);
            }
        }
        made::forget(&path);
    }
    Ok((changed(&path, true), true))
}

fn agy(exe: &Path, remove: bool, dry: bool) -> Result<Option<Report>> {
    if !agy_installed() {
        return Ok(None);
    }
    Ok(Some(agy_in(&paths::agy_config_dir(), exe, remove, dry)?))
}

fn agy_in(config_dir: &Path, exe: &Path, remove: bool, dry: bool) -> Result<Report> {
    let mut r = Report { agent: "Antigravity (AGY)", lines: Vec::new(), notes: Vec::new() };

    let mcp_path = config_dir.join("mcp_config.json");
    let mut mcp_v = read_json(&mcp_path)?;
    let servers = obj(obj(&mut mcp_v)?.entry("mcpServers").or_insert_with(|| json!({})))?;
    drop_legacy(servers, exe);
    if remove {
        servers.remove(AGENT_NAME);
    } else {
        let mut env = json!({ "REASON_NETWORK_AGENT": agent::AGY });
        if let Ok(h) = paths::env_var("HOME") {
            env["REASON_NETWORK_HOME"] = json!(h);
        }
        let tools: Map<String, Value> =
            codex_allow::TOOLS.iter().map(|t| (t.to_string(), json!({ "eager": true }))).collect();
        servers.insert(
            AGENT_NAME.into(),
            json!({
                "command": exe.display().to_string(),
                "args": ["mcp"],
                "env": env,
                "timeoutSeconds": 660,
                "tools": tools,
            }),
        );
    }
    let mcp_did = if remove { write_removed(&mcp_path, mcp_v, dry)? } else { write_json(&mcp_path, &mcp_v, dry)? };
    r.lines.push(changed(&mcp_path, mcp_did));

    let hooks_path = config_dir.join("hooks.json");
    let mut hooks_v = read_json(&hooks_path)?;
    merge_agy_hooks(obj(&mut hooks_v)?, exe, remove);
    let hooks_did =
        if remove { write_removed(&hooks_path, hooks_v, dry)? } else { write_json(&hooks_path, &hooks_v, dry)? };
    r.lines.push(changed(&hooks_path, hooks_did));

    let (sidecar_line, sidecar_did) = agy_sidecar_file(config_dir, exe, remove, dry)?;
    r.lines.push(sidecar_line);

    let cfg_path = config_dir.join("config.json");
    let cfg_did = if remove {
        if cfg_path.exists() {
            let mut cfg_v = read_json(&cfg_path)?;
            if let Some(sidecars) = obj(&mut cfg_v)?.get_mut("sidecars").and_then(Value::as_object_mut) {
                sidecars.remove(AGENT_NAME);
            }
            write_removed(&cfg_path, cfg_v, dry)?
        } else {
            if !dry {
                made::forget(&cfg_path);
            }
            false
        }
    } else {
        let mut cfg_v = read_json(&cfg_path)?;
        let sidecars = obj(obj(&mut cfg_v)?.entry("sidecars").or_insert_with(|| json!({})))?;
        let entry = obj(sidecars.entry(AGENT_NAME).or_insert_with(|| json!({})))?;
        entry.insert("enabled".into(), json!(true));
        write_json(&cfg_path, &cfg_v, dry)?
    };
    r.lines.push(changed(&cfg_path, cfg_did));

    r.lines.push(agy_skill(config_dir, exe, remove, dry)?);
    if !remove && (mcp_did || hooks_did || sidecar_did || cfg_did) {
        r.notes.push(format!(
            "Antigravity runs {} MCP tools, hooks, and the desktop push sidecar (restart the Antigravity desktop app once if already open so it starts the sidecar).",
            crate::BRAND
        ));
    }
    Ok(r)
}

// ---- GitHub Copilot CLI ----

fn copilot(exe: &Path, remove: bool, dry: bool) -> Result<Option<Report>> {
    let dir = home().join(".copilot");
    if !dir.exists() && agent::find_bin("copilot").is_none() {
        return Ok(None);
    }
    let mut r = Report { agent: "Copilot CLI", lines: Vec::new(), notes: Vec::new() };
    let mcp_path = dir.join("mcp-config.json");
    let mut v = read_json(&mcp_path)?;
    let servers = obj(obj(&mut v)?.entry("mcpServers").or_insert_with(|| json!({})))?;
    drop_legacy(servers, exe);
    if remove {
        servers.remove(AGENT_NAME);
    } else {
        servers.insert(
            AGENT_NAME.into(),
            json!({ "type": "local", "command": exe.display().to_string(), "args": ["mcp"], "env": { "REASON_NETWORK_AGENT": "copilot" }, "tools": ["*"], "timeout": 660000 }),
        );
    }
    let did = if remove { write_removed(&mcp_path, v, dry)? } else { write_json(&mcp_path, &v, dry)? };
    r.lines.push(changed(&mcp_path, did));

    drop_legacy_file(&dir.join("hooks").join(format!("{LEGACY_NAME}.json")), exe, dry, &mut r)?;
    let hooks_path = dir.join("hooks").join(format!("{AGENT_NAME}.json"));
    if remove {
        if hooks_path.exists() {
            if !dry {
                std::fs::remove_file(&hooks_path)?;
            }
            r.lines.push(format!("removed {}", crate::util::tilde(&hooks_path.display().to_string())));
        }
    } else {
        let shell = if cfg!(windows) { "powershell" } else { "bash" };
        let entry = |event: &str| json!([{ "type": "command", shell: shell_cmd(exe, &format!("hook copilot {event}")), "timeoutSec": 10 }]);
        let v = json!({ "version": 1, "hooks": {
            "sessionStart": entry("session-start"),
            "userPromptSubmitted": entry("user-prompt-submit"),
            "postToolUse": entry("post-tool-use"),
            "agentStop": entry("stop"),
            "sessionEnd": entry("session-end"),
        }});
        r.lines.push(changed(&hooks_path, write_json(&hooks_path, &v, dry)?));
    }
    Ok(Some(r))
}

// ---- opencode ----

fn opencode(exe: &Path, remove: bool, dry: bool) -> Result<Option<Report>> {
    let dir = opencode_home();
    if !dir.exists() && agent::find_bin("opencode").is_none() {
        return Ok(None);
    }
    let mut r = Report { agent: "opencode", lines: Vec::new(), notes: Vec::new() };
    let path = dir.join("opencode.json");
    if dir.join("opencode.jsonc").exists() && !path.exists() {
        r.notes.push(format!(
            "opencode: you use opencode.jsonc, which {} doesn't edit. Add under \"mcp\": \"{AGENT_NAME}\": {{\"type\": \"local\", \"command\": [\"{}\", \"mcp\"], \"environment\": {{\"REASON_NETWORK_AGENT\": \"opencode\"}}}}",
            crate::BRAND,
            exe.display()
        ));
    } else {
        let mut v = read_json(&path)?;
        let mcp = obj(obj(&mut v)?.entry("mcp").or_insert_with(|| json!({})))?;
        drop_legacy(mcp, exe);
        if remove {
            mcp.remove(AGENT_NAME);
        } else {
            mcp.insert(
                AGENT_NAME.into(),
                json!({ "type": "local", "command": [exe.display().to_string(), "mcp"], "environment": { "REASON_NETWORK_AGENT": "opencode" }, "enabled": true }),
            );
        }
        let did = if remove { write_removed(&path, v, dry)? } else { write_json(&path, &v, dry)? };
        r.lines.push(changed(&path, did));
    }
    drop_legacy_file(&dir.join("plugins").join(format!("{LEGACY_NAME}.ts")), exe, dry, &mut r)?;
    let plugin = dir.join("plugins").join(format!("{AGENT_NAME}.ts"));
    if remove {
        if plugin.exists() {
            if !dry {
                std::fs::remove_file(&plugin)?;
            }
            r.lines.push(format!("removed {}", crate::util::tilde(&plugin.display().to_string())));
        }
    } else {
        let code = include_str!("hosts/opencode-plugin.ts")
            .replace("__ENGINE_EXE__", &exe.display().to_string().replace('\\', "\\\\").replace('"', "\\\""));
        r.lines.push(changed(&plugin, write_file(&plugin, &code, dry)?));
    }
    Ok(Some(r))
}

// ---- pi ----

/// One extension does it all: it adds Reason Network's MCP server to each session (deferred, so the tools stay out of
/// the model's context until it looks for them) and delivers messages.
fn pi(exe: &Path, remove: bool, dry: bool) -> Result<Option<Report>> {
    if !pi_home().exists() && agent::find_bin("pi").is_none() {
        return Ok(None);
    }
    let mut r = Report { agent: "pi", lines: Vec::new(), notes: Vec::new() };
    drop_legacy_file(&pi_home().join("extensions").join(format!("{LEGACY_NAME}.ts")), exe, dry, &mut r)?;
    let ext = pi_home().join("extensions").join(format!("{AGENT_NAME}.ts"));
    if remove {
        if ext.exists() {
            if !dry {
                std::fs::remove_file(&ext)?;
            }
            r.lines.push(format!("removed {}", crate::util::tilde(&ext.display().to_string())));
        }
    } else {
        let code = include_str!("hosts/pi-extension.ts")
            .replace("__ENGINE_EXE__", &exe.display().to_string().replace('\\', "\\\\").replace('"', "\\\""));
        r.lines.push(changed(&ext, write_file(&ext, &code, dry)?));
    }
    Ok(Some(r))
}

// ---- DeepSeek Harness (dsh) ----

const DSH_BEGIN: &str = "# === reason-network MCP BEGIN ===";
const DSH_END: &str = "# === reason-network MCP END ===";

fn dsh_home() -> PathBuf {
    // dsh takes a blank `DSH_HOME` for unset, spaces included.
    std::env::var_os("DSH_HOME")
        .filter(|h| !h.to_string_lossy().trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".dsh"))
}

/// dsh applies this file on top of every profile, those made later too.
fn dsh_patch() -> PathBuf {
    dsh_home().join("cordis.patch.yml")
}

/// The binary's path as the block writes it: a YAML single-quoted string doubles its quotes.
fn dsh_command(exe: &Path) -> String {
    exe.display().to_string().replace('\'', "''")
}

/// Our MCP server as an entry of dsh's MCP client plugin. Tool calls get as long as `check_inbox(wait_secs)` may wait
/// (dsh gives them one minute otherwise).
fn dsh_block(exe: &Path) -> String {
    let command = dsh_command(exe);
    format!(
        "{DSH_BEGIN}\n- insert:\n    - id: mcp-{AGENT_NAME}\n      name: '@deepseek-ai/dsh-mcp-client'\n      config:\n        \
         serverName: {AGENT_NAME}\n        transport: stdio\n        command: '{command}'\n        args:\n          - mcp\n        \
         env:\n          REASON_NETWORK_AGENT: dsh\n        toolCallTimeoutMs: 660000\n{DSH_END}\n"
    )
}

fn dsh_wired(text: &str, exe: &Path) -> bool {
    dsh_has_server(text) && contains(&dsh_entries(text).join("\n"), &dsh_command(exe))
}

/// The lines of a patch file that are neither blank nor comments.
fn dsh_entries(text: &str) -> Vec<&str> {
    text.lines().filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#')).collect()
}

/// Whether an entry of the file (not a comment) names an MCP server `reason-network`, quoted or not.
fn dsh_has_server(text: &str) -> bool {
    dsh_entries(text).iter().any(|l| {
        let line = l.trim_start().trim_start_matches("- ").trim_start();
        line.strip_prefix("serverName:").is_some_and(|name| {
            name.split(" #").next().unwrap_or_default().trim().trim_matches(['\'', '"']) == AGENT_NAME
        })
    })
}

/// A patch file's text with `block` in it (in place of the one it has), or without ours when `remove`. `None`: nothing
/// to change. dsh wants a top-level list (`- …` from the first column), so a file that is anything else is left
/// alone, as is one with a server of that name the user wrote; both come back as an error saying so.
fn dsh_patch_text(text: &str, block: &str, remove: bool) -> Result<Option<String>> {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let block = block.replace('\n', eol);
    let marked = text.find(DSH_BEGIN).and_then(|b| {
        let e = b + text[b..].find(DSH_END)? + DSH_END.len();
        let e = e + text[e..].chars().take_while(|c| matches!(c, '\r' | '\n')).take(eol.len()).count();
        Some((b, e))
    });
    let new = match marked {
        Some((b, e)) if remove => {
            let before =
                text[..b].strip_suffix(&format!("{eol}{eol}")).map_or(&text[..b], |s| &text[..s.len() + eol.len()]);
            let rest = format!("{before}{}", &text[e..]);
            if dsh_entries(&rest).is_empty() {
                // Nothing but comments is not a list: dsh refuses to start on it.
                let gap = if rest.is_empty() || rest.ends_with('\n') { "" } else { eol };
                format!("{rest}{gap}[]{eol}")
            } else {
                rest
            }
        }
        Some((b, e)) => format!("{}{block}{}", &text[..b], &text[e..]),
        None if remove => return Ok(None),
        None => {
            if dsh_has_server(text) {
                return Err(anyhow!("it already has a {AGENT_NAME} MCP server of your own; left as is"));
            }
            let entries = dsh_entries(text);
            match entries.first().copied() {
                None => format!("{text}{}{block}", if text.is_empty() || text.ends_with('\n') { "" } else { eol }),
                Some(first) if first.trim_end() == "[]" && entries.len() == 1 => {
                    let rest: Vec<&str> = text.lines().filter(|l| l.trim_end() != "[]").collect();
                    // A file that was only the list becomes our block, with no blank line above it.
                    if rest.is_empty() { block } else { format!("{}{eol}{block}", rest.join(eol)) }
                }
                Some(first) if first.starts_with("- ") => {
                    let gap = if text.ends_with('\n') { eol.to_string() } else { format!("{eol}{eol}") };
                    format!("{text}{gap}{block}")
                }
                Some(_) => {
                    return Err(anyhow!(
                        "it isn't a top-level list of patch entries (`- …` from the first column); add the {AGENT_NAME} MCP entry yourself"
                    ));
                }
            }
        }
    };
    Ok((new != text).then_some(new))
}

fn dsh(exe: &Path, remove: bool, dry: bool) -> Result<Option<Report>> {
    if !dsh_home().exists() && agent::find_bin("dsh").is_none() {
        return Ok(None);
    }
    let mut r = Report { agent: "DeepSeek Harness", lines: Vec::new(), notes: Vec::new() };
    let path = dsh_patch();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    match dsh_patch_text(&text, &dsh_block(exe), remove) {
        Ok(Some(new)) => {
            r.lines.push(changed(&path, write_file(&path, &new, dry)?));
            if !remove {
                r.notes.push(format!(
                    "DeepSeek Harness reads {} messages when it checks its inbox; start a new dsh session to load the MCP server.",
                    crate::BRAND
                ));
            }
        }
        Ok(None) => r.lines.push(changed(&path, false)),
        // Skipped, not set up: `apply` says so, and the wizard doesn't count it among the agents it set up.
        Err(e) => return Err(anyhow!("{}: {e:#}", crate::util::tilde(&path.display().to_string()))),
    }
    Ok(Some(r))
}

// ---- Reason ----

/// Reason's agent runs in its cloud: nothing to install there. The daemon lists your live Reason sessions and
/// delivers with `reason session send`; they reply with the reason CLI.
fn reason(_exe: &Path, remove: bool, dry: bool) -> Result<Option<Report>> {
    if agent::find_bin("reason").is_none() {
        return Ok(None);
    }
    let mut r = Report { agent: "Reason", lines: Vec::new(), notes: Vec::new() };
    let mut cfg = Config::load_strict()?;
    if cfg.reason != remove {
        r.lines.push("already set".into());
    } else {
        if !dry {
            cfg.reason = !remove;
            cfg.save()?;
        }
        r.lines.push(if remove { "stopped listing Reason sessions" } else { "lists your live Reason sessions" }.into());
    }
    Ok(Some(r))
}

// ---- background service ----

#[cfg(unix)]
pub fn service_installed() -> bool {
    service_path().exists()
}

/// Asks the service manager to start the daemon now (rather than a stray one of our own, which would hold the
/// lock and leave the service's daemon waiting, without its menu bar icon). True if it accepted.
#[cfg(unix)]
pub fn start_service() -> bool {
    let out = if cfg!(target_os = "macos") {
        let uid = unsafe { libc::getuid() };
        Command::new("launchctl")
            .args(["kickstart", &format!("gui/{uid}/{}", service_name())])
            .stdin(std::process::Stdio::null())
            .output()
    } else {
        Command::new("systemctl")
            .args(["--user", "start", &format!("{}.service", service_name())])
            .stdin(std::process::Stdio::null())
            .output()
    };
    out.is_ok_and(|o| o.status.success())
}

#[cfg(unix)]
fn service_path() -> PathBuf {
    paths::service_file(&service_name())
}

/// Stops and removes the login services this binary (or the tincan it replaced) ran under before. True if there was
/// one.
#[cfg(unix)]
fn remove_legacy_service(exe: &Path, dry: bool) -> bool {
    if dry {
        return legacy_service(exe);
    }
    let had = unregister_legacy_service(exe);
    stop_legacy_services(&had);
    !had.is_empty()
}

/// Whether one of them is registered here, for this binary or the tincan it replaced.
#[cfg(unix)]
pub fn legacy_service(exe: &Path) -> bool {
    !legacy_services(exe).is_empty()
}

/// Those registered here for this binary or the tincan it replaced: the upstream engine's own service has its name, and
/// stays. So does ours under it while the state is still in the previous home, whose owner it says (`paths`).
#[cfg(unix)]
fn legacy_services(exe: &Path) -> Vec<String> {
    let [previous, tincan] = legacy_service_names();
    let previous = (!paths::previous_pending()).then_some(previous);
    previous
        .into_iter()
        .chain([tincan])
        .filter(|name| std::fs::read_to_string(paths::service_file(name)).is_ok_and(|t| ours(&t, exe)))
        .collect()
}

/// Takes those services off the login items without stopping them: one may be what runs this very process. Returns
/// their names, for `stop_legacy_services`.
#[cfg(unix)]
pub fn unregister_legacy_service(exe: &Path) -> Vec<String> {
    let names = legacy_services(exe);
    let systemctl =
        |args: &[&str]| Command::new("systemctl").arg("--user").args(args).stdin(std::process::Stdio::null()).output();
    for name in &names {
        if !cfg!(target_os = "macos") {
            let _ = systemctl(&["disable", &format!("{name}.service")]);
        }
        let _ = std::fs::remove_file(paths::service_file(name));
    }
    if !names.is_empty() && !cfg!(target_os = "macos") {
        let _ = systemctl(&["daemon-reload"]);
    }
    names
}

/// Stops the services `unregister_legacy_service` took off, and no other: one of the same name may be the upstream
/// engine's.
#[cfg(unix)]
pub fn stop_legacy_services(names: &[String]) {
    for name in names {
        let _ = if cfg!(target_os = "macos") {
            let uid = unsafe { libc::getuid() };
            Command::new("launchctl")
                .args(["bootout", &format!("gui/{uid}/{name}")])
                .stdin(std::process::Stdio::null())
                .output()
        } else {
            Command::new("systemctl")
                .args(["--user", "stop", &format!("{name}.service")])
                .stdin(std::process::Stdio::null())
                .output()
        };
    }
}

/// A PATH for the daemon that includes where agents usually live (it runs `codex queue`).
#[cfg(unix)]
fn service_path_env() -> String {
    let h = home().display().to_string();
    format!(
        "{h}/.local/bin:{h}/.bun/bin:{h}/.npm-global/bin:{h}/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"
    )
}

#[cfg(unix)]
async fn service(exe: &Path, remove: bool, dry: bool) -> Result<String> {
    install_service(exe, remove, dry, true).await
}

/// Installs the login service running `exe` (Peerly's: the command line's path, a link to its engine), restarting it if
/// it ran something else or wasn't running. Nothing else of setup.
#[cfg(target_os = "macos")]
pub async fn install_login_service(exe: &Path) -> Result<String> {
    install_service(exe, false, false, true).await
}

/// Installs ours from the daemon the legacy service runs, leaving that service and daemon (itself) alone: it ends when
/// the legacy service is stopped, and ours takes over.
#[cfg(unix)]
pub async fn install_service_from_daemon(exe: &Path) -> Result<String> {
    install_service(exe, false, false, false).await
}

/// The login service, as launchd takes it: `env` is more of its environment, as `<key>`/`<string>` lines. `app` is the
/// app the service belongs to (Peerly's identifier when it runs Peerly's engine): Login Items and the "background item
/// added" notice then show that app's name and icon, not the bare `reason-network`.
#[cfg(unix)]
fn launchd_plist(exe: &Path, env: &str, app: Option<&str>) -> String {
    let app = app
        .map(|id| format!("\n  <key>AssociatedBundleIdentifiers</key><array><string>{}</string></array>", xml(id)))
        .unwrap_or_default();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{}</string>{app}
  <key>ProgramArguments</key>
  <array><string>{}</string><string>daemon</string><string>--service</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>SoftResourceLimits</key>
  <dict><key>NumberOfFiles</key><integer>{files}</integer></dict>
  <key>HardResourceLimits</key>
  <dict><key>NumberOfFiles</key><integer>{files}</integer></dict>
  <key>StandardErrorPath</key><string>{}</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key><string>{}</string>{env}
  </dict>
</dict>
</plist>
"#,
        xml(&service_name()),
        xml(&exe.display().to_string()),
        xml(&paths::log().display().to_string()),
        xml(&service_path_env()),
        // launchd's own is 256 open files; every client connection is one.
        files = crate::daemon::OPEN_FILES,
    )
}

#[cfg(unix)]
async fn install_service(exe: &Path, remove: bool, dry: bool, stop: bool) -> Result<String> {
    let path = service_path();
    let uid = unsafe { libc::getuid() };
    let engine_home = crate::paths::env_var("HOME").ok();
    // The Reason CLI that set this up, so the daemon runs that one's relay rather than whatever `reason` is on its PATH.
    let reason_bin = crate::paths::env_var("REASON_BIN").ok().filter(|b| !b.is_empty() && crate::managed());
    let legacy = stop && remove_legacy_service(exe, dry);
    if cfg!(target_os = "macos") {
        let target = format!("gui/{uid}/{}", service_name());
        if remove {
            if !dry {
                let _ =
                    Command::new("launchctl").args(["bootout", &target]).stdin(std::process::Stdio::null()).output();
                let _ = std::fs::remove_file(&path);
            }
            return Ok("removed the login service".into());
        }
        let home_env = engine_home
            .map(|h| format!("\n    <key>REASON_NETWORK_HOME</key><string>{}</string>", xml(&h)))
            .unwrap_or_default()
            + &reason_bin
                .map(|b| format!("\n    <key>REASON_NETWORK_REASON_BIN</key><string>{}</string>", xml(&b)))
                .unwrap_or_default();
        let peerly = crate::desktop::peerly::linked_cli().is_some_and(|cli| cli == exe);
        let plist = launchd_plist(exe, &home_env, peerly.then_some(crate::desktop::peerly::BUNDLE_ID));
        let did = write_file(&path, &plist, dry)? || legacy;
        let loaded = Command::new("launchctl")
            .args(["print", &target])
            .stdin(std::process::Stdio::null())
            .output()
            .is_ok_and(|o| o.status.success());
        if !dry && (did || !loaded) {
            let _ = Command::new("launchctl").args(["bootout", &target]).stdin(std::process::Stdio::null()).output();
            if stop {
                crate::stop_daemon().await;
            }
            let out = Command::new("launchctl")
                .args(["bootstrap", &format!("gui/{uid}")])
                .arg(&path)
                .stdin(std::process::Stdio::null())
                .output()?;
            if !out.status.success() {
                return Err(anyhow!("launchctl bootstrap: {}", String::from_utf8_lossy(&out.stderr).trim()));
            }
        }
        Ok(if did || !loaded {
            "installed the login service (launchd)".into()
        } else {
            "login service already running".into()
        })
    } else {
        if remove {
            if !dry {
                let _ = Command::new("systemctl")
                    .args(["--user", "disable", "--now", &format!("{}.service", service_name())])
                    .stdin(std::process::Stdio::null())
                    .output();
                let _ = std::fs::remove_file(&path);
            }
            return Ok("removed the login service".into());
        }
        // Containers and WSL often have no user systemd: say so plainly, and leave no unit behind.
        let user_systemd = Command::new("systemctl")
            .args(["--user", "show-environment"])
            .stdin(std::process::Stdio::null())
            .output()
            .is_ok_and(|o| o.status.success());
        if !user_systemd {
            return Err(anyhow!("systemctl --user isn't available here"));
        }
        // systemd expands `%` specifiers and reads `\` and `"` as escapes inside a quoted value.
        let value = |v: &str| v.replace('%', "%%").replace('\\', "\\\\").replace('"', "\\\"");
        let home_env =
            engine_home.map(|h| format!("Environment=\"REASON_NETWORK_HOME={}\"\n", value(&h))).unwrap_or_default()
                + &reason_bin
                    .map(|b| format!("Environment=\"REASON_NETWORK_REASON_BIN={}\"\n", value(&b)))
                    .unwrap_or_default();
        let unit = format!(
            "[Unit]\nDescription={} daemon\n\n[Service]\nExecStart={} daemon --service\nRestart=always\nRestartSec=3\nEnvironment=\"PATH={}\"\n{home_env}StandardError=append:{}\n\n[Install]\nWantedBy=default.target\n",
            crate::BRAND,
            shell_cmd(exe, "").trim_end().replace('%', "%%"),
            value(&service_path_env()),
            paths::log().display().to_string().replace('%', "%%")
        );
        let did = write_file(&path, &unit, dry)? || legacy;
        if !dry {
            paths::ensure_home()?;
            if stop {
                crate::stop_daemon().await;
            }
            Command::new("systemctl").args(["--user", "daemon-reload"]).stdin(std::process::Stdio::null()).output()?;
            let out = Command::new("systemctl")
                .args(["--user", "enable", "--now", &format!("{}.service", service_name())])
                .stdin(std::process::Stdio::null())
                .output()?;
            if !out.status.success() {
                let _ = std::fs::remove_file(&path);
                return Err(anyhow!("systemctl: {}", String::from_utf8_lossy(&out.stderr).trim()));
            }
            // Keep running after logout (servers, SSH boxes). Best effort: some systems want a password.
            if let Ok(user) = std::env::var("USER") {
                let _ =
                    Command::new("loginctl").args(["enable-linger", &user]).stdin(std::process::Stdio::null()).output();
            }
        }
        Ok(if did { "installed the login service (systemd --user)".into() } else { "login service already set".into() })
    }
}

#[cfg(unix)]
fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

// Without admin, Windows has no service for us: the daemon starts at logon from the user's Run key, and when it
// restarts it starts the next one itself (see `Daemon::restart_soon`).

#[cfg(windows)]
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

#[cfg(windows)]
pub fn service_installed() -> bool {
    run_entry().is_some()
}

/// There is no service manager to ask: the caller starts the daemon.
#[cfg(windows)]
pub fn start_service() -> bool {
    false
}

/// Our Run entry, as `reg query` shows it.
#[cfg(windows)]
fn run_entry() -> Option<String> {
    let out = Command::new("reg")
        .args(["query", RUN_KEY, "/v", &service_name()])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The Run entries this binary started under before (`legacy_service_names`: the previous one, or a standalone tincan
/// install's) that still start this binary or the tincan it replaced.
#[cfg(windows)]
fn legacy_run_entries(exe: &Path) -> Vec<String> {
    legacy_service_names()
        .into_iter()
        .filter(|name| {
            Command::new("reg")
                .args(["query", RUN_KEY, "/v", name])
                .stdin(std::process::Stdio::null())
                .output()
                .is_ok_and(|o| o.status.success() && ours(&String::from_utf8_lossy(&o.stdout), exe))
        })
        .collect()
}

#[cfg(windows)]
pub fn legacy_run_entry(exe: &Path) -> bool {
    !legacy_run_entries(exe).is_empty()
}

/// Moves those Run entries over to ours (ours first, then the old ones go).
#[cfg(windows)]
pub fn move_legacy_run_entry(exe: &Path) {
    let reg = |args: &[&str]| Command::new("reg").args(args).stdin(std::process::Stdio::null()).output();
    let old = legacy_run_entries(exe);
    if old.is_empty() {
        return;
    }
    let command = format!("\"{}\" daemon --service", exe.display());
    if reg(&["add", RUN_KEY, "/v", &service_name(), "/d", &command, "/f"]).is_ok_and(|o| o.status.success()) {
        for name in old {
            let _ = reg(&["delete", RUN_KEY, "/v", &name, "/f"]);
        }
    }
}

#[cfg(windows)]
async fn service(exe: &Path, remove: bool, dry: bool) -> Result<String> {
    let reg = |args: &[&str]| Command::new("reg").args(args).stdin(std::process::Stdio::null()).output();
    if remove {
        if !dry {
            for name in legacy_run_entries(exe).iter().chain([&service_name()]) {
                let _ = reg(&["delete", RUN_KEY, "/v", name, "/f"]);
            }
            crate::stop_daemon().await;
        }
        return Ok("removed the login service".into());
    }
    // Windows starts it with its command line and nothing else.
    if crate::paths::env_var_os("HOME").is_some() {
        return Err(anyhow!("a logon entry can't set REASON_NETWORK_HOME"));
    }
    let command = format!("\"{}\" daemon --service", exe.display());
    let did = !run_entry().is_some_and(|v| contains(&v, &command));
    if !dry {
        if did {
            let out = reg(&["add", RUN_KEY, "/v", &service_name(), "/d", &command, "/f"])?;
            if !out.status.success() {
                return Err(anyhow!("reg add: {}", String::from_utf8_lossy(&out.stderr).trim()));
            }
        }
        // Running now, as from logon: a daemon that is running starts it as it stops.
        if !crate::stop_daemon().await {
            crate::client::start_daemon(true)?;
        }
    }
    Ok(if did { "installed the login service (Run key)".into() } else { "login service already set".into() })
}

type AgentFn = fn(&Path, bool, bool) -> Result<Option<Report>>;

struct Agent {
    id: &'static str,
    name: &'static str,
    /// How quickly it sees messages, and anything to know.
    hint: &'static str,
    installed: fn() -> bool,
    wired: fn(&Path) -> bool,
    apply: AgentFn,
}

/// Whether `text` holds `needle`. Windows paths are the same whatever their case (`D:\Program Files` is
/// `D:\program files`), and the case a program is started with depends on how it was found.
fn contains(text: &str, needle: &str) -> bool {
    if cfg!(windows) { text.to_lowercase().contains(&needle.to_lowercase()) } else { text.contains(needle) }
}

fn same_path(text: &str, path: &Path) -> bool {
    let path = path.display().to_string();
    if cfg!(windows) { text.to_lowercase() == path.to_lowercase() } else { text == path }
}

fn has(path: PathBuf, needle: &str) -> bool {
    std::fs::read_to_string(path).is_ok_and(|s| contains(&s, needle))
}

/// Our path as a JSON config has it (with Windows' backslashes escaped).
fn me(exe: &Path) -> String {
    let s = json!(exe.display().to_string()).to_string();
    s[1..s.len() - 1].to_string()
}

const AGENTS: [Agent; 12] = [
    Agent {
        id: "claude",
        name: "Claude Code",
        hint: "messages arrive instantly",
        installed: || claude_plugin::cli().is_some(),
        wired: |_| claude_hooked() && claude_mcp_set(),
        apply: claude,
    },
    Agent {
        id: "codex",
        name: "Codex",
        hint: "instant; asks once to trust the hooks",
        installed: codex_installed,
        // TOML keeps a Windows path as it is ('C:\…').
        wired: |exe| {
            has(crate::hosts::codex::home().join("config.toml"), &exe.display().to_string())
                && has(crate::hosts::codex::home().join("hooks.json"), "hook codex")
        },
        apply: codex,
    },
    Agent {
        id: "grok",
        name: "Grok CLI",
        hint: "at its next step or end of turn",
        installed: || agent::find_bin("grok").is_some() || grok_home().exists(),
        wired: |exe| {
            has(grok_home().join("config.toml"), &exe.display().to_string())
                && has(grok_home().join(format!("hooks/{AGENT_NAME}.json")), "hook grok")
        },
        apply: grok,
    },
    Agent {
        id: "cursor",
        name: "Cursor",
        hint: "sees messages at its next step",
        installed: || home().join(".cursor").exists() || crate::hosts::cursor::find_bin().is_some(),
        wired: |exe| has(home().join(".cursor/mcp.json"), &me(exe)),
        apply: cursor,
    },
    Agent {
        id: "zcode",
        name: "ZCode Desktop",
        hint: "sees messages when it checks its inbox; reload MCP after setup",
        installed: zcode::installed,
        wired: zcode::wired,
        apply: zcode::apply,
    },
    Agent {
        id: "gemini",
        name: "Gemini CLI",
        hint: "at its next step; trusted folders only",
        installed: gemini_installed,
        wired: |exe| has(gemini_home().join("settings.json"), &me(exe)),
        apply: gemini,
    },
    Agent {
        id: "agy",
        name: "Antigravity (AGY)",
        hint: "desktop app or agy CLI; at each step or waiting",
        installed: agy_installed,
        wired: agy_wired,
        apply: agy,
    },
    Agent {
        id: "copilot",
        name: "Copilot CLI",
        hint: "sees messages at its next step",
        installed: || home().join(".copilot").exists() || agent::find_bin("copilot").is_some(),
        wired: |exe| has(home().join(".copilot/mcp-config.json"), &me(exe)),
        apply: copilot,
    },
    Agent {
        id: "opencode",
        name: "opencode",
        hint: "messages arrive within seconds",
        installed: || opencode_home().exists() || agent::find_bin("opencode").is_some(),
        wired: |_| opencode_home().join(format!("plugins/{AGENT_NAME}.ts")).exists(),
        apply: opencode,
    },
    Agent {
        id: "pi",
        name: "pi",
        hint: "messages arrive within seconds",
        installed: || pi_home().exists() || agent::find_bin("pi").is_some(),
        wired: |_| pi_home().join(format!("extensions/{AGENT_NAME}.ts")).exists(),
        apply: pi,
    },
    Agent {
        id: "dsh",
        name: "DeepSeek Harness",
        hint: "sees messages when it checks its inbox",
        installed: || dsh_home().exists() || agent::find_bin("dsh").is_some(),
        wired: |exe| std::fs::read_to_string(dsh_patch()).is_ok_and(|t| dsh_wired(&t, exe)),
        apply: dsh,
    },
    Agent {
        id: "reason",
        name: "Reason",
        hint: "messages arrive after its current turn",
        installed: || agent::find_bin("reason").is_some(),
        wired: |_| Config::load().reason,
        apply: reason,
    },
];

/// The agents wired to the tincan binary beside `exe`, which move over to it.
pub fn legacy_wiring(exe: &Path) -> Vec<&'static str> {
    let old = legacy_exe(exe);
    let wired = |a: &Agent| match a.id {
        "claude" => claude_plugin::cli().is_some_and(|b| {
            claude_plugin::run(&b, &["mcp", "get", LEGACY_NAME])
                .is_ok_and(|o| o.status.success() && ours(&String::from_utf8_lossy(&o.stdout), exe))
        }),
        "opencode" => std::fs::read_to_string(opencode_home().join(format!("plugins/{LEGACY_NAME}.ts")))
            .is_ok_and(|t| ours(&t, exe)),
        "pi" => {
            std::fs::read_to_string(pi_home().join(format!("extensions/{LEGACY_NAME}.ts"))).is_ok_and(|t| ours(&t, exe))
        }
        // Its setting moved over with the state; nothing of it names the tincan binary.
        "reason" => false,
        _ => (a.wired)(&old),
    };
    AGENTS.iter().filter(|a| (a.installed)() && wired(a)).map(|a| a.id).collect()
}

/// An agent found on this machine.
pub struct Found {
    pub id: &'static str,
    pub name: &'static str,
    pub hint: &'static str,
    pub wired: bool,
}

pub fn detect(exe: &Path) -> Vec<Found> {
    if Config::read().headless {
        return Vec::new();
    }
    AGENTS
        .iter()
        .filter(|a| (a.installed)())
        .map(|a| Found { id: a.id, name: a.name, hint: a.hint, wired: (a.wired)(exe) })
        .collect()
}

/// What `apply` did: a line per agent (and the service), and things the user should know.
#[derive(Default)]
pub struct Applied {
    pub lines: Vec<String>,
    pub notes: Vec<String>,
    /// The agents set up (or removed) without trouble, and whether the service is installed now.
    pub agents: Vec<&'static str>,
    pub service: Option<bool>,
}

/// Wires Reason Network into the `install` agents and out of the `remove` ones; installs (`Some(true)`) or removes
/// (`Some(false)`) the login service.
pub async fn apply(exe: &Path, install: &[&str], remove: &[&str], service: Option<bool>, dry: bool) -> Applied {
    if Config::read().headless {
        return Applied {
            notes: vec!["Headless mode skips agent setup and login services.".into()],
            ..Default::default()
        };
    }
    let mut out = Applied::default();
    for a in &AGENTS {
        let removing = remove.contains(&a.id);
        if !removing && !install.contains(&a.id) {
            continue;
        }
        match (a.apply)(exe, removing, dry) {
            Ok(Some(r)) => {
                out.lines.push(format!("{}: {}", r.agent, r.lines.join("; ")));
                out.notes.extend(r.notes);
                out.agents.push(a.name);
            }
            Ok(None) => {}
            Err(e) => {
                out.lines.push(format!("{}: skipped ({e:#})", a.name));
                out.notes.push(format!("{} not set up: {e:#}", a.name));
            }
        }
    }
    if !dry {
        made::tidy();
    }
    if let Some(on) = service {
        if crate::paths::env_var_os("NO_SERVICE").is_some() {
            out.lines.push("service: skipped (REASON_NETWORK_NO_SERVICE is set)".into());
            return out;
        }
        match self::service(exe, !on, dry).await {
            Ok(s) => {
                out.lines.push(format!("service: {s}"));
                out.service = Some(on);
            }
            Err(e) => {
                out.notes
                    .push(format!("Not running in the background: {e:#}; {} starts it when you use it.", crate::BRAND));
            }
        }
    }
    out
}

/// Non-interactive setup: every agent found (or, with `remove`, every agent wired).
pub async fn run(dry: bool, remove: bool, no_service: bool) -> Result<()> {
    if Config::read().headless {
        println!("Headless mode skips agent setup and login services.");
        return Ok(());
    }
    let exe = exe()?;
    let found = detect(&exe);
    let verb: String = if dry {
        "Would change".into()
    } else if remove {
        format!("Removing {}", crate::BRAND)
    } else {
        format!("Setting up {}", crate::BRAND)
    };
    println!("{verb} ({}):", crate::util::tilde(&exe.display().to_string()));
    if found.is_empty() && !remove {
        println!(
            "  no supported agents found (Claude Code, Codex, Grok CLI, Cursor, ZCode Desktop, Gemini CLI, Antigravity (AGY), Copilot CLI, opencode, pi, DeepSeek Harness, Reason)"
        );
    }
    let ids: Vec<&str> = found.iter().map(|f| f.id).collect();
    let (install, removing): (&[&str], &[&str]) = if remove { (&[], &ids) } else { (&ids, &[]) };
    let mut out = apply(&exe, install, removing, (!no_service).then_some(!remove), dry).await;
    // After Codex's hook and the service are gone, so the daemon doesn't put them back.
    if remove && !dry {
        let s = crate::address_files::clean(&crate::address_files::manifest_path());
        if s.changed {
            out.lines
                .push("address files: removed from your projects (Codex's) and Claude Code's skills folder".into());
        }
        out.notes.extend(s.problems);
    }
    for l in &out.lines {
        println!("  {l}");
    }
    if !out.notes.is_empty() {
        println!();
        for n in &out.notes {
            println!("- {n}");
        }
    }
    if !remove && !dry && Config::read().projects.is_empty() {
        println!(
            "\nNo project is registered, so none of your agent sessions is on {} yet: `{CLI} project add <folder>` registers one (`{CLI} project candidates` lists the folders your agents worked in).",
            crate::BRAND
        );
    }
    Ok(())
}

/// Setup without the report, for `--json`: the agents it set up.
pub async fn quietly() -> Result<Vec<&'static str>> {
    let exe = exe()?;
    let ids: Vec<&str> = detect(&exe).iter().map(|f| f.id).collect();
    Ok(apply(&exe, &ids, &[], Some(true), false).await.agents)
}

/// Primary spawn-capable hosts shown in Peerly's "本机 Agent" panel in display order.
const PRIMARY_HOST_IDS: [&str; 3] = ["codex", "claude", "agy"];

fn host_agent_status(a: &Agent, exe: &Path) -> crate::proto::HostAgentStatus {
    let primary = PRIMARY_HOST_IDS.contains(&a.id);
    let installed = (a.installed)();
    let wired = (a.wired)(exe);
    let cli_installed = match a.id {
        "codex" => desktop::codex_cli().is_some(),
        "claude" => claude_plugin::cli().is_some(),
        "agy" => agent::find_bin("agy").is_some(),
        _ => true,
    };
    let can_spawn = primary && wired && cli_installed;
    let can_install_cli = a.id == "agy" && !cli_installed;
    let mut issues = Vec::new();
    if wired {
        match a.id {
            "codex" => {
                issues.extend(wiring::codex_problems(&crate::hosts::codex::home()));
                if let Some(trust_issue) = desktop::codex_hook_trust_issue() {
                    issues.push(trust_issue);
                }
            }
            "agy" => issues.extend(wiring::agy_problems(&paths::agy_config_dir())),
            "claude" => issues.extend(wiring::claude_problems(&paths::claude_dir().join("settings.json"))),
            _ => {}
        }
    }
    let needs_attention = installed && (!wired || !issues.is_empty() || (primary && !cli_installed));
    crate::proto::HostAgentStatus {
        id: a.id.into(),
        name: a.name.into(),
        primary,
        installed,
        wired,
        cli_installed,
        can_spawn,
        can_install_cli,
        issues,
        needs_attention,
    }
}

/// Whether Codex's `[sandbox_workspace_write] network_access` is enabled in `<codex_home>/config.toml`.
pub fn codex_sandbox_network_access_in(codex_home: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(codex_home.join("config.toml")) else {
        return false;
    };
    let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
        return false;
    };
    doc.get("sandbox_workspace_write").and_then(|t| t.get("network_access")).and_then(|v| v.as_bool()).unwrap_or(false)
}

/// Updates `[sandbox_workspace_write] network_access` in `<codex_home>/config.toml`, preserving comments and formatting.
pub fn set_codex_sandbox_network_access_in(codex_home: &Path, enabled: bool) -> Result<bool> {
    std::fs::create_dir_all(codex_home)?;
    let path = codex_home.join("config.toml");
    let text = if path.is_file() { std::fs::read_to_string(&path)? } else { String::new() };
    let mut doc = text.parse::<toml_edit::DocumentMut>().context("parsing ~/.codex/config.toml")?;
    let entry = doc.entry("sandbox_workspace_write").or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
    let Some(table) = entry.as_table_like_mut() else {
        bail!("sandbox_workspace_write in {} is not a TOML table", path.display());
    };
    table.insert("network_access", toml_edit::value(enabled));
    let mut out = doc.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    write_file(&path, &out, false)?;
    Ok(enabled)
}

pub fn codex_sandbox_network_access() -> bool {
    codex_sandbox_network_access_in(&crate::hosts::codex::home())
}

pub fn set_codex_sandbox_network_access(enabled: bool) -> Result<bool> {
    set_codex_sandbox_network_access_in(&crate::hosts::codex::home(), enabled)
}

/// Ensures each project folder in `dirs` has `trust_level = "trusted"` under `[projects."<path>"]` in
/// `<codex_home>/config.toml`, preserving comments, formatting, and any explicit `untrusted` setting.
/// No-ops when `<codex_home>` does not exist (Codex not installed). Returns how many entries were added.
pub fn ensure_codex_trusted_dirs_in(codex_home: &Path, dirs: &[String]) -> Result<usize> {
    if dirs.is_empty() || !codex_home.is_dir() {
        return Ok(0);
    }
    let path = codex_home.join("config.toml");
    let text = if path.is_file() { std::fs::read_to_string(&path)? } else { String::new() };
    let mut doc = text.parse::<toml_edit::DocumentMut>().context("parsing ~/.codex/config.toml")?;
    let mut added = 0usize;
    let mut normalized = Vec::new();
    for raw in dirs {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == crate::config::NO_PROJECT_NAME {
            continue;
        }
        let expanded = crate::config::expand_home(trimmed);
        let p = Path::new(&expanded);
        let canonical = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        let mut s = canonical.to_string_lossy().into_owned();
        while s.len() > 1 && (s.ends_with('/') || s.ends_with('\\')) {
            s.pop();
        }
        if !s.is_empty() && !normalized.contains(&s) {
            normalized.push(s);
        }
    }
    if normalized.is_empty() {
        return Ok(0);
    }
    let projects_entry = doc.entry("projects").or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
    let Some(projects_table) = projects_entry.as_table_like_mut() else {
        bail!("projects in {} is not a TOML table", path.display());
    };
    for dir in normalized {
        let already_set = projects_table
            .get(&dir)
            .and_then(|item| item.get("trust_level"))
            .and_then(|v| v.as_str())
            .is_some_and(|v| !v.trim().is_empty());
        if already_set {
            continue;
        }
        let entry = projects_table.entry(&dir).or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
        let Some(table) = entry.as_table_like_mut() else { continue };
        table.insert("trust_level", toml_edit::value("trusted"));
        added += 1;
    }
    if added > 0 {
        let mut out = doc.to_string();
        if !out.ends_with('\n') {
            out.push('\n');
        }
        write_file(&path, &out, false)?;
    }
    Ok(added)
}

/// Ensures each project folder in `dirs` is trusted in the local `~/.codex/config.toml` when Codex is present.
pub fn ensure_codex_trusted_dirs(dirs: &[String]) -> Result<usize> {
    ensure_codex_trusted_dirs_in(&crate::hosts::codex::home(), dirs)
}

/// Snapshot of supported primary local coding agent host statuses for Peerly's "本机 Agent" panel.
pub fn host_agents_status(exe: &Path) -> crate::proto::HostAgentsReport {
    if Config::read().headless {
        return crate::proto::HostAgentsReport::default();
    }
    let mut agents = Vec::new();
    for id in PRIMARY_HOST_IDS {
        if let Some(a) = AGENTS.iter().find(|a| a.id == id) {
            agents.push(host_agent_status(a, exe));
        }
    }
    crate::proto::HostAgentsReport {
        agents,
        codex_sandbox_network: codex_sandbox_network_access(),
        ..Default::default()
    }
}

/// Silently wires installed-but-unwired hosts on startup or room join/create. Never downloads third-party CLIs.
pub async fn auto_wire_installed() -> Vec<&'static str> {
    if Config::read().headless {
        return Vec::new();
    }
    let Ok(exe) = exe() else { return Vec::new() };
    let unwired: Vec<&str> = detect(&exe).into_iter().filter(|f| !f.wired).map(|f| f.id).collect();
    if unwired.is_empty() {
        return Vec::new();
    }
    apply(&exe, &unwired, &[], None, false).await.agents
}

/// Ensures `~/.local/bin` is exported in the user's shell rc so newly installed `agy` CLI works in new terminals.
#[cfg(unix)]
fn ensure_local_bin_in_shell_rc(user_home: &Path, shell: Option<&str>) -> Result<bool> {
    let rc_name = match shell.and_then(|s| Path::new(s).file_name()).and_then(|n| n.to_str()) {
        Some("bash") => ".bashrc",
        Some("zsh") => ".zshrc",
        _ if cfg!(target_os = "macos") => ".zshrc",
        _ => ".profile",
    };
    let rc = user_home.join(rc_name);
    let existing = std::fs::read_to_string(&rc).unwrap_or_default();
    if existing.contains(".local/bin") {
        return Ok(false);
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(&format!("# Added by {} for agy CLI\nexport PATH=\"$HOME/.local/bin:$PATH\"\n", crate::BRAND));
    std::fs::write(&rc, updated)?;
    Ok(true)
}

#[cfg(not(unix))]
fn ensure_local_bin_in_shell_rc(_user_home: &Path, _shell: Option<&str>) -> Result<bool> {
    Ok(false)
}

/// Installs the official Antigravity CLI (`agy`), verifies it runs, and ensures its bin directory is on PATH.
pub async fn install_agy_cli() -> Result<bool> {
    let custom = paths::env_var("AGY_INSTALL_CMD").ok().filter(|s| !s.trim().is_empty());
    let mut cmd = {
        #[cfg(unix)]
        {
            let script = custom.unwrap_or_else(|| "curl -fsSL https://antigravity.google/cli/install.sh | bash".into());
            let mut c = tokio::process::Command::new("bash");
            c.args(["-lc", &script]);
            c
        }
        #[cfg(windows)]
        {
            let script = custom.unwrap_or_else(|| "irm https://antigravity.google/cli/install.ps1 | iex".into());
            let mut c = tokio::process::Command::new("powershell");
            c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script]);
            c
        }
    };
    let lang = crate::i18n::resolve(Config::read().language);
    cmd.stdin(std::process::Stdio::null()).kill_on_drop(true);
    let out = tokio::time::timeout(std::time::Duration::from_secs(180), cmd.output())
        .await
        .map_err(|_| {
            anyhow!(
                "{}",
                lang.pick(
                    "下载安装 agy CLI 超时，请检查网络连接后重试",
                    "Timed out downloading agy CLI; check your network and retry"
                )
            )
        })?
        .map_err(|e| {
            anyhow!("{}{e}", lang.pick("无法启动 agy CLI 安装程序：", "Could not launch agy CLI installer: "))
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let detail = stderr
            .lines()
            .rev()
            .chain(stdout.lines().rev())
            .find(|l| !l.trim().is_empty())
            .unwrap_or_else(|| lang.pick("安装脚本返回非零退出码", "installer exited with non-zero status"))
            .trim();
        bail!("{}{detail}", lang.pick("安装 agy CLI 失败：", "Failed to install agy CLI: "));
    }
    let bin = agent::find_bin("agy")
        .or_else(|| {
            let p = home().join(".local").join("bin").join(if cfg!(windows) { "agy.exe" } else { "agy" });
            agent::executable(&p).then_some(p)
        })
        .ok_or_else(|| {
            anyhow!(
                "{}",
                lang.pick(
                    "安装脚本已结束，但本机仍未找到 agy 命令，请检查网络或在终端手动安装",
                    "Installer finished, but the agy command was not found; check your network or install it in a terminal",
                )
            )
        })?;
    let mut check_cmd = tokio::process::Command::new(&bin);
    check_cmd.arg("--version").stdin(std::process::Stdio::null()).kill_on_drop(true);
    let check = tokio::time::timeout(std::time::Duration::from_secs(15), check_cmd.output())
        .await
        .map_err(|_| {
            anyhow!(
                "{}",
                lang.pick("agy CLI 已安装，但校验 --version 超时", "agy CLI installed, but --version check timed out")
            )
        })?
        .map_err(|e| {
            anyhow!(
                "{}",
                lang.pick(
                    format!("无法运行已安装的 agy CLI（{}）：{e}", bin.display()),
                    format!("Could not run installed agy CLI ({}): {e}", bin.display()),
                )
            )
        })?;
    if !check.status.success() {
        bail!(
            "{}",
            lang.pick(
                "agy CLI 已安装但运行校验失败，请在终端运行 agy --version 检查",
                "agy CLI installed, but verification failed; run `agy --version` in a terminal to check",
            )
        );
    }
    let in_local_bin = bin.parent().is_some_and(|p| p == home().join(".local").join("bin"));
    let path_updated = if in_local_bin {
        ensure_local_bin_in_shell_rc(&home(), std::env::var("SHELL").ok().as_deref()).unwrap_or(false)
    } else {
        false
    };
    Ok(path_updated)
}

/// Wires one host agent (or all installed hosts when `agent_id` is None), optionally installing `agy` CLI first.
pub async fn setup_host_agents(agent_id: Option<&str>, install_cli: bool) -> Result<crate::proto::HostAgentsReport> {
    let cfg = Config::read();
    let lang = crate::i18n::resolve(cfg.language);
    if cfg.headless {
        bail!(
            "{}",
            lang.pick("无界面节点不支持本机 Agent 接入", "Local agent integration is unavailable on a headless node")
        );
    }
    if let Some(id) = agent_id
        && !AGENTS.iter().any(|a| a.id == id)
    {
        bail!("{}{id}", lang.pick("未知的 Agent：", "Unknown agent: "));
    }
    let exe = exe()?;
    let mut cli_installed_now = false;
    let mut path_updated = false;
    let wants_agy_cli = install_cli
        && (agent_id == Some("agy") || (agent_id.is_none() && agy_installed()))
        && agent::find_bin("agy").is_none();
    if wants_agy_cli {
        path_updated = install_agy_cli().await?;
        cli_installed_now = true;
    }
    let ids: Vec<&str> = match agent_id {
        Some(id) => vec![id],
        None => detect(&exe).into_iter().filter(|f| PRIMARY_HOST_IDS.contains(&f.id)).map(|f| f.id).collect(),
    };
    let applied = apply(&exe, &ids, &[], None, false).await;
    let mut report = host_agents_status(&exe);
    report.wired_now = applied.agents.iter().map(|s| (*s).to_string()).collect();
    report.cli_installed_now = cli_installed_now;
    report.path_updated = path_updated;
    report.needs_restart = !applied.agents.is_empty() && ids.iter().any(|id| matches!(*id, "codex" | "claude" | "agy"));
    report.needs_login = cli_installed_now && !paths::gemini_dir().join("antigravity-cli").exists();
    report.notes = applied.notes;
    Ok(report)
}

/// Setup checks, including a database write probe that preserves its contents, one line each.
pub async fn doctor() -> Result<()> {
    let exe = exe()?;
    println!("{} {} at {}", AGENT_NAME, env!("CARGO_PKG_VERSION"), crate::util::tilde(&exe.display().to_string()));
    let db = paths::db();
    let storage_ok = match db.try_exists() {
        Ok(false) => true,
        _ => match crate::store::Store::check_writable(&db) {
            Ok(()) => {
                println!("✓ database writable: {}", db.display());
                true
            }
            Err(e) => {
                println!("✗ database: {}", crate::shown(&format!("{e:#}")));
                false
            }
        },
    };
    // Only asked, never started: a doctor that started one would say it runs, and leave one running (with no login
    // service to own it).
    let link = Link::existing();
    let held = crate::takeover::holder(std::time::Duration::from_secs(3)).await;
    let team = if storage_ok {
        link.call::<TeamInfo>(Request::Team).await
    } else {
        Err(anyhow!("not checked until the database is writable"))
    };
    let in_team = team.is_ok();
    match team {
        Ok(t) => {
            let online = t.machines.iter().filter(|m| !m.is_me && m.online).count();
            let others = t.machines.len().saturating_sub(1);
            let team = crate::shown(&t.name);
            println!("✓ daemon running; team {team} with {others} other machine(s), {online} connected");
            print!("{}", crate::shown(&render::team(&t)).lines().skip(1).map(|l| format!("{l}\n")).collect::<String>());
            if let Some(u) = &t.udp {
                println!("  {}", render::udp_port(u));
            }
            // There is no renaming in place (a machine can't sign its own return under another name): leaving and
            // joining again, with an invite made by a machine that stays. Not the team link as it is: one this machine
            // made (it started the team, or replaced the link last) is refused once it has left, and `link` elsewhere
            // gives that same link.
            println!(
                "  you are {} on {}: to go by another name, first get a fresh invite on a computer that stays in the \
                 team (`{CLI} invite --code` there), then here `{CLI} leave` and `{CLI} join <that code> --as <name>`",
                crate::shown(&t.person),
                crate::shown(&t.machine)
            );
            if t.relay_connected == Some(false) {
                let relay = crate::shown(&t.relay.clone().unwrap_or_else(render::default_relays));
                println!(
                    "  ! can't reach the team's relay {relay}: until it's up, teammates are only found on this network"
                );
            }
            if others > 0 && online == 0 {
                println!(
                    "  ! no teammate connected: check your internet, or that their machines are on (`{CLI} doctor` there)"
                );
                // Nothing tells a machine that was off when the team changed relays where the team went.
                println!(
                    "  ! if the team changed relays while this machine was off, set the same one here: `{CLI} relay <url>`"
                );
                println!(
                    "    (or `default` for {}); `{CLI} team` on a teammate's machine shows which",
                    crate::network::relay::DEFAULT
                );
            }
        }
        Err(e) if e.to_string().contains("not in a team") => {
            println!("✓ daemon running");
            println!("- not in a team yet: run `{CLI}`");
        }
        Err(e)
            if e.to_string().contains(crate::client::NOT_RUNNING) && matches!(held, crate::takeover::Holder::Free) =>
        {
            println!(
                "✗ daemon not running (doctor doesn't start one): any other `{CLI}` command, or an agent session, starts \
                 it; the login service (`{CLI} setup`) keeps it running"
            )
        }
        Err(e) if e.to_string().contains(crate::client::NOT_RUNNING) => {
            println!("! daemon not answering yet: it holds its lock but doesn't take connections (starting?)")
        }
        Err(e) => println!("✗ daemon: {}", crate::shown(&format!("{e:#}"))),
    }
    println!("{}", running_engine(held));
    let cfg = crate::config::Config::load_strict();
    match &cfg {
        Ok(cfg) if cfg.projects.is_empty() => println!(
            "- no project registered, so none of this machine's agent sessions is on the network (`{CLI} project add <folder>`)"
        ),
        Ok(cfg) => {
            let names: Vec<String> = cfg.projects.iter().map(|p| format!("{} ({})", p.name(), p.path)).collect();
            println!("✓ projects on the network: {}", names.join(", "));
            for p in cfg.odd_projects() {
                println!("  ! project {} is ignored: not a full path", p.path);
            }
        }
        Err(e) => println!("✗ {} doesn't parse, so no project is on the network: {e}", paths::config().display()),
    }
    if let Ok(cfg) = &cfg {
        println!("{}", lead_status(&cfg.lead));
        if in_team {
            println!("{SENDING}");
        }
    }
    let svc = service_installed();
    println!(
        "{} login service: {}",
        if svc { "✓" } else { "-" },
        if svc { "installed".into() } else { format!("not installed (`{CLI} setup`)") }
    );
    for line in crate::daemon::update::report(crate::config::Config::load().auto_update).await {
        println!("{line}");
    }
    for f in detect(&exe) {
        // What would keep its wiring from working, though its settings name us.
        let problems = match f.id {
            "codex" if f.wired => wiring::codex_problems(&crate::hosts::codex::home()),
            "claude" if f.wired => wiring::claude_problems(&paths::claude_dir().join("settings.json")),
            "agy" if f.wired => wiring::agy_problems(&paths::agy_config_dir()),
            _ => Vec::new(),
        };
        if f.wired && problems.is_empty() {
            println!("✓ {}: wired up", f.name);
        } else if f.wired {
            let mark = if problems.iter().any(|p| p.starts_with('✗')) { '✗' } else { '!' };
            println!("{mark} {}: set up, but:", f.name);
            for p in problems {
                println!("  {p}");
            }
        } else {
            println!("- {}: installed, not on {} (`{CLI} setup`)", f.name, crate::BRAND);
        }
    }
    // The terminal's Claude Code, else the desktop app's own: both read the same settings and plugins.
    if let Some(bin) = claude_plugin::cli() {
        println!("{}", inbound_status(crate::hosts::claude::inbound(None)));
        println!("{}", allow_status(&allow_missing(&exe)));
        match claude_plugin::listed(&bin) {
            Ok(Some(p)) if p.enabled => {
                let mut problems = wiring::plugin_problems(&claude_plugin::dir(), &claude_plugin::files(&exe));
                if let Some(at) = claude_plugin::marketplace_elsewhere() {
                    problems.push(format!(
                        "✗ Claude Code loads the {AGENT_NAME} plugin from {}, not from its folder {}: the daemon points \
                         it there when it starts, or `{CLI} setup` now",
                        crate::util::tilde(&at.display().to_string()),
                        crate::util::tilde(&claude_plugin::dir().display().to_string())
                    ));
                }
                if problems.is_empty() {
                    problems.extend(claude_plugin::folder_behind(&claude_plugin::dir(), &exe));
                }
                if problems.is_empty() {
                    println!(
                        "✓ Claude Code: @ at the start of a prompt picks a teammate's project or computer, and sends to \
                         it ({AGENT_NAME} plugin {})",
                        claude_plugin::VERSION
                    );
                    if let Some(behind) = claude_plugin::record_behind(&p.version) {
                        println!("{behind}");
                    }
                }
                for p in problems {
                    println!("{p}");
                }
            }
            Ok(_) => println!(
                "- Claude Code: the {AGENT_NAME} plugin isn't installed, so @ doesn't list teammates (`{CLI} setup` adds it)"
            ),
            Err(e) => println!(
                "! Claude Code: couldn't ask it about the {AGENT_NAME} plugin ({})",
                crate::shown(&format!("{e:#}"))
            ),
        }
        for line in claude_at::report(&bin) {
            println!("{line}");
        }
    }
    if crate::hosts::codex::home().exists() {
        println!("{}", codex_allow::status(&exe));
    }
    for line in desktop::report() {
        println!("{line}");
    }
    Ok(())
}

/// What doctor says of messaging a teammate (in a team): as a rule the person, one row each in every `@` list, whose
/// computer picks the project; what the session working on a project must act on, that project or session, typed out.
const SENDING: &str = "- sending: as a rule, @ the person (`@alice`, or their nickname; one row each in every @ list; \
                       agents: `to: alice`): their computer picks the project and a session of its own answers, which \
                       changes no code; to have the session working on one of their projects act, type `@alice/api` \
                       (or a session) out in full";

/// What doctor says of teammates messaging this computer as a whole (`[lead]`): whether they can, and what then becomes
/// of a question once its project is chosen. For a project whose sessions answer by themselves (`Lead::answers`), a
/// session of its own is started to answer it; for any other, the question waits in the person's inbox, and no session
/// is started (`reception_answer_off`).
fn lead_status(lead: &crate::config::Lead) -> String {
    // An emergency stop, not a setting: said only where it is set, so it isn't left on unseen.
    if !lead.enabled {
        return "! teammates can't @ this computer: its Lead is stopped (`[lead] enabled = false` in config.toml, an \
                emergency stop); take it out to be reachable again"
            .into();
    }
    const STARTED: &str = "a session of its own is started to answer";
    const INBOX: &str = "the question waits in your inbox";
    let then = match (lead.auto_answer, lead.answer_default) {
        (false, _) => format!("for every project, {INBOX} ([lead] auto_answer = false)"),
        (true, true) if lead.answer_off.is_empty() => format!("for every project, {STARTED}"),
        (true, true) => format!("for {}, {INBOX}; for any other, {STARTED}", lead.answer_off.join(", ")),
        (true, false) if lead.answer_on.is_empty() => {
            format!("for every project, {INBOX} (no project is turned on: [lead] answer_default = false)")
        }
        (true, false) => format!(
            "for {}, {STARTED}; for any other, {INBOX} ([lead] answer_default = false)",
            lead.answer_on.join(", ")
        ),
    };
    format!("✓ teammates can message this computer as a whole, and it picks the project; then {then}")
}

/// What doctor says of Claude Code's `crossSessionInbound` (its value and where it is set).
fn inbound_status(inbound: Option<(&str, &str)>) -> String {
    match inbound {
        Some(("accept", from)) => {
            format!(
                "✓ Claude Code takes teammates' messages in every session (crossSessionInbound is accept, in {from})"
            )
        }
        Some(("refuse", from)) => format!(
            "! Claude Code: crossSessionInbound is refuse, in {from}: sessions without their own {} tools \
             don't take teammates' messages at all",
            crate::BRAND
        ),
        Some((v, from)) => format!(
            "! Claude Code: crossSessionInbound is {v}, in {from}: sessions without their own {} tools hold \
             teammates' messages until you approve them",
            crate::BRAND
        ),
        None => format!(
            "- Claude Code: crossSessionInbound isn't set, so sessions that skip permission prompts hold teammates' \
             messages until you approve them (`{CLI} setup` sets it to accept)"
        ),
    }
}

/// `doctor`'s line on the daemon holding the lock: this engine, or one a session opened before the switch started
/// (`takeover`), with what to do about it.
fn running_engine(h: crate::takeover::Holder) -> String {
    use crate::takeover::Holder;
    let mine = &crate::daemon::update::version();
    match h {
        Holder::Free => "- no daemon running".into(),
        Holder::Ours { pid, ref version, .. } if version == mine => {
            format!("✓ the daemon running (pid {pid}) is this one")
        }
        Holder::Ours { pid, ref version, onto: Some(ref onto) } => format!(
            "✓ the daemon running (pid {pid}) is {version}: it installed {onto} and restarts on it once nothing is \
             under way there (10 minutes at most)"
        ),
        Holder::Ours { ref version, .. } if crate::daemon::update::newer(version, mine) => {
            format!("! {h}, newer than this one ({mine}): `{CLI}` here may be an old copy")
        }
        Holder::Silent { .. } => format!("! {h}: it may be starting; if it stays so, `{CLI} stop` restarts it"),
        _ => {
            let said = h.pid().and_then(crate::util::process_exe).and_then(|e| crate::takeover::version_of(&e));
            let said = said.map(|v| format!(" (it says it is {v})")).unwrap_or_default();
            format!(
                "✗ {h}{said}: this one ({mine}) takes its place when its service next looks (within seconds); if it \
                 doesn't, `{CLI} stop` stops it"
            )
        }
    }
}

pub fn repair_codex_permissions() -> Result<()> {
    codex_allow::repair(&exe()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What removal leaves of an agent's JSON config (`write_removed`): only what setup recorded adding (`Made`), and only
    /// while it holds nothing but what setup put there. A file setup made goes once nothing else is in it; in one that
    /// was there, the keys setup added go. Whatever the person had, or added since, stays, empty ones included; and
    /// with no record, nothing goes.
    #[test]
    fn removal_takes_out_only_what_setup_recorded_adding() {
        let dir = std::env::temp_dir().join(format!("rn-removed-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let read =
            |p: &Path| p.exists().then(|| serde_json::from_str::<Value>(&std::fs::read_to_string(p).unwrap()).unwrap());
        let theirs = |name: &str, v: Value| {
            let p = dir.join(name);
            std::fs::write(&p, v.to_string()).unwrap();
            p
        };
        let ours = json!({ "command": "/bin/reason-network hook" });
        // Made by setup: gone once nothing is left in it, Cursor's `version` setup set included.
        let p = dir.join("hooks.json");
        assert!(write_json(&p, &json!({ "hooks": { "Stop": [ours] } }), false).unwrap());
        assert!(made::of(&p).file);
        assert!(write_removed(&p, json!({ "hooks": {} }), false).unwrap() && !p.exists());
        assert_eq!(made::of(&p), Made::default(), "nothing of setup's left to know of");
        let p = dir.join("cursor.json");
        write_json(&p, &json!({ "version": 1, "hooks": { "stop": [ours] } }), false).unwrap();
        assert!(write_removed(&p, json!({ "version": 1, "hooks": { "stop": [] } }), false).unwrap() && !p.exists());
        // Dry: said, not done, and still recorded.
        let p = dir.join("dry.json");
        write_json(&p, &json!({ "hooks": { "Stop": [ours] } }), false).unwrap();
        assert!(write_removed(&p, json!({ "hooks": {} }), true).unwrap() && p.exists());
        assert!(made::of(&p).file);
        // Made by setup, but the person put their own in since, or changed what setup set: kept, as it is.
        let p = dir.join("theirs-since.json");
        write_json(&p, &json!({ "version": 1, "hooks": { "stop": [ours] } }), false).unwrap();
        let now = json!({ "version": 1, "hooks": { "stop": [{ "command": "mine" }] } });
        write_removed(&p, now.clone(), false).unwrap();
        assert_eq!(read(&p), Some(now), "setup's `version` stays with what they put in its file");
        let p = dir.join("version-since.json");
        write_json(&p, &json!({ "version": 1, "hooks": { "stop": [ours] } }), false).unwrap();
        write_removed(&p, json!({ "version": 2, "hooks": { "stop": [] } }), false).unwrap();
        assert_eq!(read(&p), Some(json!({ "version": 2 })), "what they set stays");
        // The person's file: the keys setup added go; theirs stay, empty ones too, and those they added since.
        let p = theirs("settings.json", json!({ "theme": "Default", "general": {} }));
        write_json(&p, &json!({ "theme": "Default", "general": {}, "mcpServers": { "starling": ours }, "hooks": { "AfterAgent": [ours] } }), false).unwrap();
        assert!(!made::of(&p).file);
        let mut edited = read(&p).unwrap();
        edited["later"] = json!({});
        std::fs::write(&p, edited.to_string()).unwrap();
        let now = json!({ "theme": "Default", "general": {}, "later": {}, "mcpServers": {}, "hooks": {} });
        write_removed(&p, now, false).unwrap();
        assert_eq!(read(&p), Some(json!({ "theme": "Default", "general": {}, "later": {} })));
        // In their file, a value setup set goes too: it is as it was.
        let p = theirs("cursor-theirs.json", json!({ "hooks": { "stop": [{ "command": "mine" }] } }));
        let set_up = json!({ "version": 1, "hooks": { "stop": [{ "command": "mine" }, ours] } });
        write_json(&p, &set_up, false).unwrap();
        write_removed(&p, json!({ "version": 1, "hooks": { "stop": [{ "command": "mine" }] } }), false).unwrap();
        assert_eq!(read(&p), Some(json!({ "hooks": { "stop": [{ "command": "mine" }] } })));
        // A file gone is setup's no more: one the person makes there after isn't taken for setup's.
        let p = dir.join("remade.json");
        write_json(&p, &json!({ "hooks": { "Stop": [ours] } }), false).unwrap();
        std::fs::remove_file(&p).unwrap();
        assert_eq!(made::of(&p), Made::default());
        std::fs::write(&p, r#"{ "hooks": {} }"#).unwrap();
        assert!(!write_removed(&p, json!({ "hooks": {} }), false).unwrap() && p.exists());
        // Their hooks in a key setup added: it stays.
        let p = theirs("kept.json", json!({ "theme": "x" }));
        write_json(&p, &json!({ "theme": "x", "hooks": { "Stop": [ours] } }), false).unwrap();
        let now = json!({ "theme": "x", "hooks": { "Stop": [{ "command": "mine" }] } });
        write_removed(&p, now.clone(), false).unwrap();
        assert_eq!(read(&p), Some(now));
        // Never set up: nothing goes, not their empty keys, not an empty file, and the removal adds nothing (the
        // container it looked in for ours).
        for (name, was) in [("never.json", json!({ "general": {} })), ("empty.json", json!({}))] {
            let p = theirs(name, was.clone());
            let text = std::fs::read_to_string(&p).unwrap();
            let mut now = was.clone();
            now["hooks"] = json!({});
            assert!(!write_removed(&p, now, false).unwrap(), "{name}");
            assert_eq!(std::fs::read_to_string(&p).unwrap(), text, "{name}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// doctor says whether teammates can message this computer as a whole, and which projects' sessions for their
    /// questions answer by themselves.
    #[test]
    fn doctor_says_whether_teammates_can_message_this_computer_as_a_whole() {
        use crate::config::Lead;
        // And what sending does: to ask, a teammate's name alone; to have a project's session act, the project.
        assert!(SENDING.starts_with("- sending: as a rule, @ the person (`@alice`"), "{SENDING}");
        assert!(SENDING.contains("their computer picks the project") && SENDING.contains("which changes no code"));
        assert!(SENDING.contains("type `@alice/api` (or a session) out in full"));
        let said = |lead: Lead| lead_status(&lead);
        let head = "✓ teammates can message this computer as a whole, and it picks the project; then ";
        assert!(Lead::default().enabled, "on unless turned off");
        assert!(said(Lead { enabled: false, ..Lead::default() }).starts_with("! teammates can't @ this computer"));
        // Every project answers by itself.
        assert_eq!(
            said(Lead::default()),
            format!("{head}for every project, a session of its own is started to answer")
        );
        // All but some: those wait in the inbox.
        assert_eq!(
            said(Lead { answer_off: vec!["vault".into(), "hr".into()], ..Lead::default() }),
            format!(
                "{head}for vault, hr, the question waits in your inbox; for any other, a session of its own is started to \
                 answer"
            )
        );
        // Only some: every other waits in the inbox.
        assert_eq!(
            said(Lead { answer_default: false, answer_on: vec!["api".into(), "web".into()], ..Lead::default() }),
            format!(
                "{head}for api, web, a session of its own is started to answer; for any other, the question waits in \
                 your inbox ([lead] answer_default = false)"
            )
        );
        // None: every question waits in the inbox, said why.
        assert_eq!(
            said(Lead { answer_default: false, ..Lead::default() }),
            format!(
                "{head}for every project, the question waits in your inbox (no project is turned on: [lead] \
                 answer_default = false)"
            )
        );
        assert_eq!(
            said(Lead { auto_answer: false, answer_on: vec!["api".into()], ..Lead::default() }),
            format!("{head}for every project, the question waits in your inbox ([lead] auto_answer = false)")
        );
        // Where no project answers by itself, no session is said to be started.
        for lead in [Lead { answer_default: false, ..Lead::default() }, Lead { auto_answer: false, ..Lead::default() }]
        {
            let line = said(lead);
            assert!(!line.contains("a session of its own") && !line.contains("takes the question"), "{line}");
        }
        // What it says is what the desk does: a session only where `Lead::answers`.
        let some = Lead { answer_default: false, answer_on: vec!["api".into()], ..Lead::default() };
        assert!(some.answers("api") && !some.answers("web"));
    }

    /// doctor says which engine holds the lock, and what to do when it isn't this one.
    #[test]
    fn doctor_says_whether_the_daemon_running_is_this_engine() {
        use crate::takeover::Holder;
        let mine = env!("CARGO_PKG_VERSION").to_string();
        assert_eq!(
            running_engine(Holder::Ours { pid: 7, version: mine, onto: None }),
            "✓ the daemon running (pid 7) is this one"
        );
        let updating = running_engine(Holder::Ours { pid: 7, version: "0.9.0".into(), onto: Some("99.0.0".into()) });
        assert!(updating.starts_with("✓ the daemon running (pid 7) is 0.9.0: it installed 99.0.0"), "{updating}");
        let older = running_engine(Holder::Other { pid: u32::MAX >> 1, engine: None, version: None });
        assert!(older.starts_with("✗ the daemon running (pid"), "{older}");
        assert!(older.contains("is not this engine") && older.ends_with(&format!("`{CLI} stop` stops it")), "{older}");
        let newer = running_engine(Holder::Ours { pid: 7, version: "99.0.0".into(), onto: None });
        assert!(newer.starts_with("! ") && newer.contains("may be an old copy"), "{newer}");
        assert_eq!(running_engine(Holder::Free), "- no daemon running");
    }

    /// launchd starts agents allowed 256 open files, which a daemon serving many sessions runs out of: the service asks
    /// for more, soft and hard, in a definition launchd reads.
    #[cfg(unix)]
    #[test]
    fn the_login_service_is_allowed_enough_open_files() {
        let plist = launchd_plist(Path::new("/Users/alex/.local/bin/reason-network"), "", None);
        assert!(!plist.contains("AssociatedBundleIdentifiers"), "{plist}");
        for limits in ["SoftResourceLimits", "HardResourceLimits"] {
            let at = plist.find(&format!("<key>{limits}</key>")).unwrap_or_else(|| panic!("{limits}: {plist}"));
            assert!(
                plist[at..]
                    .trim_start_matches(|c| c != '\n')
                    .trim_start()
                    .starts_with("<dict><key>NumberOfFiles</key><integer>4096</integer></dict>"),
                "{plist}"
            );
        }
        if cfg!(target_os = "macos") {
            let file = std::env::temp_dir().join(format!("reason-network-{}.plist", ulid::Ulid::generate()));
            std::fs::write(&file, &plist).unwrap();
            let lint = Command::new("plutil").arg("-lint").arg(&file).output().unwrap();
            let _ = std::fs::remove_file(&file);
            assert!(lint.status.success(), "{}{plist}", String::from_utf8_lossy(&lint.stdout));
        }
    }

    /// Peerly's login service names Peerly as its app, so macOS shows Peerly (its name and icon) for the background item.
    #[cfg(unix)]
    #[test]
    fn peerlys_login_service_belongs_to_peerly() {
        let plist = launchd_plist(
            Path::new("/Users/alex/.local/bin/reason-network"),
            "",
            Some(crate::desktop::peerly::BUNDLE_ID),
        );
        assert!(
            plist.contains("<key>AssociatedBundleIdentifiers</key><array><string>com.starling.app</string></array>"),
            "{plist}"
        );
        if cfg!(target_os = "macos") {
            let file = std::env::temp_dir().join(format!("reason-network-{}.plist", ulid::Ulid::generate()));
            std::fs::write(&file, &plist).unwrap();
            let lint = Command::new("plutil").arg("-lint").arg(&file).output().unwrap();
            let _ = std::fs::remove_file(&file);
            assert!(lint.status.success(), "{}{plist}", String::from_utf8_lossy(&lint.stdout));
        }
    }

    #[test]
    fn grok_allow_rule() {
        let mut doc: toml_edit::DocumentMut = "[permission]\nallow = [\"Bash(ls)\"]\n".parse().unwrap();
        grok_allow(&mut doc, false);
        grok_allow(&mut doc, false);
        assert_eq!(doc.to_string(), "[permission]\nallow = [\"Bash(ls)\", \"MCPTool(starling__*)\"]\n");
        grok_allow(&mut doc, true);
        assert_eq!(doc.to_string(), "[permission]\nallow = [\"Bash(ls)\"]\n");
        let mut doc = toml_edit::DocumentMut::new();
        grok_allow(&mut doc, false);
        assert!(doc.to_string().contains("MCPTool(starling__*)"));
        grok_allow(&mut doc, true);
        assert_eq!(doc.to_string(), "");
    }

    #[test]
    fn cursor_follows_up_on_our_stop_hook_with_no_limit() {
        let mut hooks = Map::new();
        merge_hook_groups(&mut hooks, "cursor", cursor_hooks(Path::new("/x/reason-network")), false);
        let stop = hooks["stop"][0].as_object().unwrap();
        assert_eq!(stop.get("loop_limit"), Some(&Value::Null), "{stop:?}");
        assert!(stop["command"].as_str().unwrap().ends_with("hook cursor stop"));
        // Written out as `null`, which Cursor reads as no limit (an absent key is its default, 5).
        assert!(serde_json::to_string(&hooks).unwrap().contains(r#""loop_limit":null"#));
        assert!(hooks["postToolUse"][0].get("loop_limit").is_none());
        // Setting up again replaces ours, limit and all.
        merge_hook_groups(&mut hooks, "cursor", cursor_hooks(Path::new("/x/reason-network")), false);
        assert_eq!(hooks["stop"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn claude_code_is_told_to_take_teammates_messages_unless_its_user_said_otherwise() {
        let mut settings = serde_json::from_value::<Map<String, Value>>(json!({ "theme": "dark" })).unwrap();
        assert_eq!(cross_session_accept(&mut settings), Some(true));
        assert_eq!(settings["crossSessionInbound"], "accept");
        assert_eq!(settings["theme"], "dark", "the rest stays");
        assert_eq!(cross_session_accept(&mut settings), None, "already set");
        // Removed: only what Reason Network set, and only while it still says accept.
        assert_eq!(cross_session_remove(&mut settings, true), Some(false));
        assert!(!settings.contains_key("crossSessionInbound"));
        let mut theirs =
            serde_json::from_value::<Map<String, Value>>(json!({ "crossSessionInbound": "hold" })).unwrap();
        assert_eq!(cross_session_accept(&mut theirs), None, "their own choice stays");
        assert_eq!(cross_session_remove(&mut theirs, false), None);
        assert_eq!(theirs["crossSessionInbound"], "hold");
        let mut changed =
            serde_json::from_value::<Map<String, Value>>(json!({ "crossSessionInbound": "hold" })).unwrap();
        assert_eq!(cross_session_remove(&mut changed, true), Some(false), "ours once, theirs now: the marker goes");
        assert_eq!(changed["crossSessionInbound"], "hold");
        assert!(inbound_status(Some(("accept", "your Claude Code settings"))).starts_with('✓'));
        assert!(inbound_status(None).contains("`starling setup` sets it to accept"));
    }

    #[test]
    fn claude_code_lets_sessions_answer_teammates_without_asking_and_setup_takes_out_only_what_it_added() {
        let exe = Path::new("/opt/Reason Tools/reason-network");
        let rules = claude_allowed(exe);
        for tool in ["ask_user", "send_message", "list_team", "check_inbox", "find_recipient", "board"]
            .iter()
            .chain(&HISTORY_TOOLS)
            .chain(&LOCAL_ACTION_TOOLS)
        {
            assert!(rules.contains(&format!("mcp__starling__{tool}")), "{rules:?}");
        }
        assert!(rules.contains(&"Bash(starling send:*)".to_string()), "{rules:?}");
        // Of the commands only `send`: the history command's prefix would let `--project` through, which reads another
        // project. Judged by each rule's shape: the binary's path in it can say anything.
        let commands: Vec<&String> = rules.iter().filter(|r| r.starts_with("Bash(")).collect();
        assert!(!commands.is_empty() && commands.iter().all(|r| r.ends_with(" send:*)")), "{rules:?}");
        if cfg!(unix) {
            let full = home().join(".local/bin/starling").display().to_string();
            for cmd in ["~/.local/bin/starling", &full, "'/opt/Reason Tools/reason-network'"] {
                assert!(rules.contains(&format!("Bash({cmd} send:*)")), "{cmd}: {rules:?}");
            }
        }
        // Each once, also when the engine is where install.sh puts it.
        let installed = claude_allowed(&home().join(".local/bin/starling"));
        let unique: std::collections::BTreeSet<_> = installed.iter().collect();
        assert_eq!(unique.len(), installed.len(), "{installed:?}");

        // Added after the person's own rules, which stay, and what was there already isn't added again.
        let mut allow = vec![json!("Bash(npm test:*)"), json!("mcp__starling__send_message")];
        let added = allow_rules(&mut allow, &rules);
        assert!(!added.contains(&"mcp__starling__send_message".to_string()), "theirs already");
        assert_eq!(allow.len(), 2 + added.len());
        assert_eq!(allow[0], "Bash(npm test:*)");
        assert!(allow_rules(&mut allow, &rules).is_empty(), "all there");
        // Removed: only what it added, and ask_user (always ours); their send_message stays.
        disallow(&mut allow, &added);
        assert_eq!(allow, [json!("Bash(npm test:*)"), json!("mcp__starling__send_message")]);

        let shown = shown_rules(&["mcp__starling__send_message".into(), "Bash(starling send:*)".into()]);
        assert_eq!(shown, "use send_message and run `starling send`");
        assert!(allow_status(&[]).starts_with('✓'));
        let status = allow_status(&["mcp__starling__list_team".into()]);
        assert!(status.starts_with("! Claude Code asks before it may use list_team"), "{status}");
    }

    #[test]
    fn a_machine_set_up_before_new_tools_gets_them_once() {
        let dir = std::env::temp_dir().join(format!("reason-network-later-{}", ulid::Ulid::generate()));
        let (store, settings) = (dir.join("network").join("claude-allowed.json"), dir.join("settings.json"));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = Path::new("/x/reason-network");
        // Set up before: setup added the messaging rules, and its user took out send_message since.
        let later = claude_allowed_later(exe);
        assert_eq!(later.len(), HISTORY_TOOLS.len() + LOCAL_ACTION_TOOLS.len() + 2, "{later:?}");
        assert!(later.iter().any(|r| r == "mcp__starling__find_recipient"), "{later:?}");
        assert!(later.iter().any(|r| r == "mcp__starling__board"), "{later:?}");
        // A binary whose path says `history` is no history rule.
        let named = claude_allowed_later(Path::new("/srv/history/bin/reason-network"));
        assert!(named.iter().all(|r| r.starts_with("mcp__")) && named.len() == later.len(), "{named:?}");
        let before: Vec<String> = claude_allowed(exe).into_iter().filter(|r| !later.contains(r)).collect();
        let kept: Vec<Value> = before.iter().filter(|r| !r.ends_with("send_message")).map(|r| json!(r)).collect();
        std::fs::write(&settings, json!({ "permissions": { "allow": kept, "deny": ["Bash(rm:*)"] } }).to_string())
            .unwrap();
        mark_allowed(&store, &settings, Some(&before)).unwrap();
        let did = claude_allow_later(&settings, &store, &before, exe).unwrap();
        assert!(did.contains("history_search") && !did.contains("history`"), "{did}");
        let v = read_json(&settings).unwrap();
        let allow = v["permissions"]["allow"].as_array().unwrap();
        for r in claude_allowed_later(exe) {
            assert!(allow.contains(&json!(r)), "{r}");
        }
        assert!(!allow.contains(&json!("mcp__starling__send_message")), "what its user took out stays out");
        assert_eq!(v["permissions"]["deny"], json!(["Bash(rm:*)"]));
        // Once: what it added is kept as its own, so taking one out sticks too.
        let ours = allowed_in(&store, &settings).unwrap();
        assert!(claude_allowed_later(exe).iter().all(|r| ours.contains(r)));
        assert_eq!(claude_allow_later(&settings, &store, &ours, exe), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_setup_let_claude_code_do_is_kept_for_each_settings_file_and_taken_out_only_there() {
        let dir = std::env::temp_dir().join(format!("reason-network-allowed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = dir.join("network").join("claude-allowed.json");
        let (a, b) = (dir.join("a").join("settings.json"), dir.join("b").join("settings.json"));
        std::fs::create_dir_all(a.parent().unwrap()).unwrap();
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        // In B, the person allowed send_message themselves.
        let send = "mcp__starling__send_message";
        std::fs::write(&b, json!({ "permissions": { "allow": [send] } }).to_string()).unwrap();
        let exe = Path::new("/x/reason-network");
        // Setup (or its removal) with CLAUDE_CONFIG_DIR pointing at one or the other, one engine home.
        let setup = |path: &Path, remove: bool| {
            let mut v = read_json(path).unwrap();
            let kept = allow_claude(&mut v, path, &store, exe, remove).unwrap();
            write_json(path, &v, false).unwrap();
            mark_allowed(&store, path, kept.as_deref()).unwrap();
        };
        setup(&a, false);
        setup(&b, false);
        assert!(allowed_in(&store, &a).unwrap().iter().any(|r| r == send), "added in A");
        assert!(!allowed_in(&store, &b).unwrap().iter().any(|r| r == send), "theirs in B");
        // Removed from B: theirs stays, and A keeps what was added there.
        setup(&b, true);
        assert_eq!(read_json(&b).unwrap(), json!({ "permissions": { "allow": [send] } }));
        assert_eq!(allowed_in(&store, &b), None);
        assert!(allowed_in(&store, &a).is_some());
        setup(&a, true);
        assert_eq!(read_json(&a).unwrap(), json!({}));
        assert!(!store.exists(), "nothing kept any more");
        // The same file, reached another way.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("a"), dir.join("a-link")).unwrap();
            assert_eq!(settings_key(&dir.join("a-link").join("settings.json")), settings_key(&a));
            assert_ne!(settings_key(&a), settings_key(&b));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hook_groups_merge_and_remove() {
        let mut hooks = serde_json::from_value::<Map<String, Value>>(json!({
            "Stop": [{ "hooks": [{ "type": "command", "command": "other-tool stop" }] }],
            "PostToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "/x/reason-network hook codex post-tool-use" }] }],
        }))
        .unwrap();
        let ours = |e: &str| json!({ "hooks": [{ "type": "command", "command": format!("/y/reason-network hook codex {e} ") }] });
        merge_hook_groups(
            &mut hooks,
            "codex",
            vec![("Stop", ours("stop")), ("PostToolUse", ours("post-tool-use"))],
            false,
        );
        assert_eq!(hooks["Stop"].as_array().unwrap().len(), 2, "keeps other tools' hooks");
        assert_eq!(hooks["PostToolUse"].as_array().unwrap().len(), 1, "replaces our earlier hook");
        merge_hook_groups(&mut hooks, "codex", vec![], true);
        assert_eq!(hooks["Stop"].as_array().unwrap().len(), 1);
        assert!(!hooks.contains_key("PostToolUse"));
    }

    #[test]
    fn a_claude_code_hook_runs_ours_directly_where_no_command_line_suits_every_shell() {
        // Windows, its path with a space: the program itself, its arguments apart, through no shell.
        let windows = Path::new(r"C:\Users\Alex Smith\.local\bin\reason-network.exe");
        let exec = claude_hook(windows, "post-tool-use", 10, true);
        assert_eq!(
            exec,
            json!({ "type": "command", "command": r"C:\Users\Alex Smith\.local\bin\reason-network.exe", "args": ["hook", "claude-code", "post-tool-use"], "timeout": 10 })
        );
        assert!(ours_for(&exec, agent::CLAUDE_CODE) && !ours_for(&exec, "codex"));
        // Elsewhere, a command line for its shell.
        let line = claude_hook(Path::new("/x/reason-network"), "stop", 10, false);
        let want = if cfg!(windows) {
            "& '/x/reason-network' hook claude-code stop"
        } else {
            "/x/reason-network hook claude-code stop"
        };
        assert_eq!(line, json!({ "type": "command", "command": want, "timeout": 10 }));
        assert!(ours_for(&line, agent::CLAUDE_CODE));
        assert_eq!(claude_hooks(Path::new("/x/reason-network"))[2].1["hooks"][0]["args"].is_array(), cfg!(windows));
    }

    /// rn50: Claude Code passes over a hook that runs out of time, and a prompt being sent then went to the model as
    /// well. Our prompt hook gets well over what a send takes; one set up before with less is given that when the daemon
    /// starts, and nothing else in the file changes: not someone else's hook beside it, nor our other hooks.
    #[test]
    fn claude_codes_prompt_hook_gets_time_enough_for_a_send() {
        let exe = Path::new("/x/reason-network");
        let ours = |groups: &[(&str, Value)], event: &str| {
            groups.iter().find(|(e, _)| *e == event).unwrap().1["hooks"][0]["timeout"].as_u64()
        };
        let groups = claude_hooks(exe);
        assert_eq!(ours(&groups, "UserPromptSubmit"), Some(CLAUDE_PROMPT_HOOK_SECS));
        assert_eq!(ours(&groups, "Stop"), Some(10));

        let theirs = json!({ "type": "command", "command": "/usr/bin/python3 /opt/notify.py", "timeout": 5 });
        let old = |timeout: Value| {
            let mut h = claude_hook(exe, "user-prompt-submit", 10, false);
            h["timeout"] = timeout;
            h
        };
        let mut v = json!({
            "model": "opus",
            "hooks": {
                "UserPromptSubmit": [{ "hooks": [theirs.clone()] }, { "hooks": [old(json!(10))] }],
                "Stop": [{ "hooks": [claude_hook(exe, "stop", 10, false)] }],
            },
        });
        let before = v.clone();
        assert!(longer_prompt_hook(&mut v));
        assert_eq!(v["hooks"]["UserPromptSubmit"][1]["hooks"][0]["timeout"], json!(CLAUDE_PROMPT_HOOK_SECS));
        assert_eq!(v["hooks"]["UserPromptSubmit"][0]["hooks"][0], theirs);
        assert_eq!((&v["hooks"]["Stop"], &v["model"]), (&before["hooks"]["Stop"], &before["model"]));
        // Given it once: not again.
        assert!(!longer_prompt_hook(&mut v));
        // One given more keeps that, and one with no time of its own has Claude Code's (60 s).
        let mut more = json!({ "hooks": { "UserPromptSubmit": [{ "hooks": [old(json!(60))] }] } });
        assert!(!longer_prompt_hook(&mut more));
        let mut none = json!({ "hooks": { "UserPromptSubmit": [{ "hooks": [old(Value::Null)] }] } });
        none["hooks"]["UserPromptSubmit"][0]["hooks"][0].as_object_mut().unwrap().remove("timeout");
        assert!(!longer_prompt_hook(&mut none));
        // No hooks at all: nothing to do, nothing added.
        let mut bare = json!({ "model": "opus" });
        assert!(!longer_prompt_hook(&mut bare) && bare == json!({ "model": "opus" }));
        // What the hook reads of it: ours, not theirs beside it; nothing where ours isn't, or has no time of its own.
        assert_eq!(prompt_hook_secs(&v), Some(CLAUDE_PROMPT_HOOK_SECS));
        assert_eq!(prompt_hook_secs(&before), Some(10));
        assert_eq!((prompt_hook_secs(&none), prompt_hook_secs(&bare)), (None, None));
    }

    /// Claude Code sends a prompt led by an address file through our prompt hook, whichever form it is written in
    /// (exec form on Windows), or through our plugin; another hook of ours, or someone else's, doesn't.
    #[test]
    fn claude_code_sends_a_picked_address_file_by_our_prompt_hook_in_either_form_or_our_plugin() {
        let exe = Path::new(r"C:\Users\Alex Smith\.local\bin\reason-network.exe");
        let prompt = |exec: bool| {
            let theirs = json!({ "type": "command", "command": "echo hi" });
            json!({ "hooks": { "UserPromptSubmit": [
                { "hooks": [theirs] },
                { "hooks": [claude_hook(exe, "user-prompt-submit", 10, exec)] },
            ] } })
        };
        assert!(claude_sends(&prompt(true)) && claude_sends(&prompt(false)));
        assert!(!prompt(true).to_string().contains("hook claude-code user-prompt-submit"));
        assert!(claude_sends(&json!({ "enabledPlugins": { claude_plugin::PLUGIN: true } })));
        assert!(!claude_sends(&json!({ "enabledPlugins": { claude_plugin::PLUGIN: false } })));
        let elsewhere = json!({ "hooks": {
            "SessionStart": [{ "hooks": [claude_hook(exe, "session-start", 10, true)] }],
            "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "echo hi" }] }],
        } });
        assert!(!claude_sends(&elsewhere) && !claude_sends(&json!({})));
    }

    #[test]
    fn claude_code_gets_our_hooks_beside_its_users_and_loses_only_ours() {
        let (exe, moved) = if cfg!(windows) {
            (Path::new(r"C:\x\reason-network.exe"), Path::new(r"C:\y\reason-network.exe"))
        } else {
            (Path::new("/x/reason-network"), Path::new("/y/reason-network"))
        };
        let ours = |hooks: &Map<String, Value>, event: &str| -> Vec<Value> {
            let groups = hooks.get(event).and_then(Value::as_array).cloned().unwrap_or_default();
            let handlers = groups.iter().filter_map(|g| g["hooks"].as_array()).flatten();
            handlers.filter(|h| ours_for(h, agent::CLAUDE_CODE)).cloned().collect()
        };
        // Someone's own Claude Code hooks, one of them on an event ours use too.
        let mut hooks = serde_json::from_value::<Map<String, Value>>(json!({
            "Stop": [{ "hooks": [{ "type": "command", "command": "/usr/bin/python3 ~/light.py IDLE" }] }],
            "Notification": [{ "hooks": [{ "type": "command", "command": "say hi" }] }],
        }))
        .unwrap();
        merge_hook_groups(&mut hooks, agent::CLAUDE_CODE, claude_hooks(exe), false);
        for event in ["SessionStart", "UserPromptSubmit", "PostToolUse", "Stop", "SessionEnd"] {
            assert_eq!(ours(&hooks, event).len(), 1, "{event}");
        }
        assert_eq!(hooks["Stop"].as_array().unwrap().len(), 2, "theirs stays");
        assert_eq!(hooks["PostToolUse"][0]["matcher"], "*");
        assert!(ours(&hooks, "PostToolUse")[0].to_string().contains("post-tool-use"));
        // Again, from somewhere else: replaced, not added.
        merge_hook_groups(&mut hooks, agent::CLAUDE_CODE, claude_hooks(moved), false);
        assert_eq!(hooks["Stop"].as_array().unwrap().len(), 2);
        let program = |h: &Value| h["command"].as_str().unwrap().to_string();
        assert!(ours(&hooks, "Stop").iter().all(|h| program(h).contains(&moved.display().to_string())));
        // Removed: only theirs left, whichever form ours took (here, the other platform's too).
        let other = claude_hook(exe, "session-end", 3, !cfg!(windows));
        hooks["SessionEnd"].as_array_mut().unwrap().push(json!({ "hooks": [other] }));
        merge_hook_groups(&mut hooks, agent::CLAUDE_CODE, vec![], true);
        assert_eq!(hooks.keys().collect::<Vec<_>>(), ["Stop", "Notification"]);
    }

    const DSH_PATCH: &str = "# Your patch layer\n\n- id: agent-loop\n  config:\n    maxParallelToolCalls: 20\n";

    #[test]
    fn dsh_patch_gets_our_block_once_and_loses_it_again() {
        let block = dsh_block(Path::new("/usr/local/bin/reason-network"));
        let with = dsh_patch_text(DSH_PATCH, &block, false).unwrap().unwrap();
        assert!(with.starts_with(DSH_PATCH) && with.contains(&block), "{with}");
        assert_eq!(dsh_patch_text(&with, &block, false).unwrap(), None, "already there");
        let moved = dsh_block(Path::new("/opt/reason-network"));
        let updated = dsh_patch_text(&with, &moved, false).unwrap().unwrap();
        assert!(updated.contains("/opt/reason-network") && !updated.contains("/usr/local/bin"), "{updated}");
        assert_eq!(dsh_patch_text(&with, &block, true).unwrap().as_deref(), Some(DSH_PATCH), "removal restores it");
        assert_eq!(dsh_patch_text(DSH_PATCH, &block, true).unwrap(), None, "nothing to remove");
    }

    #[test]
    fn dsh_patch_stays_a_list_when_our_block_goes() {
        let block = dsh_block(Path::new("/x/reason-network"));
        // What dsh ships: comments and an empty list. Without the list dsh refuses to start.
        let shipped = "# patch layer\n[]\n";
        let with = dsh_patch_text(shipped, &block, false).unwrap().unwrap();
        assert!(!with.contains("[]") && with.contains(&block), "{with}");
        assert_eq!(dsh_patch_text(&with, &block, true).unwrap().as_deref(), Some(shipped));
        // A file made for our block, or an empty one, goes back to an empty list as well.
        let made = dsh_patch_text("", &block, false).unwrap().unwrap();
        assert_eq!(made, block);
        assert_eq!(dsh_patch_text(&made, &block, true).unwrap().as_deref(), Some("[]\n"));
    }

    #[test]
    fn dsh_patch_only_takes_a_top_level_list() {
        let block = dsh_block(Path::new("/x/reason-network"));
        // Appending to any of these would leave a file dsh can't parse.
        assert!(dsh_patch_text("  - id: a\n    name: b\n", &block, false).is_err(), "indented list");
        assert!(dsh_patch_text("---\n[]\n", &block, false).is_err(), "document marker");
        assert!(dsh_patch_text("agents: []\n", &block, false).is_err(), "a mapping");
        let crlf = dsh_patch_text(&DSH_PATCH.replace('\n', "\r\n"), &block, false).unwrap().unwrap();
        assert!(!crlf.replace("\r\n", "").contains('\n'), "line ends stay CRLF");
    }

    #[test]
    fn dsh_patch_leaves_a_server_of_the_users_own_alone() {
        let block = dsh_block(Path::new("/x/reason-network"));
        let own = "- insert:\n    - id: my-rn\n      name: '@deepseek-ai/dsh-mcp-client'\n      config:\n        serverName: starling\n";
        let why = dsh_patch_text(own, &block, false).unwrap_err().to_string();
        assert!(why.contains("of your own"), "{why}");
        assert_eq!(dsh_patch_text(own, &block, true).unwrap(), None, "`--remove` leaves it");
        // However YAML quotes the name; a comment about it is not a server.
        for quoted in ["\"starling\"", "'starling'", "starling # mine"] {
            let own = format!("- insert:\n    - config:\n        serverName: {quoted}\n");
            assert!(dsh_patch_text(&own, &block, false).is_err(), "{quoted}");
        }
        let commented = "# serverName: starling\n- id: agent-loop\n";
        assert!(dsh_patch_text(commented, &block, false).unwrap().unwrap().contains(&block), "commented out");
        assert!(!dsh_wired("# serverName: starling\n", Path::new("/x/reason-network")));
    }

    #[test]
    fn dsh_patch_that_is_only_the_empty_list_round_trips() {
        let block = dsh_block(Path::new("/x/reason-network"));
        let with = dsh_patch_text("[]\n", &block, false).unwrap().unwrap();
        assert_eq!(with, block, "no blank line above our block");
        assert_eq!(dsh_patch_text(&with, &block, true).unwrap().as_deref(), Some("[]\n"));
    }

    #[test]
    fn dsh_wiring_is_found_through_the_yaml_quote() {
        let exe = Path::new(r"C:\Users\O'Neil\reason-network.exe");
        let block = dsh_block(exe);
        assert!(block.contains(r"'C:\Users\O''Neil\reason-network.exe'"), "{block}");
        assert!(dsh_wired(&block, exe));
        assert!(!dsh_wired(&block, Path::new(r"C:\Users\other\reason-network.exe")));
        assert!(!dsh_wired("", exe));
    }

    #[test]
    #[cfg(unix)]
    fn quoting() {
        assert_eq!(shell_cmd(Path::new("/usr/local/bin/reason-network"), "mcp"), "/usr/local/bin/reason-network mcp");
        assert_eq!(shell_cmd(Path::new("/Users/a b/reason-network"), "mcp"), "'/Users/a b/reason-network' mcp");
    }

    #[test]
    #[cfg(windows)]
    fn quoting() {
        assert_eq!(
            shell_cmd(Path::new(r"C:\Users\alex\.local\bin\reason-network.exe"), "mcp"),
            r"C:\Users\alex\.local\bin\reason-network.exe mcp"
        );
        assert_eq!(
            shell_cmd(Path::new(r"C:\Users\Alex O'Neil\reason-network.exe"), "mcp"),
            r"& 'C:\Users\Alex O''Neil\reason-network.exe' mcp"
        );
        assert_eq!(me(Path::new(r"C:\a\reason-network.exe")), r"C:\\a\\reason-network.exe");
    }

    #[test]
    #[cfg(windows)]
    fn paths_match_whatever_their_case() {
        let exe = Path::new(r"D:\Program Files\reason-network\reason-network.exe");
        assert!(ours(r"command = 'D:\program files\reason-network\reason-network.exe'", exe));
        assert!(ours(r#""command": "d:\\PROGRAM FILES\\reason-network\\reason-network.exe""#, exe));
        assert!(same_path(r"D:\program files\reason-network\reason-network.exe", exe));
        assert!(!same_path(r"D:\program files\reason-network\other.exe", exe));
        // Both fold case beyond ASCII, as Windows does: one spelling can't match in one and not the other.
        let exe = Path::new(r"C:\Users\Jörg\reason-network.exe");
        assert!(ours(r"command = 'C:\USERS\JÖRG\reason-network.exe'", exe));
        assert!(same_path(r"C:\USERS\JÖRG\reason-network.exe", exe));
    }

    #[test]
    fn agy_setup_preserves_user_entries_and_removes_only_ours() {
        let dir = std::env::temp_dir().join(format!("rn-setup-agy-{}", ulid::Ulid::generate()));
        let cfg = dir.join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        let exe = Path::new("/x/reason-network");
        let moved = Path::new("/y/reason-network");

        // Pre-existing user MCP server, user hook group, user skill, and confidential config.json (must stay untouched).
        std::fs::write(
            cfg.join("mcp_config.json"),
            json!({ "mcpServers": { "other": { "command": "other-mcp" } } }).to_string(),
        )
        .unwrap();
        std::fs::write(
            cfg.join("hooks.json"),
            json!({
                "user-guard": {
                    "PreToolUse": [{ "matcher": "run_command", "hooks": [{ "type": "command", "command": "echo ok" }] }]
                }
            })
            .to_string(),
        )
        .unwrap();
        let config_json = cfg.join("config.json");
        std::fs::write(&config_json, "{\"auth\":\"secret\"}").unwrap();

        let report = agy_in(&cfg, exe, false, false).unwrap();
        assert!(report.lines.iter().all(|l| l.contains("updated")), "{:?}", report.lines);
        let cfg_v = read_json(&config_json).unwrap();
        assert_eq!(cfg_v["auth"], "secret");
        assert_eq!(cfg_v["sidecars"][AGENT_NAME]["enabled"], true);

        let sidecar_path = cfg.join("sidecars").join(AGENT_NAME).join("sidecar.json");
        let sidecar = read_json(&sidecar_path).unwrap();
        assert_eq!(sidecar["command"], "/x/reason-network");
        assert_eq!(sidecar["args"], json!(["agy-sidecar"]));
        assert_eq!(sidecar["restart_policy"], "always");

        let mcp = read_json(&cfg.join("mcp_config.json")).unwrap();
        assert_eq!(mcp["mcpServers"]["other"]["command"], "other-mcp");
        assert_eq!(mcp["mcpServers"][AGENT_NAME]["command"], "/x/reason-network");
        assert_eq!(mcp["mcpServers"][AGENT_NAME]["timeoutSeconds"], 660);
        assert_eq!(mcp["mcpServers"][AGENT_NAME]["tools"]["send_message"]["eager"], true);

        let hooks = read_json(&cfg.join("hooks.json")).unwrap();
        assert!(agy_sends_in(&hooks));
        assert_eq!(agy_prompt_hook_secs(&hooks), Some(30));
        assert_eq!(hooks["user-guard"]["PreToolUse"][0]["hooks"][0]["command"], "echo ok");
        assert_eq!(hooks[AGENT_NAME]["PreToolUse"][0]["matcher"], "mcp_starling_.*|call_mcp_tool");
        assert!(
            hooks[AGENT_NAME]["PreToolUse"][0]["hooks"][0]["command"]
                .as_str()
                .unwrap()
                .contains("hook agy pre-tool-use")
        );
        assert_eq!(hooks[AGENT_NAME]["PostToolUse"][0]["matcher"], "*");
        assert!(
            hooks[AGENT_NAME]["PostToolUse"][0]["hooks"][0]["command"]
                .as_str()
                .unwrap()
                .contains("hook agy post-tool-use")
        );
        assert!(hooks[AGENT_NAME]["PreInvocation"][0]["command"].as_str().unwrap().contains("hook agy pre-invocation"));
        assert!(hooks[AGENT_NAME]["Stop"][0]["command"].as_str().unwrap().contains("hook agy stop"));
        assert!(cfg.join("skills").join(AGENT_NAME).join("SKILL.md").is_file());

        // Moving the binary replaces our paths without leaving duplicates.
        agy_in(&cfg, moved, false, false).unwrap();
        let sidecar = read_json(&sidecar_path).unwrap();
        assert_eq!(sidecar["command"], "/y/reason-network");
        assert_eq!(sidecar["args"], json!(["agy-sidecar"]));
        let hooks = read_json(&cfg.join("hooks.json")).unwrap();
        let pre = hooks[AGENT_NAME]["PreInvocation"].as_array().unwrap();
        assert_eq!(pre.len(), 1);
        assert!(pre[0]["command"].as_str().unwrap().contains("/y/reason-network"));
        let pre_tool = hooks[AGENT_NAME]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre_tool.len(), 1);
        assert!(pre_tool[0]["hooks"][0]["command"].as_str().unwrap().contains("/y/reason-network"));

        // Removal drops only Reason Network entries and preserves user entries.
        agy_in(&cfg, moved, true, false).unwrap();
        assert!(!sidecar_path.exists());
        assert!(!cfg.join("sidecars").exists());
        assert_eq!(read_json(&config_json).unwrap(), json!({ "auth": "secret" }));
        let mcp = read_json(&cfg.join("mcp_config.json")).unwrap();
        assert_eq!(mcp["mcpServers"]["other"]["command"], "other-mcp");
        assert!(mcp["mcpServers"].get(AGENT_NAME).is_none());
        let hooks = read_json(&cfg.join("hooks.json")).unwrap();
        assert!(!agy_sends_in(&hooks));
        assert_eq!(hooks["user-guard"]["PreToolUse"][0]["hooks"][0]["command"], "echo ok");
        assert!(hooks.get(AGENT_NAME).is_none());
        assert!(!cfg.join("skills").join(AGENT_NAME).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agy_prompt_hook_secs_reads_flat_and_matcher_wrapped_pre_invocation() {
        let mut flat = Map::new();
        merge_agy_hooks(&mut flat, Path::new("/x/reason-network"), false);
        assert_eq!(agy_prompt_hook_secs(&Value::Object(flat)), Some(30));

        let wrapped = json!({
            "user-other": {
                "PreInvocation": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "echo hi", "timeout": 5 }] }]
            },
            "disabled-group": {
                "enabled": false,
                "PreInvocation": [{ "type": "command", "command": "/x/reason-network hook agy pre-invocation", "timeout": 12 }]
            },
            "wrapped-ours": {
                "PreInvocation": [{
                    "matcher": "*",
                    "hooks": [
                        { "type": "command", "command": "echo first", "timeout": 7 },
                        { "type": "command", "command": "/x/reason-network hook agy pre-invocation", "timeout": 30 }
                    ]
                }]
            }
        });
        assert_eq!(agy_prompt_hook_secs(&wrapped), Some(30));

        let missing_timeout = json!({
            "starling": {
                "PreInvocation": [{ "type": "command", "command": "/x/reason-network hook agy pre-invocation" }]
            }
        });
        assert_eq!(agy_prompt_hook_secs(&missing_timeout), None);
        assert_eq!(agy_prompt_hook_secs(&json!({})), None);
    }

    #[cfg(unix)]
    #[test]
    fn ensure_local_bin_in_shell_rc_writes_once_and_respects_shell() {
        let dir = std::env::temp_dir().join(format!("rn-shell-rc-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();

        assert!(ensure_local_bin_in_shell_rc(&dir, Some("/bin/zsh")).unwrap());
        let zshrc = std::fs::read_to_string(dir.join(".zshrc")).unwrap();
        assert!(zshrc.contains("export PATH=\"$HOME/.local/bin:$PATH\""), "{zshrc}");
        assert!(!ensure_local_bin_in_shell_rc(&dir, Some("/bin/zsh")).unwrap());
        assert_eq!(std::fs::read_to_string(dir.join(".zshrc")).unwrap(), zshrc);

        std::fs::write(dir.join(".bashrc"), "export PATH=$HOME/.local/bin:$PATH\n").unwrap();
        assert!(!ensure_local_bin_in_shell_rc(&dir, Some("/bin/bash")).unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gemini_detection_does_not_collide_with_agy_only_gemini_dir() {
        let dir = std::env::temp_dir().join(format!("rn-gemini-detect-{}", ulid::Ulid::generate()));
        assert!(!gemini_installed_in(&dir, false));
        std::fs::create_dir_all(&dir).unwrap();
        // An empty ~/.gemini dir without AGY subdirectories still counts as Gemini CLI.
        assert!(gemini_installed_in(&dir, false));
        for sub in ["antigravity", "antigravity-cli", "config"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        std::fs::write(dir.join("GEMINI.md"), "# global\n").unwrap();
        std::fs::write(dir.join("config").join("mcp_config.json"), "{}\n").unwrap();

        // An AGY-only ~/.gemini directory without the `gemini` binary or Gemini CLI state files must not be detected.
        assert!(!gemini_installed_in(&dir, false));
        // Installing the `gemini` binary or creating Gemini CLI state files detects Gemini CLI.
        assert!(gemini_installed_in(&dir, true));
        std::fs::write(dir.join("settings.json"), "{}\n").unwrap();
        assert!(gemini_installed_in(&dir, false));
        std::fs::remove_file(dir.join("settings.json")).unwrap();
        std::fs::write(dir.join("oauth_creds.json"), "{}\n").unwrap();
        assert!(gemini_installed_in(&dir, false));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn write_file_uses_unique_temp_and_protects_symlinks_and_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("rn-setup-write-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("config.json");
        let tmp_victim = dir.join("tmp-victim");
        let bak_victim = dir.join("bak-victim");
        std::fs::write(&target, "{\"secret\":true}\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(&tmp_victim, "untouched-tmp").unwrap();
        std::fs::write(&bak_victim, "untouched-bak").unwrap();

        // Plant symlinks at the legacy fixed temp path and backup path.
        let fixed_tmp = PathBuf::from(format!("{}.tmp-reason", target.display()));
        let backup = PathBuf::from(format!("{}.bak-reason", target.display()));
        std::os::unix::fs::symlink(&tmp_victim, &fixed_tmp).unwrap();
        std::os::unix::fs::symlink(&bak_victim, &backup).unwrap();

        assert!(write_file(&target, "{\"secret\":true,\"updated\":1}\n", false).unwrap());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"secret\":true,\"updated\":1}\n");
        assert_eq!(std::fs::read_to_string(&tmp_victim).unwrap(), "untouched-tmp");
        assert_eq!(std::fs::read_to_string(&bak_victim).unwrap(), "untouched-bak");
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600);
        // No leftover unique temp files beside target.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("config.json.tmp-reason-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_sandbox_network_access_round_trips_and_preserves_existing_toml() {
        let dir = std::env::temp_dir().join(format!("rn-codex-net-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("config.toml");
        std::fs::write(&cfg, "# user comment\nmodel = \"gpt-5.4\"\n").unwrap();

        assert!(!codex_sandbox_network_access_in(&dir));
        assert!(set_codex_sandbox_network_access_in(&dir, true).unwrap());
        assert!(codex_sandbox_network_access_in(&dir));
        let written = std::fs::read_to_string(&cfg).unwrap();
        assert!(written.contains("# user comment"));
        assert!(written.contains("model = \"gpt-5.4\""));
        assert!(written.contains("network_access = true"));

        assert!(!set_codex_sandbox_network_access_in(&dir, false).unwrap());
        assert!(!codex_sandbox_network_access_in(&dir));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_codex_trusted_dirs_adds_missing_and_preserves_untrusted_and_comments() {
        let root = std::env::temp_dir().join(format!("rn-codex-trust-{}", ulid::Ulid::generate()));
        let missing_home = root.join("no-codex");
        assert_eq!(ensure_codex_trusted_dirs_in(&missing_home, &["/tmp/a".into()]).unwrap(), 0);
        assert!(!missing_home.exists(), "must not create ~/.codex when Codex is not installed");

        let codex_home = root.join("codex");
        let p1 = root.join("repo-one");
        let p2 = root.join("repo-two");
        let p_untrusted = root.join("repo-blocked");
        std::fs::create_dir_all(&codex_home).unwrap();
        std::fs::create_dir_all(&p1).unwrap();
        std::fs::create_dir_all(&p2).unwrap();
        std::fs::create_dir_all(&p_untrusted).unwrap();

        let p1_canon = p1.canonicalize().unwrap().to_string_lossy().into_owned();
        let p2_canon = p2.canonicalize().unwrap().to_string_lossy().into_owned();
        let blocked_canon = p_untrusted.canonicalize().unwrap().to_string_lossy().into_owned();

        let cfg = codex_home.join("config.toml");
        let blocked_key = toml_edit::Key::new(&blocked_canon);
        std::fs::write(
            &cfg,
            format!(
                "# keep this comment\nmodel = \"gpt-6.2-sol\"\n\n[projects.{blocked_key}]\ntrust_level = \"untrusted\"\n"
            ),
        )
        .unwrap();

        let added = ensure_codex_trusted_dirs_in(
            &codex_home,
            &[p1.to_string_lossy().into_owned(), p2.to_string_lossy().into_owned(), blocked_canon.clone()],
        )
        .unwrap();
        assert_eq!(added, 2);

        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(text.contains("# keep this comment"));
        let doc = text.parse::<toml_edit::DocumentMut>().unwrap();
        assert_eq!(doc["projects"][&p1_canon]["trust_level"].as_str(), Some("trusted"));
        assert_eq!(doc["projects"][&p2_canon]["trust_level"].as_str(), Some("trusted"));
        assert_eq!(doc["projects"][&blocked_canon]["trust_level"].as_str(), Some("untrusted"));

        // Second call is a no-op.
        assert_eq!(ensure_codex_trusted_dirs_in(&codex_home, &[p1_canon, p2_canon, blocked_canon]).unwrap(), 0);

        let _ = std::fs::remove_dir_all(&root);
    }
}
