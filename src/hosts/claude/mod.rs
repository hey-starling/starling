//! Claude Code keeps one `~/.claude/sessions/<pid>.json` per live session (name, cwd, busy/idle). Reading them
//! lists every Claude session on this machine, including ones that don't have Reason Network loaded.

pub(crate) mod host;
pub(crate) use host::ClaudeHost;

use crate::{hosts::agent::ClaudeSocket, paths, util};
use serde::Deserialize;
use std::path::Path;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeSession {
    pub pid: u32,
    pub session_id: Option<String>,
    pub cwd: Option<String>,
    pub name: Option<String>,
    /// `user` after a `/rename` (`derived` for the default name).
    pub name_source: Option<String>,
    pub status: Option<String>,
    pub status_updated_at: Option<i64>,
    pub started_at: Option<i64>,
    /// Where the session takes messages from peers (what SendMessage uses).
    pub messaging_socket_path: Option<String>,
    /// While `status` is `waiting`: on what (`dialog open`: its user has something to answer before it goes on).
    pub waiting_for: Option<String>,
    /// What started it: `claude-desktop` for Claude's desktop app (`cli`, `sdk-ts`… otherwise).
    pub entrypoint: Option<String>,
    /// The desktop app's own id for the conversation it runs: set for one of its conversations, not for the queries it
    /// runs for itself (`is_desktop_query`).
    pub host_session_id: Option<String>,
}

/// How long Claude's desktop app lets one of its own queries run (`TEMP_QUERY_TIMEOUT_MS`, 90 s), and some.
const DESKTOP_QUERY_MAX_MS: i64 = 2 * 60_000;

/// The live Claude sessions, but for the desktop app's own queries (`is_desktop_query`), which are none.
pub fn scan() -> Vec<ClaudeSession> {
    let Ok(dir) = std::fs::read_dir(paths::claude_sessions()) else {
        return Vec::new();
    };
    let now = util::now_ms();
    dir.flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| serde_json::from_str::<ClaudeSession>(&std::fs::read_to_string(p).ok()?).ok())
        .filter(|s| util::pid_alive(s.pid) && !s.is_desktop_query(now))
        .collect()
}

/// Whether the Claude Code process `pid` is one of the desktop app's own queries (`ClaudeSession::is_desktop_query`), as
/// its registry entry says: its reason-network server registers it too, a few seconds in.
pub fn desktop_query(pid: u32) -> bool {
    desktop_query_in(&paths::claude_sessions(), pid, util::now_ms())
}

fn desktop_query_in(dir: &std::path::Path, pid: u32, now: i64) -> bool {
    std::fs::read_to_string(dir.join(format!("{pid}.json")))
        .ok()
        .and_then(|s| serde_json::from_str::<ClaudeSession>(&s).ok())
        .is_some_and(|c| c.is_desktop_query(now))
}

impl ClaudeSession {
    /// A query Claude's desktop app runs for itself (a folder's commands and agents: "config loading only"), not a
    /// conversation: with its hooks off and a new session id each time, gone within seconds, it would be on and off the
    /// network as a session no one is in, and take a name. Only the app's conversations carry its id for them
    /// (`CLAUDE_CODE_HOST_SESSION_ID`, as `hostSessionId`); one without, younger than such a query may run, is one of
    /// these. (An engine of the app's from before that id shows its conversations after that while.)
    pub fn is_desktop_query(&self, now: i64) -> bool {
        self.entrypoint.as_deref() == Some("claude-desktop")
            && self.host_session_id.is_none()
            && self.started_at.is_none_or(|at| now - at < DESKTOP_QUERY_MAX_MS)
    }

    /// A short name for the directory: Claude Code's own, or, when it named the session after its title (`auto`),
    /// the first words of it (the whole title shows as what it's doing).
    pub fn label(&self) -> Option<String> {
        let name = self.name.as_deref()?;
        let name = if self.name_source.as_deref() == Some("auto") {
            name.split_whitespace().take(3).collect::<Vec<_>>().join(" ")
        } else {
            name.to_string()
        };
        Some(util::slug(&name)).filter(|n| !n.is_empty())
    }

    /// What it goes by here when it has a name of its own (one it was given, or its title): `None` for the one Claude
    /// Code makes up, which leaves the name to this machine.
    pub fn named_label(&self) -> Option<String> {
        matches!(self.name_source.as_deref(), Some("user" | "peer" | "hook" | "auto")).then(|| self.label()).flatten()
    }

    /// The name someone chose for the session (`/rename`), as opposed to the one Claude Code made up.
    pub fn chosen_name(&self) -> Option<&str> {
        let chosen = matches!(self.name_source.as_deref(), Some("user" | "peer" | "hook"));
        self.name.as_deref().filter(|_| chosen)
    }
}

/// What the live session `id` goes by, by [`ClaudeSession::named_label`].
pub fn named(id: &str) -> Option<String> {
    scan().into_iter().find(|c| c.session_id.as_deref() == Some(id))?.named_label()
}

/// One of the Code conversations Claude's desktop app keeps (`paths::claude_desktop_sessions`): the app's own id for
/// it, the Claude Code session it runs, and whether its person archived it. The app's record, not Claude Code's: read
/// only to place a session that no longer runs, and nothing is taken from one that can't be read.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DesktopConversation {
    pub session_id: String,
    pub cli_session_id: Option<String>,
    #[serde(default)]
    pub is_archived: bool,
}

/// The desktop app's conversation, under `root` (`<account>/<org>/local_<id>.json`), that runs Claude Code session
/// `id`. A file is read again only once it changed: the app rewrites its conversations' as they go on, and the island
/// asks every few seconds.
pub fn desktop_conversation(root: &Path, id: &str) -> Option<DesktopConversation> {
    type Read =
        std::collections::HashMap<std::path::PathBuf, ((std::time::SystemTime, u64), Option<DesktopConversation>)>;
    static READ: std::sync::Mutex<Option<Read>> = std::sync::Mutex::new(None);
    let entries = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
    let mut read = READ.lock().unwrap_or_else(|e| e.into_inner());
    let read = read.get_or_insert_with(Default::default);
    for path in entries(root).flat_map(|account| entries(&account)).flat_map(|org| entries(&org)) {
        let named =
            path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("local_") && n.ends_with(".json"));
        let Some(stamp) =
            std::fs::metadata(&path).ok().filter(|_| named).and_then(|m| Some((m.modified().ok()?, m.len())))
        else {
            continue;
        };
        let conversation = match read.get(&path) {
            Some((at, conversation)) if *at == stamp => conversation.clone(),
            _ => {
                let conversation = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok());
                read.insert(path, (stamp, conversation.clone()));
                conversation
            }
        };
        if let Some(c) = conversation.filter(|c: &DesktopConversation| c.cli_session_id.as_deref() == Some(id)) {
            return Some(c);
        }
    }
    None
}

/// Has Claude's desktop app take in Claude Code session `id` and open it, by Claude Code's own `claude --desktop
/// --resume` (2.1.285 and later): the app keeps it as a conversation of its own from then on (`desktop_conversation`).
/// The CLI refuses a session a process still has, and one it finds nowhere; it runs only in a terminal (here,
/// `script`'s), and says why it failed there.
#[cfg(target_os = "macos")]
pub async fn open_in_desktop(id: &str, lang: crate::i18n::Lang) -> anyhow::Result<()> {
    use std::process::Stdio;
    let bin = crate::hosts::agent::find_bin("claude")
        .ok_or_else(|| anyhow::anyhow!("{}", lang.pick("没有找到 Claude Code 命令行", "Claude Code CLI not found")))?;
    let mut cmd = tokio::process::Command::new("/usr/bin/script");
    cmd.args(["-q", "/dev/null"]).arg(bin).args(["--desktop", "--resume", id]);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    let out = tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output()).await.map_err(|_| {
        anyhow::anyhow!(
            "{}",
            lang.pick("Claude 桌面端没有响应，请稍后重试", "Claude Desktop did not respond; try again later")
        )
    })??;
    anyhow::ensure!(
        out.status.success(),
        "{}{}",
        lang.pick("无法在 Claude 桌面端打开原会话：", "Could not open the original session in Claude Desktop: "),
        terminal_said(&out.stdout, lang)
    );
    Ok(())
}

/// The last line a program wrote to a terminal, without its escape sequences and control characters.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn terminal_said(out: &[u8], lang: crate::i18n::Lang) -> String {
    let text = String::from_utf8_lossy(out);
    let mut plain = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            // CSI (`ESC [ … final`), OSC (`ESC ] … BEL`, or `… ESC \`), else a two-character escape.
            '\x1b' => match chars.next() {
                Some('[') => {
                    chars.by_ref().find(|c| ('\x40'..='\x7e').contains(c));
                }
                Some(']') if chars.by_ref().find(|c| *c == '\x07' || *c == '\x1b') == Some('\x1b') => {
                    chars.next();
                }
                _ => {}
            },
            '\n' => plain.push('\n'),
            // Back over what was there (the terminal's `^D` for the end of the input it was given, `^D\b\b`).
            '\x08' => {
                plain.pop();
            }
            c if !c.is_control() => plain.push(c),
            _ => {}
        }
    }
    plain
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or_else(|| lang.pick("没有输出", "no output"))
        .to_string()
}

/// Whether Reason Network is one of Claude Code's MCP servers here (`reason network setup` chose Claude Code). Read once: the
/// daemon restarts after setup.
pub fn wired() -> bool {
    static WIRED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WIRED.get_or_init(|| {
        std::fs::read(paths::claude_json())
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .is_some_and(|v| v["mcpServers"][crate::AGENT_NAME].is_object())
    })
}

/// How Claude Code takes a message the daemon posts into a session: without a `reason-network mcp` of its own (open
/// before setup, or its server turned off or crashed), the session can't post with its own token, so the post reaches
/// it as a stranger's. Unless `crossSessionInbound` says otherwise, a session that skips permission prompts holds those
/// for its user, and drops one nobody approves within `dialogExpiry`.
#[derive(Debug, Clone, PartialEq)]
pub struct Hold {
    /// How long Claude Code keeps it waiting for approval; `None`: until approved, or (`known` not) not known.
    pub expires: Option<std::time::Duration>,
    /// Whether `expires` is what the session's settings say: not when one of them that may apply can't be read.
    pub known: bool,
    /// Why it holds it, for the record.
    pub why: &'static str,
}

impl Hold {
    /// The session takes no messages from other sessions at all (`crossSessionInbound` is `refuse`).
    pub fn refused(&self) -> bool {
        self.expires == Some(std::time::Duration::ZERO)
    }

    /// The deadline as people say it: `5 minutes`.
    pub fn wait(&self) -> Option<String> {
        let secs = self.expires?.as_secs();
        Some(match secs {
            s if s % 60 == 0 && s >= 60 => format!("{} minute{}", s / 60, if s == 60 { "" } else { "s" }),
            s => format!("{s} seconds"),
        })
    }

    /// The deadline as its person reads it: `5 分钟`.
    pub fn wait_zh(&self) -> Option<String> {
        wait_zh(&self.wait()?)
    }

    /// What to tell the sender.
    pub fn note(&self) -> String {
        if self.refused() {
            return format!(
                "refused by Claude Code: {}, and the session has no `reason-network mcp` of its own (restarted, or \
                 with the server turned on in /mcp, it takes messages straight away); you get a message saying so",
                self.why
            );
        }
        let then = match self.wait() {
            Some(wait) => {
                format!("unless they approve it within {wait}, Claude Code drops it, and you get a message saying so")
            }
            None if self.known => "it waits there until they approve it".into(),
            None => "it waits there for their approval; how long isn't known: not all of the session's settings could \
                     be read"
                .into(),
        };
        format!(
            "held by Claude Code for its user's approval: {}, and the session has no `reason-network mcp` of its own \
             (restarted, or with the server turned on in /mcp, it takes messages straight away); {then}",
            self.why
        )
    }
}

/// Whether Claude Code will hold a message the daemon posts into this session (process `pid`, working in `cwd`; see
/// [`Hold`]), as the settings it reads say ([`Layers`]). `None`: not known to be held (the mode is not in its
/// transcript, say). Where not all of them could be read, it is held or refused as those that could be say, but no
/// deadline is given: one of the others may set another.
pub fn hold_for(session: Option<&str>, pid: Option<u32>, cwd: Option<&Path>) -> Option<Hold> {
    let transcript = crate::hosts::doing::claude_transcript(session?)?;
    Layers::of(pid.and_then(crate::util::process_args).as_deref(), cwd).hold(permission_mode(&transcript).as_deref())
}

/// What `crossSessionInbound` is for a session working in `cwd` that was started without settings of its own, and where
/// that is set (see [`settle`]). `None`: not set.
pub fn inbound(cwd: Option<&Path>) -> Option<(&'static str, &'static str)> {
    Layers::of(Some(&[]), cwd).inbound()
}

/// How Claude Code holds a message its transcript says it holds (`said`, its `Held peer message` record) in the session
/// of process `pid` working in `cwd`: why, as it says, and until when, as the settings that session reads say. When one
/// that may apply can't be read, or they say it wouldn't hold it, how long isn't known: the record only shows that it
/// holds it.
pub fn held(said: &str, pid: Option<u32>, cwd: Option<&str>) -> Hold {
    let bypass = said.contains("bypasses prompts");
    let why =
        if bypass { "the session skips permission prompts" } else { "its settings hold messages from other sessions" };
    let layers = Layers::of(pid.and_then(crate::util::process_args).as_deref(), cwd.map(Path::new));
    match layers.hold(bypass.then_some("bypassPermissions")) {
        Some(h) if h.known && !h.refused() => h,
        _ => Hold { expires: None, known: false, why },
    }
}

/// The settings a Claude Code session reads these from, where it reads them, as Claude Code 2.1 does: its device's
/// management (`managed-settings.json` and the files of `managed-settings.d`, and what its organization's server sent,
/// which it keeps in `remote-settings.json`), the session's own `--settings`, its user's, and its project's
/// (`.claude/settings.local.json`, `.claude/settings.json`) where its `--setting-sources` names them (all, without it).
#[derive(Debug, Default)]
struct Layers {
    managed: Vec<serde_json::Value>,
    flag: Option<serde_json::Value>,
    local: Option<serde_json::Value>,
    project: Option<serde_json::Value>,
    user: Option<serde_json::Value>,
    /// Its `--setting-sources` leaves the user's out: for `crossSessionInbound`, not for `dialogExpiry`.
    without_user: bool,
    /// All that may apply was read. Not with a management profile or Windows' policies, management settings that
    /// disagree, a session whose arguments can't be read, a `--settings` or `--setting-sources` this can't make out,
    /// `--add-dir` folders (whose settings it may read too), or a settings file that can't be read.
    known: bool,
}

impl Layers {
    /// Those of a session started with `args` (`None`: not known) working in `cwd`.
    fn of(args: Option<&[String]>, cwd: Option<&Path>) -> Layers {
        Layers::read(args, cwd, &paths::claude_dir())
    }

    /// The same, with the user's settings in `claude` (`~/.claude`).
    fn read(args: Option<&[String]>, cwd: Option<&Path>, claude: &Path) -> Layers {
        let known = std::cell::Cell::new(true);
        // A file that is there but can't be read, or isn't JSON: what it says isn't known.
        let read = |path: &Path| {
            json_file(path).unwrap_or_else(|| {
                known.set(false);
                None
            })
        };
        let (files, all) = managed_files();
        let mut managed: Vec<serde_json::Value> = files.iter().filter_map(|f| read(f)).collect();
        managed.extend(read(&claude.join("remote-settings.json")));
        let flags = args.and_then(Flags::of);
        if !all || flags.as_ref().is_none_or(|f| f.add_dir) {
            known.set(false);
        }
        let flag = match flags.as_ref().and_then(|f| f.settings.as_deref()) {
            None => None,
            Some(json) if json.trim_start().starts_with('{') => serde_json::from_str(json).ok().or_else(|| {
                known.set(false);
                None
            }),
            // A file, from where the session started: it couldn't have started without it.
            Some(file) => {
                let path = cwd.map_or_else(|| Path::new(file).to_path_buf(), |d| d.join(file));
                if !path.is_file() {
                    known.set(false);
                }
                read(&path)
            }
        };
        let sources = flags.and_then(|f| f.sources);
        let enabled = |source: &str| sources.as_ref().is_none_or(|s| s.iter().any(|x| x == source));
        let dir = cwd.map(|d| d.join(".claude"));
        let local = dir.as_ref().filter(|_| enabled("local")).and_then(|d| read(&d.join("settings.local.json")));
        let project = dir.as_ref().filter(|_| enabled("project")).and_then(|d| read(&d.join("settings.json")));
        let (user, without_user) = (read(&claude.join("settings.json")), !enabled("user"));
        for key in ["crossSessionInbound", "dialogExpiry"] {
            let mut said: Vec<&serde_json::Value> = managed.iter().filter_map(|v| v.get(key)).collect();
            said.dedup();
            if said.len() > 1 {
                known.set(false);
            }
        }
        Layers { managed, flag, local, project, user, without_user, known: known.get() }
    }

    /// Its `crossSessionInbound`, settled as Claude Code does (see [`settle`]), and where it is set.
    fn inbound(&self) -> Option<(&'static str, &'static str)> {
        let managed = self.managed.iter().map(Some).map(raw_inbound).find(|r| *r != Raw::Unset).unwrap_or(Raw::Unset);
        let repo = vec![raw_inbound(self.local.as_ref()), raw_inbound(self.project.as_ref())];
        let user = self.user.as_ref().filter(|_| !self.without_user);
        settle(managed, raw_inbound(self.flag.as_ref()), raw_inbound(user), repo)
    }

    /// Its `dialogExpiry`, as Claude Code 2.1 reads it: the first of its device's management, its `--settings` and its
    /// user's that sets it to a value it knows (one it doesn't know reads as unset), whatever `--setting-sources` says.
    /// Never the project's: they can't make a hold last more or less.
    fn expiry(&self) -> Option<&str> {
        let layers = self.managed.iter().chain([&self.flag, &self.user].into_iter().flatten());
        layers.filter_map(|v| v.get("dialogExpiry")?.as_str()).find(|e| ["60s", "5m", "10m", "never"].contains(e))
    }

    /// Whether Claude Code holds a message the daemon posts into a session in `mode` (see [`hold`]). Not all of them
    /// read, no deadline is given: one of the others may set another.
    fn hold(&self, mode: Option<&str>) -> Option<Hold> {
        let h = hold(mode, self.inbound().map(|(v, _)| v), self.expiry())?;
        Some(if self.known || h.refused() { h } else { Hold { expires: None, known: false, ..h } })
    }
}

/// What a Claude Code session's arguments say of the settings it reads, each flag by its own argument (a prompt that
/// mentions one is no flag): its `--settings` (the last one), the sources its `--setting-sources` names, and whether it
/// adds folders (`--add-dir`).
#[derive(Debug, Default, PartialEq)]
struct Flags {
    settings: Option<String>,
    sources: Option<Vec<String>>,
    add_dir: bool,
}

impl Flags {
    /// Read as Claude Code's command line parser does: an option that takes a value takes the argument after it,
    /// whatever it looks like (`--append-system-prompt --settings=…` appends that text), so it is skipped. `None`: what
    /// this can't make out (a source Claude Code doesn't know, a flag without its value), or a settings flag right after
    /// an option this doesn't know, whose value it may be.
    fn of(args: &[String]) -> Option<Flags> {
        let mut f = Flags::default();
        // The argument before was an option this doesn't know: it may take this one.
        let mut unknown = false;
        // The program.
        let mut i = 1;
        while i < args.len() {
            let (flag, inline) = match args[i].split_once('=') {
                Some((flag, v)) if flag.starts_with("--") => (flag, Some(v)),
                _ => (args[i].as_str(), None),
            };
            // What follows `--` is no flag.
            if flag == "--" {
                break;
            }
            if unknown && matches!(flag, "--settings" | "--setting-sources" | "--add-dir") {
                return None;
            }
            unknown = false;
            let value = |i: &mut usize| match inline {
                Some(v) => Some(v.to_string()),
                None => {
                    *i += 1;
                    args.get(*i).cloned()
                }
            };
            match flag {
                "--settings" => f.settings = Some(value(&mut i)?),
                "--setting-sources" => {
                    let names: Vec<String> = value(&mut i)?
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect();
                    if !names.iter().all(|s| matches!(s.as_str(), "user" | "project" | "local")) {
                        return None;
                    }
                    f.sources = Some(names);
                }
                "--add-dir" => {
                    f.add_dir = true;
                    value(&mut i);
                }
                _ if VALUED.contains(&flag) => {
                    value(&mut i);
                }
                _ if flag.starts_with("--") => unknown = inline.is_none() && !FLAGS.contains(&flag),
                // Short ones, maybe together (`-pc`): one that takes a value takes the rest of them, or (`-n`, with
                // nothing after it) the next argument.
                _ if flag.len() > 1 && flag.starts_with('-') => {
                    let letters = &flag[1..];
                    for (at, c) in letters.char_indices() {
                        match c {
                            'c' | 'h' | 'p' | 'v' => continue,
                            'n' if at + 1 == letters.len() => i += 1,
                            'n' | 'd' | 'r' | 'w' => {}
                            _ => unknown = true,
                        }
                        break;
                    }
                }
                // A prompt.
                _ => {}
            }
            i += 1;
        }
        Some(f)
    }
}

/// Claude Code's options that take the argument after them as their value, whatever it looks like (`<value>` and
/// `<values...>` in `claude --help` for 2.1; the more a list takes don't start with `-`).
const VALUED: &[&str] = &[
    "--agent",
    "--agents",
    "--allowedTools",
    "--allowed-tools",
    "--append-system-prompt",
    "--append-system-prompt-file",
    "--autocompact",
    "--betas",
    "--debug-file",
    "--disallowedTools",
    "--disallowed-tools",
    "--effort",
    "--environment",
    "--fallback-model",
    "--file",
    "--input-format",
    "--json-schema",
    "--max-budget-usd",
    "--mcp-config",
    "--model",
    "--name",
    "--output-format",
    "--permission-mode",
    "--permission-prompt-tool",
    "--permission-prompts",
    "--plugin-dir",
    "--plugin-url",
    "--remote-control-session-name-prefix",
    "--session-id",
    "--system-prompt",
    "--system-prompt-file",
    "--system-prompt-snapshot",
    "--tools",
];

/// Its options without a value, or with one they take only when it doesn't start with `-` (`[value]`).
const FLAGS: &[&str] = &[
    "--allow-dangerously-skip-permissions",
    "--ax-screen-reader",
    "--background",
    "--bare",
    "--bg",
    "--brief",
    "--chrome",
    "--cloud",
    "--continue",
    "--dangerously-skip-permissions",
    "--debug",
    "--desktop",
    "--disable-slash-commands",
    "--exclude-dynamic-system-prompt-sections",
    "--fork-session",
    "--forward-subagent-text",
    "--from-pr",
    "--help",
    "--ide",
    "--include-hook-events",
    "--include-partial-messages",
    "--no-chrome",
    "--no-session-persistence",
    "--print",
    "--prompt-suggestions",
    "--remote-control",
    "--replay-user-messages",
    "--restricted",
    "--resume",
    "--safe-mode",
    "--strict-mcp-config",
    "--teleport",
    "--tmux",
    "--verbose",
    "--version",
    "--worktree",
];

/// One settings file's `crossSessionInbound`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Raw {
    Unset,
    Known(&'static str),
    /// Set to something Claude Code doesn't know.
    Invalid,
}

fn raw_inbound(settings: Option<&serde_json::Value>) -> Raw {
    match settings.and_then(|v| v.get("crossSessionInbound")) {
        None => Raw::Unset,
        Some(v) => match v.as_str() {
            Some("accept") => Raw::Known("accept"),
            Some("hold") => Raw::Known("hold"),
            Some("refuse") => Raw::Known("refuse"),
            _ => Raw::Invalid,
        },
    }
}

const MANAGED: &str = "managed settings";
const FLAG: &str = "the session's --settings";
const USER: &str = "your Claude Code settings";
const REPO: &str = "the project's settings";

/// The managed, the session's own (`--settings`), the user's and the project's (local first) `crossSessionInbound`,
/// settled as Claude Code's own resolver does: the first of managed, the session's and the user's that sets it, then
/// tightened by each project file that is stricter (one as strict takes the credit, unless managed settings decided). A
/// value it doesn't know fails closed: in managed settings, to their strictest, `refuse`; elsewhere it counts as unset,
/// and while it is there nothing looser than `hold` applies.
fn settle(managed: Raw, flag: Raw, user: Raw, repo: Vec<Raw>) -> Option<(&'static str, &'static str)> {
    let rank = |v: &str| ["accept", "hold", "refuse"].iter().position(|k| *k == v).unwrap_or(2);
    let (mut value, mut from) = match (managed, flag, user) {
        (Raw::Known(v), ..) => (Some(v), MANAGED),
        (Raw::Invalid, ..) => (Some("refuse"), "managed settings (an unrecognized value)"),
        (Raw::Unset, Raw::Known(v), _) => (Some(v), FLAG),
        (Raw::Unset, _, Raw::Known(v)) => (Some(v), USER),
        _ => (None, USER),
    };
    let mut invalid = if flag == Raw::Invalid {
        Some("the session's --settings (an unrecognized value)")
    } else {
        (user == Raw::Invalid).then_some("your Claude Code settings (an unrecognized value)")
    };
    for r in repo {
        match r {
            Raw::Known(v) if rank(v) > rank(value.unwrap_or("accept")) => (value, from) = (Some(v), REPO),
            Raw::Known(v) if v != "accept" && value == Some(v) && from != MANAGED => from = REPO,
            Raw::Invalid => {
                invalid.get_or_insert("the project's settings (an unrecognized value)");
            }
            _ => {}
        }
    }
    if let Some(bad) = invalid
        && rank(value.unwrap_or("accept")) < rank("hold")
    {
        (value, from) = (Some("hold"), bad);
    }
    value.map(|v| (v, from))
}

fn hold(mode: Option<&str>, inbound: Option<&str>, expiry: Option<&str>) -> Option<Hold> {
    match inbound {
        Some("accept") => None,
        // An explicit hold keeps it until an `accept` applies: no deadline.
        Some("hold") => Some(Hold { expires: None, known: true, why: "its crossSessionInbound setting is `hold`" }),
        // The session takes no messages from other sessions: dropped at once.
        Some("refuse") => Some(Hold { expires: Some(std::time::Duration::ZERO), known: true, why: REFUSED }),
        _ if mode == Some("bypassPermissions") => {
            Some(Hold { expires: dialog_expiry(expiry), known: true, why: "the session skips permission prompts" })
        }
        _ => None,
    }
}

/// `dialogExpiry` (`60s`, `5m`, `10m`, or `never`); five minutes when it isn't set, or isn't one of those.
fn dialog_expiry(setting: Option<&str>) -> Option<std::time::Duration> {
    let secs = match setting {
        Some("never") => return None,
        Some("60s") => 60,
        Some("10m") => 600,
        _ => 300,
    };
    Some(std::time::Duration::from_secs(secs))
}

/// A deadline as `Hold::wait` says it (`5 minutes`, `60 seconds`; so a notice from any version does), as its person
/// reads it (`5 分钟`); `None` for other words.
pub fn wait_zh(wait: &str) -> Option<String> {
    let (n, unit) = wait.trim().split_once(' ')?;
    let n: u64 = n.parse().ok()?;
    match unit {
        "minute" | "minutes" => Some(format!("{n} 分钟")),
        "second" | "seconds" => Some(format!("{n} 秒")),
        _ => None,
    }
}

pub fn wait_en(wait: &str) -> Option<String> {
    let (n, unit) = wait.trim().split_once(' ')?;
    let n: u64 = n.parse().ok()?;
    match unit {
        "minute" | "minutes" => Some(if n == 1 { "1 minute".into() } else { format!("{n} minutes") }),
        "second" | "seconds" => Some(if n == 1 { "1 second".into() } else { format!("{n} seconds") }),
        _ => None,
    }
}

/// Why a session whose `crossSessionInbound` is `refuse` doesn't take a message.
pub const REFUSED: &str = "its crossSessionInbound setting is `refuse`, so it takes no messages from other sessions";

/// Where Claude Code reads managed settings (on Windows no longer `C:\ProgramData`, which it once did).
fn managed_settings_path() -> std::path::PathBuf {
    if cfg!(target_os = "macos") {
        std::path::PathBuf::from("/Library/Application Support/ClaudeCode/managed-settings.json")
    } else if cfg!(windows) {
        std::path::PathBuf::from(r"C:\Program Files\ClaudeCode\managed-settings.json")
    } else {
        std::path::PathBuf::from("/etc/claude-code/managed-settings.json")
    }
}

/// The files of its device's management settings Claude Code reads: `managed-settings.json`, then the JSON files of
/// `managed-settings.d` beside it, in order. With them, whether that is all it reads: not where a management profile
/// (macOS) or Windows' policies may say more.
fn managed_files() -> (Vec<std::path::PathBuf>, bool) {
    let file = managed_settings_path();
    let mut files = vec![file.clone()];
    if let Some(dir) = file.parent()
        && let Ok(entries) = std::fs::read_dir(dir.join("managed-settings.d"))
    {
        let mut more: Vec<_> =
            entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
        more.sort();
        files.extend(more);
    }
    let all = if cfg!(target_os = "macos") {
        let user = std::env::var("USER").unwrap_or_default();
        let profiles = [
            "/Library/Managed Preferences/com.anthropic.claudecode.plist".to_string(),
            format!("/Library/Managed Preferences/{user}/com.anthropic.claudecode.plist"),
        ];
        !profiles.iter().any(|p| Path::new(p).exists())
    } else {
        !cfg!(windows)
    };
    (files, all)
}

/// A settings file's JSON: `Some(None)` when it isn't there, `None` when it is but can't be read.
fn json_file(path: &Path) -> Option<Option<serde_json::Value>> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).ok().map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

/// The permission mode a session's transcript last records (Claude Code writes it with the session's entries).
fn permission_mode(transcript: &std::path::Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(transcript).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(2 << 20))).ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    // The first line may be cut by the seek; it just doesn't parse.
    tail.split(|&b| b == b'\n').rev().find_map(|line| {
        let v: serde_json::Value = serde_json::from_slice(line).ok()?;
        v.get("permissionMode")?.as_str().map(str::to_string)
    })
}

/// The messaging socket of a live session, by its id or process, and when the session started (ms), if it says.
pub fn socket_for(session_id: Option<&str>, pid: Option<u32>) -> Option<(ClaudeSocket, Option<i64>)> {
    let c = scan().into_iter().find(|c| {
        (session_id.is_some() && c.session_id.as_deref() == session_id) || (pid.is_some() && Some(c.pid) == pid)
    })?;
    let started = c.started_at;
    Some((ClaudeSocket { path: c.messaging_socket_path?.into(), token: peer_token(c.pid) }, started))
}

/// The token a session's messaging socket wants from its peers, which Claude Code asks for on Windows only. It
/// leaves it for them in `~/.claude/sessions/<pid>.<hash>.key`.
pub fn peer_token(pid: u32) -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    let prefix = format!("{pid}.");
    std::fs::read_dir(paths::claude_sessions()).ok()?.flatten().find_map(|e| {
        let name = e.file_name().into_string().ok()?;
        if !name.starts_with(&prefix) || !name.ends_with(".key") {
            return None;
        }
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok()?;
        v["peerToken"].as_str().map(str::to_string)
    })
}

/// What a Claude Code session was started allowed to do on its own (`--allowedTools`, `--disallowedTools`, `--tools`,
/// `--permission-mode`), from its process's arguments.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Limits {
    /// `--permission-mode` (`--dangerously-skip-permissions` is `bypassPermissions`).
    pub mode: Option<String>,
    /// The tools it may use without asking, when it was given a list (`--allowedTools`).
    pub allowed: Option<Vec<String>>,
    /// The built-in tools it has at all, when it was given a list (`--tools`; `default` is all of them): MCP servers'
    /// are not among them.
    pub builtin: Option<Vec<String>>,
    pub disallowed: Vec<String>,
}

impl Limits {
    /// Read from a session's arguments: the flags may take their values after `=` or as the arguments that follow
    /// (several, or one with commas).
    pub fn of(args: &[String]) -> Limits {
        let mut l = Limits::default();
        let mut i = 0;
        while i < args.len() {
            let (flag, inline) = match args[i].split_once('=') {
                Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
                _ => (args[i].as_str(), None),
            };
            let mut values = || -> Vec<String> {
                let mut taken: Vec<String> = inline.iter().cloned().collect();
                if taken.is_empty() {
                    while i + 1 < args.len() && !args[i + 1].starts_with('-') {
                        i += 1;
                        taken.push(args[i].clone());
                    }
                }
                taken.iter().flat_map(|v| tool_list(v)).collect()
            };
            match flag {
                "--allowedTools" | "--allowed-tools" => {
                    let v = values();
                    l.allowed.get_or_insert_with(Vec::new).extend(v);
                }
                "--tools" => {
                    let v = values();
                    if v != ["default"] {
                        l.builtin.get_or_insert_with(Vec::new).extend(v);
                    }
                }
                "--disallowedTools" | "--disallowed-tools" => {
                    let v = values();
                    l.disallowed.extend(v);
                }
                "--permission-mode" => l.mode = values().into_iter().next().or(l.mode),
                "--dangerously-skip-permissions" => l.mode = Some("bypassPermissions".into()),
                _ => {}
            }
            i += 1;
        }
        l
    }

    /// Whether it can answer a message by itself: with Reason Network's tools (`tools`: it has them, through its own
    /// `reason-network mcp`), or by running `reason-network send` in its shell, unless its flags keep it from both. A
    /// list of tools it may use without asking that has neither leaves its user to approve a reply (in `auto` mode, its
    /// classifier), and nobody may be there to.
    pub fn can_reply(&self, tools: bool) -> bool {
        let ours = |t: &str| t == "mcp__reason-network" || t.starts_with("mcp__reason-network__");
        let command = |t: &str| t == "Bash" || t == "Bash(*)" || t.starts_with("Bash(reason-network");
        let unasked = |is: &dyn Fn(&str) -> bool| {
            self.mode.as_deref() == Some("bypassPermissions")
                || self.allowed.as_ref().is_none_or(|a| a.iter().any(|t| is(t)))
        };
        if self.mode.as_deref() == Some("plan") {
            return false;
        }
        let with_tools = tools && !self.disallowed.iter().any(|t| ours(t)) && unasked(&ours);
        let shell = self.builtin.as_ref().is_none_or(|b| b.iter().any(|t| t == "Bash"));
        let with_shell = shell && !self.disallowed.iter().any(|t| command(t)) && unasked(&command);
        with_tools || with_shell
    }

    /// For the model picking a session: what it is limited to, if it is.
    pub fn summary(&self) -> Option<String> {
        let list = |tools: &[String]| {
            let mut shown: Vec<&str> = tools.iter().take(6).map(String::as_str).collect();
            if tools.len() > shown.len() {
                shown.push("…");
            }
            if shown.is_empty() { "none".to_string() } else { shown.join(", ") }
        };
        let mut s = match (&self.allowed, &self.builtin) {
            _ if self.mode.as_deref() == Some("plan") => "it only plans (--permission-mode plan)".to_string(),
            (Some(a), _) if self.mode.as_deref() != Some("bypassPermissions") => {
                format!("its tools are limited to {}", list(a))
            }
            (_, Some(b)) => format!("its built-in tools are {}", list(b)),
            _ if !self.disallowed.is_empty() => String::new(),
            _ => return None,
        };
        if !self.disallowed.is_empty() {
            let not = format!("{} not allowed", self.disallowed.join(", "));
            s = if s.is_empty() { not } else { format!("{s} ({not})") };
        }
        Some(s)
    }
}

/// `Read,Grep,Bash(git diff:*)` or `Read Grep` as tools: split at commas and spaces outside parentheses.
fn tool_list(v: &str) -> Vec<String> {
    let (mut out, mut cur, mut depth) = (Vec::new(), String::new(), 0usize);
    for ch in v.chars() {
        match ch {
            '(' => {
                depth += 1;
                cur.push(ch);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                cur.push(ch);
            }
            ',' | ' ' if depth == 0 => {
                if !cur.trim().is_empty() {
                    out.push(cur.trim().to_string());
                }
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Claude's desktop app runs short queries of its own (a folder's commands and agents), each in the registry for a
    /// few seconds under a new session id: they are not sessions anyone talks to. Its conversations carry its id for
    /// them; a session from the terminal or an SDK is never taken for one.
    #[test]
    fn the_desktop_apps_own_queries_are_not_sessions() {
        let now = 1_000_000_000;
        let session = |v: serde_json::Value| -> ClaudeSession { serde_json::from_value(v).unwrap() };
        // As the app's query writes it (engine 2.1.308).
        let query = session(serde_json::json!({
            "pid": 1, "sessionId": "q", "cwd": "/w", "startedAt": now - 3_000, "kind": "interactive",
            "entrypoint": "claude-desktop", "nameSource": "derived"
        }));
        assert!(query.is_desktop_query(now));
        assert!(session(serde_json::json!({"pid": 1, "entrypoint": "claude-desktop"})).is_desktop_query(now));
        // One of its conversations.
        let chat = session(serde_json::json!({
            "pid": 2, "sessionId": "c", "cwd": "/w", "startedAt": now - 3_000, "entrypoint": "claude-desktop",
            "hostSessionId": "local_7a6b1d2e-0000-4000-8000-00000000abcd"
        }));
        assert!(!chat.is_desktop_query(now));
        // Running longer than any query may: a conversation, from an engine that doesn't say.
        assert!(!query.is_desktop_query(now + DESKTOP_QUERY_MAX_MS));
        // Not the app's.
        for entrypoint in [serde_json::json!("cli"), serde_json::json!("sdk-ts"), serde_json::Value::Null] {
            let s = session(serde_json::json!({"pid": 3, "startedAt": now - 3_000, "entrypoint": entrypoint}));
            assert!(!s.is_desktop_query(now));
        }
        // By its process, as its reason-network server registers it: its registry entry says.
        let dir = std::env::temp_dir().join(format!("rn-desktop-query-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("1.json"),
            serde_json::to_string(&serde_json::json!({
                "pid": 1, "sessionId": "q", "startedAt": now - 3_000, "entrypoint": "claude-desktop"
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.join("2.json"),
            serde_json::to_string(&serde_json::json!({
                "pid": 2, "sessionId": "c", "startedAt": now - 3_000, "entrypoint": "claude-desktop",
                "hostSessionId": "local_7a6b1d2e-0000-4000-8000-00000000abcd"
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(desktop_query_in(&dir, 1, now));
        assert!(!desktop_query_in(&dir, 2, now) && !desktop_query_in(&dir, 3, now));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The flags a Claude Code session was started with say whether it can answer by itself.
    #[test]
    fn a_session_whose_tools_are_limited_cant_reply() {
        let args = |a: &[&str]| -> Vec<String> { a.iter().map(|s| s.to_string()).collect() };
        // As a reviewer is started: reading and a few read-only commands, no edits.
        let reviewer = Limits::of(&args(&[
            "/Users/alex/.local/bin/claude",
            "--permission-mode",
            "auto",
            "--allowedTools",
            "Read,Grep,Glob,Bash(printf:*),Bash(gh pr view:*),Bash(git diff:*),Bash(git log:*)",
            "--disallowedTools",
            "Edit",
            "Write",
            "--append-system-prompt",
            "review",
        ]));
        assert_eq!(reviewer.mode.as_deref(), Some("auto"));
        assert_eq!(reviewer.allowed.as_ref().unwrap().len(), 7);
        assert_eq!(reviewer.allowed.as_ref().unwrap()[4], "Bash(gh pr view:*)");
        assert_eq!(reviewer.disallowed, ["Edit", "Write"]);
        assert!(!reviewer.can_reply(true) && !reviewer.can_reply(false));
        assert_eq!(
            reviewer.summary().unwrap(),
            "its tools are limited to Read, Grep, Glob, Bash(printf:*), Bash(gh pr view:*), Bash(git diff:*), … \
             (Edit, Write not allowed)"
        );
        // A list that lets it run any command, or `reason-network`, or none at all: it can, with Reason Network's tools
        // or without.
        for ok in [
            &["claude", "--allowedTools", "Read,Bash"][..],
            &["claude", "--allowedTools", "Read", "Bash(reason-network send:*)"][..],
            &["claude", "--permission-mode", "bypassPermissions", "--allowedTools", "Read"][..],
            &["claude", "--dangerously-skip-permissions"][..],
            &["claude", "--resume", "abc"][..],
        ] {
            let l = Limits::of(&args(ok));
            assert!(l.can_reply(true) && l.can_reply(false), "{ok:?}");
        }
        assert!(Limits::of(&args(&["claude", "--resume", "abc"])).summary().is_none());
        // Reason Network's tools on its list: only if it has them.
        for tools in [
            &["claude", "--allowedTools=Read,mcp__reason-network__send_message"][..],
            &["claude", "--allowed-tools", "Read", "mcp__reason-network"][..],
        ] {
            let l = Limits::of(&args(tools));
            assert!(l.can_reply(true) && !l.can_reply(false), "{tools:?}");
        }
        // Kept from them, or from commands, or only planning.
        let denied = Limits::of(&args(&["claude", "--disallowedTools", "mcp__reason-network"]));
        assert!(denied.can_reply(true), "it still runs commands, asking");
        let denied = Limits::of(&args(&["claude", "--disallowedTools", "mcp__reason-network,Bash"]));
        assert!(!denied.can_reply(true));
        assert!(!Limits::of(&args(&["claude", "--permission-mode", "plan"])).can_reply(true));
        // As an SDK host starts it: the default tools, its prompts answered by the host.
        let hosted = Limits::of(&args(&[
            "claude",
            "--output-format",
            "stream-json",
            "--permission-prompt-tool",
            "stdio",
            "--tools",
            "default",
            "--permission-mode",
            "default",
            "--allow-dangerously-skip-permissions",
        ]));
        assert!(hosted.can_reply(false) && hosted.builtin.is_none() && hosted.summary().is_none());
        // Built-in tools without a shell: only with Reason Network's own.
        let no_shell = Limits::of(&args(&["claude", "--tools", "Read,Grep"]));
        assert!(no_shell.can_reply(true) && !no_shell.can_reply(false));
        assert_eq!(no_shell.summary().as_deref(), Some("its built-in tools are Read, Grep"));
        assert_eq!(
            Limits::of(&args(&["claude", "--tools", ""])).summary().as_deref(),
            Some("its built-in tools are none")
        );
    }

    #[test]
    fn cross_session_inbound_is_settled_as_claude_code_settles_it() {
        use Raw::{Invalid, Known, Unset};
        let (accept, hold, refuse) = (Known("accept"), Known("hold"), Known("refuse"));
        // Without settings of the session's own.
        let settle = |managed, user, repo| settle(managed, Unset, user, repo);
        assert_eq!(settle(Unset, Unset, vec![]), None, "not set");
        assert_eq!(settle(Unset, accept, vec![]), Some(("accept", USER)));
        // Managed settings start it, ahead of the user's; the project tightens either.
        assert_eq!(settle(accept, hold, vec![]), Some(("accept", MANAGED)));
        assert_eq!(settle(accept, Unset, vec![refuse]), Some(("refuse", REPO)), "managed accept, project refuse");
        assert_eq!(settle(Unset, accept, vec![hold]), Some(("hold", REPO)));
        assert_eq!(settle(Unset, refuse, vec![hold]), Some(("refuse", USER)), "never loosened");
        assert_eq!(settle(Unset, Unset, vec![accept]), None, "a project can't loosen anything");
        assert_eq!(settle(Unset, Unset, vec![hold, refuse]), Some(("refuse", REPO)));
        // As strict as what decided: the project takes the credit, unless managed settings decided.
        assert_eq!(settle(Unset, hold, vec![hold]), Some(("hold", REPO)));
        assert_eq!(settle(hold, Unset, vec![hold]), Some(("hold", MANAGED)));
        // Unrecognized values fail closed, and say where they are.
        let bad_managed = "managed settings (an unrecognized value)";
        let bad_user = "your Claude Code settings (an unrecognized value)";
        let bad_project = "the project's settings (an unrecognized value)";
        assert_eq!(settle(Invalid, accept, vec![]), Some(("refuse", bad_managed)));
        assert_eq!(settle(Unset, Invalid, vec![]), Some(("hold", bad_user)));
        assert_eq!(settle(accept, Invalid, vec![]), Some(("hold", bad_user)), "at least hold while it is there");
        assert_eq!(settle(Unset, accept, vec![Invalid]), Some(("hold", bad_project)));
        assert_eq!(settle(Unset, Invalid, vec![refuse]), Some(("refuse", REPO)), "stricter than hold stays");
        let raw = |v: serde_json::Value| raw_inbound(Some(&serde_json::json!({ "crossSessionInbound": v })));
        assert_eq!((raw("refuse".into()), raw("yes".into()), raw(true.into())), (refuse, Invalid, Invalid));
        assert_eq!(raw_inbound(Some(&serde_json::json!({}))), Unset);
        // The session's own --settings: over the user's, under managed settings, tightened by the project's.
        let settle = super::settle;
        assert_eq!(settle(Unset, accept, hold, vec![]), Some(("accept", FLAG)));
        assert_eq!(settle(hold, accept, Unset, vec![]), Some(("hold", MANAGED)));
        assert_eq!(settle(Unset, accept, Unset, vec![hold]), Some(("hold", REPO)));
        let bad_flag = "the session's --settings (an unrecognized value)";
        assert_eq!(settle(Unset, Invalid, accept, vec![]), Some(("hold", bad_flag)));
    }

    #[test]
    fn managed_settings_are_read_where_claude_code_reads_them() {
        let want = if cfg!(target_os = "macos") {
            "/Library/Application Support/ClaudeCode/managed-settings.json"
        } else if cfg!(windows) {
            r"C:\Program Files\ClaudeCode\managed-settings.json"
        } else {
            "/etc/claude-code/managed-settings.json"
        };
        assert_eq!(managed_settings_path(), std::path::PathBuf::from(want));
    }

    #[test]
    fn a_session_set_to_refuse_drops_it_at_once_and_says_so() {
        let refused = hold(Some("bypassPermissions"), Some("refuse"), Some("10m")).unwrap();
        assert!(refused.refused());
        assert!(
            refused.note().starts_with("refused by Claude Code: its crossSessionInbound setting is `refuse`"),
            "{}",
            refused.note()
        );
        assert!(hold(Some("default"), Some("refuse"), None).unwrap().refused(), "whatever the mode");
        assert!(!hold(Some("bypassPermissions"), None, None).unwrap().refused());
    }

    #[test]
    fn held_when_the_session_skips_prompts_or_the_setting_holds_and_dropped_at_the_dialog_deadline() {
        let five = Some(std::time::Duration::from_secs(300));
        let skips = hold(Some("bypassPermissions"), None, None).unwrap();
        assert_eq!(skips.expires, five);
        assert_eq!(skips.wait().as_deref(), Some("5 minutes"));
        assert!(
            skips.note().contains("within 5 minutes, Claude Code drops it, and you get a message"),
            "{}",
            skips.note()
        );
        assert!(hold(Some("bypassPermissions"), Some("accept"), None).is_none());
        assert!(hold(Some("auto"), None, None).is_none());
        assert!(hold(None, None, None).is_none());
        // `dialogExpiry`: its values, and five minutes for anything else.
        let wait = |e: &str| hold(Some("bypassPermissions"), None, Some(e)).unwrap().wait();
        assert_eq!(wait("60s").as_deref(), Some("1 minute"));
        assert_eq!(wait("10m").as_deref(), Some("10 minutes"));
        assert_eq!(wait("2h").as_deref(), Some("5 minutes"));
        assert_eq!(wait("never"), None);
        // An explicit hold holds whatever the mode, until approved.
        let held = hold(Some("default"), Some("hold"), Some("60s")).unwrap();
        assert_eq!(held.expires, None);
        assert!(held.note().ends_with("it waits there until they approve it"), "{}", held.note());
    }

    #[test]
    fn a_hold_lasts_as_long_as_all_the_sessions_settings_say_or_isnt_known() {
        use serde_json::json;
        let secs = |l: &Layers| {
            l.hold(Some("bypassPermissions")).map(|h| (h.expires.map(|d| d.as_secs()), h.known, h.refused()))
        };
        let mut l = Layers { known: true, ..Default::default() };
        // Nothing set anywhere: Claude Code's five minutes.
        assert_eq!(secs(&l), Some((Some(300), true, false)));
        l.user = Some(json!({ "dialogExpiry": "60s" }));
        assert_eq!(secs(&l), Some((Some(60), true, false)));
        // Not the project's: Claude Code reads it from its device's, the session's and the user's only.
        (l.project, l.local) = (Some(json!({ "dialogExpiry": "10m" })), Some(json!({ "dialogExpiry": "never" })));
        assert_eq!(secs(&l), Some((Some(60), true, false)));
        // Whatever --setting-sources says.
        l.without_user = true;
        assert_eq!(secs(&l), Some((Some(60), true, false)));
        // The session's --settings over the user's (one it doesn't know reads as unset); its device's over all.
        l.flag = Some(json!({ "dialogExpiry": "2h" }));
        assert_eq!(secs(&l), Some((Some(60), true, false)));
        l.flag = Some(json!({ "dialogExpiry": "10m" }));
        assert_eq!(secs(&l), Some((Some(600), true, false)));
        l.managed = vec![json!({ "dialogExpiry": "never" })];
        assert_eq!(secs(&l), Some((None, true, false)));
        // Its --settings hold messages until approved, the user's say nothing: no deadline at all.
        let l = Layers { known: true, flag: Some(json!({ "crossSessionInbound": "hold" })), ..Default::default() };
        assert_eq!(secs(&l), Some((None, true, false)));
        // Not all read: held or refused as those that were say, with no deadline.
        let l = Layers { user: Some(json!({ "dialogExpiry": "60s" })), ..Default::default() };
        assert_eq!(secs(&l), Some((None, false, false)));
        let l = Layers { user: Some(json!({ "crossSessionInbound": "refuse" })), ..Default::default() };
        assert_eq!(secs(&l), Some((Some(0), true, true)));
        // Its record says it holds it: as its settings say, or (not all read, or they say it wouldn't) not known how
        // long.
        let h = held("… this session bypasses prompts.", None, None);
        assert_eq!((h.expires, h.known, h.why), (None, false, "the session skips permission prompts"));
        assert!(
            h.note().ends_with("how long isn't known: not all of the session's settings could be read"),
            "{}",
            h.note()
        );
    }

    #[test]
    fn a_sessions_own_settings_are_read_from_its_arguments_one_by_one() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(Flags::of(&args(&["claude", "-n", "web"])), Some(Flags::default()));
        // A prompt that mentions --settings is no flag; the last --settings counts, with `=` or after it.
        let f = Flags::of(&args(&[
            "claude",
            r#"explain --settings {"dialogExpiry":"60s"}"#,
            "--settings",
            "first.json",
            r#"--settings={"dialogExpiry":"10m"}"#,
        ]))
        .unwrap();
        assert_eq!(f.settings.as_deref(), Some(r#"{"dialogExpiry":"10m"}"#));
        let f = Flags::of(&args(&["claude", "--settings", "my settings.json", "--setting-sources", "user, local"]));
        let f = f.unwrap();
        assert_eq!(f.settings.as_deref(), Some("my settings.json"), "a path with a space is one argument");
        assert_eq!(f.sources, Some(vec!["user".to_string(), "local".to_string()]));
        // After `--`, a prompt.
        assert_eq!(Flags::of(&args(&["claude", "--", "--settings", "x.json"])), Some(Flags::default()));
        // An option's value is its value, whatever it looks like: here, the text to append to the system prompt.
        let ten = r#"{"dialogExpiry":"10m"}"#;
        let f = Flags::of(&args(&[
            "claude",
            "--settings",
            ten,
            "--append-system-prompt",
            r#"--settings={"dialogExpiry":"60s"}"#,
        ]));
        assert_eq!(f.unwrap().settings.as_deref(), Some(ten));
        for name in [&["-n", "--settings=x.json"][..], &["-pn", "--settings=x.json"], &["--name", "--settings"]] {
            let f = Flags::of(&args(&[&["claude", "--settings", ten][..], name].concat())).unwrap();
            assert_eq!(f.settings.as_deref(), Some(ten), "{name:?}: a session's name");
        }
        let tools = Flags::of(&args(&["claude", "--allowedTools", "--settings=x.json", "--settings", ten])).unwrap();
        assert_eq!(tools.settings.as_deref(), Some(ten));
        // One whose value is optional takes none that starts with `-`.
        let debug = Flags::of(&args(&["claude", "--debug", "--settings", ten, "-d", "--settings", "x.json"])).unwrap();
        assert_eq!(debug.settings.as_deref(), Some("x.json"));
        // After an option it doesn't know, which may take it: not known. With its value after `=`, it takes none.
        assert_eq!(Flags::of(&args(&["claude", "--some-new-flag", "--settings", ten])), None);
        assert_eq!(Flags::of(&args(&["claude", "-x", "--settings", ten])), None);
        let inline = Flags::of(&args(&["claude", "--some-new-flag=1", "--settings", ten])).unwrap();
        assert_eq!(inline.settings.as_deref(), Some(ten));
        // What it can't make out.
        assert_eq!(Flags::of(&args(&["claude", "--setting-sources", "user,policy"])), None);
        assert_eq!(Flags::of(&args(&["claude", "--settings"])), None);
        assert!(Flags::of(&args(&["claude", "--add-dir", "../other"])).unwrap().add_dir);

        let dir = std::env::temp_dir().join(format!("reason-network-layers-{}", std::process::id()));
        let (claude, project) = (dir.join("claude"), dir.join("project"));
        std::fs::create_dir_all(project.join(".claude")).unwrap();
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::write(claude.join("settings.json"), r#"{"dialogExpiry":"10m"}"#).unwrap();
        std::fs::write(project.join(".claude/settings.json"), r#"{"dialogExpiry":"60s"}"#).unwrap();
        std::fs::write(project.join("my settings.json"), r#"{"dialogExpiry":"never"}"#).unwrap();
        let layers = |a: &[&str]| Layers::read(Some(&args(a)), Some(&project), &claude);
        let expiry = |l: &Layers| l.hold(Some("bypassPermissions")).map(|h| (h.expires.map(|d| d.as_secs()), h.known));
        let ten = if managed_files().1 { Some((Some(600), true)) } else { Some((None, false)) };
        assert_eq!(expiry(&layers(&["claude"])), ten, "the user's 10 minutes; the project's minute isn't read");
        // Only the sources it names, for crossSessionInbound.
        let user_only = layers(&["claude", "--setting-sources", "user"]);
        assert!(user_only.project.is_none() && !user_only.without_user);
        assert_eq!(expiry(&user_only), ten);
        std::fs::write(claude.join("settings.json"), r#"{"crossSessionInbound":"hold"}"#).unwrap();
        assert_eq!(layers(&["claude"]).inbound(), Some(("hold", USER)));
        let none = layers(&["claude", "--setting-sources", "project,local"]);
        assert!(none.without_user && none.project.is_some());
        assert_eq!(none.inbound(), None, "the user's left out");
        // Its --settings file, from where it started, path and all.
        let own = layers(&["claude", "explain --settings {}", "--settings", "my settings.json"]);
        assert_eq!(own.flag, Some(serde_json::json!({ "dialogExpiry": "never" })));
        // What can't be made out isn't known.
        assert!(!layers(&["claude", "--settings", "missing.json"]).known);
        assert!(!layers(&["claude", "--settings", "{broken"]).known);
        assert!(!layers(&["claude", "--setting-sources", "everything"]).known);
        assert!(!layers(&["claude", "--add-dir", "../other"]).known);
        assert!(!Layers::read(None, Some(&project), &claude).known, "its arguments not read");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What `claude --desktop` said in `script`'s terminal, as its person reads it: its last line, with the terminal's
    /// echo of the input's end and its escape sequences gone.
    #[test]
    fn what_the_cli_said_in_a_terminal_is_its_last_line() {
        let out = b"^D\x08\x08\x1b[?25lNo session found with ID x. Run `claude --resume`.\r\n\x1b[?25h";
        assert_eq!(terminal_said(out, crate::i18n::Lang::Zh), "No session found with ID x. Run `claude --resume`.");
        assert_eq!(terminal_said(b"Opening\r\n  \r\n\x1b]0;t\x07", crate::i18n::Lang::Zh), "Opening");
        assert_eq!(terminal_said(b"\x1b[?25h", crate::i18n::Lang::Zh), "没有输出");
        assert_eq!(terminal_said(b"\x1b[?25h", crate::i18n::Lang::En), "no output");
    }

    #[test]
    fn the_last_permission_mode_in_the_transcript_counts() {
        let dir = std::env::temp_dir().join(format!("reason-network-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.jsonl");
        let lines = [
            r#"{"type":"user","permissionMode":"bypassPermissions","message":"a"}"#,
            r#"{"type":"assistant","message":"no mode here"}"#,
            r#"{"type":"permission-mode","permissionMode":"auto"}"#,
            r#"{"type":"assistant","message":"still no mode"}"#,
        ];
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        assert_eq!(permission_mode(&path).as_deref(), Some("auto"));
        std::fs::write(&path, "not json\n{\"type\":\"user\"}\n").unwrap();
        assert_eq!(permission_mode(&path), None, "no mode recorded");
        assert_eq!(permission_mode(&dir.join("missing.jsonl")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
