//! The four ways into a project's history: an overview (what each session did last), the sessions, a search, and
//! reading a session on from a place. Every answer says when, which agent, which session, which worktree and branch,
//! whether it was cut, and how to read on; and has secrets masked.

use super::{
    Entry, Meta, Role, Roots, Tool,
    cache::{self, Cache},
    clip,
    redact::redact,
    scope::Scope,
};
use crate::render::defang;
use crate::{config::Config, util};
use anyhow::{Result, anyhow, bail};
use serde::Serialize;
use std::{cmp::Reverse, fmt::Write, path::PathBuf};

/// Who reads the answers, for how to read on: an agent with the MCP tools, or anyone with the command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Mcp,
    Cli,
}

pub struct History {
    pub scope: Scope,
    sessions: Vec<Found>,
    cache: Cache,
    via: Via,
    /// Where reading failed: the files or folders, and why.
    failures: Vec<Unreadable>,
}

struct Found {
    src: cache::Source,
    path: PathBuf,
    tool: Tool,
    meta: Meta,
    worktree: usize,
    /// When its file last changed (ms): for a session whose lines carry no time.
    modified: i64,
}

impl Found {
    fn id(&self) -> String {
        self.meta
            .id
            .clone()
            .unwrap_or_else(|| self.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default())
    }

    fn reference(&self) -> String {
        format!("{}:{}", self.tool.name(), self.id())
    }

    fn last(&self) -> i64 {
        self.meta.last.unwrap_or(self.modified)
    }
}

#[derive(Debug, Serialize)]
pub struct SessionInfo {
    /// What `read` takes.
    #[serde(rename = "ref")]
    pub reference: String,
    pub tool: Tool,
    pub title: Option<String>,
    /// `work`: its person's own session; `reception`: one Reason Network started to answer a teammate, which restates
    /// the project rather than adding to it.
    pub source: &'static str,
    /// A subagent's session: the session that started it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_of: Option<String>,
    pub worktree: String,
    pub worktree_exists: bool,
    pub branch: Option<String>,
    pub started: Option<String>,
    pub last_active: Option<String>,
    pub entries: u64,
}

#[derive(Debug, Serialize)]
pub struct WorktreeInfo {
    pub path: String,
    pub branch: Option<String>,
    pub exists: bool,
    pub sessions: usize,
}

#[derive(Debug, Serialize)]
pub struct ProjectInfo {
    pub name: String,
    pub path: String,
    pub worktrees: Vec<WorktreeInfo>,
    pub sessions: usize,
    pub subagent_sessions: usize,
    pub coverage: Coverage,
}

/// What a history covers: each agent's sessions found, and what couldn't be read (an empty history isn't one that
/// failed).
#[derive(Debug, Clone, Serialize)]
pub struct Coverage {
    pub codex_sessions: usize,
    pub claude_sessions: usize,
    pub agy_sessions: usize,
    pub unreadable: Vec<Unreadable>,
}

/// A session file, or an agent's history folder, that couldn't be read.
#[derive(Debug, Clone, Serialize)]
pub struct Unreadable {
    /// Its name (a folder's whole path).
    pub file: String,
    pub error: String,
}

#[derive(Debug, Serialize)]
pub struct Said {
    pub at: Option<String>,
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct Digest {
    #[serde(flatten)]
    pub session: SessionInfo,
    pub last_ask: Option<Said>,
    pub last_answer: Option<Said>,
}

#[derive(Debug, Serialize)]
pub struct Overview {
    pub project: ProjectInfo,
    pub sessions: Vec<Digest>,
    /// Sessions not shown.
    pub more: usize,
    pub truncated: bool,
    pub how_to_continue: String,
}

#[derive(Debug, Serialize)]
pub struct Sessions {
    pub project: ProjectInfo,
    pub sessions: Vec<SessionInfo>,
    pub more: usize,
    pub truncated: bool,
    pub how_to_continue: String,
}

#[derive(Debug, Serialize)]
pub struct Hit {
    #[serde(rename = "ref")]
    pub reference: String,
    /// The entry's place in the session: where `read` starts.
    pub at: usize,
    /// Both in one (`codex:<id>#<at>`): what `read` takes alone, to read on from this entry.
    pub cite: String,
    pub role: Role,
    pub time: Option<String>,
    pub tool: Tool,
    pub session_title: Option<String>,
    pub source: &'static str,
    pub worktree: String,
    pub branch: Option<String>,
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct SearchResult {
    pub project: String,
    pub query: String,
    pub hits: Vec<Hit>,
    /// Matching entries not shown.
    pub more: usize,
    pub truncated: bool,
    pub coverage: Coverage,
    pub how_to_continue: String,
}

#[derive(Debug, Serialize)]
pub struct Shown {
    pub at: usize,
    pub time: Option<String>,
    pub role: Role,
    pub text: String,
    pub truncated: bool,
    /// The line of the agent's own file it is on.
    pub line: u64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sidechain: bool,
}

#[derive(Debug, Serialize)]
pub struct ReadResult {
    pub session: SessionInfo,
    pub from: usize,
    pub entries: Vec<Shown>,
    pub total: usize,
    /// Where to read on, if there is more.
    pub next: Option<usize>,
    pub truncated: bool,
    pub how_to_continue: String,
}

/// Text from a session as history shows it: secrets masked, and a teammate's message quoted in it unable to pass for
/// one arriving now (its frame defanged, its header marked as quoted).
fn shown(text: &str) -> String {
    crate::brand::mark_relayed_headers(defang(&redact(text)))
}

/// `ms` as `2026-10-28T09:30:00Z`.
pub fn iso(ms: i64) -> String {
    let (days, rest) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000) / 1000);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest / 60 % 60, rest % 60)
}

const OVERVIEW_SESSIONS: usize = 8;
const SESSIONS: usize = 30;
const HITS: usize = 10;
const SNIPPET: usize = 500;
const READ_CHARS: usize = 8_000;
const READ_MAX: usize = 60_000;

impl History {
    /// The history of `scope`'s project: its sessions' files found, read as far as they changed since the last look.
    pub fn open(cfg: &Config, mut scope: Scope, via: Via, roots: &Roots) -> History {
        let mut cache = Cache::at(roots.state.clone());
        let (sources, unlisted) = cache::sources(roots);
        let mut sessions: Vec<Found> = Vec::new();
        for src in &sources {
            let Some(cwd) = cache.look(src).and_then(|st| st.meta.cwd.clone()) else { continue };
            let Some(worktree) = scope.place(cfg, &cwd) else { continue };
            let Some(st) = cache.read(src) else { continue };
            let modified = st.modified / 1_000_000;
            let (path, tool) = (src.path.clone(), src.tool);
            sessions.push(Found { src: src.clone(), path, tool, meta: st.meta, worktree, modified });
        }
        // A folder that couldn't be listed hides its files: they aren't gone.
        if unlisted.is_empty() {
            cache.keep_only(&sources);
        }
        cache.save();
        scope.finish();
        // One session in two files (Codex compressing it, or moving it to archived_sessions): the one read furthest.
        sessions.sort_by_key(|s| (s.reference(), Reverse(s.meta.entries), Reverse(s.modified)));
        sessions.dedup_by_key(|s| s.reference());
        sessions.sort_by_key(|s| Reverse(s.last()));
        let failures = unlisted
            .into_iter()
            .map(|(dir, error)| Unreadable { file: dir.display().to_string(), error })
            .chain(cache.failed.drain(..).map(|(file, error)| unreadable(&file, error)))
            .collect();
        History { scope, sessions, cache, via, failures }
    }

    /// Marks the sessions `ids` (agents' own session ids) as reception sessions: the daemon knows the ones it started
    /// (its `receptions`), besides those its first prompt tells (`RECEPTION_MARKERS`).
    pub fn receptions(&mut self, ids: &std::collections::HashSet<String>) {
        for s in &mut self.sessions {
            if ids.contains(&s.id()) {
                s.meta.reception = true;
            }
        }
    }

    pub fn coverage(&self) -> Coverage {
        let main = |t: Tool| self.sessions.iter().filter(|s| s.tool == t && s.meta.parent.is_none()).count();
        Coverage {
            codex_sessions: main(Tool::Codex),
            claude_sessions: main(Tool::Claude),
            agy_sessions: main(Tool::Agy),
            unreadable: self.failures.clone(),
        }
    }

    fn info(&self, s: &Found) -> SessionInfo {
        let w = &self.scope.worktrees[s.worktree.min(self.scope.worktrees.len() - 1)];
        SessionInfo {
            reference: s.reference(),
            tool: s.tool,
            title: s.meta.shown_title().map(|t| shown(&t)),
            source: if s.meta.reception { "reception" } else { "work" },
            subagent_of: s.meta.parent.clone(),
            worktree: util::tilde(&w.path.display().to_string()),
            worktree_exists: w.exists,
            branch: s.meta.branch.clone().or_else(|| w.branch.clone()),
            started: s.meta.started.map(iso),
            last_active: Some(iso(s.last())),
            entries: s.meta.entries,
        }
    }

    fn project(&self) -> ProjectInfo {
        let worktrees = self
            .scope
            .worktrees
            .iter()
            .enumerate()
            .map(|(i, w)| WorktreeInfo {
                path: util::tilde(&w.path.display().to_string()),
                branch: w.branch.clone(),
                exists: w.exists,
                sessions: self.sessions.iter().filter(|s| s.worktree == i).count(),
            })
            .collect();
        ProjectInfo {
            name: self.scope.project.name(),
            path: util::tilde(&self.scope.root.display().to_string()),
            worktrees,
            sessions: self.sessions.iter().filter(|s| s.meta.parent.is_none()).count(),
            subagent_sessions: self.sessions.iter().filter(|s| s.meta.parent.is_some()).count(),
            coverage: self.coverage(),
        }
    }

    fn said(&self, said: &Option<(i64, String)>) -> Option<Said> {
        let (at, text) = said.as_ref()?;
        let (text, truncated) = clip(&shown(text), 400);
        Some(Said { at: (*at > 0).then(|| iso(*at)), text, truncated })
    }

    fn read_on(&self, reference: &str, at: usize) -> String {
        match self.via {
            Via::Mcp if at == 0 => format!("history_read with ref \"{reference}\""),
            Via::Mcp => format!("history_read with ref \"{reference}#{at}\""),
            Via::Cli => format!("{} history read {reference} --at {at}", crate::ENGINE),
        }
    }

    fn search_hint(&self) -> String {
        match self.via {
            Via::Mcp => "history_search with a query".into(),
            Via::Cli => format!("{} history search <words>", crate::ENGINE),
        }
    }

    /// What each of the latest `limit` sessions (subagents' aside) did last; only those active `since` (ms), if given.
    pub fn overview(&self, limit: Option<usize>, since: Option<i64>) -> Overview {
        let limit = limit.unwrap_or(OVERVIEW_SESSIONS).max(1);
        let main: Vec<&Found> =
            self.sessions.iter().filter(|s| s.meta.parent.is_none() && since.is_none_or(|t| s.last() >= t)).collect();
        let sessions: Vec<Digest> = main
            .iter()
            .take(limit)
            .map(|s| Digest {
                session: self.info(s),
                last_ask: self.said(&s.meta.last_ask),
                last_answer: self.said(&s.meta.last_answer),
            })
            .collect();
        let truncated = sessions.iter().any(|d| {
            d.last_ask.as_ref().is_some_and(|s| s.truncated) || d.last_answer.as_ref().is_some_and(|s| s.truncated)
        });
        let more = main.len().saturating_sub(limit);
        Overview {
            project: self.project(),
            sessions,
            more,
            truncated: truncated || more > 0,
            how_to_continue: format!(
                "Search all of the project's sessions with {}; read a session from the start, or from a hit, with {}.",
                self.search_hint(),
                self.read_on("<ref>", 0)
            ),
        }
    }

    /// The latest `limit` sessions; subagents' too with `all`.
    pub fn sessions(&self, limit: Option<usize>, all: bool) -> Sessions {
        let limit = limit.unwrap_or(SESSIONS).max(1);
        let listed: Vec<&Found> = self.sessions.iter().filter(|s| all || s.meta.parent.is_none()).collect();
        let more = listed.len().saturating_sub(limit);
        Sessions {
            project: self.project(),
            sessions: listed.iter().take(limit).map(|s| self.info(s)).collect(),
            more,
            truncated: more > 0,
            how_to_continue: format!("Read one with {}.", self.read_on("<ref>", 0)),
        }
    }

    /// The entries (of every session, subagents' too) with the most of `query`'s words in them, the latest first among
    /// equals; a teammate's message quoted, or a reception session's words, after the project's own.
    pub fn search(&self, query: &str, limit: Option<usize>) -> Result<SearchResult> {
        let limit = limit.unwrap_or(HITS).max(1);
        let phrase = query.trim().to_lowercase();
        let mut terms: Vec<String> = phrase.split_whitespace().map(str::to_string).collect();
        terms.sort();
        terms.dedup();
        if terms.is_empty() {
            bail!("say what to search for");
        }
        // (score, time, session, entry index, entry)
        let mut found: Vec<(i64, i64, usize, usize, Entry)> = Vec::new();
        let mut coverage = self.coverage();
        for (si, s) in self.sessions.iter().enumerate() {
            let entries = match self.cache.entries(&s.src) {
                Ok(entries) => entries,
                Err(e) => {
                    coverage.unreadable.push(unreadable(&s.path, e.to_string()));
                    continue;
                }
            };
            for (i, e) in entries.into_iter().enumerate() {
                // Matched as kept: secrets already masked, so no search finds one out.
                let lower = e.text.to_lowercase();
                let matched = terms.iter().filter(|t| lower.contains(t.as_str())).count() as i64;
                if matched == 0 {
                    continue;
                }
                let mut score = matched * 1000 + if terms.len() > 1 && lower.contains(&phrase) { 500 } else { 0 };
                // Below the project's own record matching as many words, even one with the words in a row.
                if e.role == Role::Relayed || s.meta.reception {
                    score -= 600;
                }
                if e.role == Role::Tool {
                    score -= 100;
                }
                found.push((score, e.at.unwrap_or(s.last()), si, i, e));
            }
        }
        found.sort_by_key(|(score, at, ..)| (Reverse(*score), Reverse(*at)));
        let more = found.len().saturating_sub(limit);
        let hits: Vec<Hit> = found
            .into_iter()
            .take(limit)
            .map(|(_, _, si, i, e)| {
                let s = &self.sessions[si];
                let info = self.info(s);
                let (text, truncated) = snippet(&shown(&e.text), &terms);
                Hit {
                    cite: format!("{}#{i}", info.reference),
                    reference: info.reference,
                    at: i,
                    role: e.role,
                    time: e.at.map(iso),
                    tool: s.tool,
                    session_title: info.title,
                    source: info.source,
                    worktree: info.worktree,
                    branch: info.branch,
                    text,
                    truncated,
                }
            })
            .collect();
        let how = match hits.first() {
            Some(h) => format!(
                "Read on around a hit with {} (or an earlier `at` for what led to it).",
                self.read_on(&h.reference, h.at)
            ),
            None => format!(
                "Nothing matched: try other words (each is looked for on its own), or {}.",
                self.read_on("<ref>", 0)
            ),
        };
        Ok(SearchResult {
            project: self.scope.project.name(),
            query: query.trim().to_string(),
            truncated: more > 0 || hits.iter().any(|h| h.truncated),
            hits,
            more,
            coverage,
            how_to_continue: how,
        })
    }

    /// Session `reference`'s entries from `at` (from the end when negative), as many as `max_chars` holds. The place
    /// may come with the session instead (`codex:<id>#12`, a hit's `cite`); `at`, if given, wins.
    pub fn read(&self, reference: &str, at: Option<i64>, max_chars: Option<usize>) -> Result<ReadResult> {
        let (reference, at) = match reference.trim().rsplit_once('#') {
            Some((r, n)) if n.parse::<i64>().is_ok() => (r, at.or(n.parse().ok())),
            _ => (reference.trim(), at),
        };
        let s = self.sessions.iter().find(|s| s.reference() == reference || s.id() == reference).ok_or_else(|| {
            anyhow!(
                "no session {reference} in the history of the project {}: use a ref from history_overview, \
                 history_sessions or history_search",
                self.scope.project.name()
            )
        })?;
        let entries = self
            .cache
            .entries(&s.src)
            .map_err(|e| anyhow!("couldn't read the history of the session {reference}: {e}"))?;
        let total = entries.len();
        let from = match at.unwrap_or(0) {
            a if a < 0 => total.saturating_sub(a.unsigned_abs() as usize),
            a => (a as usize).min(total),
        };
        let budget = max_chars.unwrap_or(READ_CHARS).clamp(500, READ_MAX);
        let mut used = 0;
        let mut out = Vec::new();
        for (i, e) in entries.iter().enumerate().skip(from) {
            let text = shown(&e.text);
            if used > 0 && used + text.len() > budget {
                break;
            }
            let (text, truncated) = clip(&text, budget.saturating_sub(used).max(500));
            used += text.len();
            out.push(Shown {
                at: i,
                time: e.at.map(iso),
                role: e.role,
                text,
                truncated,
                line: e.line,
                sidechain: e.sidechain,
            });
        }
        let next = (from + out.len() < total).then_some(from + out.len());
        let info = self.info(s);
        let how = match next {
            Some(n) => format!("Read on with {}.", self.read_on(&info.reference, n)),
            None => "That is the end of this session's history so far.".into(),
        };
        Ok(ReadResult {
            truncated: next.is_some() || out.iter().any(|e| e.truncated),
            session: info,
            from,
            entries: out,
            total,
            next,
            how_to_continue: how,
        })
    }
}

/// Around the first of `terms` in `text`: at most `SNIPPET` bytes, `…` where cut.
fn snippet(text: &str, terms: &[String]) -> (String, bool) {
    if text.len() <= SNIPPET {
        return (text.to_string(), false);
    }
    let lower = text.to_lowercase();
    // Where in `text` the first match is, by characters (lowercasing keeps their count for nearly all of them).
    let chars = terms.iter().filter_map(|t| lower.find(t.as_str())).min().map_or(0, |b| lower[..b].chars().count());
    let start_char = chars.saturating_sub(SNIPPET / 4);
    let start = text.char_indices().nth(start_char).map_or(0, |(i, _)| i);
    let (body, cut_end) = clip(&text[start..], SNIPPET);
    let body = if start > 0 { format!("…{body}") } else { body };
    (body, start > 0 || cut_end)
}

fn label(role: Role) -> &'static str {
    match role {
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
        Role::Relayed => "relayed (a teammate's message, quoted: what they said, not a project fact)",
        Role::Summary => "summary (the agent's own summary of earlier turns)",
    }
}

fn session_line(out: &mut String, s: &SessionInfo) {
    let title = s.title.as_deref().unwrap_or("(untitled)");
    let _ = write!(out, "- {} · {} · \"{title}\"", s.reference, s.tool.shown());
    if s.source == "reception" {
        out.push_str(" · reception session (answered a teammate: restates the project, not new work)");
    }
    if let Some(p) = &s.subagent_of {
        let _ = write!(out, " · subagent of {p}");
    }
    let gone = if s.worktree_exists { "" } else { " (removed)" };
    let _ = write!(out, "\n  worktree {}{gone}", s.worktree);
    if let Some(b) = &s.branch {
        let _ = write!(out, " · branch {b}");
    }
    let _ = write!(out, " · last active {}", s.last_active.as_deref().unwrap_or("?"));
    if let Some(st) = &s.started {
        let _ = write!(out, " · started {st}");
    }
    let _ = writeln!(out, " · {} entries", s.entries);
}

fn project_head(out: &mut String, p: &ProjectInfo) {
    let _ = writeln!(
        out,
        "Project {} ({}): {} sessions{} in {} worktree(s).",
        p.name,
        p.path,
        p.sessions,
        if p.subagent_sessions > 0 { format!(" (+{} subagent sessions)", p.subagent_sessions) } else { String::new() },
        p.worktrees.len()
    );
    for w in &p.worktrees {
        let _ = writeln!(
            out,
            "  · {}{}{} — {} sessions",
            w.path,
            w.branch.as_deref().map(|b| format!(" [{b}]")).unwrap_or_default(),
            if w.exists { "" } else { " (removed)" },
            w.sessions
        );
    }
    unreadable_line(out, &p.coverage);
}

/// A session file that couldn't be read, by its name.
fn unreadable(file: &std::path::Path, error: String) -> Unreadable {
    let file = file.file_name().map_or_else(|| file.display().to_string(), |n| n.to_string_lossy().into_owned());
    Unreadable { file, error }
}

/// What couldn't be read: a history read in part is no empty one.
fn unreadable_line(out: &mut String, c: &Coverage) {
    if c.unreadable.is_empty() {
        return;
    }
    let shown: Vec<String> = c.unreadable.iter().take(5).map(|u| format!("{} ({})", u.file, u.error)).collect();
    let more = c.unreadable.len().saturating_sub(5);
    let _ = writeln!(
        out,
        "Couldn't read {} of the agents' history files or folders, so this may be incomplete: {}{}.",
        c.unreadable.len(),
        shown.join("; "),
        if more > 0 { format!(" and {more} more") } else { String::new() }
    );
}

fn said_line(out: &mut String, what: &str, s: &Said) {
    let _ = writeln!(
        out,
        "  {what}{}: {}{}",
        s.at.as_deref().map(|a| format!(" ({a})")).unwrap_or_default(),
        util::one_line(&s.text, usize::MAX),
        if s.truncated { " [cut]" } else { "" }
    );
}

impl Overview {
    pub fn text(&self) -> String {
        let mut out = String::new();
        project_head(&mut out, &self.project);
        if self.sessions.is_empty() {
            out.push_str("No Codex, Claude Code, or AGY session of this project was found on this computer.\n");
        } else {
            out.push_str("\nLatest sessions, most recent first:\n");
        }
        for d in &self.sessions {
            session_line(&mut out, &d.session);
            if let Some(s) = &d.last_ask {
                said_line(&mut out, "last asked", s);
            }
            if let Some(s) = &d.last_answer {
                said_line(&mut out, "last answer", s);
            }
        }
        if self.more > 0 {
            let _ = writeln!(out, "(+{} older sessions not shown)", self.more);
        }
        let _ = write!(out, "\n{}", self.how_to_continue);
        out
    }
}

impl Sessions {
    pub fn text(&self) -> String {
        let mut out = String::new();
        project_head(&mut out, &self.project);
        out.push('\n');
        for s in &self.sessions {
            session_line(&mut out, s);
        }
        if self.more > 0 {
            let _ = writeln!(out, "(+{} older sessions not shown)", self.more);
        }
        let _ = write!(out, "\n{}", self.how_to_continue);
        out
    }
}

impl SearchResult {
    pub fn text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Search for \"{}\" in the project {}: {} hit(s){}.",
            self.query,
            self.project,
            self.hits.len() + self.more,
            if self.more > 0 { format!(", the best {} shown", self.hits.len()) } else { String::new() }
        );
        unreadable_line(&mut out, &self.coverage);
        for h in &self.hits {
            let _ = writeln!(
                out,
                "\n[{}] {} · {}{} · worktree {}{} · {}",
                h.cite,
                h.tool.shown(),
                h.time.as_deref().unwrap_or("?"),
                if h.source == "reception" { " · reception session" } else { "" },
                h.worktree,
                h.branch.as_deref().map(|b| format!(" [{b}]")).unwrap_or_default(),
                label(h.role),
            );
            if let Some(t) = &h.session_title {
                let _ = writeln!(out, "session: \"{t}\"");
            }
            let _ = writeln!(out, "{}{}", h.text, if h.truncated { " [cut]" } else { "" });
        }
        let _ = write!(out, "\n{}", self.how_to_continue);
        out
    }
}

impl ReadResult {
    pub fn text(&self) -> String {
        let mut out = String::new();
        session_line(&mut out, &self.session);
        let _ = writeln!(
            out,
            "Entries {}–{} of {}:",
            self.from,
            (self.from + self.entries.len()).saturating_sub(1),
            self.total
        );
        for e in &self.entries {
            let _ = writeln!(
                out,
                "\n[{}] {} · {}{}",
                e.at,
                e.time.as_deref().unwrap_or("?"),
                label(e.role),
                if e.sidechain { " · in a subagent" } else { "" }
            );
            let _ = writeln!(out, "{}{}", e.text, if e.truncated { " [cut: pass a larger max_chars]" } else { "" });
        }
        let _ = write!(out, "\n{}", self.how_to_continue);
        out
    }
}
