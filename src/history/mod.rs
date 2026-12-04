//! A project's history: what its Codex, Claude Code, and AGY sessions said and did, in its main checkout and in every git
//! worktree of it (removed ones too), finished sessions included, read from what those agents record anyway. For a
//! session answering a teammate, and for Lead, to look up what was done; read only, one project at a time, with
//! secrets masked (`redact`).
//!
//! Each agent's files are read by its own adapter (`codex`, `claude`, `agy`) into the same entries: what the person
//! asked, what the agent answered, a line per tool call, summaries a compaction left, and messages from teammates,
//! which are only what someone said (`Role::Relayed`), not a fact about the project. What was read is kept in Reason
//! Network's state folder (`cache`), so a later look reads only what was appended since. `query` answers the four
//! questions: an overview, the sessions, a search, and reading on from a place.

mod agy;
mod cache;
mod claude;
pub mod cli;
mod codex;
mod query;
mod redact;
pub(crate) use redact::redact;
mod scope;

pub use query::{History, Via};
pub use scope::{Scope, remember_worktrees};

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The agent whose session it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tool {
    Codex,
    Claude,
    Agy,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Tool::Codex => "codex",
            Tool::Claude => "claude",
            Tool::Agy => "agy",
        }
    }

    pub fn shown(self) -> &'static str {
        match self {
            Tool::Codex => "Codex",
            Tool::Claude => "Claude Code",
            Tool::Agy => "AGY",
        }
    }
}

/// Who said an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The person working in the session.
    User,
    /// Its agent's answer.
    Assistant,
    /// A tool call the agent made, in one line.
    Tool,
    /// A teammate's message that reached the session (Reason Network mail): what they said, quoted; not a fact about
    /// the project.
    Relayed,
    /// What the agent kept of the conversation before it compacted it.
    Summary,
}

/// One entry of a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// When (ms), if the record says.
    #[serde(rename = "t", default, skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
    #[serde(rename = "r")]
    pub role: Role,
    #[serde(rename = "x")]
    pub text: String,
    /// The line of the agent's file it is on, counting from 1.
    #[serde(rename = "l")]
    pub line: u64,
    /// Said in a subagent's side conversation kept in the session's own file.
    #[serde(rename = "s", default, skip_serializing_if = "std::ops::Not::not")]
    pub sidechain: bool,
}

/// What a session's file says of the session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Meta {
    pub id: Option<String>,
    /// The folder it was started in.
    pub cwd: Option<String>,
    /// The branch checked out, as the agent last noted it.
    pub branch: Option<String>,
    /// Its title: one its person gave, else the agent's own.
    pub title: Option<String>,
    /// Whether its person named it (that title wins over the agent's).
    pub named: bool,
    /// The first thing it was asked, for a title when it has none.
    pub first: Option<String>,
    /// Started by Reason Network to answer a teammate (`RECEPTION_MARKERS`): what it says restates the project.
    pub reception: bool,
    /// A subagent's session: the session that started it.
    pub parent: Option<String>,
    /// What started it (Codex's `originator`: `codex_exec`, `codex-tui`, …).
    pub originator: Option<String>,
    pub started: Option<i64>,
    pub last: Option<i64>,
    /// The latest of what its person asked and of what its agent answered (clipped), for the overview.
    pub last_ask: Option<(i64, String)>,
    pub last_answer: Option<(i64, String)>,
    /// Entries so far.
    pub entries: u64,
}

/// How the first prompt of a session started here for a teammate's message begins (`daemon::spawn`). A
/// session that began so is a reception session: what it says answers a teammate from the project's history, so it
/// is no new fact about the project.
pub const RECEPTION_MARKERS: &[&str] = &[
    concat!(crate::brand!(), " started this session"),
    concat!(crate::brand!(), " resumed this session"),
    "Reason Network started this session",
    "Reason Network resumed this session",
];

/// Whether `prompt`, a session's first, is a reception's: as started here (`RECEPTION_MARKERS` / `brand`), or the
/// teammate's message alone, as its person reads it there (`render::reception_letter`).
fn reception_first(prompt: &str) -> bool {
    let _ = RECEPTION_MARKERS;
    crate::brand::is_reception_first(prompt)
}

/// What a reception session answers, from its first prompt: `answering bob/web: <the message's first line>`.
fn answering(prompt: &str) -> Option<String> {
    if let Some(rest) = crate::brand::strip_bubble_head(crate::render::past_hidden_ids(prompt.trim_start())) {
        let mut lines = rest.lines();
        // Who wrote it: the header's rest, an id after it as headers had them once.
        let head = lines.next()?.trim();
        let ulid = |id: &str| id.len() == 26 && id.chars().all(|c| c.is_ascii_alphanumeric());
        let from = head.rsplit_once(" · ").filter(|(_, id)| ulid(id)).map_or(head, |(from, _)| from).trim();
        // Past the rule under the header.
        let said = lines.map(str::trim).find(|l| !l.is_empty() && *l != "---").unwrap_or_default();
        return Some(format!("answering {from}: {said}"));
    }
    let rest = crate::brand::after_mail_head(prompt)?;
    let mut lines = rest.lines();
    let from = lines.next()?.split(" · ").next()?.trim();
    let said = lines.find_map(|l| l.strip_prefix("> ")).unwrap_or_default();
    Some(format!("answering {from}: {said}"))
}

/// Whether `text` is a teammate's message as handed to a session.
fn relayed(text: &str) -> bool {
    crate::brand::contains_mail_or_bubble_head(text) || text.contains("<reason-message")
}

/// The most of an entry kept: a pasted log can be megabytes.
const ENTRY_MAX: usize = 32 * 1024;
const LAST_MAX: usize = 600;

/// An entry as it is kept: its secrets masked first, so that nothing kept, searched or shown has them (a search on the
/// text as written would let a secret be found out a character at a time), then cut to `ENTRY_MAX`.
fn entry(at: Option<i64>, role: Role, text: &str, line: u64, sidechain: bool) -> Entry {
    Entry { at, role, text: clip(&redact::redact(text), ENTRY_MAX).0, line, sidechain }
}

/// `text` cut at `max` bytes (at a character), with `…` where it was cut.
fn clip(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_string(), false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (format!("{}…", &text[..end]), true)
}

impl Meta {
    /// Takes the session's next entry, `whole` as its file has it, before it was cut to what is kept (`entry`): what
    /// tells a reception's first message apart may come after that.
    fn took(&mut self, e: &Entry, whole: &str) {
        self.entries += 1;
        if let Some(at) = e.at {
            self.started = Some(self.started.map_or(at, |s| s.min(at)));
            self.last = Some(self.last.map_or(at, |l| l.max(at)));
        }
        let at = e.at.or(self.last).unwrap_or(0);
        match e.role {
            Role::User | Role::Relayed if !e.sidechain => {
                if self.first.is_none() {
                    self.reception = reception_first(whole);
                    let first = if self.reception { answering(&e.text) } else { None };
                    self.first = Some(crate::util::one_line(&first.unwrap_or_else(|| e.text.clone()), 200));
                }
                self.last_ask = Some((at, clip(&e.text, LAST_MAX).0));
            }
            Role::Assistant if !e.sidechain => self.last_answer = Some((at, clip(&e.text, LAST_MAX).0)),
            _ => {}
        }
    }

    /// Its title, or what it was first asked.
    fn shown_title(&self) -> Option<String> {
        self.title.clone().or_else(|| self.first.clone()).map(|t| crate::util::one_line(&t, 100))
    }
}

/// The folder an agent's session was started in, as its own file says (`agent` as Reason Network names it, `id` its
/// session or thread): where its history tools look, wherever its shell has gone since.
pub fn session_folder(agent: &str, id: &str) -> Option<String> {
    if agent == crate::hosts::agent::AGY {
        return crate::hosts::agy::folder_in(&crate::hosts::agy::data_dirs(), id);
    }
    let tool = match agent {
        "codex" => Tool::Codex,
        crate::hosts::agent::CLAUDE_CODE => Tool::Claude,
        _ => return None,
    };
    let path = crate::hosts::seen::transcript(agent, id)?;
    cache::folder_of(&cache::Source { path, tool, parent: None, id: None, cwd: None, title: None })
}

/// Where the histories are, and where what was read of them is kept.
#[derive(Debug, Clone)]
pub struct Roots {
    /// `$CODEX_HOME`, `~/.codex`.
    pub codex: PathBuf,
    /// `$CLAUDE_CONFIG_DIR`, `~/.claude`.
    pub claude: PathBuf,
    /// `~/.gemini/antigravity`, `~/.gemini/antigravity-cli`.
    pub agy: Vec<PathBuf>,
    /// Reason Network's own: `history` in its state folder.
    pub state: PathBuf,
}

impl Roots {
    /// This machine's, as the environment says. Never in a test: a test reads the histories it made, in folders of its
    /// own, not its person's (and keeps no cache in their state folder).
    pub fn here() -> Roots {
        #[cfg(test)]
        panic!("history::Roots::here() in a test: give it Roots in a temporary folder");
        #[cfg(not(test))]
        Roots {
            codex: crate::hosts::codex::home(),
            claude: crate::paths::claude_dir(),
            agy: crate::paths::agy_data_dirs().to_vec(),
            state: crate::paths::home().join("history"),
        }
    }
}

/// Writes `path` whole or not at all: another process may be reading it.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// A tool call in a line: its name and what it was given, the part that says most (a command, a file, a pattern).
fn tool_line(name: &str, args: &serde_json::Value) -> String {
    use serde_json::Value;
    let said = match args {
        Value::Object(o) => {
            ["command", "cmd", "file_path", "path", "pattern", "url", "query", "description", "prompt", "subject"]
                .iter()
                .find_map(|k| match o.get(*k) {
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(Value::Array(a)) if a.iter().all(Value::is_string) => {
                        Some(a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
                    }
                    _ => None,
                })
                .unwrap_or_else(|| args.to_string())
        }
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    };
    // Masked before it is cut: a secret cut short no longer looks like one.
    let said = crate::util::one_line(&redact::redact(&said), 240);
    if said.is_empty() { name.to_string() } else { format!("{name}: {said}") }
}

/// Text that isn't anyone's words but what an agent put in front of its model: `<environment_context>…`,
/// `<system-reminder>…`, AGENTS.md. A tag that closes at the end of the text, unless it is a teammate's message.
fn injected(text: &str) -> bool {
    let t = text.trim();
    if t.starts_with("# AGENTS.md instructions") || t.starts_with("<INSTRUCTIONS>") {
        return true;
    }
    let Some(rest) = t.strip_prefix('<') else { return false };
    let tag: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
    !tag.is_empty() && tag != "reason-message" && t.ends_with(&format!("</{tag}>"))
}

/// `text` without the `<system-reminder>` blocks an agent added to it.
fn without_reminders(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(a) = rest.find("<system-reminder>") {
        out.push_str(&rest[..a]);
        rest = match rest[a..].find("</system-reminder>") {
            Some(b) => &rest[a + b + "</system-reminder>".len()..],
            None => "",
        };
    }
    out.push_str(rest);
    out.trim().to_string()
}

#[cfg(test)]
mod tests;
