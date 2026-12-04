//! Sending straight from the prompt box: a prompt that starts with `@chunlin-warehouse`, or with the address `who`
//! shows (`@chunlin/warehouse`, `@chunlin/warehouse-claude`), goes, the rest of it as it is, to that project or
//! session, from the session it was typed in, with no model in between. So does one that starts with `@chunlin` (or
//! `@chunlin@laptop`), where chunlin's machine takes messages as a whole (`crate::device`): its desk picks the project. What a host's `@` list offers (the picks) and
//! which prompts are such a send are decided here, so that every host (Claude Code's mod, the agents' hooks) does the
//! same, and a message is sent once whichever of them sees it first.
//!
//! Hosts reach it through `reason-network at list` and `reason-network at send` (JSON in, JSON out), or, in-process,
//! [`picks`] and [`send`].

use crate::{
    address_files,
    client::{Link, Unanswered},
    proto::*,
    util,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// One project, or one session in it, or a machine as a whole, a prompt can be sent to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pick {
    /// What follows `@`, unique among the picks: `person-project`, `person-project-session`, `person` (a machine), or
    /// (where that names more than one) the exact address.
    pub handle: String,
    /// What it is sent to: `person@machine/project`, `person@machine/session` for one session, or `person@machine` for
    /// the machine as a whole.
    pub address: String,
    pub person: String,
    pub machine: String,
    pub project: String,
    /// One session in the project; none for the project itself (whose machine picks the session).
    pub session: Option<String>,
    /// The session's agent.
    pub agent: Option<String>,
    /// As the directory has it: `busy`, `idle`, `live`, `no sessions` or `offline`.
    pub status: String,
    /// Its machine is online.
    pub online: bool,
    /// The project's sessions online.
    pub sessions: u32,
    /// This person's own.
    pub mine: bool,
    /// The dim line beside it in the list.
    pub description: String,
    /// The person's nickname (`春林`, which others may go by too), where their machine says: for finding them by it
    /// and showing beside their account, never for sending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person_name: Option<String>,
    /// The project's name as written: its folder's (`仓库` for `cang-ku`), where that is what it is named after.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    /// `person-project` as those names as written are also read (`chen-han-bin-cang-ku`, where its person's name became
    /// `chen-yi-bin` as deunicode reads `汉`): typing any finds it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spellings: Vec<String>,
    /// A machine as a whole, whose desk picks the project (`crate::device`; no project or session then), shown so
    /// (`陈汉斌`, `陈汉斌（xps）`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// The name that machine goes by, where its person gave it one (`[device] label`): for finding it by, never for
    /// sending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// On this very machine (a project or session here), which no machine as a whole stands for: a session here
    /// messages a project here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub here: bool,
}

/// The picks in a directory (`who`, with `all` for offline machines' projects): every project row, and, from machines
/// that list them (`SessionInfo::members`), each session online in it.
pub fn picks(d: &Directory) -> Vec<Pick> {
    // The session asking (`who`'s `me`), which nobody sends to from itself.
    let me = d.sessions.iter().find(|r| r.is_me).map(|r| r.name.as_str());
    // A person's name as written, where a machine of theirs says it (`util::person_name`): on that machine's projects,
    // and on their other machines' too, which may not say it (where several say different ones, the first by machine).
    let mut said: Vec<(&str, &str, String)> =
        d.sessions.iter().filter_map(|r| Some((r.person.as_str(), r.machine.as_str(), person_name(d, r)?))).collect();
    said.sort();
    let named = |r: &SessionInfo| {
        person_name(d, r).or_else(|| said.iter().find(|(person, ..)| *person == r.person).map(|(.., n)| n.clone()))
    };
    // The daemon resolves a project name before a session with that name, regardless of row order.
    let project_names: HashSet<_> =
        d.sessions.iter().filter(|r| r.sessions.is_some()).map(|r| (&r.person, &r.machine, &r.name)).collect();
    let mut out: Vec<Pick> = Vec::new();
    for r in d.sessions.iter().filter(|r| r.sessions.is_some()) {
        if ![&r.person, &r.machine, &r.name].into_iter().all(|s| plain(s)) {
            continue;
        }
        let address = format!("{}@{}/{}", r.person, r.machine, r.name);
        if out.iter().any(|p| p.address == address) {
            continue;
        }
        let online = r.status != "offline";
        let project = Pick {
            handle: String::new(),
            address,
            person: r.person.clone(),
            machine: r.machine.clone(),
            project: r.name.clone(),
            session: None,
            agent: None,
            status: r.status.clone(),
            online,
            sessions: r.sessions.unwrap_or_default(),
            mine: r.person == d.person,
            description: String::new(),
            person_name: named(r),
            project_name: util::original(folder(&r.cwd), &r.name),
            spellings: Vec::new(),
            device: None,
            label: None,
            here: r.person == d.person && r.machine == d.machine,
        };
        let project = Pick { spellings: read_as(&project), ..project };
        let members = if online { r.members.as_deref().unwrap_or_default() } else { &[] };
        let here = project.here;
        let sessions: Vec<Pick> = members
            .iter()
            .filter(|s| {
                plain(&s.name)
                    && !(here && Some(s.name.as_str()) == me)
                    && !project_names.contains(&(&r.person, &r.machine, &s.name))
            })
            .map(|s| Pick {
                address: format!("{}@{}/{}", r.person, r.machine, s.name),
                session: Some(s.name.clone()),
                agent: Some(s.agent.clone()),
                status: s.status.clone(),
                ..project.clone()
            })
            .collect();
        out.push(project);
        for s in sessions {
            if !out.iter().any(|p| p.address == s.address) {
                out.push(s);
            }
        }
    }
    // Machines that take messages as a whole, each by what it is called (`Device::name`: `person`, or `person@machine`
    // where its person has more than one), as long as that names no other pick.
    let mut device_names: HashMap<String, String> = HashMap::new();
    for v in crate::device::devices(d) {
        if ![&v.person, &v.machine].into_iter().all(|s| plain(s)) || out.iter().any(|p| p.address == v.address) {
            continue;
        }
        device_names.insert(v.address.clone(), v.name);
        let device = Pick {
            handle: String::new(),
            address: v.address,
            person: v.person.clone(),
            machine: v.machine,
            project: String::new(),
            session: None,
            agent: None,
            status: if v.online { "online" } else { "offline" }.into(),
            online: v.online,
            sessions: 0,
            mine: v.mine,
            description: String::new(),
            person_name: v.person_name,
            project_name: None,
            spellings: Vec::new(),
            device: Some(v.shown),
            label: v.label,
            here: false,
        };
        out.push(Pick { spellings: read_as(&device), ..device });
    }
    let mut taken: HashMap<String, usize> = HashMap::new();
    for p in &out {
        *taken.entry(spelled(p).to_lowercase()).or_default() += 1;
        *taken.entry(on_machine(p).to_lowercase()).or_default() += 1;
    }
    let mut machines: HashMap<&str, Vec<&str>> = HashMap::new();
    for p in &out {
        let of = machines.entry(&p.person).or_default();
        if !of.contains(&p.machine.as_str()) {
            of.push(&p.machine);
        }
    }
    let several: Vec<String> =
        machines.into_iter().filter(|(_, m)| m.len() > 1).map(|(person, _)| person.to_string()).collect();
    for p in &mut out {
        let (name, there) = (spelled(p), on_machine(p));
        let name = device_names.get(&p.address).cloned().unwrap_or(name);
        // (A machine named by its address, `person@machine/-lead`, is the only one so called.)
        let count = |n: &str| taken.get(&n.to_lowercase()).copied().unwrap_or(1);
        p.handle = match (count(&name), count(&there)) {
            (1, _) => name,
            (_, 1) => there,
            _ => p.address.clone(),
        };
        p.description = describe(p, several.contains(&p.person));
    }
    // Teammates first (one messages them more than oneself); each person's machines as a whole first, what a message
    // to them goes to by default, then their projects, each followed by its sessions: naming one is the choice made.
    out.sort_by(|a, b| {
        (a.mine, &a.person, a.device.is_none(), &a.machine, &a.project, &a.session).cmp(&(
            b.mine,
            &b.person,
            b.device.is_none(),
            &b.machine,
            &b.project,
            &b.session,
        ))
    });
    out
}

/// What an `@` list shows a person (`at list`, the address files): of all the picks, one row per machine that takes
/// messages as a whole (`device`, whose desk picks the project); and, for any machine without one (this very machine
/// whose desk is for teammates, a headless cloud node such as Grok Cloud, or an engine without a desk), its projects.
/// Nothing else: no session, and no project of a machine that already has a `device` row (those are sent to typed out:
/// `@person/project`, `@person/session`, as `read` knows every pick still).
///
/// A person's nickname is on their row alone: a project's row is named, shown and found by account and project only
/// (`me-api`, `me/api`), so typing a nickname (`春林`) finds one row a person.
pub fn shown(picks: &[Pick]) -> Vec<Pick> {
    let machines = |person: &str| {
        let mut of: Vec<&str> = picks.iter().filter(|p| p.person == person).map(|p| p.machine.as_str()).collect();
        of.sort();
        of.dedup();
        of.len()
    };
    let has_device = |person: &str, machine: &str| {
        picks.iter().any(|p| p.device.is_some() && p.person == person && p.machine == machine)
    };
    let rows =
        picks.iter().filter(|p| p.device.is_some() || (p.session.is_none() && !has_device(&p.person, &p.machine)));
    rows.map(|p| match &p.device {
        Some(_) => p.clone(),
        None => {
            let plain = Pick { person_name: None, ..p.clone() };
            let spellings = read_as(&plain);
            let description = describe(&plain, machines(&p.person) > 1);
            Pick { spellings, description, ..plain }
        }
    })
    .collect()
}

/// The nickname a row says its person goes by, never another's account in the directory (`Directory::nickname`).
fn person_name(d: &Directory, r: &SessionInfo) -> Option<String> {
    d.nickname(&r.person, r.person_name.as_deref())
}

/// How a pick's `person-project` (a machine's `person`) is read where its names as written are known, other than as it
/// is spelled.
fn read_as(p: &Pick) -> Vec<String> {
    if p.person_name.is_none() && p.project_name.is_none() {
        return Vec::new();
    }
    let read = |written: &Option<String>, name: &str| match written {
        Some(w) => crate::pinyin::spellings(w),
        None => vec![name.to_string()],
    };
    if p.device.is_some() {
        let people = read(&p.person_name, &p.person);
        return people.into_iter().filter(|s| *s != p.person).take(16).collect();
    }
    let (people, projects) = (read(&p.person_name, &p.person), read(&p.project_name, &p.project));
    let both = people.iter().flat_map(|a| projects.iter().map(move |b| format!("{a}-{b}")));
    let spelled = format!("{}-{}", p.person, p.project);
    both.filter(|s| *s != spelled).take(16).collect()
}

/// The last part of a path as a project's row has it (`~/code/仓库`, or `仓库` where paths aren't shared).
fn folder(cwd: &str) -> &str {
    cwd.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or_default()
}

/// A name that can stand in a handle: one word, and no `@` or `/` (which the exact address uses).
fn plain(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '@' | '/'))
}

/// What a pick is called when that names no other: `person-project`, `person-project-session`, `person` for a machine
/// as a whole. Where it does, it goes by its machine as well (`person-project@machine`: the person has the project on
/// more than one), and where that does too (`a-b` + `c`, `a` + `b-c`), by its exact address.
fn spelled(p: &Pick) -> String {
    if p.device.is_some() {
        return p.person.clone();
    }
    match &p.session {
        None => format!("{}-{}", p.person, p.project),
        // A session named after its project (`warehouse-claude`) isn't named after it twice.
        Some(s) => {
            let own = s.strip_prefix(&format!("{}-", p.project)).filter(|rest| !rest.is_empty()).unwrap_or(s);
            format!("{}-{}-{own}", p.person, p.project)
        }
    }
}

/// What a pick is called on its machine: `person-project@machine`.
pub fn on_machine(p: &Pick) -> String {
    format!("{}@{}", spelled(p), p.machine)
}

fn describe(p: &Pick, machine: bool) -> String {
    // A machine as a whole: shown as it is (with its machine where its person has two), and what becomes of a message.
    if let Some(shown) = &p.device {
        let state = if p.online { "在线" } else { "离线，上线后送达" };
        return format!("{shown} · 整台电脑：由它选项目，开新会话接待 · {state}");
    }
    let state = match (&p.session, p.online, p.sessions) {
        (_, false, _) => "离线，上线后送达".to_string(),
        (Some(_), true, _) => {
            let status = match p.status.as_str() {
                "busy" => "正忙",
                "idle" => "空闲",
                _ => "在线",
            };
            format!("{} · {status}", p.agent.as_deref().unwrap_or("会话"))
        }
        (None, true, 0) => "在线 · 没有开着的会话，会进收件箱".to_string(),
        (None, true, n) => format!("在线 · {n} 个会话"),
    };
    // The person's name as written never alone: `陈汉斌（chenhanbin1101）`. The project's as written.
    let person = util::person_shown(&p.person, p.person_name.as_deref());
    let project = p.project_name.as_deref().unwrap_or(&p.project);
    let what = match &p.session {
        None => format!("{person}/{project}"),
        Some(s) => format!("{person}/{project} 的会话 {s}"),
    };
    if machine { format!("{what} · {} · {state}", p.machine) } else { format!("{what} · {state}") }
}

/// How well what is typed after `@` finds a pick, `0` best; `None`: not at all. A pick is found by its handle and exact
/// address as typed, by its person's and project's names as written (`春林`, `仓库`, `春林仓库`), and by how its handle
/// and address sound (and its names as written, every way they read: `spellings`): what is typed, slugged as every name
/// is (its Chinese characters read every way they can be), read with the dashes left out from the start of one of their
/// words (`chunlin` and `春林` find `chun-lin`; `陈汉斌`, and `chenhanbin` where that is known as `陈汉斌`, find
/// `chen-yi-bin`; `李` doesn't find `client`). Found only by the sound ranks below, and a name it reads into the middle
/// of below that (`李` and `lin`): another's name may sound alike, so all are listed, for the person to pick from.
pub fn found(p: &Pick, query: &str) -> Option<u8> {
    let mut written: Vec<String> =
        [&p.person_name, &p.project_name].into_iter().flatten().map(|n| n.to_lowercase()).collect();
    if let [person, project] = &written[..] {
        written.push(format!("{person}{project}"));
    }
    written.extend(p.label.as_ref().map(|l| l.to_lowercase()));
    rank(&p.handle, &p.address, &written, &p.spellings, query)
}

/// `found`, of a name (`handle`, `address`), its names as written (lowercase), and the other ways they are spelled.
fn rank(handle: &str, address: &str, written: &[String], spellings: &[String], query: &str) -> Option<u8> {
    let q = query.trim().to_lowercase();
    let handle = handle.to_lowercase();
    if handle.starts_with(&q) || written.iter().any(|w| w.starts_with(&q)) {
        return Some(0);
    }
    if handle.contains(&q) || address.to_lowercase().contains(&q) || written.iter().any(|w| w.contains(&q)) {
        return Some(1);
    }
    // Every way it may have been spelled: Chinese characters read every way they can be (`pinyin::spellings`).
    let sounds = crate::pinyin::spellings(&q).into_iter().map(|s| util::bare(&s)).filter(|s| !s.is_empty());
    let names: Vec<String> =
        [handle, address.to_lowercase()].into_iter().chain(spellings.iter().map(|n| n.to_lowercase())).collect();
    sounds.flat_map(|sound| names.iter().filter_map(move |name| sounded(name, &sound)).collect::<Vec<_>>()).min()
}

/// Whether `sound` (letters and digits) reads in `name` from the start of one of its words, dashes and the like left
/// out: to the end of a word (`2`), or into the middle of one (`3`).
fn sounded(name: &str, sound: &str) -> Option<u8> {
    let word = |c: char| c.is_ascii_alphanumeric();
    let starts = name.char_indices().filter(|&(i, c)| word(c) && !name[..i].ends_with(word)).map(|(i, _)| i);
    starts
        .filter_map(|i| {
            let mut want = sound.chars();
            let mut rest = name[i..].chars();
            let mut next = want.next();
            while let Some(w) = next {
                match rest.next() {
                    Some(c) if c == w => next = want.next(),
                    Some(c) if !word(c) => {}
                    _ => return None,
                }
            }
            Some(if rest.next().is_none_or(|c| !word(c)) { 2 } else { 3 })
        })
        .min()
}

/// The picks what is typed after `@` finds, best first (and else in their order). Sessions only once it goes past their
/// project's name (`listed`).
pub fn search(picks: &[Pick], query: &str) -> Vec<Pick> {
    let listed = picks.iter().filter(|p| listed(p, query));
    let mut found: Vec<(u8, &Pick)> = listed.filter_map(|p| Some((found(p, query)?, p))).collect();
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().map(|(_, p)| p.clone()).collect()
}

/// Whether a pick is listed for what is typed: a project always, a session once what is typed goes past its project's
/// name, from the start of a word, into the session's own (`chunlin-warehouse-`, `warehouse-42`; `春林仓库-` where they
/// are known as written), or is three characters or more of the session's own from the start of one of its words
/// (`cla`, `fix-ui`). A person's name, or a project's, lists projects alone: one may have dozens of sessions; and
/// `@c` isn't every `-claude` and `-codex` there is.
fn listed(p: &Pick, query: &str) -> bool {
    let Some(session) = &p.session else { return true };
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return false;
    }
    let base = format!("{}-{}-", p.person, p.project).to_lowercase();
    let handle = p.handle.to_lowercase();
    let word_at = |at: usize| !handle[..at].ends_with(|c: char| c.is_ascii_alphanumeric());
    let past = |(at, m): (usize, &str)| {
        word_at(at) && at + m.len() >= base.len() && (at < base.len() || q.chars().count() >= 3)
    };
    if handle.starts_with(&base) && handle.match_indices(&q).any(past) {
        return true;
    }
    if q.contains('/') && p.address.to_lowercase().contains(&q) {
        return true;
    }
    // Its project named as written (or as that reads), then `-` and some of the session's own name.
    let Some((head, tail)) = q.split_once('-').filter(|(head, _)| !head.is_ascii()) else { return false };
    let mut names = vec![util::bare(&format!("{}{}", p.person, p.project)), util::bare(&p.project)];
    names.extend(p.spellings.iter().map(|s| util::bare(s)));
    let written = [&p.person_name, &p.project_name].into_iter().flatten().map(|n| n.to_lowercase());
    let named = written.clone().any(|w| w == head)
        || written.collect::<String>() == head
        || crate::pinyin::spellings(head).iter().any(|s| names.contains(&util::bare(s)));
    let own = session.strip_prefix(&format!("{}-", p.project)).unwrap_or(session).to_lowercase();
    named && (own.starts_with(tail) || own.contains(&format!("-{tail}")))
}

/// A teammate with nothing to pick yet, and why: what a host says where what is typed names them and finds no pick.
/// Never a pick, never sent to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Waiting {
    /// Their name, which what is typed is matched against as a pick's handle is.
    pub handle: String,
    pub hint: String,
}

/// The teammates in `d` with no row in an `@` list (`shown`): never seen online yet, or with no project on the network
/// and no machine that takes messages as a whole.
pub fn waiting(d: &Directory, picks: &[Pick]) -> Vec<Waiting> {
    let visible = shown(picks);
    let mut out: Vec<Waiting> = Vec::new();
    for m in d.machines.iter().filter(|m| m.person != d.person) {
        if visible.iter().any(|p| p.person == m.person) || out.iter().any(|w| w.handle == m.person) {
            continue;
        }
        let seen = d.machines.iter().any(|o| o.person == m.person && (o.online || o.last_seen.is_some()));
        let hint = if seen {
            format!("{}：TA 还没有把项目放到网络上，放上来以后才能 @ 到", m.person)
        } else {
            format!("{}：还没见过 TA 上线，等 TA 上线后才能看到 TA 的项目", m.person)
        };
        out.push(Waiting { handle: m.person.clone(), hint });
    }
    out
}

/// The teammates in a team (`t`), each with why nothing of theirs is there to pick from a session in a folder not on
/// the network: what a host says where what is typed names one of them.
fn off_the_network(t: &TeamInfo) -> Vec<Waiting> {
    let hint = format!("这个目录不在网络上：先运行 `{} project add .`，才能 @ 队友", crate::CLI);
    let mut out: Vec<Waiting> = Vec::new();
    for m in t.machines.iter().filter(|m| m.person != t.person) {
        if !out.iter().any(|w| w.handle == m.person) {
            out.push(Waiting { handle: m.person.clone(), hint: hint.clone() });
        }
    }
    out
}

/// What a host shows where what is typed finds no pick: the teammates it names that have nothing to pick (yet, or from
/// here), and why. Nothing for a name of no teammate (`@Makefile`), nor for what looks like a file's path (`src/`,
/// `a.rs`): the host's own list is for those.
pub fn hints(waiting: &[Waiting], query: &str) -> Vec<String> {
    let q = query.trim();
    if q.is_empty() || q.contains(['/', '.']) {
        return Vec::new();
    }
    let named = waiting.iter().filter(|w| rank(&w.handle, &w.handle, &[], &[], q).is_some());
    named.map(|w| w.hint.clone()).take(3).collect()
}

/// What a host knows of the prompt beyond its text.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Context {
    /// What the host's `@` list offered (handle → address): a prompt starting with one of them goes to that address,
    /// or (it is gone now) isn't sent, never to another that took its handle.
    #[serde(default)]
    pub offered: BTreeMap<String, String>,
    /// The folder the session works in: a prompt may start with the path of an address file in it, as Codex's `@` puts
    /// a picked file in (`address_files`), which stands for the address it was written for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    /// Where the address files' manifest is, if not where the daemon keeps it.
    #[serde(skip)]
    pub manifest: Option<PathBuf>,
    /// The prompt comes from Codex's desktop app, which wraps the person's words in context of its own (`own_text`).
    /// Said by the hook, which knows the host; never taken from what a host sends `at`.
    #[serde(skip)]
    pub wrapped: bool,
    /// When whoever asked stops being waited on: a prompt-submit hook's time, counted from when its process started.
    /// Its host then hands the prompt to its model, and a send already handed to the daemon goes out as well: so a
    /// send that can't be through by then isn't begun (`AFTER_HANDING`). None: no such limit (the plugin's `at send`).
    #[serde(skip)]
    pub deadline: Option<tokio::time::Instant>,
}

impl Context {
    /// What is left before `deadline`, if there is one.
    fn left(&self) -> Option<Duration> {
        self.deadline.map(|d| d.saturating_duration_since(tokio::time::Instant::now()))
    }
}

/// What to do with a prompt.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Not a send: it goes on as it is.
    Pass,
    /// Send `body` to `pick`, named in the prompt as `handle`.
    Send { pick: Box<Pick>, handle: String, body: String },
    /// Meant as a send, but it can't be: the person hears why, and nothing goes to the model.
    Refuse { handle: String, why: String },
}

/// How a prompt names whom it goes to.
struct Lead<'a> {
    /// The name as written, without what leads it (`@`).
    handle: String,
    /// The address it stands for, when the host or a file says (else it is looked up among the picks).
    address: Option<String>,
    /// The prompt after the name.
    rest: &'a str,
    /// Why it names nobody it can go to, said without looking further.
    refuse: Option<String>,
    /// It is an address file's name, not an `@` name.
    file: bool,
}

/// What the person hears of a prompt led by two names (or address files).
const TWO: &str = "一条消息只能直接发给一个地址，请分开发送";

/// What the person hears of a name that was a pick, and is gone.
fn gone(name: &str) -> String {
    format!("{name}：这个地址已失效（项目或会话已删除、改名），请重新 @ 选择")
}

/// Why `address` (named `shown`), no pick now, can't be sent to: it is the asking session; a session not online (its
/// machine asleep or offline, or the session over: sessions are listed only while online), whose project still is
/// one; or gone.
fn unreachable(shown: &str, address: &str, picks: &[Pick], known: &Known) -> String {
    if known.me.as_deref() == Some(address) {
        return format!("{shown} 是正在用的这个会话自己，不能发给自己");
    }
    let project = known.seen.values().find(|w| w.address == address).and_then(|w| w.project.clone());
    let machine = address.split_once('/').map(|(pm, _)| pm);
    let its = picks.iter().find(|p| {
        p.session.is_none()
            && Some(p.project.as_str()) == project.as_deref()
            && machine == Some(&format!("{}@{}", p.person, p.machine))
    });
    match its {
        Some(p) => {
            format!("{shown}：这个会话现在不在线（可能已结束，或对方电脑离线、睡眠），可以改发给项目 @{}", p.handle)
        }
        None => gone(&format!("{shown}（{address}）")),
    }
}

/// The one rule for every host: a prompt is a send when it starts with `@` and a name of the picks (or one the host
/// offered), followed by the message. A name stands alone: it ends the prompt or is followed by a space or anything
/// a name can't go on with (`@chunlin-warehouse接口已更新` is one; `@chunlin-warehouse2` is not). As `who` shows an
/// address, `person/project` and `person/session` are names too, and so is either with its machine
/// (`person/name@machine`, `person@machine/name`), when that person is one we know. A file's path (`@src/main.rs`,
/// `@src/main`) and anything else whose person isn't (`@types/node`) is not an address.
pub fn read(prompt: &str, picks: &[Pick], ctx: &Context) -> Verdict {
    read_with(prompt, picks, ctx, &Known::default())
}

/// What a check of a prompt knows besides the picks now.
#[derive(Debug, Default)]
struct Known {
    /// What was a pick lately (`Seen`), by its name: a prompt led by one that isn't now is refused for what became of
    /// it, not handed to the model as if it named nobody.
    seen: BTreeMap<String, Was>,
    /// The asking session's exact address: never one to send to.
    me: Option<String>,
}

/// `read`, knowing what is `known`.
fn read_with(prompt: &str, picks: &[Pick], ctx: &Context, known: &Known) -> Verdict {
    let Some(text) = own_text(prompt, ctx.wrapped) else { return Verdict::Pass };
    let Some(lead) = lead(text, picks, ctx, known) else { return Verdict::Pass };
    // Another name (or address file) right after it: a message to two is no send to the first, whichever way each is
    // written.
    let two = self::lead(message(lead.rest), picks, ctx, known).is_some();
    let handle = lead.handle;
    if let Some(why) = lead.refuse {
        return Verdict::Refuse { handle, why };
    }
    if two {
        return Verdict::Refuse { handle, why: TWO.into() };
    }
    let shown = if lead.file { handle.clone() } else { format!("@{handle}") };
    let pick = match &lead.address {
        // Picked (from a host's list, an address file, or as it was lately) by a name without its machine, which named
        // it alone then and names more now: another machine of its person's has one of the same name since. Refused,
        // listing them, never sent on to the one it named then as if nothing had changed.
        Some(address) => match picks.iter().find(|p| p.address == *address) {
            Some(p) if !names_machine(&handle, p) && alike(picks, p, &handle).len() > 1 => {
                let why =
                    format!("{shown} 现在对应不止一个地址：{}，请选其中一个", alike(picks, p, &handle).join("、"));
                return Verdict::Refuse { handle, why };
            }
            Some(p) => p.clone(),
            None => {
                let why = unreachable(&shown, address, picks, known);
                return Verdict::Refuse { handle, why };
            }
        },
        None => match picks
            .iter()
            .find(|p| p.handle.eq_ignore_ascii_case(&handle) || p.address.eq_ignore_ascii_case(&handle))
        {
            Some(p) => p.clone(),
            None => {
                let same: Vec<String> = picks
                    .iter()
                    .filter(|p| {
                        [spelled(p), on_machine(p), slash(p), slash_on_machine(p)]
                            .iter()
                            .any(|n| n.eq_ignore_ascii_case(&handle))
                    })
                    .map(|p| format!("@{}", p.handle))
                    .collect();
                let why = if same.is_empty() && handle.contains('/') {
                    missing_slash(&handle, picks)
                } else {
                    format!("@{handle} 对应不止一个地址：{}，请选其中一个", same.join("、"))
                };
                return Verdict::Refuse { handle, why };
            }
        },
    };
    let body = message(lead.rest);
    if body.is_empty() {
        let why = if lead.file {
            format!("{handle} 后面没有要发的话")
        } else {
            format!("@{handle} 后面没有要发的话")
        };
        return Verdict::Refuse { handle, why };
    }
    Verdict::Send { pick: Box::new(pick), handle, body: body.to_string() }
}

/// Whether `name`, what `p` was picked by, says its machine: `person-project@machine`, an exact address, or an address
/// file's name as engines before 1.0.10 wrote it, which always had the machine in it (`rn--chunlin--warehouse--laptop`;
/// cut to 30 characters, and a hash after it, where names ran long or alike).
fn names_machine(name: &str, p: &Pick) -> bool {
    if name.contains('@') {
        return true;
    }
    let Some(parts) = name.strip_prefix("rn--") else { return false };
    let machine = p.machine.to_lowercase();
    parts.split("--").any(|part| part == machine || (part.len() >= 30 && machine.starts_with(part)))
}

/// The handles of the picks called as `p` is by `name`. A slash name (`person/project`, `person/session`) is shared by
/// the same name on each of its person's machines; any other, by the same `person-project`. More than one where that
/// name doesn't say which.
fn alike(picks: &[Pick], p: &Pick, name: &str) -> Vec<String> {
    let same = |q: &Pick| {
        if name.contains('/') {
            slash(q).eq_ignore_ascii_case(&slash(p))
        } else {
            spelled(q).eq_ignore_ascii_case(&spelled(p))
        }
    };
    picks.iter().filter(|q| same(q)).map(|q| format!("@{}", q.handle)).collect()
}

/// Whether `lead` may find a name in the prompt: what is checked before asking the daemon for the picks.
pub fn may_lead(prompt: &str, ctx: &Context) -> bool {
    own_text(prompt, ctx.wrapped)
        .is_some_and(|t| t.trim_start().starts_with('@') || (ctx.cwd.is_some() && address_files::may_lead(t)))
}

/// The part of a prompt its person typed, which alone may name whom it goes to: the prompt as typed, unless Codex's
/// desktop app wrapped it (`wrapped`), in its own shape: what it adds first, under one of its headings (`# Files
/// mentioned by the user:` and the files, pasted text, selected text, …), then their words after the one `## My
/// request:` (`## My request for Codex:`) line. A prompt that only looks so (another such line, pasted with what
/// someone copied) is read as typed. A message from someone else in a thread it shares (`[from: …]`, or the whole of
/// their words in the app's `<codex_multi_user_message>` shape: `shared`) is none of theirs to send; the same tags in
/// what they wrote (pasted, in a code block) are only text.
pub fn own_text(prompt: &str, wrapped: bool) -> Option<&str> {
    let mut text = prompt;
    if let Some(after) = text.trim_start().strip_prefix("<USER_REQUEST>")
        && after.starts_with(['\n', '\r'])
        && let Some((inner, rest)) = after.split_once("</USER_REQUEST>")
        && (rest.trim().is_empty()
            || rest.trim_start().starts_with("<ADDITIONAL_METADATA>")
            || rest.trim_start().starts_with("<USER_"))
    {
        text = inner.trim_matches(['\r', '\n']);
    }
    if wrapped && WRAPPER_HEADINGS.iter().any(|h| text.trim_start().starts_with(h)) {
        let mut at = 0;
        let mut after = Vec::new();
        for line in text.split_inclusive('\n') {
            at += line.len();
            if matches!(line.trim_end(), "## My request:" | "## My request for Codex:") {
                after.push(at);
            }
        }
        if let [one] = after.as_slice() {
            text = &text[*one..];
        }
    }
    (!text.trim_start().starts_with("[from: ") && !shared(text)).then_some(text)
}

/// Whether `text` is, as a whole, a message Codex's desktop app passes on from someone else in a thread it shares, in
/// the shape it writes and reads one in: the sender's fields, then their words, each escaped (no `<` in any), to the
/// end.
fn shared(text: &str) -> bool {
    let Some(mut rest) = text.trim().strip_prefix("<codex_multi_user_message>\n") else { return false };
    let mut values = Vec::new();
    for (tag, then) in [
        ("account_user_id", "\n"),
        ("name", "\n"),
        ("email", "\n"),
        ("profile_picture_url", "\n"),
        ("body", "\n</codex_multi_user_message>"),
    ] {
        let Some(after) = rest.strip_prefix(&format!("<{tag}>")) else { return false };
        let close = format!("</{tag}>{then}");
        let Some(end) = after.find(&close) else { return false };
        values.push(&after[..end]);
        rest = &after[end + close.len()..];
    }
    rest.is_empty() && !values[0].is_empty() && values.iter().all(|v| !v.contains('<'))
}

/// The headings Codex's desktop app starts the context it puts before the person's words with.
const WRAPPER_HEADINGS: [&str; 12] = [
    "# Files mentioned by the user:",
    "# Files pasted by the user:",
    "# Worktree instructions:",
    "# Response annotations:",
    "# Diff comments:",
    "# Browser comments:",
    "# Selected text:",
    "# Failing PR checks:",
    "# In app browser:",
    "# Chrome tabs:",
    "# Applications mentioned by the user:",
    "<page-comment-context>",
];

/// Who a prompt names first, if anyone: the longest name that leads it.
fn lead<'a>(prompt: &'a str, picks: &[Pick], ctx: &Context, known: &Known) -> Option<Lead<'a>> {
    // An address file's path, as Codex puts one in (no `@`; in double quotes with a space in it): it stands for what the
    // manifest says it was written for, like a name the host offered. One it doesn't keep was picked all the same.
    if let Some(cwd) = &ctx.cwd
        && address_files::may_lead(prompt)
    {
        let manifest = ctx.manifest.clone().unwrap_or_else(address_files::manifest_path);
        let refused =
            |handle: String, why: String| Lead { handle, address: None, rest: "", refuse: Some(why), file: true };
        match address_files::lead(prompt, cwd, &manifest) {
            Some(address_files::Led::File(file, rest)) => {
                let address = Some(file.address);
                return Some(Lead { handle: file.handle, address, rest, refuse: None, file: false });
            }
            // Not kept now: what it was written for, when that is known, says what became of it.
            Some(address_files::Led::Gone(name, rest)) => {
                return Some(match known.seen.get(&format!("{FILE}{name}")) {
                    Some(was) => {
                        let address = Some(was.address.clone());
                        Lead { handle: name, address, rest, refuse: None, file: true }
                    }
                    None => refused(name.clone(), gone(&name)),
                });
            }
            // In a folder of someone's own: theirs, unless its name is one of ours this machine wrote lately (the
            // folder since taken off), which stands for what it did.
            Some(address_files::Led::Elsewhere(name, rest)) => {
                if let Some(was) = known.seen.get(&format!("{FILE}{name}")) {
                    let address = Some(was.address.clone());
                    return Some(Lead { handle: name, address, rest, refuse: None, file: true });
                }
            }
            Some(address_files::Led::Two) => return Some(refused("两个地址".into(), TWO.into())),
            None => {}
        }
    }
    let text = prompt.trim_start().strip_prefix('@')?;
    // Every name the prompt may start with, and the address it stands for when that is fixed: what the host offered
    // first (it is what the person picked), then each pick's handle and exact address, then what it goes by short of
    // those, which may name more than one (refused, not guessed).
    let mut names: Vec<(&str, Option<&str>)> = Vec::new();
    names.extend(ctx.offered.iter().map(|(h, a)| (h.as_str(), Some(a.as_str()))));
    for p in picks {
        names.push((&p.handle, None));
        names.push((&p.address, None));
    }
    // What each goes by short of its handle (`person-project`, `person-project@machine`, and as `who` shows it
    // `person/name`, `person/name@machine`; a machine as a whole, `person` and `person@machine` alone): its own where it
    // is the only one's, else refused, naming the ones it may be.
    let short: Vec<(String, &str)> = picks
        .iter()
        .flat_map(|p| {
            let address = p.address.as_str();
            let slashed = p.device.is_none().then(|| [(slash(p), address), (slash_on_machine(p), address)]);
            [(spelled(p), address), (on_machine(p), address)].into_iter().chain(slashed.into_iter().flatten())
        })
        .collect();
    for (name, address) in &short {
        let of = short.iter().filter(|(n, _)| n.eq_ignore_ascii_case(name)).count();
        names.push((name, (of == 1).then_some(*address)));
    }
    let mut best: Option<(&str, Option<&str>)> = None;
    for (name, address) in names {
        if name.is_empty() || !starts_with_name(text, name) {
            continue;
        }
        if best.is_none_or(|(b, _)| name.len() > b.len()) {
            best = Some((name, address));
        }
    }
    // A machine as a whole by its person's nickname (`@陈汉斌`), standing alone: the one machine of theirs that takes
    // messages so. Never a guess: where others go by the same nickname (on any pick of theirs, a machine or a project),
    // or that person has several such machines, it is refused, naming each by its handle, which is theirs alone. And
    // never someone's account, which `@` takes as theirs.
    // A longer name of a pick's is that pick; a shorter one, with the nickname going on past it (`@bob smith`, bob's
    // handle or alice's nickname), names either: refused.
    if let Some((len, why, address)) = by_nickname(text, picks) {
        let (handle, rest) = (text[..len].to_string(), &text[len..]);
        match best {
            Some((b, _)) if b.len() >= len => {}
            Some((b, _)) => {
                let why =
                    format!("@{handle}：开头的 @{b} 是地址，整个又是昵称，分不清要发给谁，请从 @ 列表里选，或者写账号");
                return Some(Lead { handle, address: None, rest, refuse: Some(why), file: false });
            }
            // Alone, it goes to the one machine it stands for, or is refused; one whose person has no machine taking
            // messages as a whole is no name here, as before.
            None if why.is_none() && address.is_none() => {}
            None => return Some(Lead { handle, address, rest, refuse: why, file: false }),
        }
    }
    // None now: a name that was one lately stands for where it went then, which is gone (or, under another name, still
    // there). A slash form is read off the exact address that was kept, so it is the same name whether or not it was
    // stored as its own key.
    let best = best.or_else(|| seen_lead(text, known));
    if let Some((name, address)) = best {
        let (handle, rest) = (text[..name.len()].to_string(), &text[name.len()..]);
        return Some(Lead { handle, address: address.map(str::to_string), rest, refuse: None, file: false });
    }
    // A slash that matches no name is an address only when its person is someone known (a pick, a seen address, or
    // this session). Then a wrong one is said so, never handed to the model. `@types/node` and `@src/main` are not
    // that person's, so they are not a name at all, and don't count as a second one after a real address.
    let token = written_slash(text)?;
    if !known_slash_person(token, picks, known) {
        return None;
    }
    let why = if slash_is_me(token, known.me.as_deref()) {
        format!("@{token} 是正在用的这个会话自己，不能发给自己")
    } else {
        missing_slash(token, picks)
    };
    Some(Lead { handle: token.to_string(), address: None, rest: &text[token.len()..], refuse: Some(why), file: false })
}

/// What `who` calls a pick: `person/project`, or `person/session` (the session's own name); a machine as a whole,
/// `person`.
fn slash(p: &Pick) -> String {
    if p.device.is_some() {
        return p.person.clone();
    }
    match &p.session {
        Some(s) => format!("{}/{}", p.person, s),
        None => format!("{}/{}", p.person, p.project),
    }
}

/// The same on its machine, as an address is also written (`person/name@machine`).
fn slash_on_machine(p: &Pick) -> String {
    format!("{}@{}", slash(p), p.machine)
}

/// `person`, `name` and `machine` of an address written `person/name`, `person/name@machine` or `person@machine/name`.
struct Slash<'a> {
    person: &'a str,
    name: &'a str,
    machine: Option<&'a str>,
}

/// A part of such an address: a word, with no `.` (that is a file's extension) and no second `@` or `/`.
fn address_part(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn slash_parts(token: &str) -> Option<Slash<'_>> {
    let (left, right) = token.split_once('/')?;
    if let Some((person, machine)) = left.split_once('@') {
        if machine.contains('@') || right.contains('@') {
            return None;
        }
        if address_part(person) && address_part(machine) && address_part(right) {
            return Some(Slash { person, name: right, machine: Some(machine) });
        }
        return None;
    }
    if let Some((name, machine)) = right.split_once('@') {
        if machine.contains('@') {
            return None;
        }
        if address_part(left) && address_part(name) && address_part(machine) {
            return Some(Slash { person: left, name, machine: Some(machine) });
        }
        return None;
    }
    if address_part(left) && address_part(right) {
        return Some(Slash { person: left, name: right, machine: None });
    }
    None
}

/// The leading name-token of `text` (what [`starts_with_name`] would take as one name).
fn name_token(text: &str) -> &str {
    let end = text
        .char_indices()
        .find(|(_, c)| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@' | '/')))
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    &text[..end]
}

/// The slash token a prompt starts with, when it has the shape of an address and not a file's path. A dot or more than
/// one `/` is a path (`src/main.rs`, `docs/a/b`); an empty side (`src/`) is too. A machine named and the rest not an
/// address (`chunlin@laptop/`) is still this shape. Whether its person is known, and so whether it is an address, is
/// [`known_slash_person`]'s.
fn written_slash(text: &str) -> Option<&str> {
    let token = name_token(text);
    if token.is_empty() || token.contains('.') || token.matches('/').count() != 1 {
        return None;
    }
    if slash_parts(token).is_some() {
        return Some(token);
    }
    token.contains('@').then_some(token)
}

/// `person/name` and `person/name@machine` of an exact address (`person@machine/name`), when it is one.
fn slash_forms_of(address: &str) -> Option<(String, String)> {
    let parts = slash_parts(address)?;
    let machine = parts.machine?;
    let bare = format!("{}/{}", parts.person, parts.name);
    Some((bare.clone(), format!("{bare}@{machine}")))
}

/// The longest name in `known` that leads `text`, or the slash form of an exact address that was kept: where a name
/// that is gone still stands.
fn seen_lead<'a>(text: &'a str, known: &'a Known) -> Option<(&'a str, Option<&'a str>)> {
    let mut best: Option<(usize, &'a str)> = None;
    for (key, was) in known.seen.iter().filter(|(name, _)| !name.starts_with(FILE)) {
        let forms = slash_forms_of(&was.address);
        let bare = forms.as_ref().map(|(s, _)| s.as_str()).unwrap_or("");
        let there = forms.as_ref().map(|(_, s)| s.as_str()).unwrap_or("");
        for candidate in [key.as_str(), bare, there] {
            if candidate.is_empty() || !starts_with_name(text, candidate) {
                continue;
            }
            if best.is_none_or(|(n, _)| candidate.len() > n) {
                best = Some((candidate.len(), was.address.as_str()));
            }
        }
    }
    best.map(|(n, address)| (&text[..n], Some(address)))
}

/// The person a slash token names, including one written wrong (`chunlin@laptop/`).
fn slash_person(token: &str) -> Option<&str> {
    if let Some(parts) = slash_parts(token) {
        return Some(parts.person);
    }
    token.split(['@', '/']).next().filter(|s| address_part(s))
}

/// Whether `token`'s person is someone this check knows: a pick, an address kept in `known.seen`, or `known.me`.
fn known_slash_person(token: &str, picks: &[Pick], known: &Known) -> bool {
    let Some(person) = slash_person(token) else { return false };
    let same = |p: &str| p.eq_ignore_ascii_case(person);
    picks.iter().any(|p| same(&p.person))
        || known.me.as_deref().and_then(slash_person).is_some_and(same)
        || known.seen.values().any(|was| slash_person(&was.address).is_some_and(same))
}

/// Whether `token` is the asking session: `known.me` is its exact address (`person@machine/name`).
fn slash_is_me(token: &str, me: Option<&str>) -> bool {
    let Some(me) = me else { return false };
    let (Some(mine), Some(theirs)) = (slash_parts(me), slash_parts(token)) else {
        return false;
    };
    if !(theirs.person.eq_ignore_ascii_case(mine.person) && theirs.name.eq_ignore_ascii_case(mine.name)) {
        return false;
    }
    theirs.machine.is_none_or(|m| mine.machine.is_some_and(|mm| m.eq_ignore_ascii_case(mm)))
}

/// Why a slash address that is no pick can't be sent to.
fn missing_slash(token: &str, picks: &[Pick]) -> String {
    let Some(parts) = slash_parts(token) else {
        return format!("@{token}：地址写错了，请用 `{} who` 查看后再写", crate::CLI);
    };
    let person_of = |p: &Pick| p.person.eq_ignore_ascii_case(parts.person);
    let called = |p: &Pick| {
        let name = p.session.as_deref().unwrap_or(p.project.as_str());
        name.eq_ignore_ascii_case(parts.name)
    };
    let named: Vec<&Pick> = picks.iter().filter(|p| person_of(p) && called(p)).collect();
    if named.is_empty() {
        return format!(
            "@{token}：{} 没有叫 {} 的项目或会话，请用 `{} who` 查看",
            parts.person,
            parts.name,
            crate::CLI
        );
    }
    if let Some(machine) = parts.machine {
        let mut there: Vec<String> = named.iter().map(|p| format!("@{}", slash_on_machine(p))).collect();
        there.sort();
        there.dedup();
        return format!("@{token}：不在 {machine} 上，在 {}，请选其中一个", there.join("、"));
    }
    format!("@{token}：没有这个地址，请用 `{} who` 查看", crate::CLI)
}

/// The nickname `text` starts with (`@陈汉斌 …`, `@max …`), what it stands for, and how long it is there: the one machine
/// of the one person going by it that takes messages as a whole (its address), or why it can't be sent to (`Some`
/// why): more than one person goes by it, or that person has more than one such machine. Neither where its one person
/// has no such machine: it is theirs all the same, so a shorter name leading it still names either (`lead`). None
/// where no one goes by it, or it is someone's account, which is theirs.
fn by_nickname(text: &str, picks: &[Pick]) -> Option<(usize, Option<String>, Option<String>)> {
    let mut found: Vec<(&str, usize)> = picks
        .iter()
        .filter_map(|p| p.person_name.as_deref())
        .filter_map(|n| Some((n, nickname_at(text, n)?)))
        .collect();
    found.sort_by_key(|&(_, len)| std::cmp::Reverse(len));
    let &(name, len) = found.first()?;
    let typed = &text[..len];
    // `@Max Chen hi`, where one goes by Max and another by Max Chen: either may be meant.
    if let Some(&(shorter, _)) = found.iter().find(|&&(_, l)| l < len) {
        let why =
            format!("@{typed}：「{shorter}」和「{typed}」都是同事的昵称，分不清要发给谁，请从 @ 列表里选，或者写账号");
        return Some((len, Some(why), None));
    }
    let account = |p: &Pick| {
        p.person.eq_ignore_ascii_case(typed)
            || (!util::bare(typed).is_empty() && util::bare(&p.person) == util::bare(typed))
    };
    if picks.iter().any(account) {
        return None;
    }
    let goes_by = |p: &&Pick| p.person_name.as_deref().is_some_and(|n| same_nickname(n, name));
    let mut people: Vec<&str> = picks.iter().filter(goes_by).map(|p| p.person.as_str()).collect();
    people.sort();
    people.dedup();
    if let [_, _, ..] = people[..] {
        // Each by what is theirs alone: their machines as a whole, else their projects.
        let theirs = |person: &str| {
            let of: Vec<&Pick> = picks.iter().filter(|p| p.person == person && p.session.is_none()).collect();
            let devices: Vec<String> =
                of.iter().filter(|p| p.device.is_some()).map(|p| format!("@{}", p.handle)).collect();
            let named = if devices.is_empty() {
                of.iter().take(3).map(|p| format!("@{}", p.handle)).collect()
            } else {
                devices
            };
            named.join(" 或 ")
        };
        let shown: Vec<String> = people.iter().map(|p| util::person_shown(p, Some(name))).collect();
        let pick: Vec<String> = people.iter().map(|p| theirs(p)).collect();
        let why = format!(
            "有 {} 位同事的昵称是「{name}」：{}。昵称可以重名，请用账号选一位：{}",
            people.len(),
            shown.join("、"),
            pick.join("、")
        );
        return Some((len, Some(why), None));
    }
    let devices: Vec<&Pick> = picks.iter().filter(|p| p.device.is_some() && goes_by(p)).collect();
    match devices[..] {
        // Theirs, though nothing it alone can be sent to: still a nickname a shorter name may lead (`lead`).
        [] => Some((len, None, None)),
        [one] => Some((len, None, Some(one.address.clone()))),
        _ => {
            let named: Vec<String> = devices.iter().map(|p| format!("@{}", p.handle)).collect();
            Some((len, Some(format!("@{typed} 对应不止一个地址：{}，请选其中一个", named.join("、"))), None))
        }
    }
}

/// Whether two nicknames are the same, as a person reads them: letters in either case alike.
fn same_nickname(a: &str, b: &str) -> bool {
    a.chars().flat_map(char::to_lowercase).eq(b.chars().flat_map(char::to_lowercase))
}

/// How long the nickname `name` is where `text` starts with it (letters in either case alike), standing alone: then
/// the end, a space, or what parts a name from a message (`:`, `：`, `,`, `，`). Characters of its script go on into
/// words (`陈汉斌的项目`), so nothing else ends it.
fn nickname_at(text: &str, name: &str) -> Option<usize> {
    let count = name.chars().count();
    let len = text.char_indices().nth(count).map_or(text.len(), |(i, _)| i);
    if text.chars().count() < count || !same_nickname(&text[..len], name) {
        return None;
    }
    text[len..].chars().next().is_none_or(|c| c.is_whitespace() || matches!(c, ':' | '：' | ',' | '，')).then_some(len)
}

/// Whether `text` starts with `name` (whatever its case) standing alone.
fn starts_with_name(text: &str, name: &str) -> bool {
    let Some(head) = text.get(..name.len()) else { return false };
    if !head.eq_ignore_ascii_case(name) {
        return false;
    }
    text[name.len()..]
        .chars()
        .next()
        .is_none_or(|c| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@' | '/')))
}

/// The message after the name: without the space (or a colon or comma) that parts them.
fn message(rest: &str) -> &str {
    let rest = rest.trim_start();
    let rest = rest.strip_prefix([':', '：', ',', '，']).unwrap_or(rest);
    rest.trim()
}

/// What became of a prompt, for the host to show (and, `send`, to keep from its model).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Receipt {
    /// It was meant as a send (sent or not): the host doesn't pass it on.
    pub send: bool,
    /// Sent: the receiving machine (or this one's outbox) has it.
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// The exact address it went to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// The session confirmed by the receiving machine, never inferred from the requested project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// As sending said: `pushed`, `delivered`, `queued`, `received`, `inbox`, `held`, `refused`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// The same message from the same session went out just before: this is that one's receipt, not a new send.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub duplicate: bool,
    /// Not known to have gone out, and it may have (its send didn't say in time, or another was sending it): the host
    /// gives the person no copy to send again, as for one that went.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub maybe_sent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The receipt shown to the person.
    pub text: String,
}

impl Receipt {
    fn pass() -> Self {
        Receipt::default()
    }

    fn refused(handle: Option<String>, to: Option<String>, error: String) -> Self {
        let text = format!("没有发出：{error}");
        Receipt { send: true, handle, to, error: Some(error), text, ..Default::default() }
    }

    /// Not known to have gone, and it may have: never said to be "not sent".
    fn unsure(handle: Option<String>, to: Option<String>, error: String) -> Self {
        let text = format!("结果不确定：{error}");
        Receipt { send: true, maybe_sent: true, handle, to, error: Some(error), text, ..Default::default() }
    }
}

/// How long a send waits, at most: for the directory, for the receiving machine to say it took the message, then (it
/// hasn't yet) for how it stands here. All of it (`BUDGET`) inside the 10 s agents give a prompt-submit hook.
const LOOKUP: Duration = Duration::from_secs(3);
const SENDING: Duration = Duration::from_secs(3);
const STANDING: Duration = Duration::from_millis(1500);
pub const BUDGET: Duration = Duration::from_millis(7500);

/// What a send takes once it is handed to the daemon: to hear the receiving machine took it, else to see how it stands
/// here. With less left before `Context::deadline` it isn't handed over: the daemon sends what it was handed, whatever
/// becomes of whoever asked.
const AFTER_HANDING: Duration = Duration::from_millis(SENDING.as_millis() as u64 + STANDING.as_millis() as u64);

/// Less time than this to look the picks up in isn't worth asking the daemon for.
const LEAST_LOOKUP: Duration = Duration::from_millis(500);

/// Why a send wasn't begun: too little time left before its host stops waiting (`Context::deadline`).
const TOO_SLOW: &str = concat!(crate::brand!(), " 现在太慢，这次没有发，请稍后再试");

/// How long the same message from the same session counts as sent again by mistake (a second Enter, a host's hook
/// running after its mod).
const AGAIN_WITHIN: Duration = Duration::from_secs(30);

/// How long a send that may have gone out, its daemon gone before it said (`Unsure::closed`), is looked up before the
/// same message goes again: well over a daemon's restart, and the person seeing it may have gone.
const UNSURE_KEPT: Duration = Duration::from_secs(600);

/// Sends `prompt` from the session `from` if it is a send (`read`), as that session, checked against the directory
/// as it is now. Never sends the same message from the same session twice within `AGAIN_WITHIN`.
pub async fn send(link: &Arc<Link>, from: &str, prompt: &str, ctx: &Context) -> Receipt {
    // Not even a name: nothing to ask the daemon.
    if !may_lead(prompt, ctx) {
        return Receipt::pass();
    }
    // Looked up in what time leaves before a send after it (`Context::deadline`); with too little, told apart without
    // the daemon, as when it can't be asked.
    let dir = match lookup_time(ctx.left()) {
        None => Err(TOO_SLOW.to_string()),
        Some(lookup) => {
            let who = link.call::<Directory>(Request::Who {
                me: Some(from.to_string()),
                filter: None,
                all: true,
                recent: true,
            });
            match tokio::time::timeout(lookup, who).await {
                Ok(Ok(d)) => Ok(d),
                Ok(Err(e)) => Err(unusable(&format!("{e:#}"))),
                Err(_) if lookup < LOOKUP => Err(TOO_SLOW.to_string()),
                Err(_) => Err(unusable(&format!("no answer from {} in {}s", crate::BRAND, LOOKUP.as_secs()))),
            }
        }
    };
    let seen = Seen::new();
    let mut known = Known::default();
    // And the asking session as what it sends is recorded from now: its address here (`person/name`).
    let (picks, sender) = match dir {
        Ok(d) => {
            let picks = picks(&d);
            seen.note(&picks);
            let me = d.sessions.iter().find(|r| r.is_me);
            known.me = me.map(|r| format!("{}@{}/{}", r.person, r.machine, r.name));
            (picks, me.map(|r| r.address.clone()))
        }
        // Only what the host offered can still be told apart from a prompt for its model.
        Err(why) => {
            known.seen = seen.load().0;
            return match read_with(prompt, &[], ctx, &known) {
                Verdict::Pass => Receipt::pass(),
                Verdict::Send { handle, .. } | Verdict::Refuse { handle, .. } => {
                    Receipt::refused(Some(handle), None, why)
                }
            };
        }
    };
    known.seen = seen.load().0;
    match read_with(prompt, &picks, ctx, &known) {
        Verdict::Pass => Receipt::pass(),
        Verdict::Refuse { handle, why } => Receipt::refused(Some(handle), None, why),
        Verdict::Send { pick, handle, body } => {
            let by = Sender { key: from, address: sender.as_deref() };
            deliver(link, by, &pick, handle, &body, &Ledger::new(), ctx.deadline).await
        }
    }
}

/// How long the picks may be looked up in with `left` before whoever asked stops being waited on (`Context::deadline`):
/// what leaves a send its time after it (`AFTER_HANDING`), and `LOOKUP` at most. None: too little to ask in.
fn lookup_time(left: Option<Duration>) -> Option<Duration> {
    let t = left.map_or(LOOKUP, |left| left.saturating_sub(AFTER_HANDING).min(LOOKUP));
    (t >= LEAST_LOOKUP).then_some(t)
}

/// Why a send wasn't begun when the daemon can't be asked (`error`, what asking it said).
fn unusable(error: &str) -> String {
    format!("{} 现在用不了（{}）", crate::BRAND, util::one_line(error, 300))
}

/// The session a prompt is sent from: its key, and its address here when the daemon said (what its messages are
/// recorded as from, until it goes by another name).
#[derive(Clone, Copy)]
struct Sender<'a> {
    key: &'a str,
    address: Option<&'a str>,
}

/// The names (handles and exact addresses) that were picks on this machine lately, and where each went: a prompt led by
/// one that is gone since is told so, never handed to its model as a prompt that names nobody (`read_with`).
pub struct Seen {
    path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Was {
    address: String,
    /// The project of the session it was (none for a project).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    /// When it was last a pick, ms since epoch.
    at: i64,
}

/// What an address file's name is kept under, beside the `@` names (which never start so).
const FILE: &str = "file:";

/// How long a name that is no pick any more is still known as one that was; and how stale a time is let get before it
/// is written again (each look at the picks would write the file otherwise).
const SEEN_FOR_MS: i64 = 30 * 24 * 3_600_000;
const SEEN_AGAIN_MS: i64 = 3_600_000;

/// How long an address file's name isn't given to another address, after it last stood for one: well over how long a
/// list that shows it may stay open (`address_files::named`).
const FILE_KEPT_MS: i64 = 24 * 3_600_000;

/// What each address file's name stood for lately, by name (without `FILE`).
fn files_of(all: &BTreeMap<String, Was>, now: i64) -> BTreeMap<String, String> {
    let kept = all.iter().filter(|(_, was)| now - was.at < FILE_KEPT_MS);
    kept.filter_map(|(name, was)| Some((name.strip_prefix(FILE)?.to_string(), was.address.clone()))).collect()
}

impl Seen {
    pub fn new() -> Self {
        Seen { path: crate::paths::home().join("at-seen.json") }
    }

    /// What it keeps, and whether it read as it should (none kept is fine; one that doesn't read is rewritten).
    fn load(&self) -> (BTreeMap<String, Was>, bool) {
        self.read().unwrap_or_default()
    }

    /// `load`, or none where the file is there and can't be read now: on Windows, while another writer puts its own in
    /// place, opening it fails for a moment. Tried again a few times first; whoever can't read it then writes nothing
    /// over it (`note`), which would leave out all it keeps.
    fn read(&self) -> Option<(BTreeMap<String, Was>, bool)> {
        for _ in 0..20 {
            match std::fs::read_to_string(&self.path) {
                Ok(s) => {
                    return Some(serde_json::from_str(&s).map_or_else(|_| (BTreeMap::new(), false), |all| (all, true)));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some((BTreeMap::new(), true)),
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        None
    }

    /// What each address file's name stood for lately, which a new one for another address doesn't take.
    pub fn files(&self) -> BTreeMap<String, String> {
        files_of(&self.load().0, util::now_ms())
    }

    /// Keeps the picks now as seen (by handle, exact address and address file), and forgets what is long gone.
    pub fn note(&self, picks: &[Pick]) {
        let now = util::now_ms();
        let Some((mut all, sound)) = self.read() else { return };
        let before = all.len();
        let mut changed = !sound;
        let files = address_files::names(picks, &files_of(&all, now));
        for p in picks {
            // Codex's file, and Claude Code's of the same name as `.md`.
            let file = files
                .iter()
                .filter(|(_, a)| *a == p.address)
                .flat_map(|(f, _)| [format!("{FILE}{f}"), format!("{FILE}{f}{}", address_files::MD)]);
            let names: Vec<String> =
                [p.handle.to_lowercase(), p.address.to_lowercase()].into_iter().chain(file).collect();
            for name in names {
                let project = p.session.is_some().then(|| p.project.clone());
                let fresh = Was { address: p.address.clone(), project, at: now };
                match all.get_mut(&name) {
                    Some(was) if was.address == p.address && now - was.at < SEEN_AGAIN_MS => {}
                    Some(was) => (*was, changed) = (fresh, true),
                    None => (_, changed) = (all.insert(name, fresh), true),
                }
            }
        }
        all.retain(|_, was| now - was.at < SEEN_FOR_MS);
        if !changed && all.len() == before {
            return;
        }
        // Several processes write it (the daemon, each `at` a host runs): each through a file of its own, put in place
        // whole, so none sees another's half written.
        let tmp = self.path.with_extension(format!("json.{}.{}.tmp", std::process::id(), ulid::Ulid::generate()));
        let Ok(text) = serde_json::to_string(&all) else { return };
        if std::fs::write(&tmp, text).is_err() || std::fs::rename(&tmp, &self.path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// Sends `body` to `pick` from `by`, once: a second call for the same message is told how the first went. Not begun with
/// less than `AFTER_HANDING` left before `deadline` (`Context::deadline`): "not sent", which it then wasn't.
async fn deliver(
    link: &Arc<Link>,
    by: Sender<'_>,
    pick: &Pick,
    handle: String,
    body: &str,
    ledger: &Ledger,
    deadline: Option<tokio::time::Instant>,
) -> Receipt {
    let from = by.key;
    let key = ledger.key(from, &pick.address, body);
    let not_known = |handle: String, error: String| Receipt::unsure(Some(handle), Some(pick.address.clone()), error);
    let in_time = || deadline.is_none_or(|d| d.saturating_duration_since(tokio::time::Instant::now()) >= AFTER_HANDING);
    match ledger.claim(&key).await {
        // Not begun: given back, so the same message may go the next time.
        Claim::Mine if !in_time() => {
            ledger.release(&key);
            return Receipt::refused(Some(handle), Some(pick.address.clone()), TOO_SLOW.into());
        }
        Claim::Mine => {}
        Claim::Done(mut r) => {
            r.duplicate = true;
            r.text = format!("同一条消息刚才已经发过，这次没有再发。{}", r.text);
            return r;
        }
        // Another call of this session's is sending it: gone already, by this machine's record of it from this
        // session, or still not known.
        Claim::Unknown => {
            let since = util::now_ms() - AGAIN_WITHIN.as_millis() as i64 - 1000;
            if let Looked::Went(record) = sent_since(link, pick, body, since, by.address, deadline).await {
                return sent_before(ledger, &key, handle, pick, &record);
            }
            let error = format!("同一条消息刚才正在发送，还不知道结果；这次没有再发，请用 `{} sent` 查看", crate::CLI);
            return not_known(handle, error);
        }
        // Sent before, and how that went was never said: by this machine's record of it, every one since then, from
        // the session as it was then (it may go by another name since).
        Claim::Unsure(u) => match sent_since(link, pick, body, u.since, u.sender.as_deref(), deadline).await {
            Looked::Went(record) => return sent_before(ledger, &key, handle, pick, &record),
            // The daemon that was asked is gone, and the one now keeps no such message at all (of all it sent since,
            // from any session): it never took it. Sent now, by one call, if it can be in time: another trying it at
            // once hears it isn't known yet. The same words from another session, or what can't all be read, aren't
            // known either way.
            Looked::None if u.closed && in_time() && ledger.again(&key) => {}
            _ => {
                let error = format!(
                    "上一次发送这条消息时没有得到结果，还不知道是否已经发出；这次没有再发，请用 `{} sent` 查看",
                    crate::CLI
                );
                return not_known(handle, error);
            }
        },
    }
    let req = Request::Send {
        idempotency_key: None,
        expected_team: None,
        from: from.to_string(),
        to: pick.address.clone(),
        body: body.to_string(),
        summary: None,
        reply_to: None,
        wake: true,
        notify: false,
        files: Vec::new(),
        typed: true,
        board_id: None,
    };
    let since = util::now_ms() - 1000;
    let r = match tokio::time::timeout(SENDING, link.call::<SendResult>(req)).await {
        Ok(Ok(r)) => receipt(handle, pick, &r),
        // The daemon went (exited, or was killed) once it was asked, before it said: it may have taken the message, and
        // then sends it when it is back. Never "not sent": kept as may have gone, so trying again asks its record.
        Ok(Err(e)) if e.is::<Unanswered>() => {
            ledger.unsure(&key, &Unsure { since, closed: true, sender: by.address.map(String::from) });
            let error = format!(
                "发送时 {} 断开了，消息可能已经发出，它重新启动后会接着送。请用 `{} sent` 查看，不要重发",
                crate::BRAND,
                crate::CLI
            );
            return not_known(handle, error);
        }
        // It never went (no daemon to ask, or it refused it).
        Ok(Err(e)) => {
            Receipt::refused(Some(handle), Some(pick.address.clone()), util::one_line(&format!("{e:#}"), 500))
        }
        // The receiving machine hasn't said yet (the daemon goes on sending, and tries again): it is on its way, by
        // this session's record of it.
        Err(_) => match on_its_way(link, from, pick, body, since).await {
            Some(record) => underway(handle, pick, &record),
            // Not even that: it may have gone out. Kept as being sent, so it isn't sent again while that can't be told.
            None => {
                ledger.unsure(&key, &Unsure { since, closed: false, sender: by.address.map(String::from) });
                let error = format!(
                    "{} 没有及时说发送结果，消息可能已经发出。请用 `{} sent` 查看，不要重发",
                    crate::BRAND,
                    crate::CLI
                );
                return not_known(handle, error);
            }
        },
    };
    // A failure may be tried again; what went out is kept, so it isn't sent twice.
    if r.ok {
        ledger.done(&key, &r)
    } else {
        ledger.release(&key)
    }
    r
}

/// The receipt of a message this machine's record says went before, sent again: that one, kept as done.
fn sent_before(ledger: &Ledger, key: &str, handle: String, pick: &Pick, record: &MessageRecord) -> Receipt {
    let id = record.message.id.clone();
    let state = if record.stage.is_empty() { record.status.clone() } else { record.stage.clone() };
    let mut text = format!(
        "同一条消息刚才已经发出（消息 ID {id}，现在：{state}），这次没有再发；可以用 `{} sent` 查看",
        crate::CLI
    );
    if let Some(session) = &record.delivered_session {
        text.push_str(&format!("；收件会话：{session}"));
    }
    let r = Receipt {
        send: true,
        ok: true,
        handle: Some(handle),
        to: Some(pick.address.clone()),
        id: Some(id),
        state: Some(state),
        duplicate: true,
        delivered_session: record.delivered_session.clone(),
        text,
        ..Default::default()
    };
    ledger.done(key, &r);
    r
}

/// This session's record of the message, sent to `pick` since `since`.
async fn on_its_way(link: &Arc<Link>, from: &str, pick: &Pick, body: &str, since: i64) -> Option<MessageRecord> {
    record_of(link, from, pick, body, since).await.ok().flatten()
}

/// How many of this machine's records `sent_since` reads at a time, and how many times at most.
const PAGE: u32 = 500;
const PAGES: u32 = 4;

/// What this machine's records say of a message sent to an address, in some words, from a session.
#[derive(Debug)]
enum Looked {
    /// That session sent it: here it is.
    Went(Box<MessageRecord>),
    /// No session sent those words there.
    None,
    /// Not known: only another session sent the same (or which one sent it can't be told), or they couldn't all be
    /// read, in time or at all.
    Unclear,
}

/// Whether `sender` (a session's address, as its messages were recorded then) sent `body` to `pick` since `since`: read
/// from every message this machine sent since then, not only the latest. The same words to the same address from
/// another session are never taken for it (that would credit one session with another's message): unclear.
async fn sent_since(
    link: &Arc<Link>,
    pick: &Pick,
    body: &str,
    since: i64,
    sender: Option<&str>,
    deadline: Option<tokio::time::Instant>,
) -> Looked {
    // Up to now, fixed: what is sent meanwhile comes after it, so it doesn't move what is read page by page.
    let until = util::now_ms();
    let mut others = false;
    for page in 0..PAGES {
        // Each page within what is left before `deadline`: past it, not known.
        let wait =
            deadline.map_or(STANDING, |d| STANDING.min(d.saturating_duration_since(tokio::time::Instant::now())));
        if wait.is_zero() {
            return Looked::Unclear;
        }
        let filter = MessageFilter {
            direction: Some(Direction::Outgoing),
            since: Some(since),
            until: Some(until),
            limit: Some(PAGE),
            offset: page * PAGE,
            ..Default::default()
        };
        let call = link.call::<Vec<MessageRecord>>(Request::Messages { filter });
        let Ok(Ok(rows)) = tokio::time::timeout(wait, call).await else { return Looked::Unclear };
        for r in rows.iter().filter(|r| r.requested_recipient == pick.address && r.message.body == body.trim()) {
            match sender {
                Some(s) if r.message.from == s => return Looked::Went(Box::new(r.clone())),
                _ => others = true,
            }
        }
        if rows.len() < PAGE as usize {
            return if others { Looked::Unclear } else { Looked::None };
        }
    }
    Looked::Unclear
}

/// This session's record of the message, sent to `pick` since `since`, among the latest it sent, if it has one; `Err`
/// while the daemon can't say. For one just sent: whether it is on its way.
async fn record_of(
    link: &Arc<Link>,
    from: &str,
    pick: &Pick,
    body: &str,
    since: i64,
) -> Result<Option<MessageRecord>, ()> {
    let call = link.call::<Vec<MessageRecord>>(Request::Sent { from: from.to_string(), message_id: None });
    let list = tokio::time::timeout(STANDING, call).await.map_err(|_| ())?.map_err(|_| ())?;
    Ok(list
        .into_iter()
        .find(|r| r.requested_recipient == pick.address && r.message.body == body.trim() && r.message.sent_at >= since))
}

fn underway(handle: String, pick: &Pick, record: &MessageRecord) -> Receipt {
    let id = record.message.id.clone();
    // One line. Claude Code keeps this hook reason on a single system line and replaces a newline with U+FFFD.
    let text = format!(
        "{} 正在送往 {}，{} 那边还没确认收到；可以用 `{} sent` 查看 · 消息 ID {id}",
        sent_text(pick, record.delivered_session.as_deref()),
        pick.address,
        pick.person,
        crate::CLI
    );
    let state = Some(if record.stage.is_empty() { record.status.clone() } else { record.stage.clone() });
    Receipt {
        send: true,
        ok: true,
        handle: Some(handle),
        to: Some(pick.address.clone()),
        id: Some(id),
        state,
        delivered_session: record.delivered_session.clone(),
        text,
        ..Default::default()
    }
}

fn receipt(handle: String, pick: &Pick, r: &SendResult) -> Receipt {
    let Some(rc) = r.recipients.first() else {
        return Receipt::refused(Some(handle), Some(pick.address.clone()), "没有找到收件人".into());
    };
    let id = r.ids.first().cloned();
    let note = util::one_line(&rc.note, 300);
    if rc.state == "refused" {
        let mut out =
            Receipt::refused(Some(handle), Some(rc.address.clone()), format!("{} 拒收了：{note}", pick.person));
        out.id = id;
        out.state = Some(rc.state.clone());
        return out;
    }
    // The requested address alone does not prove which session accepted it.
    let delivered_session = rc.delivered_session.clone();
    // One line. Claude Code keeps this hook reason on a single system line and replaces a newline with U+FFFD.
    let text = format!("{} {}", sent_text(pick, delivered_session.as_deref()), stage(rc));
    Receipt {
        send: true,
        ok: true,
        handle: Some(handle),
        to: Some(pick.address.clone()),
        id,
        state: Some(rc.state.clone()),
        delivered_session,
        duplicate: false,
        maybe_sent: false,
        error: None,
        text,
    }
}

fn sent_text(pick: &Pick, delivered: Option<&str>) -> String {
    // A machine as a whole: the session its desk had take it, once that machine says (none is called `-…`: its desk).
    if let Some(shown) = &pick.device {
        let session = delivered.and_then(|a| a.split_once('/')).map(|(_, s)| s).filter(|s| !s.starts_with('-'));
        let then = session
            .filter(|s| !s.is_empty())
            .map_or("由它选项目，开新会话接待".into(), |s| format!("会话 {s} 接待"));
        return format!("✅ 已发出：{shown} 这台电脑，{then}。上方“已阻止 / blocked”只表示未交给 AI。");
    }
    let person = pick.person_name.as_ref().map_or_else(|| pick.person.clone(), |n| format!("{n}（{}）", pick.person));
    let project = pick.project_name.as_deref().unwrap_or(&pick.project);
    let session =
        delivered.and_then(|a| a.split_once('/').map(|(_, s)| s)).filter(|s| !s.is_empty()).unwrap_or("等待分配");
    format!("✅ 已发出：{person} / {project} / {session}。上方“已阻止 / blocked”只表示未交给 AI。")
}

/// The message's status, the words before the explanation that used to follow them.
fn stage(rc: &Recipient) -> String {
    match rc.state.as_str() {
        "queued" => "排队中".into(),
        "received" if rc.delivered_session.is_some() => "对方已接收".into(),
        "pushed" | "delivered" | "received" | "inbox" | "held" => "已送达".into(),
        other => other.into(),
    }
}

/// What this machine sent from prompts lately, one file per message (named by its session, address and text), so a
/// prompt seen twice (by a host's mod, then its hook) goes out once: empty while it is being sent, then its receipt;
/// or, a send that never said how it went, since when (`Unsure`), so the same message again is looked up first.
struct Ledger {
    dir: PathBuf,
}

enum Claim {
    /// Not sent lately: this call sends it.
    Mine,
    /// Sent just before.
    Done(Receipt),
    /// Being sent by another call, which hasn't said how it went.
    Unknown,
    /// Sent before, and how that went was never said.
    Unsure(Unsure),
}

/// A send that never said how it went.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Unsure {
    /// From when its record would be (ms since epoch).
    since: i64,
    /// The daemon's connection closed before it said (`Unanswered`): that daemon is gone, and what it took it kept, so
    /// no record of it, once a daemon can be asked, means it never took it. Else it only didn't say in time.
    closed: bool,
    /// The sending session's address then (`Sender::address`): what its record would be from, whatever it goes by
    /// since. None when the daemon didn't say: then no record is taken for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sender: Option<String>,
}

/// How a ledger file keeps an `Unsure` (a `Receipt` reads otherwise).
#[derive(Serialize, Deserialize)]
struct Marked {
    unsure: Unsure,
}

/// The `Unsure` a ledger file keeps, if that is what it keeps.
fn unsure_in(path: &Path) -> Option<Unsure> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<Marked>(&text).ok().map(|m| m.unsure)
}

impl Ledger {
    fn new() -> Self {
        Ledger { dir: crate::paths::home().join("prompt-sends") }
    }

    fn key(&self, from: &str, to: &str, body: &str) -> String {
        blake3::hash(format!("{from}\0{to}\0{body}").as_bytes()).to_hex()[..32].to_string()
    }

    fn path(&self, key: &str) -> PathBuf {
        self.dir.join(key)
    }

    async fn claim(&self, key: &str) -> Claim {
        if std::fs::create_dir_all(&self.dir).is_err() {
            return Claim::Mine;
        }
        self.prune();
        let path = self.path(key);
        for _ in 0..2 {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Claim::Mine,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return Claim::Mine,
            }
            if old(&path) {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            // Another call is sending it: wait a little for how that went.
            for _ in 0..15 {
                if let Some(u) = unsure_in(&path) {
                    return Claim::Unsure(u);
                }
                if let Some(r) = std::fs::read_to_string(&path).ok().and_then(|s| serde_json::from_str(&s).ok()) {
                    return Claim::Done(r);
                }
                if !path.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if path.exists() {
                return Claim::Unknown;
            }
        }
        Claim::Mine
    }

    fn done(&self, key: &str, r: &Receipt) {
        if let Ok(text) = serde_json::to_string(r) {
            self.put(key, &text);
        }
    }

    /// Keeps it as sent, not known how (`Unsure`).
    fn unsure(&self, key: &str, u: &Unsure) {
        if let Ok(text) = serde_json::to_string(&Marked { unsure: u.clone() }) {
            self.put(key, &text);
        }
    }

    /// Takes an `Unsure` one to send again: this call's, unless another took it first (the one that makes its
    /// `.again` file, which goes as the ledger's files do).
    fn again(&self, key: &str) -> bool {
        let taken =
            std::fs::OpenOptions::new().write(true).create_new(true).open(self.dir.join(format!("{key}.again")));
        if taken.is_ok() {
            self.put(key, "");
        }
        taken.is_ok()
    }

    /// Puts `text` in the file whole, so none reads it half written.
    fn put(&self, key: &str, text: &str) {
        let tmp = self.dir.join(format!("{key}.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, self.path(key));
        }
    }

    fn release(&self, key: &str) {
        let _ = std::fs::remove_file(self.path(key));
    }

    fn prune(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return };
        for e in entries.flatten() {
            if old(&e.path()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// Whether a ledger file is past counting: `AGAIN_WITHIN` after it was written, or `UNSURE_KEPT` for a send whose
/// daemon went before it said.
fn old(path: &Path) -> bool {
    let kept = if unsure_in(path).is_some_and(|u| u.closed) { UNSURE_KEPT } else { AGAIN_WITHIN };
    std::fs::metadata(path).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age > kept))
}

/// `reason-network at list`: the picks a list shows (`shown`; those `query` finds, best first), as JSON: `{"ok": true, "picks": [...],
/// "waiting": [...]}`, and for a `query`, the `hints` to show in place of picks where it finds none; or `{"ok": false,
/// "error": ...}`, with `waiting` where that is for the person to hear when they name a teammate (a folder off the
/// network).
pub async fn list_json(from: Option<String>, query: Option<String>) -> serde_json::Value {
    let link = Link::existing();
    let call = link.call::<Directory>(Request::Who { me: from, filter: None, all: true, recent: true });
    match tokio::time::timeout(LOOKUP, call).await {
        Ok(Ok(d)) => {
            // Every pick is kept as seen and counts for who has none; the list shows a row per person (`shown`).
            let all = picks(&d);
            Seen::new().note(&all);
            let waiting = waiting(&d, &all);
            let mut picks = shown(&all);
            let mut out = serde_json::json!({ "ok": true, "waiting": waiting });
            if let Some(q) = query {
                picks = search(&picks, &q);
                if picks.is_empty() {
                    out["hints"] = serde_json::json!(hints(&waiting, &q));
                }
            }
            out["picks"] = serde_json::json!(picks);
            out
        }
        Ok(Err(e)) => {
            let error = format!("{e:#}");
            let mut waiting = Vec::new();
            if error.contains(crate::config::NOT_REGISTERED)
                && let Ok(Ok(t)) = tokio::time::timeout(LOOKUP, link.call::<TeamInfo>(Request::Team)).await
            {
                waiting = off_the_network(&t);
            }
            let mut out = serde_json::json!({ "ok": false, "error": error, "waiting": waiting });
            if let Some(q) = query {
                out["hints"] = serde_json::json!(hints(&waiting, &q));
            }
            out
        }
        Err(_) => {
            serde_json::json!({ "ok": false, "error": format!("no answer from {} in {}s", crate::BRAND, LOOKUP.as_secs()) })
        }
    }
}

/// What `reason-network at send` reads on stdin: the prompt, and what the host offered. Plain text is a prompt alone.
#[derive(Debug, Default, Deserialize)]
pub struct Input {
    pub prompt: String,
    #[serde(flatten)]
    pub ctx: Context,
}

impl Input {
    pub fn parse(stdin: &str) -> Input {
        serde_json::from_str(stdin).unwrap_or_else(|_| Input { prompt: stdin.to_string(), ctx: Context::default() })
    }
}

/// `reason-network at send`: the receipt, as JSON. Without a session to send as, a send is refused (a message comes
/// from a session, which its replies go back to).
pub async fn send_json(from: Option<String>, input: Input) -> Receipt {
    let link = Link::existing();
    match from {
        Some(from) => send(&link, &from, &input.prompt, &input.ctx).await,
        None => match read(&input.prompt, &[], &input.ctx) {
            Verdict::Pass if !may_lead(&input.prompt, &input.ctx) => Receipt::pass(),
            _ => {
                // Without a session nothing is sent, but a prompt that may be a send isn't handed on either.
                let who = link.call::<Directory>(Request::Who { me: None, filter: None, all: true, recent: true });
                let picks = match tokio::time::timeout(LOOKUP, who).await {
                    Ok(Ok(d)) => picks(&d),
                    _ => Vec::new(),
                };
                match read(&input.prompt, &picks, &input.ctx) {
                    Verdict::Pass => Receipt::pass(),
                    Verdict::Send { handle, pick, .. } => Receipt::refused(
                        Some(handle),
                        Some(pick.address),
                        "不知道是从哪个会话发的（缺少 --from）".into(),
                    ),
                    Verdict::Refuse { handle, why } => Receipt::refused(Some(handle), None, why),
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(person: &str, machine: &str, project: &str, status: &str, n: u32) -> SessionInfo {
        SessionInfo {
            address: format!("{person}/{project}"),
            name: project.into(),
            person: person.into(),
            machine: machine.into(),
            agent: "project".into(),
            cwd: "~".into(),
            repo: None,
            branch: None,
            status: status.into(),
            since: None,
            doing: None,
            tier: Tier::Push,
            unread: 0,
            is_me: false,
            sessions: Some(n),
            project: None,
            members: None,
            person_name: None,
        }
    }

    fn dir(rows: Vec<SessionInfo>) -> Directory {
        Directory {
            team: Some("t".into()),
            person: "me".into(),
            machine: "mine".into(),
            machines: vec![],
            sessions: rows,
            invite_line: None,
        }
    }

    /// The picks of `d` as if each were this machine's own: each with a file of its own (`shown`), for tests of the
    /// files themselves.
    fn here_picks(d: &Directory) -> Vec<Pick> {
        let mut p = picks(d);
        p.iter_mut().for_each(|p| p.here = true);
        p
    }

    fn handles(p: &[Pick]) -> Vec<(&str, &str)> {
        p.iter().map(|p| (p.handle.as_str(), p.address.as_str())).collect()
    }

    #[test]
    fn receipts_preserve_the_state_id_and_refusal_without_claiming_a_session() {
        let p = picks(&dir(vec![row("chunlin", "laptop", "warehouse", "idle", 1)])).remove(0);
        for (state, status) in [
            ("pushed", "已送达"),
            ("received", "已送达"),
            ("inbox", "已送达"),
            ("held", "已送达"),
            ("queued", "排队中"),
            ("refused", "拒收"),
        ] {
            let sent: SendResult = serde_json::from_value(serde_json::json!({ "ids": ["01M"], "recipients": [{ "address": p.address, "state": state, "note": "offline", "expect": "woken" }] })).unwrap();
            let r = receipt(p.handle.clone(), &p, &sent);
            assert_eq!(r.id.as_deref(), Some("01M"));
            assert_eq!(r.state.as_deref(), Some(state));
            assert_eq!(r.delivered_session, None);
            if state == "refused" {
                assert!(!r.ok && r.text.starts_with("没有发出：") && r.text.contains(status) && !r.text.contains("✅"));
            } else {
                assert!(r.ok);
                assert_eq!(
                    r.text,
                    format!(
                        "✅ 已发出：chunlin / warehouse / 等待分配。上方“已阻止 / blocked”只表示未交给 AI。 {status}"
                    )
                );
            }
        }
    }

    #[test]
    fn success_receipts_name_the_actual_session_or_wait_for_allocation() {
        let mut p = picks(&dir(vec![row("chunlin", "laptop", "warehouse", "idle", 1)])).remove(0);
        p.person_name = Some("春林".into());
        p.project_name = Some("仓库".into());
        assert_eq!(
            sent_text(&p, Some("chunlin/warehouse-claude")),
            "✅ 已发出：春林（chunlin） / 仓库 / warehouse-claude。上方“已阻止 / blocked”只表示未交给 AI。"
        );
        // A project address or an old peer doesn't prove a recipient session, even when only one is listed.
        assert_eq!(
            sent_text(&p, None),
            "✅ 已发出：春林（chunlin） / 仓库 / 等待分配。上方“已阻止 / blocked”只表示未交给 AI。"
        );
        p.person_name = None;
        p.project_name = None;
        assert_eq!(
            sent_text(&p, None),
            "✅ 已发出：chunlin / warehouse / 等待分配。上方“已阻止 / blocked”只表示未交给 AI。"
        );
    }

    #[test]
    fn receipt_uses_the_receivers_route_without_turning_allocation_into_delivery() {
        let p = picks(&dir(vec![row("chunlin", "laptop", "warehouse", "idle", 1)])).remove(0);
        for (state, status) in [("pushed", "已送达"), ("received", "对方已接收"), ("queued", "排队中")] {
            let sent: SendResult = serde_json::from_value(serde_json::json!({ "ids": ["01M"], "recipients": [{
                "address": p.address, "state": state, "note": "offline",
                "delivered_session": "chunlin/actual-claude"
            }] }))
            .unwrap();
            let r = receipt(p.handle.clone(), &p, &sent);
            assert_eq!(r.delivered_session.as_deref(), Some("chunlin/actual-claude"));
            assert_eq!(
                r.text,
                format!(
                    "✅ 已发出：chunlin / warehouse / actual-claude。上方“已阻止 / blocked”只表示未交给 AI。 {status}"
                )
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_known_route_is_kept_in_a_slow_or_duplicate_receipt_with_its_original_id() {
        let p = picks(&dir(vec![row("chunlin", "laptop", "warehouse", "idle", 1)])).remove(0);
        let mut value = record("01ORIGINAL", &p.address, "hello");
        value["delivered_session"] = "chunlin/actual-claude".into();
        let record: MessageRecord = serde_json::from_value(value).unwrap();
        let slow = underway(p.handle.clone(), &p, &record);
        assert!(slow.text.starts_with("✅ 已发出：chunlin / warehouse / actual-claude。"));
        assert!(slow.text.contains("还没确认收到") && slow.text.ends_with("消息 ID 01ORIGINAL"));
        let path = std::env::temp_dir().join(format!("reason-network-receipt-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&path).unwrap();
        let ledger = Ledger { dir: path.clone() };
        let duplicate = sent_before(&ledger, "duplicate", p.handle.clone(), &p, &record);
        assert!(
            duplicate.duplicate && duplicate.text.contains("这次没有再发") && duplicate.text.contains("01ORIGINAL")
        );
        assert!(duplicate.text.contains("收件会话：chunlin/actual-claude"));
        assert_eq!(duplicate.delivered_session, slow.delivered_session);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn a_project_is_picked_as_person_dash_project_and_by_its_exact_address_where_that_names_two() {
        let mut session = row("me", "mine", "api-claude", "idle", 0);
        session.sessions = None;
        let d = dir(vec![
            row("me", "mine", "notes", "idle", 1),
            row("chunlin", "laptop", "warehouse", "idle", 2),
            row("chunlin", "desktop", "warehouse", "offline", 0),
            row("chunlin", "laptop", "maxgent", "no sessions", 0),
            // `a-b` + `c` and `a` + `b-c` read alike.
            row("a-b", "m", "c", "idle", 1),
            row("a", "m", "b-c", "idle", 1),
            session,
        ]);
        let p = picks(&d);
        assert_eq!(
            handles(&p),
            vec![
                ("a@m/b-c", "a@m/b-c"),
                ("a-b@m/c", "a-b@m/c"),
                ("chunlin-warehouse@desktop", "chunlin@desktop/warehouse"),
                ("chunlin-maxgent", "chunlin@laptop/maxgent"),
                ("chunlin-warehouse@laptop", "chunlin@laptop/warehouse"),
                ("me-notes", "me@mine/notes"),
            ]
        );
        let desc = |a: &str| p.iter().find(|p| p.address == a).unwrap().description.clone();
        assert_eq!(desc("chunlin@laptop/warehouse"), "chunlin/warehouse · laptop · 在线 · 2 个会话");
        assert_eq!(desc("chunlin@desktop/warehouse"), "chunlin/warehouse · desktop · 离线，上线后送达");
        assert_eq!(desc("me@mine/notes"), "me/notes · 在线 · 1 个会话");
        assert!(p.iter().find(|p| p.address == "me@mine/notes").unwrap().mine);
    }

    #[test]
    fn sessions_are_picked_from_machines_that_list_them_and_only_while_online() {
        let mut wh = row("chunlin", "laptop", "warehouse", "busy", 2);
        wh.members = Some(vec![
            ProjectSession { name: "warehouse-claude".into(), agent: "claude-code".into(), status: "busy".into() },
            ProjectSession { name: "fix-ui".into(), agent: "codex".into(), status: "idle".into() },
            // Not one word: never a handle.
            ProjectSession { name: "fix ui".into(), agent: "codex".into(), status: "idle".into() },
        ]);
        let mut gone = row("chunlin", "desktop", "api", "offline", 0);
        gone.members =
            Some(vec![ProjectSession { name: "api-codex".into(), agent: "codex".into(), status: "idle".into() }]);
        let p = picks(&dir(vec![wh, gone]));
        assert_eq!(
            handles(&p),
            vec![
                ("chunlin-api", "chunlin@desktop/api"),
                ("chunlin-warehouse", "chunlin@laptop/warehouse"),
                ("chunlin-warehouse-fix-ui", "chunlin@laptop/fix-ui"),
                ("chunlin-warehouse-claude", "chunlin@laptop/warehouse-claude"),
            ]
        );
        assert_eq!(p[3].session.as_deref(), Some("warehouse-claude"));
        assert!(p[3].description.ends_with("claude-code · 正忙"), "{}", p[3].description);
        // The asking session isn't offered to itself; the others of its project are.
        let mut mine = row("me", "mine", "notes", "idle", 2);
        mine.members = Some(vec![
            ProjectSession { name: "notes-claude".into(), agent: "claude-code".into(), status: "busy".into() },
            ProjectSession { name: "notes-codex".into(), agent: "codex".into(), status: "idle".into() },
        ]);
        let mut asking = row("me", "mine", "notes-claude", "busy", 0);
        (asking.sessions, asking.is_me) = (None, true);
        let p = picks(&dir(vec![mine, asking]));
        assert_eq!(handles(&p), vec![("me-notes", "me@mine/notes"), ("me-notes-codex", "me@mine/notes-codex")]);
    }

    /// Typed after `@`, a name as its owner wrote it (a nickname, which two may share), or its sound, finds the pick;
    /// only a pick's handle sends.
    #[test]
    fn a_pick_is_found_by_its_names_as_written_or_their_sound_and_sent_only_by_its_handle() {
        let mut chunlin = row("chun-lin", "laptop", "cang-ku", "idle", 1);
        (chunlin.cwd, chunlin.person_name) = ("~/code/仓库".into(), Some("春林".into()));
        chunlin.members = Some(vec![ProjectSession {
            name: "cang-ku-claude".into(),
            agent: "claude-code".into(),
            status: "idle".into(),
        }]);
        // Sounds the same, from a machine that doesn't say a name; one going by the same nickname; one named in ASCII.
        let older = row("chunlin", "desk", "api", "idle", 1);
        let mut alex = row("alex", "mbp", "web", "idle", 1);
        alex.person_name = Some("春林".into());
        let mut liming = row("li-ming", "pc", "client", "idle", 1);
        liming.cwd = "/srv/client".into();
        let p = picks(&dir(vec![chunlin, older, alex, liming]));
        let found = |q: &str| search(&p, q).into_iter().map(|p| p.handle).collect::<Vec<_>>();
        let wh = |s: &str| format!("chun-lin-cang-ku{s}");
        // Both who go by 春林, each by their own handle; then the one whose name sounds so.
        assert_eq!(found("春林"), ["alex-web".to_string(), wh(""), "chunlin-api".into()]);
        assert_eq!(found("春林仓库"), [wh("")]);
        assert_eq!(found("仓库"), [wh("")]);
        assert_eq!(found("chunlin"), ["chunlin-api".to_string(), "alex-web".into(), wh("")]);
        assert_eq!(found("Chun-Lin"), [wh(""), "alex-web".into(), "chunlin-api".into()]);
        assert_eq!(found("chunlin仓库"), [wh("")]);
        assert_eq!(found("cangku"), [wh("")]);
        // A whole word first: `li` is all of li-ming's, and the start of `lin` (春林's); never a word's middle.
        assert_eq!(found("李"), ["li-ming-client".to_string(), "alex-web".into(), wh("")]);
        // Sessions once what is typed goes past their project's name: `-` after it, or some of their own name.
        assert_eq!(found("chun-lin-cang-ku-"), [wh("-claude"), wh("")]);
        assert_eq!(found("春林仓库-"), [wh(""), wh("-claude")]);
        assert_eq!(found("仓库-cl"), [wh("-claude")]);
        assert_eq!(found("claude"), [wh("-claude")]);
        assert_eq!(found("cla"), [wh("-claude")]);
        assert_eq!(found("cang-ku-cl"), [wh("-claude")]);
        assert_eq!(found("cang-ku"), [wh("")]);
        // Not a letter or two of it, nor from the middle of a word: `@c` isn't every `-claude` and `-codex`.
        for q in ["c", "cl", "laude", "u-cl"] {
            assert!(!found(q).contains(&wh("-claude")), "{q}");
        }
        assert!(found("").iter().all(|h| !h.ends_with("-claude")));
        assert_eq!(found("李明"), ["li-ming-client"]);
        assert!(found("ient").contains(&"li-ming-client".to_string()) && found("林明").is_empty());
        assert!(found("").len() == p.len() - 1 && found("！").is_empty());
        // Every way the characters read: deunicode's (`汉` as `yi`, as engines so far slugged it), and as they are.
        let chen = picks(&dir(vec![row("chen-yi-bin", "a", "x", "idle", 1), row("chen-han-bin", "b", "y", "idle", 1)]));
        let found = |q: &str| search(&chen, q).into_iter().map(|p| p.handle).collect::<Vec<_>>();
        assert_eq!(found("陈汉斌"), ["chen-han-bin-y", "chen-yi-bin-x"]);
        assert_eq!(found("汉斌"), ["chen-han-bin-y", "chen-yi-bin-x"]);
        // Its machine says it is 陈汉斌: typed as it is read, it is found too.
        assert_eq!(found("chenhanbin"), ["chen-han-bin-y"]);
        let mut said = row("chen-yi-bin", "a", "x", "idle", 1);
        said.person_name = Some("陈汉斌".into());
        let chen = picks(&dir(vec![said]));
        assert_eq!(chen[0].spellings, ["chen-han-bin-x"]);
        assert_eq!(search(&chen, "chenhanbin").len(), 1);
        // Shown as written; the one its machine names wrongly as neither.
        let of = |h: &str| p.iter().find(|p| p.handle == h).unwrap();
        assert_eq!(of(&wh("")).description, "春林（chun-lin）/仓库 · 在线 · 1 个会话");
        assert!(of(&wh("-claude")).description.starts_with("春林（chun-lin）/仓库 的会话 cang-ku-claude"));
        assert_eq!(of("alex-web").description, "春林（alex）/web · 在线 · 1 个会话");
        assert_eq!(of("alex-web").project_name, None);
        assert_eq!(of("li-ming-client").project_name, None);
        // Chinese finds; it never sends. A nickname two go by is refused, naming each by their handle.
        let ctx = Context::default();
        for prompt in ["@春林仓库 hi", "@仓库", "春林 hi"] {
            assert_eq!(read(prompt, &p, &ctx), Verdict::Pass, "{prompt}");
        }
        match read("@春林 接口更新了", &p, &ctx) {
            Verdict::Refuse { why, .. } => {
                assert!(why.contains("2 位") && why.contains("春林（alex）、春林（chun-lin）"), "{why}");
                assert!(why.contains("@alex-web、@chun-lin-cang-ku"), "{why}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(send_of(read("@chun-lin-cang-ku 接口更新了", &p, &ctx)).0, "chun-lin@laptop/cang-ku");
    }

    /// A nickname is anyone's, others' too: each who goes by it is found by it, and shown beside their own account,
    /// never alone. Only a pick's handle sends; the nickname alone, which three go by, is refused.
    #[test]
    fn a_nickname_finds_everyone_going_by_it_each_shown_beside_their_account() {
        let mut han = row("chenhanbin1101", "mbp", "maxgent", "idle", 2);
        han.person_name = Some("陈汉斌".into());
        // Another who reads the same, and one whose name reads otherwise.
        let mut other = row("chenhanbin2", "pc", "web", "idle", 1);
        other.person_name = Some("陈汉斌".into());
        let mut alex = row("alex7", "pc", "api", "idle", 1);
        alex.person_name = Some("陈汉斌".into());
        let p = picks(&dir(vec![han, other, alex]));
        let found = |q: &str| search(&p, q).into_iter().map(|p| p.handle).collect::<Vec<_>>();
        let all = ["alex7-api", "chenhanbin1101-maxgent", "chenhanbin2-web"];
        for q in ["陈汉斌", "陈汉", "chen-han-bin"] {
            assert_eq!(found(q), all, "{q}");
        }
        assert_eq!(found("chenhanbin"), ["chenhanbin1101-maxgent", "chenhanbin2-web", "alex7-api"]);
        assert_eq!(found("陈汉斌maxgent"), ["chenhanbin1101-maxgent"]);
        // Said by one machine of theirs, it goes with their projects on another, which doesn't say it.
        let mut said = row("chenhanbin1101", "mbp", "maxgent", "idle", 2);
        said.person_name = Some("陈汉斌".into());
        let (elsewhere, someone) =
            (row("chenhanbin1101", "imac", "notes", "idle", 0), row("bob", "pc", "x", "idle", 1));
        let both = picks(&dir(vec![elsewhere, said, someone]));
        let names: Vec<_> = both.iter().map(|p| (p.project.as_str(), p.person_name.as_deref())).collect();
        assert_eq!(names, [("x", None), ("notes", Some("陈汉斌")), ("maxgent", Some("陈汉斌"))]);
        let of = |h: &str| p.iter().find(|p| p.handle == h).unwrap();
        assert_eq!(of("chenhanbin1101-maxgent").description, "陈汉斌（chenhanbin1101）/maxgent · 在线 · 2 个会话");
        assert_eq!(of("chenhanbin2-web").description, "陈汉斌（chenhanbin2）/web · 在线 · 1 个会话");
        assert_eq!(of("alex7-api").description, "陈汉斌（alex7）/api · 在线 · 1 个会话");
        let ctx = Context::default();
        match read("@陈汉斌 hi", &p, &ctx) {
            Verdict::Refuse { why, .. } => assert!(
                why.contains("3 位") && why.contains("@alex7-api、@chenhanbin1101-maxgent、@chenhanbin2-web"),
                "{why}"
            ),
            other => panic!("{other:?}"),
        }
        assert_eq!(send_of(read("@chenhanbin1101-maxgent hi", &p, &ctx)).0, "chenhanbin1101@mbp/maxgent");
    }

    /// Two who go by one nickname are never told apart by a guess: written alone (`@春林 …`), it is refused, naming each
    /// by their handle (their machine as a whole, else their projects), whichever of them has a machine taking messages
    /// as a whole, and in whatever case it is written. Someone's account is theirs, whoever's nickname reads so; and
    /// where a handle starts a longer nickname, it names either, and is refused.
    #[test]
    fn a_nickname_two_go_by_is_never_sent_to_either_by_a_guess() {
        let ctx = Context::default();
        let refused = |prompt: &str, p: &[Pick]| match read(prompt, p, &ctx) {
            Verdict::Refuse { why, .. } => why,
            other => panic!("{prompt}: {other:?}"),
        };
        // Both with a machine taking messages as a whole.
        let mut alice = row("alice", "air", "web", "idle", 1);
        alice.person_name = Some("春林".into());
        let mut chunlin = row("chunlin", "xps", "api", "idle", 1);
        chunlin.person_name = Some("春林".into());
        let mut d = dir(vec![alice.clone(), chunlin.clone()]);
        d.machines = vec![machine("alice", "air", true), machine("chunlin", "xps", true)];
        let p = picks(&d);
        let why = refused("@春林 你好", &p);
        assert!(why.contains("春林（alice）、春林（chunlin）") && why.contains("@alice、@chunlin"), "{why}");
        // One of them without: their projects instead.
        d.machines[1].desk = false;
        let why = refused("@春林：你好", &picks(&d));
        assert!(why.contains("@alice、@chunlin-api"), "{why}");
        // Neither: still never handed on for a guess.
        d.machines[0].desk = false;
        assert!(refused("@春林 你好", &picks(&d)).contains("@alice-web、@chunlin-api"));
        // Letters in either case are the same nickname.
        let (mut max, mut max2) = (row("maxwell", "mbp", "a", "idle", 1), row("mchen", "pc", "b", "idle", 1));
        (max.person_name, max2.person_name) = (Some("Max".into()), Some("max".into()));
        let mut d = dir(vec![max.clone(), max2]);
        d.machines = vec![machine("maxwell", "mbp", true), machine("mchen", "pc", true)];
        assert!(refused("@MAX hi", &picks(&d)).contains("@maxwell、@mchen"));
        // One alone goes to their machine, as written in any case.
        let mut d = dir(vec![max]);
        d.machines = vec![machine("maxwell", "mbp", true)];
        assert_eq!(send_of(read("@max hi", &picks(&d), &ctx)).0, "maxwell@mbp");
        // A nickname reading as someone's account is theirs: bob's, never alice's.
        let mut alice = row("alice", "air", "web", "idle", 1);
        alice.person_name = Some("Bob".into());
        let mut d = dir(vec![alice.clone(), row("bob", "xps", "api", "idle", 1)]);
        d.machines = vec![machine("alice", "air", true), machine("bob", "xps", false)];
        assert_eq!(read("@Bob hi", &picks(&d), &ctx), Verdict::Pass);
        d.machines[1].desk = true;
        assert_eq!(send_of(read("@bob hi", &picks(&d), &ctx)).0, "bob@xps");
        // `@Max Chen`: one going by Max, or another going by Max Chen.
        let (mut a, mut b) = (row("maxwell", "mbp", "a", "idle", 1), row("mchen", "pc", "b", "idle", 1));
        (a.person_name, b.person_name) = (Some("Max".into()), Some("Max Chen".into()));
        let mut d = dir(vec![a, b]);
        d.machines = vec![machine("maxwell", "mbp", true), machine("mchen", "pc", true)];
        assert!(refused("@max chen 在吗", &picks(&d)).contains("「Max」和「max chen」"));
        assert!(refused("@Max Chen 在吗", &picks(&d)).contains("分不清"));
        assert_eq!(send_of(read("@mchen 在吗", &picks(&d), &ctx)).0, "mchen@pc");
        // `@bob smith`: bob's handle, or alice's nickname, whether or not her machine takes messages as a whole.
        alice.person_name = Some("bob smith".into());
        let mut d = dir(vec![alice, row("bob", "xps", "api", "idle", 1)]);
        d.machines = vec![machine("alice", "air", true), machine("bob", "xps", true)];
        assert!(refused("@bob smith 在吗", &picks(&d)).contains("分不清"));
        d.machines[0].desk = false;
        let p = picks(&d);
        assert!(refused("@bob smith 在吗", &p).contains("分不清"));
        assert!(refused("@Bob Smith", &p).contains("分不清"));
        assert_eq!(send_of(read("@bob 在吗", &p, &ctx)).0, "bob@xps");
        // A nickname no name leads, alone, with no such machine of its person's: no name here, as before.
        let mut alice = row("alice", "air", "web", "idle", 1);
        alice.person_name = Some("老板".into());
        let mut d = dir(vec![alice, row("bob", "xps", "api", "idle", 1)]);
        d.machines = vec![machine("alice", "air", false), machine("bob", "xps", true)];
        assert_eq!(read("@老板 在吗", &picks(&d), &ctx), Verdict::Pass);
    }

    /// A nickname set before an account of the same name joined (alice going by Bob, then bob joining with nothing to
    /// pick yet) never takes that account: not as alice's nickname anywhere in the directory (her rows here, which no
    /// teammate filtered, nor her other machine's), not shown, and `@bob` never goes to her machine.
    #[test]
    fn a_nickname_set_before_an_account_joined_never_takes_it() {
        let mut here = row("alice", "laptop", "api", "idle", 1);
        here.person_name = Some("Bob".into());
        let mut other = row("alice", "xps", "web", "idle", 1);
        other.person_name = Some("Bob".into());
        let mut d = dir(vec![here, other]);
        (d.person, d.machine) = ("alice".into(), "laptop".into());
        let mut me = machine("alice", "laptop", true);
        me.is_me = true;
        d.machines = vec![me, machine("alice", "xps", true), machine("bob", "mac", false)];
        let p = picks(&d);
        assert!(p.iter().all(|p| p.person_name.is_none()), "{p:?}");
        let xps = crate::device::devices(&d).remove(0);
        assert_eq!((xps.person_name, xps.shown.as_str()), (None, "alice（xps）"));
        let ctx = Context::default();
        for prompt in ["@bob hi", "@Bob hi", "@BOB 你好"] {
            assert!(
                !matches!(read(prompt, &p, &ctx), Verdict::Send { ref pick, .. } if pick.person == "alice"),
                "{prompt}: {:?}",
                read(prompt, &p, &ctx)
            );
        }
        assert!(!crate::render::directory_for_agent(&d).contains("Bob（alice）"));
        // Before bob joined, it was hers.
        d.machines.pop();
        assert_eq!(send_of(read("@Bob hi", &picks(&d), &ctx)).0, "alice@xps");
    }

    /// A machine of these people's, as `who` lists it: `desk`, its desk takes messages to it as a whole.
    fn machine(person: &str, machine: &str, desk: bool) -> MachineInfo {
        MachineInfo {
            person: person.into(),
            machine: machine.into(),
            endpoint: format!("{person}-{machine}"),
            is_me: false,
            online: true,
            link: None,
            rtt_ms: None,
            last_seen: None,
            verified: false,
            has_proof: false,
            desk,
            label: None,
        }
    }

    /// Picks with machines that take messages as a whole: chenhanbin1101 (陈汉斌) has one, bob two, and old's engine
    /// is from before desks; this machine has one too.
    fn with_devices() -> Directory {
        let mut chen = row("chenhanbin1101", "mbp", "maxgent", "idle", 2);
        chen.person_name = Some("陈汉斌".into());
        let mut d = dir(vec![
            chen,
            row("bob", "xps", "api", "idle", 1),
            row("bob", "air", "web", "idle", 0),
            row("old", "pc", "x", "idle", 1),
            row("me", "mine", "notes", "idle", 1),
        ]);
        let mut here = machine("me", "mine", true);
        here.is_me = true;
        d.machines = vec![
            here,
            machine("bob", "air", true),
            machine("bob", "xps", true),
            machine("chenhanbin1101", "mbp", true),
            machine("old", "pc", false),
        ];
        d
    }

    /// A teammate's machine whose desk takes messages is a pick of its own, before its projects: `@person`, or
    /// `@person@machine` where they have two machines, found by their name as written as well, and sent to that machine
    /// alone (`person@machine`), whose desk picks the project. A machine without one (an older engine, its `[lead]`
    /// off) has none, and its projects are picked as ever; nor is this machine one.
    #[test]
    fn a_machine_whose_desk_takes_messages_is_picked_by_its_persons_name() {
        let d = with_devices();
        let p = picks(&d);
        assert_eq!(
            handles(&p),
            [
                // Each person's machines as a whole first, what a message to them goes to by default; then the projects.
                ("bob@air", "bob@air"),
                ("bob@xps", "bob@xps"),
                ("bob-web", "bob@air/web"),
                ("bob-api", "bob@xps/api"),
                ("chenhanbin1101", "chenhanbin1101@mbp"),
                ("chenhanbin1101-maxgent", "chenhanbin1101@mbp/maxgent"),
                ("old-x", "old@pc/x"),
                ("me-notes", "me@mine/notes"),
            ]
        );
        let of = |h: &str| p.iter().find(|p| p.handle == h).unwrap();
        assert_eq!(
            of("chenhanbin1101").description,
            "陈汉斌（chenhanbin1101） · 整台电脑：由它选项目，开新会话接待 · 在线"
        );
        assert_eq!(of("bob@xps").description, "bob（xps） · 整台电脑：由它选项目，开新会话接待 · 在线");
        let found = |q: &str| search(&p, q).into_iter().map(|p| p.handle).collect::<Vec<_>>();
        for q in ["陈汉斌", "陈汉", "chenhan", "chen-han-bin"] {
            assert_eq!(found(q), ["chenhanbin1101", "chenhanbin1101-maxgent"], "{q}");
        }
        let ctx = Context::default();
        assert_eq!(
            send_of(read("@chenhanbin1101 你最近在忙什么？", &p, &ctx)),
            ("chenhanbin1101@mbp".into(), "chenhanbin1101".into(), "你最近在忙什么？".into())
        );
        assert_eq!(send_of(read("@chenhanbin1101@mbp hi", &p, &ctx)).0, "chenhanbin1101@mbp");
        assert_eq!(send_of(read("@bob@xps hi", &p, &ctx)).0, "bob@xps");
        assert_eq!(send_of(read("@chenhanbin1101-maxgent hi", &p, &ctx)).0, "chenhanbin1101@mbp/maxgent");
        // Two of bob's: `@bob` names neither, and is refused, never sent to one of them.
        match read("@bob hi", &p, &ctx) {
            Verdict::Refuse { why, .. } => assert!(why.contains("@bob@air") && why.contains("@bob@xps"), "{why}"),
            other => panic!("{other:?}"),
        }
        // No desk: `@old` is no name of a pick, and goes on to the model as ever.
        assert_eq!(read("@old hi", &p, &ctx), Verdict::Pass);
        // Sent: to that machine, which picks the project; the session that took it, once it says one.
        let took = |session: Option<&str>| {
            let r = SendResult {
                ids: vec!["01M".into()],
                recipients: vec![Recipient {
                    address: "chenhanbin1101/-lead".into(),
                    delivered_session: session.map(String::from),
                    state: "received".into(),
                    note: String::new(),
                    expect: None,
                    no_reply: false,
                }],
            };
            receipt("chenhanbin1101".into(), of("chenhanbin1101"), &r).text
        };
        let picks_one = "✅ 已发出：陈汉斌（chenhanbin1101） 这台电脑，由它选项目，开新会话接待。";
        assert!(took(None).starts_with(picks_one), "{}", took(None));
        assert!(took(Some("chenhanbin1101/-lead")).starts_with(picks_one));
        let session = took(Some("chenhanbin1101/maxgent-codex-2"));
        assert!(
            session.starts_with("✅ 已发出：陈汉斌（chenhanbin1101） 这台电脑，会话 maxgent-codex-2 接待。"),
            "{session}"
        );
        // A machine's own name shows, beside whose it is (it isn't exactly theirs), finds it, and is in its address
        // file's name; it is never what is sent to.
        let mut d = with_devices();
        d.machines[3].label = Some("陈汉斌的个人电脑".into());
        let p = picks(&d);
        let chen = p.iter().find(|p| p.handle == "chenhanbin1101").unwrap();
        assert!(
            chen.description.starts_with("陈汉斌的个人电脑（陈汉斌 · chenhanbin1101） · 整台电脑"),
            "{}",
            chen.description
        );
        assert_eq!(search(&p, "个人电脑").into_iter().map(|p| p.handle).collect::<Vec<_>>(), ["chenhanbin1101"]);
        // Its file is named as its person is shown: the label only describes it.
        let names = crate::address_files::names(&p, &BTreeMap::new());
        assert!(names.contains(&("陈汉斌（chenhanbin1101）".into(), "chenhanbin1101@mbp".into())), "{names:?}");
        assert_eq!(read("@个人电脑 hi", &p, &ctx), Verdict::Pass);
    }

    /// A person's name as written alone (`@陈汉斌`) goes to their machine as a whole, as `@chenhanbin1101` does: where
    /// it standing alone (then a space, the end, or `：`), and where only one machine of one person takes such
    /// messages; two are named, never one guessed. Where none does, or the name goes on into words, it is no name.
    #[test]
    fn a_persons_name_as_written_alone_goes_to_their_machine_as_a_whole() {
        let ctx = Context::default();
        let p = picks(&with_devices());
        for prompt in ["@陈汉斌 最近在忙什么", "@陈汉斌：最近在忙什么", "@陈汉斌，最近在忙什么"]
        {
            assert_eq!(
                send_of(read(prompt, &p, &ctx)),
                ("chenhanbin1101@mbp".into(), "陈汉斌".into(), "最近在忙什么".into()),
                "{prompt}"
            );
        }
        assert_eq!(read("@陈汉斌的项目怎么样了", &p, &ctx), Verdict::Pass);
        // Its project is named as it always was.
        assert_eq!(send_of(read("@chenhanbin1101-maxgent hi", &p, &ctx)).0, "chenhanbin1101@mbp/maxgent");
        // bob writes his name Bób, and has two machines that take such messages: both are named.
        let mut d = with_devices();
        for row in d.sessions.iter_mut().filter(|r| r.person == "bob") {
            row.person_name = Some("Bób".into());
        }
        match read("@Bób hi", &picks(&d), &ctx) {
            Verdict::Refuse { why, .. } => assert!(why.contains("@bob@air") && why.contains("@bob@xps"), "{why}"),
            other => panic!("{other:?}"),
        }
        // No machine of theirs takes them: their name as written is no name here, as before.
        d.machines.iter_mut().for_each(|m| m.desk = false);
        assert_eq!(read("@陈汉斌 hi", &picks(&d), &ctx), Verdict::Pass);
    }

    /// Without a machine that takes messages as a whole, the picks are what they were before machines could.
    #[test]
    fn without_a_desk_the_picks_are_as_before() {
        let mut d = with_devices();
        let before = picks(&dir(d.sessions.clone()));
        d.machines.iter_mut().for_each(|m| m.desk = false);
        assert_eq!(picks(&d), before);
    }

    /// A machine renamed is picked by its new name; what was picked by the old one is refused as gone, never sent to
    /// another.
    #[test]
    fn a_renamed_machine_is_picked_by_its_new_name_and_the_old_one_is_refused() {
        let d = with_devices();
        let before = picks(&d);
        let mut renamed = with_devices();
        renamed.machines[3].machine = "mbp2".into();
        renamed.sessions[0].machine = "mbp2".into();
        let after = picks(&renamed);
        let ctx = Context::default();
        assert_eq!(send_of(read("@chenhanbin1101 hi", &after, &ctx)).0, "chenhanbin1101@mbp2");
        // As a host offered it before (handle → the address then): gone, never the new one by the same handle.
        let offered = before.iter().find(|p| p.handle == "chenhanbin1101").unwrap();
        let ctx = Context { offered: [(offered.handle.clone(), offered.address.clone())].into(), ..Default::default() };
        match read("@chenhanbin1101 hi", &after, &ctx) {
            Verdict::Refuse { why, .. } => assert!(why.contains("已失效"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    /// A list shows a row a person: each machine of theirs that takes messages as a whole, its file named as they are
    /// shown (`陈汉斌（chenhanbin1101）`, `bob@xps` where they have two and no nickname), what follows `@` for it in
    /// brackets after the nickname, so typing either finds it; a prompt led by it goes to that machine alone. Projects
    /// and sessions of those machines aren't listed (typed out, they are sent to as ever); projects of machines without
    /// a desk (`old`, headless cloud nodes, and this machine itself) are listed.
    #[test]
    fn a_machines_address_file_goes_to_that_machine() {
        let p = picks(&with_devices());
        let names = crate::address_files::names(&p, &BTreeMap::new());
        let mut sorted: Vec<(&str, &str)> = names.iter().map(|(n, a)| (n.as_str(), a.as_str())).collect();
        sorted.sort();
        assert_eq!(
            sorted,
            [
                ("bob@air", "bob@air"),
                ("bob@xps", "bob@xps"),
                ("me-notes", "me@mine/notes"),
                ("old-x", "old@pc/x"),
                ("陈汉斌（chenhanbin1101）", "chenhanbin1101@mbp"),
            ]
        );
        // `at list` shows the same rows, every pick still known to `read`.
        let rows: Vec<String> = shown(&p).into_iter().map(|p| p.handle).collect();
        assert_eq!(rows, ["bob@air", "bob@xps", "chenhanbin1101", "old-x", "me-notes"]);
        let ctx = Context::default();
        for (typed, to) in [
            ("@chenhanbin1101-maxgent hi", "chenhanbin1101@mbp/maxgent"),
            ("@chenhanbin1101/maxgent hi", "chenhanbin1101@mbp/maxgent"),
            ("@bob-api hi", "bob@xps/api"),
            ("@old/x hi", "old@pc/x"),
            ("@old-x hi", "old@pc/x"),
        ] {
            assert_eq!(send_of(read(typed, &p, &ctx)).0, to, "{typed}");
        }
        // No nickname, one machine: its handle alone.
        let mut alone = with_devices();
        alone.sessions[0].person_name = None;
        let names = crate::address_files::names(&picks(&alone), &BTreeMap::new());
        assert!(names.contains(&("chenhanbin1101".into(), "chenhanbin1101@mbp".into())), "{names:?}");
        let d = std::env::temp_dir().join(format!("reason-network-at-device-{}", ulid::Ulid::generate()));
        let project = d.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let manifest = d.join("address-files.json");
        crate::address_files::sync(&manifest, std::slice::from_ref(&project), &[], None, &p, &BTreeMap::new());
        let line = std::fs::read_to_string(project.join(".rn/陈汉斌（chenhanbin1101）")).unwrap();
        assert!(line.starts_with("Starling 地址 chenhanbin1101@mbp：陈汉斌（chenhanbin1101） 的电脑 mbp"), "{line}");
        let ctx = Context { cwd: Some(project.clone()), manifest: Some(manifest.clone()), ..Default::default() };
        assert_eq!(
            send_of(read(".rn/陈汉斌（chenhanbin1101） 最近在忙什么", &p, &ctx)),
            ("chenhanbin1101@mbp".into(), "chenhanbin1101".into(), "最近在忙什么".into())
        );
        let _ = std::fs::remove_dir_all(d);
    }

    /// Where what is typed finds no pick, a teammate it names that has nothing to pick yet is said to, and why; or why
    /// there is nothing at all. Never for a file's path.
    #[test]
    fn a_teammate_with_nothing_to_pick_is_said_why_where_their_name_finds_nothing() {
        let machine = |person: &str, online: bool, last_seen: Option<i64>| MachineInfo {
            person: person.into(),
            machine: "m".into(),
            endpoint: String::new(),
            is_me: false,
            online,
            link: None,
            rtt_ms: None,
            last_seen,
            verified: false,
            has_proof: false,
            desk: false,
            label: None,
        };
        let mut d = dir(vec![row("alex", "mbp", "api", "idle", 1)]);
        d.machines = vec![machine("me", true, None), machine("chunlin", false, None), machine("bob", true, Some(1))];
        d.machines.push(machine("alex", true, Some(1)));
        let p = picks(&d);
        let waiting = waiting(&d, &p);
        // alex has a project on a deskless machine, so `shown` already lists `alex-api`: no waiting hint.
        assert_eq!(waiting.iter().map(|w| w.handle.as_str()).collect::<Vec<_>>(), ["chunlin", "bob"]);
        let hints = |q: &str| hints(&waiting, q);
        assert_eq!(hints("chun"), ["chunlin：还没见过 TA 上线，等 TA 上线后才能看到 TA 的项目"]);
        assert_eq!(hints("春林").len(), 1);
        assert!(hints("bob")[0].starts_with("bob：TA 还没有把项目放到网络上"));
        assert!(hints("alex").is_empty());
        // With a machine that takes messages as a whole, still a row: no hint.
        d.machines[3].desk = true;
        let p = picks(&d);
        assert!(!super::waiting(&d, &p).iter().any(|w| w.handle == "alex"));
        for q in ["", "src/main", "a.rs", "zzz", "Makefile"] {
            assert!(hints(q).is_empty(), "{q}");
        }
        // From a folder off the network: for a teammate's name only, never `@Makefile`.
        let team: TeamInfo = serde_json::from_value(serde_json::json!({
            "name": "t", "relay": null, "person": "me", "machine": "mine",
            "machines": [machine("me", true, None), machine("chunlin", false, None), machine("chunlin", true, None)]
        }))
        .unwrap();
        let off = off_the_network(&team);
        assert_eq!(off.iter().map(|w| w.handle.as_str()).collect::<Vec<_>>(), ["chunlin"]);
        assert!(
            super::hints(&off, "chun")[0].starts_with("这个目录不在网络上") && super::hints(&off, "main").is_empty()
        );
    }

    fn send_of(v: Verdict) -> (String, String, String) {
        match v {
            Verdict::Send { pick, handle, body } => (pick.address, handle, body),
            other => panic!("not a send: {other:?}"),
        }
    }

    /// A message Codex's desktop app passes on from someone else in a thread it shares, in the shape it writes one.
    fn shared_message(body: &str) -> String {
        format!(
            "<codex_multi_user_message>\n<account_user_id>user-1</account_user_id>\n<name>Alice</name>\n\
             <email>alice@example.com</email>\n<profile_picture_url></profile_picture_url>\n<body>{body}</body>\n\
             </codex_multi_user_message>"
        )
    }

    /// RN29-01: two names lead it, handles or exact addresses (or a name and an address file, above): refused, as two
    /// address files are, never sent to the first with the second as its message.
    #[test]
    fn a_prompt_led_by_two_names_is_refused_whichever_way_they_are_written() {
        let p = picks(&dir(vec![
            row("chunlin", "laptop", "warehouse", "idle", 1),
            row("chunlin", "laptop", "warehouse-api", "idle", 1),
        ]));
        let ctx = Context::default();
        for s in [
            "@chunlin-warehouse @chunlin-warehouse-api RN29 two handles",
            "@chunlin@laptop/warehouse @chunlin@laptop/warehouse-api RN29 two exact",
            "@chunlin-warehouse, @chunlin-warehouse-api hi",
            "@chunlin-warehouse：@chunlin-warehouse-api hi",
            "@chunlin-warehouse @chunlin-warehouse hi",
            "@chunlin-warehouse\n@chunlin-warehouse-api hi",
        ] {
            match read(s, &p, &ctx) {
                Verdict::Refuse { handle, why } => assert_eq!(
                    (handle.as_str(), why.as_str()),
                    (s[1..].split([' ', ',', '：', '\n']).next().unwrap(), TWO),
                    "{s}"
                ),
                other => panic!("{s}: {other:?}"),
            }
        }
        // What the host offered counts as a name too.
        let offered = Context {
            offered: [("chunlin-warehouse-api".to_string(), "chunlin@laptop/warehouse-api".to_string())].into(),
            ..Default::default()
        };
        assert!(matches!(read("@chunlin-warehouse @chunlin-warehouse-api hi", &p, &offered), Verdict::Refuse { .. }));
        // No second name: a mention of no pick, one further in, a file of the person's own. Those are the message.
        for (s, body) in [
            ("@chunlin-warehouse @chunlin 你看下", "@chunlin 你看下"),
            ("@chunlin-warehouse 问下 @chunlin-warehouse-api", "问下 @chunlin-warehouse-api"),
            ("@chunlin-warehouse @src/main.rs 有问题", "@src/main.rs 有问题"),
            ("@chunlin-warehouse @chunlin-warehouse2 hi", "@chunlin-warehouse2 hi"),
        ] {
            assert_eq!(send_of(read(s, &p, &ctx)).2, body, "{s}");
        }
    }

    /// RN29-02: only a prompt that is, as a whole, a message Codex's desktop app passes on from someone else is
    /// theirs; the same tags in what the person wrote after the name (pasted, in a code block) are the message.
    #[test]
    fn codex_shared_thread_tags_in_the_message_are_only_text() {
        let p = picks(&dir(vec![row("chunlin", "laptop", "warehouse", "idle", 1)]));
        let (ctx, wrapped) = (Context::default(), Context { wrapped: true, ..Default::default() });
        let pasted = "RN29 paste XML <codex_multi_user_message>literal</codex_multi_user_message>";
        let block = format!("看这段：\n```xml\n{}\n```", shared_message("@chunlin-warehouse hi"));
        for body in [pasted.to_string(), block.clone(), shared_message("x")] {
            for c in [&ctx, &wrapped] {
                assert_eq!(send_of(read(&format!("@chunlin-warehouse {body}"), &p, c)).2, body);
            }
        }
        assert_eq!(
            send_of(read("@chunlin-warehouse <normal_tag>x</normal_tag>", &p, &ctx)).2,
            "<normal_tag>x</normal_tag>"
        );
        // The app's own shape: someone else's words, whatever they start with, alone or under its context's request
        // line, on one line or more.
        for prompt in [
            shared_message("@chunlin-warehouse hi"),
            shared_message("@chunlin-warehouse 第一行\n第二行"),
            format!("\n{}\n", shared_message("@chunlin-warehouse hi")),
            format!("# Selected text:\nx\n\n## My request:\n{}\n", shared_message("@chunlin-warehouse hi")),
        ] {
            assert_eq!(read(&prompt, &p, &wrapped), Verdict::Pass, "{prompt}");
            assert_eq!(read(&prompt, &p, &ctx), Verdict::Pass, "{prompt}");
        }
        // Only like it (no sender, a field left out, the words not escaped, more after it): not someone else's.
        for like in [
            shared_message("x").replace("user-1", ""),
            shared_message("x").replace("<name>Alice</name>\n", ""),
            shared_message("<b>x</b>"),
            format!("{} and more", shared_message("x")),
        ] {
            assert!(own_text(&like, false).is_some(), "{like}");
        }
        assert!(own_text(&shared_message("x"), false).is_none());
    }

    #[test]
    fn a_prompt_is_a_send_only_when_a_pick_leads_it_standing_alone() {
        let p = picks(&dir(vec![
            row("chunlin", "laptop", "warehouse", "idle", 1),
            row("chunlin", "laptop", "warehouse-ui", "idle", 1),
        ]));
        let ctx = Context::default();
        let read = |s: &str| read(s, &p, &ctx);
        assert_eq!(
            send_of(read("@chunlin-warehouse 接口已经更新，请检查兼容性")),
            ("chunlin@laptop/warehouse".into(), "chunlin-warehouse".into(), "接口已经更新，请检查兼容性".into())
        );
        // The longest name that fits; no space needed before Chinese text; case doesn't matter; the exact address too.
        assert_eq!(send_of(read("@chunlin-warehouse-ui hi")).0, "chunlin@laptop/warehouse-ui");
        assert_eq!(send_of(read("@chunlin-warehouse接口已更新")).2, "接口已更新");
        assert_eq!(send_of(read("  @Chunlin-Warehouse: hi")).2, "hi");
        assert_eq!(send_of(read("@chunlin@laptop/warehouse hi")).0, "chunlin@laptop/warehouse");
        assert_eq!(send_of(read("@chunlin-warehouse@laptop hi")).0, "chunlin@laptop/warehouse");
        // Lines and spaces inside it are kept as typed.
        assert_eq!(send_of(read("@chunlin-warehouse\n  a  $b\n\nc ")).2, "a  $b\n\nc");
        // Everything else goes on to the model.
        for s in [
            "@chunlin-warehouse2 hi",
            "@src/main.rs explain this",
            "please ask @chunlin-warehouse",
            "/clear",
            "@chunlin hi",
            "chunlin-warehouse hi",
        ] {
            assert_eq!(read(s), Verdict::Pass, "{s}");
        }
        assert!(matches!(read("@chunlin-warehouse"), Verdict::Refuse { .. }));
        assert!(matches!(read("@chunlin-warehouse   "), Verdict::Refuse { .. }));
    }

    /// Who shows `person/project` and `person/session`. Typed that way, or with the machine (`person/name@machine`,
    /// `person@machine/name`), a prompt is the same send as the handle. A wrong one is refused; a file's path is not
    /// an address. `person-a-b` and a session `b` of project `a` share a handle's spelling and not this slash.
    #[test]
    fn a_slash_address_as_who_shows_it_is_sent_and_a_file_path_is_not() {
        let mut wh = row("chunlin", "laptop", "warehouse", "idle", 1);
        wh.members = Some(vec![ProjectSession {
            name: "warehouse-claude".into(),
            agent: "claude-code".into(),
            status: "idle".into(),
        }]);
        let p = picks(&dir(vec![wh, row("chunlin", "laptop", "api", "idle", 1)]));
        let ctx = Context::default();
        let send = |s: &str| send_of(read(s, &p, &ctx));
        assert_eq!(send("@chunlin/warehouse 接口已经更新").0, "chunlin@laptop/warehouse");
        assert_eq!(send("@chunlin/warehouse接口已更新").2, "接口已更新");
        assert_eq!(send("@Chunlin/Warehouse: hi").2, "hi");
        assert_eq!(send("@chunlin/warehouse-claude hi").0, "chunlin@laptop/warehouse-claude");
        assert_eq!(send("@chunlin/warehouse-claude@laptop hi").0, "chunlin@laptop/warehouse-claude");
        assert_eq!(send("@chunlin@laptop/warehouse-claude hi").0, "chunlin@laptop/warehouse-claude");
        assert_eq!(send("@chunlin/warehouse @src/main.rs 看这个").2, "@src/main.rs 看这个");
        // The same project on two machines: refused, and the machine picks one, as a handle's does.
        let two = picks(&dir(vec![
            row("chunlin", "laptop", "warehouse", "idle", 1),
            row("chunlin", "desktop", "warehouse", "idle", 1),
        ]));
        match read("@chunlin/warehouse hi", &two, &ctx) {
            Verdict::Refuse { why, .. } => assert!(
                why.contains("不止一个地址")
                    && why.contains("@chunlin-warehouse@laptop")
                    && why.contains("@chunlin-warehouse@desktop"),
                "{why}"
            ),
            other => panic!("{other:?}"),
        }
        assert_eq!(send_of(read("@chunlin/warehouse@laptop hi", &two, &ctx)).0, "chunlin@laptop/warehouse");
        assert_eq!(send_of(read("@chunlin@desktop/warehouse hi", &two, &ctx)).0, "chunlin@desktop/warehouse");
        for prompt in ["@chunlin/warehouse@phone hi", "@chunlin@phone/warehouse hi"] {
            match read(prompt, &two, &ctx) {
                Verdict::Refuse { why, .. } => {
                    assert!(why.contains("不在 phone") && why.contains("@chunlin/warehouse@laptop"), "{prompt}: {why}")
                }
                other => panic!("{prompt}: {other:?}"),
            }
        }
        match read("@chunlin/warehouse @chunlin/api hi", &p, &ctx) {
            Verdict::Refuse { why, .. } => assert_eq!(why, TWO),
            other => panic!("{other:?}"),
        }
        match read("@chunlin/warehouse", &p, &ctx) {
            Verdict::Refuse { why, .. } => assert!(why.contains("后面没有"), "{why}"),
            other => panic!("{other:?}"),
        }
        let refuse = |s: &str| match read(s, &p, &ctx) {
            Verdict::Refuse { why, .. } => why,
            other => panic!("{s}: {other:?}"),
        };
        assert!(refuse("@chunlin/nope hi").contains("没有叫 nope"), "{}", refuse("@chunlin/nope hi"));
        assert!(refuse("@chunlin@laptop/ hi").contains("地址写错了"));
        // Not an address: the part before the slash is nobody on the team. These go on as typed, and so does one of
        // them after a real name. No picks (the daemon down) is the same.
        for s in [
            "@src/main.rs explain this",
            "@docs/a/b.md hi",
            "@src/ hi",
            "@.github/workflows hi",
            "@src/main hi",
            "@nobody/warehouse hi",
            "@types/node hi",
            "@types/node 的版本要升吗",
            "@anthropic-ai/sdk 怎么开 streaming",
            "@docker/Dockerfile",
            "@docker/Dockerfile 为什么失败",
            "@scripts/install",
            "@scripts/install 看一下",
            "@tests/e2e",
        ] {
            assert_eq!(read(s, &p, &ctx), Verdict::Pass, "{s}");
            assert_eq!(read_with(s, &[], &ctx, &Known::default()), Verdict::Pass, "{s}");
        }
        assert_eq!(send("@chunlin-warehouse @types/node hi").2, "@types/node hi");
        assert_eq!(send("@chunlin-warehouse @types/node 要升到 22").2, "@types/node 要升到 22");
        assert_eq!(send("@chunlin-warehouse @src/components 看一下").2, "@src/components 看一下");
        let was = Was { address: "chunlin@laptop/warehouse".into(), project: None, at: util::now_ms() };
        let seen = Known { seen: [("chunlin@laptop/warehouse".into(), was)].into(), me: None };
        match read_with("@chunlin/nope hi", &[], &ctx, &seen) {
            Verdict::Refuse { why, .. } => assert!(why.contains("没有叫 nope"), "{why}"),
            other => panic!("{other:?}"),
        }
        for s in [
            "@types/node 的版本要升吗",
            "@anthropic-ai/sdk 怎么开 streaming",
            "@docker/Dockerfile 为什么失败",
            "@scripts/install 看一下",
            "@tests/e2e",
        ] {
            assert_eq!(read_with(s, &[], &ctx, &seen), Verdict::Pass, "{s}");
        }
        // `chunlin-a-b` is how both a project `a-b` and a session `b` of project `a` are spelled. The slash is each.
        let mut a = row("chunlin", "laptop", "a", "idle", 1);
        a.members = Some(vec![ProjectSession { name: "b".into(), agent: "codex".into(), status: "idle".into() }]);
        let collided = picks(&dir(vec![a, row("chunlin", "laptop", "a-b", "idle", 1)]));
        assert_eq!(send_of(read("@chunlin/a-b hi", &collided, &ctx)).0, "chunlin@laptop/a-b");
        assert_eq!(send_of(read("@chunlin/b hi", &collided, &ctx)).0, "chunlin@laptop/b");
        let me = Known { me: Some("chunlin@laptop/warehouse-claude".into()), ..Default::default() };
        match read_with("@chunlin/warehouse-claude hi", &[], &ctx, &me) {
            Verdict::Refuse { why, .. } => assert!(why.contains("不能发给自己"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_name_that_now_names_two_or_a_pick_that_is_gone_is_refused_never_sent_elsewhere() {
        let two = picks(&dir(vec![
            row("chunlin", "laptop", "warehouse", "idle", 1),
            row("chunlin", "desktop", "warehouse", "idle", 1),
        ]));
        match read("@chunlin-warehouse hi", &two, &Context::default()) {
            Verdict::Refuse { why, .. } => {
                assert!(
                    why.contains("@chunlin-warehouse@laptop") && why.contains("@chunlin-warehouse@desktop"),
                    "{why}"
                )
            }
            other => panic!("{other:?}"),
        }
        // What the host offered goes where it pointed when it was picked, while that is there and the name still names
        // it alone; one that names two now (the other machine's came since) is refused, listing both, never sent on.
        let offered = |a: &str| Context {
            offered: [("chunlin-warehouse".to_string(), a.to_string())].into(),
            ..Default::default()
        };
        let one = picks(&dir(vec![row("chunlin", "desktop", "warehouse", "idle", 1)]));
        assert_eq!(
            send_of(read("@chunlin-warehouse hi", &one, &offered("chunlin@desktop/warehouse"))).0,
            "chunlin@desktop/warehouse"
        );
        match read("@chunlin-warehouse hi", &two, &offered("chunlin@desktop/warehouse")) {
            Verdict::Refuse { why, .. } => assert!(
                why.starts_with("@chunlin-warehouse 现在对应不止一个地址")
                    && why.contains("@chunlin-warehouse@laptop")
                    && why.contains("@chunlin-warehouse@desktop"),
                "{why}"
            ),
            other => panic!("{other:?}"),
        }
        // Offered with its machine: that one, as before.
        let there = Context {
            offered: [("chunlin-warehouse@desktop".to_string(), "chunlin@desktop/warehouse".to_string())].into(),
            ..Default::default()
        };
        assert_eq!(send_of(read("@chunlin-warehouse@desktop hi", &two, &there)).0, "chunlin@desktop/warehouse");
        // Picked on the laptop, which is gone: the handle now names the desktop's, which is not who was picked.
        assert_eq!(one[0].handle, "chunlin-warehouse");
        assert!(matches!(
            read("@chunlin-warehouse hi", &one, &offered("chunlin@laptop/warehouse")),
            Verdict::Refuse { .. }
        ));
        // Offered and gone entirely (the daemon unreachable reads as no picks).
        assert!(matches!(
            read("@chunlin-warehouse hi", &[], &offered("chunlin@laptop/warehouse")),
            Verdict::Refuse { .. }
        ));
        assert_eq!(read("@chunlin-warehouse hi", &[], &Context::default()), Verdict::Pass);
    }

    #[test]
    fn a_prompt_starting_with_an_address_files_path_goes_where_the_file_was_written_for() {
        let d = std::env::temp_dir().join(format!("reason-network-at-files-{}", ulid::Ulid::generate()));
        let project = d.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let manifest = d.join("address-files.json");
        let laptop = here_picks(&dir(vec![row("chunlin", "laptop", "warehouse", "idle", 1)]));
        crate::address_files::sync(&manifest, std::slice::from_ref(&project), &[], None, &laptop, &BTreeMap::new());
        let ctx = Context { cwd: Some(project.clone()), manifest: Some(manifest.clone()), ..Default::default() };
        let file = ".rn/chunlin-warehouse";
        let prompt = format!("{file} 接口更新了");
        assert!(may_lead(&prompt, &ctx) && !may_lead(&prompt, &Context::default()));
        assert_eq!(
            send_of(read(&prompt, &laptop, &ctx)),
            ("chunlin@laptop/warehouse".into(), "chunlin-warehouse".into(), "接口更新了".into())
        );
        // As Claude Code puts it in, and as Codex does a path with a space in it.
        assert_eq!(send_of(read(&format!("@{file} hi"), &laptop, &ctx)).0, "chunlin@laptop/warehouse");
        assert_eq!(send_of(read(&format!("\"{}/{file}\" hi", project.display()), &laptop, &ctx)).2, "hi");
        // The same name, now on another machine: the file stands for the laptop's, which is gone.
        let desktop = here_picks(&dir(vec![row("chunlin", "desktop", "warehouse", "idle", 1)]));
        assert!(matches!(read(&prompt, &desktop, &ctx), Verdict::Refuse { .. }));
        assert!(matches!(read(file, &laptop, &ctx), Verdict::Refuse { .. }));
        // Without the folder the session works in, in the middle of a sentence, or in a folder of that name that isn't
        // one this machine placed (someone's own): the prompt goes on as it is.
        for (prompt, ctx) in [
            (prompt.clone(), Context::default()),
            (format!("look at {file} hi"), ctx.clone()),
            (format!("{file} hi"), Context { cwd: Some(d.clone()), ..ctx.clone() }),
            ("@.rn/notes.md explain this".into(), Context { cwd: Some(d.clone()), ..ctx.clone() }),
            (".rn/notes.md explain this".into(), Context { cwd: Some(d.clone()), ..ctx.clone() }),
        ] {
            assert_eq!(read(&prompt, &laptop, &ctx), Verdict::Pass, "{prompt}");
        }
        // A file in a folder of ours this machine doesn't keep (any more: Codex's list showed it before its project
        // went): picked to be sent, so refused as gone, never handed to the model. Nor is a message to two.
        for (prompt, ctx) in [(".rn/alex-api hi".into(), ctx.clone()), (format!("{file} {file} hi"), ctx.clone())] {
            match read(&prompt, &laptop, &ctx) {
                Verdict::Refuse { why, .. } => assert!(why.contains("已失效") || why.contains("一个地址"), "{why}"),
                other => panic!("{prompt}: {other:?}"),
            }
        }
        // A file as engines before this one named it, in the folder they used: what it stood for, as this machine saw.
        let old = ".reason-addresses/rn--chunlin--warehouse--laptop";
        let was = Was { address: "chunlin@laptop/warehouse".into(), project: None, at: util::now_ms() };
        let known = Known { seen: [(format!("{FILE}rn--chunlin--warehouse--laptop"), was)].into(), me: None };
        assert_eq!(send_of(read_with(&format!("{old} hi"), &laptop, &ctx, &known)).0, "chunlin@laptop/warehouse");
        assert!(matches!(read_with(&format!("{old} hi"), &desktop, &ctx, &known), Verdict::Refuse { .. }));
        // The desktop has a warehouse too: the old file named the laptop's (its machine is in its name), so it goes
        // there still; so does one whose name ran long (cut, a hash after it).
        let both = here_picks(&dir(vec![
            row("chunlin", "laptop", "warehouse", "idle", 1),
            row("chunlin", "desktop", "warehouse", "idle", 1),
        ]));
        assert_eq!(send_of(read_with(&format!("{old} hi"), &both, &ctx, &known)).0, "chunlin@laptop/warehouse");
        let p = both.iter().find(|p| p.machine == "laptop").unwrap();
        assert!(names_machine("rn--chunlin--warehouse--laptop--1a2b3c4d", p));
        let long = Pick { machine: "m".repeat(40), ..p.clone() };
        assert!(names_machine(&format!("rn--chunlin--warehouse--{}--1a2b3c4d", "m".repeat(30)), &long));
        assert!(!names_machine("rn--chunlin--warehouse--desktop", p) && !names_machine("chunlin-warehouse", p));
        assert!(matches!(read(&format!("{old} hi"), &laptop, &ctx), Verdict::Refuse { .. }));
        // Once its project is gone, the file Codex's list still shows is too; the desktop's has a name of its own.
        let synced = crate::address_files::sync(
            &manifest,
            std::slice::from_ref(&project),
            &[],
            None,
            &desktop,
            &BTreeMap::new(),
        );
        assert!(synced.problems.is_empty());
        let placed = crate::address_files::load(&manifest).files;
        assert_eq!(placed.keys().collect::<Vec<_>>(), ["chunlin-warehouse@desktop"]);
        match read(&prompt, &desktop, &ctx) {
            Verdict::Refuse { why, .. } => assert!(why.contains("这个地址已失效（项目或会话已删除、改名）"), "{why}"),
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(d);
    }

    /// A second machine of the person's registers a project of the same name: the files and records this machine had
    /// for the first, by its name alone, go on standing for it only as that name names it alone, which it doesn't now.
    /// Each is refused, listing both; the files written since (with their machines) go each to its own.
    #[test]
    fn a_file_or_record_by_a_name_that_names_two_now_is_refused_and_the_new_files_go_each_to_its_own() {
        let d = std::env::temp_dir().join(format!("reason-network-at-second-{}", ulid::Ulid::generate()));
        let project = d.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let manifest = d.join("address-files.json");
        let seen = Seen { path: d.join("at-seen.json") };
        let one = here_picks(&dir(vec![row("chunlin", "desktop", "warehouse", "idle", 1)]));
        crate::address_files::sync(&manifest, std::slice::from_ref(&project), &[], None, &one, &seen.files());
        seen.note(&one);
        let ctx = Context { cwd: Some(project.clone()), manifest: Some(manifest.clone()), ..Default::default() };
        let old = ".rn/chunlin-warehouse 接口更新了";
        assert_eq!(send_of(read(old, &one, &ctx)).0, "chunlin@desktop/warehouse");
        // The laptop's comes. Before this machine has written its files again, and after: the old file, as Codex's list
        // may still show it, is refused either way.
        let two = here_picks(&dir(vec![
            row("chunlin", "desktop", "warehouse", "idle", 1),
            row("chunlin", "laptop", "warehouse", "idle", 1),
        ]));
        let refused = |known: &Known| match read_with(old, &two, &ctx, known) {
            Verdict::Refuse { why, .. } => why,
            other => panic!("{other:?}"),
        };
        let known = Known { seen: seen.load().0, me: None };
        assert!(refused(&known).contains("现在对应不止一个地址"), "{}", refused(&known));
        crate::address_files::sync(&manifest, std::slice::from_ref(&project), &[], None, &two, &seen.files());
        seen.note(&two);
        let files = crate::address_files::load(&manifest).files;
        assert_eq!(files.keys().collect::<Vec<_>>(), ["chunlin-warehouse@desktop", "chunlin-warehouse@laptop"]);
        let known = Known { seen: seen.load().0, me: None };
        let why = refused(&known);
        assert!(why.contains("@chunlin-warehouse@desktop") && why.contains("@chunlin-warehouse@laptop"), "{why}");
        for (file, to) in [
            ("chunlin-warehouse@desktop", "chunlin@desktop/warehouse"),
            ("chunlin-warehouse@laptop", "chunlin@laptop/warehouse"),
        ] {
            assert_eq!(send_of(read_with(&format!(".rn/{file} hi"), &two, &ctx, &known)).0, to);
        }
        let _ = std::fs::remove_dir_all(d);
    }

    /// A person's one row is found by their nickname, their account, or the start of either as it sounds (`春林`,
    /// `chun`, `chunlin`); another going by the same nickname is found beside them, each by their own account.
    #[test]
    fn a_persons_row_is_found_by_nickname_account_or_sound() {
        let mut chunlin = row("chunlin", "xps", "reason", "idle", 1);
        chunlin.person_name = Some("春林".into());
        let mut alice = row("alice", "air", "web", "idle", 1);
        alice.person_name = Some("春林".into());
        let mut d = dir(vec![chunlin, alice, row("bob", "pc", "api", "idle", 1)]);
        d.machines = vec![machine("chunlin", "xps", true), machine("alice", "air", true), machine("bob", "pc", true)];
        let rows = shown(&picks(&d));
        assert_eq!(rows.iter().map(|p| p.handle.as_str()).collect::<Vec<_>>(), ["alice", "bob", "chunlin"]);
        let found = |q: &str| search(&rows, q).into_iter().map(|p| p.handle).collect::<Vec<_>>();
        for q in ["春林", "chun", "chunlin", "Chun Lin", "春"] {
            let f = found(q);
            assert!(f.contains(&"chunlin".to_string()) && f.contains(&"alice".to_string()), "{q}: {f:?}");
        }
        assert_eq!(found("chunlin")[0], "chunlin", "the account itself first");
        assert_eq!(found("bob"), ["bob"]);
        // Another of the same nickname on a deskless machine: its project is listed by account and project alone
        // (never by nickname), so `春林` still finds only the device rows while `dan` finds `dan-web`.
        let mut older = row("dan", "box", "web", "idle", 1);
        older.person_name = Some("春林".into());
        let mut with_older = d.clone();
        with_older.sessions.push(older);
        with_older.machines.push(machine("dan", "box", false));
        let all = picks(&with_older);
        let rows = shown(&all);
        let dan = rows.iter().find(|p| p.person == "dan").unwrap();
        assert_eq!((dan.handle.as_str(), dan.person_name.as_deref()), ("dan-web", None));
        let found = |q: &str| search(&rows, q).into_iter().map(|p| p.handle).collect::<Vec<_>>();
        assert_eq!(found("春林"), ["alice", "chunlin"]);
        assert_eq!(found("dan"), ["dan-web"]);
        assert!(super::hints(&waiting(&with_older, &all), "dan").is_empty());
        // This machine's own projects are rows, by account and project alone, never the nickname.
        let mut mine = row("me", "mine", "notes", "idle", 1);
        mine.person_name = Some("春林".into());
        with_older.sessions.push(mine);
        let rows = shown(&picks(&with_older));
        let notes = rows.iter().find(|p| p.person == "me").unwrap();
        assert_eq!((notes.handle.as_str(), notes.person_name.as_deref()), ("me-notes", None));
        assert_eq!(notes.description, "me/notes · 在线 · 1 个会话");
        let found = |q: &str| search(&rows, q).into_iter().map(|p| p.handle).collect::<Vec<_>>();
        assert_eq!(found("春林"), ["alice", "chunlin"]);
        assert_eq!(found("notes"), ["me-notes"]);
        let of = |h: &str| rows.iter().find(|p| p.handle == h).unwrap().description.clone();
        assert!(of("chunlin").starts_with("春林（chunlin） · 整台电脑"), "{}", of("chunlin"));
        assert!(of("bob").starts_with("bob · 整台电脑"), "{}", of("bob"));
    }

    /// When a teammate's machine comes to take messages as a whole (they upgrade, or turn it on), one row for them takes
    /// the place of their projects' files, which go at the next pass. A file picked before, theirs or the machine's as
    /// an engine before named it (`person+name`), still goes where it pointed, by what this machine noted of it, never
    /// to another; with nothing noted, it is refused as gone.
    #[test]
    fn a_file_gone_for_its_persons_row_still_goes_where_it_pointed() {
        let d = std::env::temp_dir().join(format!("reason-network-at-row-{}", ulid::Ulid::generate()));
        let project = d.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let manifest = d.join("address-files.json");
        let seen = Seen { path: d.join("at-seen.json") };
        // Before: files for their projects, as an engine before this one placed them.
        let mut before = with_devices();
        before.machines.iter_mut().for_each(|m| m.desk = false);
        let old = here_picks(&before);
        crate::address_files::sync(&manifest, std::slice::from_ref(&project), &[], None, &old, &seen.files());
        seen.note(&old);
        let theirs = project.join(".rn/chenhanbin1101-maxgent");
        assert!(theirs.exists());
        let now = picks(&with_devices());
        crate::address_files::sync(&manifest, std::slice::from_ref(&project), &[], None, &now, &seen.files());
        seen.note(&now);
        assert!(!theirs.exists() && project.join(".rn/陈汉斌（chenhanbin1101）").exists());
        let ctx = Context { cwd: Some(project.clone()), manifest: Some(manifest.clone()), ..Default::default() };
        let mut known = Known { seen: seen.load().0, me: None };
        // As engines before named them: the machine `person+nickname`, a project with the nickname after it.
        for (file, address) in [
            ("chenhanbin1101+陈汉斌", "chenhanbin1101@mbp"),
            ("chenhanbin1101-maxgent-陈汉斌", "chenhanbin1101@mbp/maxgent"),
        ] {
            let was = Was { address: address.into(), project: None, at: util::now_ms() };
            known.seen.insert(format!("{FILE}{file}"), was);
        }
        for (prompt, to) in [
            (".rn/chenhanbin1101-maxgent 接口改了", "chenhanbin1101@mbp/maxgent"),
            (".rn/chenhanbin1101-maxgent-陈汉斌 接口改了", "chenhanbin1101@mbp/maxgent"),
            (".rn/chenhanbin1101+陈汉斌 最近在忙什么", "chenhanbin1101@mbp"),
            (".rn/陈汉斌（chenhanbin1101） 最近在忙什么", "chenhanbin1101@mbp"),
        ] {
            assert_eq!(send_of(read_with(prompt, &now, &ctx, &known)).0, to, "{prompt}");
        }
        for prompt in [".rn/chenhanbin1101-maxgent 接口改了", ".rn/chenhanbin1101+陈汉斌 hi"] {
            match read_with(prompt, &now, &ctx, &Known::default()) {
                Verdict::Refuse { why, .. } => assert!(why.contains("已失效"), "{why}"),
                other => panic!("{prompt}: {other:?}"),
            }
        }
        let _ = std::fs::remove_dir_all(d);
    }

    /// A name that was a pick lately, gone since, is refused as gone, typed or offered; one that never was goes on.
    #[test]
    fn a_name_gone_since_it_was_a_pick_is_refused_never_handed_to_the_model() {
        let dir_ = std::env::temp_dir().join(format!("reason-network-at-seen-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir_).unwrap();
        let seen = Seen { path: dir_.join("at-seen.json") };
        let before = picks(&dir(vec![
            row("chunlin", "laptop", "warehouse", "idle", 1),
            row("chunlin", "laptop", "api", "idle", 1),
        ]));
        seen.note(&before);
        let now = picks(&dir(vec![row("chunlin", "laptop", "api", "idle", 1)]));
        seen.note(&now);
        let known = Known { seen: seen.load().0, me: None };
        let refused = |prompt: &str, ctx: &Context| match read_with(prompt, &now, ctx, &known) {
            Verdict::Refuse { why, .. } => why,
            other => panic!("{prompt}: {other:?}"),
        };
        for prompt in [
            "@chunlin-warehouse 接口更新了",
            "@Chunlin-Warehouse hi",
            "@chunlin@laptop/warehouse hi",
            "@chunlin/warehouse hi",
            "@Chunlin/Warehouse@laptop hi",
        ] {
            assert!(refused(prompt, &Context::default()).contains("这个地址已失效"), "{prompt}");
        }
        // What the list showed, and is gone: the same.
        let offered = Context {
            offered: [("chunlin-warehouse".into(), "chunlin@laptop/warehouse".into())].into(),
            ..Default::default()
        };
        assert!(refused("@chunlin-warehouse hi", &offered).contains("这个地址已失效"));
        // A pick now still goes; a name that never was one goes on to the model.
        assert_eq!(send_of(read_with("@chunlin-api hi", &now, &Context::default(), &known)).0, "chunlin@laptop/api");
        assert_eq!(read_with("@chunlin-old hi", &now, &Context::default(), &known), Verdict::Pass);
        assert_eq!(read_with("@src/main.rs hi", &now, &Context::default(), &known), Verdict::Pass);
        // Long gone, it is forgotten.
        let (mut all, _) = seen.load();
        all.values_mut().for_each(|w| w.at -= SEEN_FOR_MS);
        std::fs::write(&seen.path, serde_json::to_string(&all).unwrap()).unwrap();
        seen.note(&now);
        let (all, sound) = seen.load();
        assert!(sound && !all.contains_key("chunlin-warehouse") && all.contains_key("chunlin-api"));
        let _ = std::fs::remove_dir_all(dir_);
    }

    /// A session that isn't listed now is offline with its machine, or over: its project is offered in its place, not
    /// called gone. And the asking session is no one to send to.
    #[test]
    fn a_session_not_online_points_to_its_project_and_the_asking_session_isnt_called_gone() {
        let dir_ = std::env::temp_dir().join(format!("reason-network-at-away-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir_).unwrap();
        let seen = Seen { path: dir_.join("at-seen.json") };
        let mut wh = row("chunlin", "laptop", "warehouse", "idle", 1);
        wh.members = Some(vec![ProjectSession {
            name: "warehouse-claude".into(),
            agent: "claude-code".into(),
            status: "idle".into(),
        }]);
        let mut mine = row("me", "mine", "notes", "busy", 1);
        mine.members = Some(vec![ProjectSession {
            name: "notes-claude".into(),
            agent: "claude-code".into(),
            status: "busy".into(),
        }]);
        seen.note(&here_picks(&dir(vec![wh, mine.clone()])));
        // chunlin's laptop is asleep: its project is there (offline), its session not. Asked from notes-claude.
        let mut asking = row("me", "mine", "notes-claude", "busy", 0);
        (asking.sessions, asking.is_me) = (None, true);
        let asleep = here_picks(&dir(vec![row("chunlin", "laptop", "warehouse", "offline", 0), mine, asking]));
        let known = Known { seen: seen.load().0, me: Some("me@mine/notes-claude".into()) };
        let why = |prompt: &str| match read_with(prompt, &asleep, &Context::default(), &known) {
            Verdict::Refuse { why, .. } => why,
            other => panic!("{prompt}: {other:?}"),
        };
        let away = why("@chunlin-warehouse-claude 在吗");
        assert!(
            away.contains("这个会话现在不在线") && away.contains("@chunlin-warehouse") && !away.contains("已失效"),
            "{away}"
        );
        let away_slash = why("@chunlin/warehouse-claude 在吗");
        assert!(
            away_slash.contains("这个会话现在不在线")
                && away_slash.contains("@chunlin-warehouse")
                && !away_slash.contains("已失效"),
            "{away_slash}"
        );
        // Sessions get no address file (Codex lists every file a name finds): one is typed out, as above.
        let mut r = row("chunlin", "laptop", "warehouse", "idle", 1);
        r.members = Some(vec![ProjectSession {
            name: "warehouse-claude".into(),
            agent: "claude-code".into(),
            status: "idle".into(),
        }]);
        let files = address_files::names(&here_picks(&dir(vec![r])), &BTreeMap::new());
        assert_eq!(files, [("chunlin-warehouse".to_string(), "chunlin@laptop/warehouse".to_string())]);
        let own = why("@me-notes-claude hi");
        assert!(own.contains("不能发给自己") && !own.contains("已失效"), "{own}");
        let own_slash = why("@me/notes-claude hi");
        assert!(own_slash.contains("不能发给自己") && !own_slash.contains("已失效"), "{own_slash}");
        let _ = std::fs::remove_dir_all(dir_);
    }

    /// The file several processes keep is never left half written, and one that doesn't read is written anew.
    #[test]
    fn what_was_seen_survives_writers_at_once_and_a_broken_file_is_mended() {
        let dir_ = std::env::temp_dir().join(format!("reason-network-at-writers-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir_).unwrap();
        let path = dir_.join("at-seen.json");
        std::fs::write(&path, "{\"chunlin-ware").unwrap();
        let p = picks(&dir(vec![row("chunlin", "laptop", "warehouse", "idle", 1)]));
        let seen = Seen { path: path.clone() };
        assert!(!seen.load().1);
        seen.note(&p);
        assert!(seen.load().1 && seen.load().0.contains_key("chunlin-warehouse"));
        let writers: Vec<_> = (0..8)
            .map(|i| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let p = picks(&dir(vec![row("chunlin", "laptop", &format!("p{i}"), "idle", 1)]));
                    for _ in 0..20 {
                        Seen { path: path.clone() }.note(&p);
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        let (all, sound) = seen.load();
        assert!(sound && all.contains_key("chunlin-warehouse"), "{all:?}");
        let left: Vec<_> = std::fs::read_dir(&dir_).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, [std::ffi::OsString::from("at-seen.json")]);
        let _ = std::fs::remove_dir_all(dir_);
    }

    /// What Codex's desktop app sends for a picked file: its context first, the person's words after `## My request:`.
    /// Only those words count, and only an address leading them; a message someone else sent counts not at all.
    #[test]
    fn codexs_desktop_prompt_is_a_send_only_when_the_persons_own_words_lead_with_the_file() {
        let d = std::env::temp_dir().join(format!("reason-network-at-desktop-{}", ulid::Ulid::generate()));
        let project = d.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let manifest = d.join("address-files.json");
        let laptop = here_picks(&dir(vec![row("chunlin", "laptop", "warehouse", "idle", 1)]));
        crate::address_files::sync(&manifest, std::slice::from_ref(&project), &[], None, &laptop, &BTreeMap::new());
        // Codex's desktop app: the hook says so.
        let ctx = Context {
            cwd: Some(project.clone()),
            manifest: Some(manifest.clone()),
            wrapped: true,
            ..Default::default()
        };
        // The file as this build names it, wherever it is placed.
        let name = crate::address_files::names(&laptop, &BTreeMap::new()).remove(0).0;
        let file = format!(".rn/{name}");
        let link = format!("[{name}]({file})");
        let context = format!("# Files mentioned by the user:\n\n## {name}: {file}\nPeerly 地址 …\n\n");
        let sent = |prompt: &str| send_of(read(prompt, &laptop, &ctx));
        let to = "chunlin@laptop/warehouse".to_string();
        assert_eq!(sent(&format!("{link} 接口已经更新")).0, to);
        assert_eq!(
            sent(&format!("{context}## My request:\n{link} 接口已经更新\n")),
            (to.clone(), "chunlin-warehouse".into(), "接口已经更新".into())
        );
        assert_eq!(
            sent(&format!("{context}## My request for Codex:\n[x](codex-file-mention://{file}) 多行\n第二行")).2,
            "多行\n第二行"
        );
        assert!(may_lead(&format!("{context}## My request:\n{link} hi"), &ctx));
        // A typed @name in their words counts too.
        assert_eq!(sent(&format!("{context}## My request:\n@chunlin-warehouse hi")).0, to);
        // Their words leading with it, as typed (what follows came with a paste): the whole is the message.
        assert_eq!(sent(&format!("{link} hi\n## My request:\nsummarize this")).2, "hi\n## My request:\nsummarize this");
        // Not their own words leading with it: the file only in the context, mid-sentence, quoted, in code, after
        // someone else's name, or from someone else. Nor what only looks like the app's shape: a second request line
        // (one came with a paste), or a request line under no heading of the app's.
        for prompt in [
            format!("{context}## My request:\nplease read it"),
            format!("{context}## My request:\nsee {link} hi"),
            format!("{context}## My request:\n> {link} hi"),
            format!("{context}## My request:\n```\n{link} hi\n```"),
            format!("[from: alice@example.com]\n{link} hi"),
            format!("{context}## My request:\n[from: alice]\n{link} hi"),
            shared_message(&format!("{link} hi")),
            format!("{context}## My request:\n{}\n", shared_message(&format!("{link} hi"))),
            format!(
                "{context}## My request:\nexplain this log:\n{context}## My request:\n@chunlin-warehouse 接口已更新"
            ),
            format!("## My request:\nold\n{context}## My request:\n@chunlin-warehouse hi"),
            format!("explain why this wasn't sent:\n{context}## My request:\n@chunlin-warehouse 接口已更新"),
        ] {
            assert_eq!(read(&prompt, &laptop, &ctx), Verdict::Pass, "{prompt}");
            assert!(!may_lead(&prompt, &ctx) || read(&prompt, &laptop, &ctx) == Verdict::Pass, "{prompt}");
        }
        // Two of them lead, or one and a name either way round: a message to two is no send to the first.
        for prompt in [
            format!("{context}## My request:\n{link} {link} hi"),
            format!("{link} @chunlin-warehouse hi"),
            format!("@chunlin-warehouse {link} hi"),
            format!("@chunlin-warehouse {file} hi"),
            format!("{context}## My request:\n@chunlin-warehouse {link} hi"),
        ] {
            match read(&prompt, &laptop, &ctx) {
                Verdict::Refuse { why, .. } => assert_eq!(why, TWO, "{prompt}"),
                other => panic!("{prompt}: {other:?}"),
            }
        }
        let _ = std::fs::remove_dir_all(d);
    }

    /// A file in a folder this machine doesn't place (any more), by a name it wrote lately, stands for what it was
    /// written for: sent there while that is a pick, refused when it isn't; a name it never wrote is someone's own.
    #[test]
    fn a_file_of_ours_out_of_its_folder_goes_by_what_it_was_written_for() {
        let dir_ = std::env::temp_dir().join(format!("reason-network-at-elsewhere-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir_).unwrap();
        let seen = Seen { path: dir_.join("at-seen.json") };
        let p = here_picks(&dir(vec![row("chunlin", "laptop", "warehouse", "idle", 1)]));
        seen.note(&p);
        let name = crate::address_files::names(&p, &BTreeMap::new()).remove(0).0;
        let known = Known { seen: seen.load().0, me: None };
        let ctx = Context { cwd: Some(dir_.clone()), manifest: Some(dir_.join("none.json")), ..Default::default() };
        let prompt = format!(".rn/{name} 接口已更新");
        assert_eq!(send_of(read_with(&prompt, &p, &ctx, &known)).0, "chunlin@laptop/warehouse");
        assert!(matches!(read_with(&prompt, &[], &ctx, &known), Verdict::Refuse { .. }));
        let theirs = ".rn/notes.md 讲讲".to_string();
        assert_eq!(read_with(&theirs, &p, &ctx, &known), Verdict::Pass);
        let _ = std::fs::remove_dir_all(dir_);
    }

    /// A prompt from anywhere but Codex's desktop app is read as typed: text pasted into it that carries the app's
    /// request line (a log, a test's fixture) is never taken for the person's words, whatever it leads with.
    #[test]
    fn a_pasted_wrapper_in_a_terminal_prompt_is_no_send() {
        let p = picks(&dir(vec![row("chunlin", "laptop", "warehouse", "idle", 1)]));
        let pasted = "# Files mentioned by the user:\n\n## a: .rn/a\n\n## My request:\n@chunlin-warehouse 接口已更新";
        for prompt in [pasted.to_string(), format!("explain why this was not sent:\n{pasted}")] {
            for ctx in [Context::default(), Context { cwd: Some("/tmp".into()), ..Default::default() }] {
                assert_eq!(read(&prompt, &p, &ctx), Verdict::Pass, "{prompt}");
            }
        }
        // Read as typed, a prompt that leads with a name is a send of all of it.
        let typed = format!("@chunlin-warehouse look:\n{pasted}");
        assert_eq!(send_of(read(&typed, &p, &Context::default())).2, format!("look:\n{pasted}"));
        assert_eq!(own_text(pasted, false), Some(pasted));
        assert_eq!(own_text(pasted, true), Some("@chunlin-warehouse 接口已更新"));
    }

    /// The receiving machine hadn't said yet when the hook had to answer: sent all the same, by its record here.
    #[test]
    fn a_send_its_receiver_hasnt_taken_yet_is_said_to_be_on_its_way_with_its_id() {
        let p = picks(&dir(vec![row("chunlin", "laptop", "warehouse", "idle", 1)])).remove(0);
        let record: MessageRecord = serde_json::from_value(serde_json::json!({
            "message": {"id": "01M", "from": "me/a", "from_agent": null, "from_repo": null, "to": "chunlin/warehouse",
                        "via": null, "reply_to": null, "body": "hi", "wake": true, "sent_at": 1},
            "direction": "outgoing", "sender": {"person": "me"}, "requested_recipient": "chunlin@laptop/warehouse",
            "recipient": {"person": "chunlin"}, "delivered_session": null, "selection": null, "selection_reason": null,
            "delivery_method": null, "status": "sending", "stage": "sending", "read_at": null, "root_id": "01M",
            "attachments": [], "timeline": []
        }))
        .unwrap();
        let r = underway("chunlin-warehouse".into(), &p, &record);
        assert!(r.send && r.ok && r.id.as_deref() == Some("01M") && r.state.as_deref() == Some("sending"));
        assert!(r.text.contains("01M") && r.text.contains("还没确认收到"), "{}", r.text);
        assert!(
            r.text.starts_with("✅ 已发出：chunlin / warehouse / 等待分配。上方“已阻止 / blocked”只表示未交给 AI。 "),
            "{}",
            r.text
        );
        assert_eq!(r.text.lines().count(), 1);
        assert!(!r.text.contains('\u{FFFD}'));
        assert!(r.text.contains("`reason-network sent` 查看") && !r.text.contains("已送达"));
        assert_eq!(r.delivered_session, None);
    }

    #[test]
    fn a_host_says_the_prompt_and_what_it_offered_in_json_or_just_the_prompt() {
        let i = Input::parse(r#"{"prompt": "@a-b hi", "offered": {"a-b": "a@m/b"}}"#);
        assert_eq!((i.prompt.as_str(), i.ctx.offered["a-b"].as_str()), ("@a-b hi", "a@m/b"));
        let plain = Input::parse("@a-b hi\n");
        assert_eq!((plain.prompt.as_str(), plain.ctx.offered.len()), ("@a-b hi\n", 0));
    }

    /// What a fake daemon does with a request.
    #[cfg(unix)]
    enum Says {
        Answer(serde_json::Value),
        /// Nothing, keeping the connection: as a daemon that is slow to say.
        Nothing,
        /// Closes the connection without an answer: as a daemon killed while at it.
        Dies,
    }

    /// A daemon at a socket of its own, answering each request as `says` does; what it was asked, by op.
    #[cfg(unix)]
    struct FakeDaemon {
        path: PathBuf,
        asked: Arc<std::sync::Mutex<Vec<String>>>,
        task: tokio::task::JoinHandle<()>,
        /// Its connections: each closed when it stops.
        open: Arc<std::sync::Mutex<Vec<tokio::task::AbortHandle>>>,
    }

    #[cfg(unix)]
    impl FakeDaemon {
        fn start(path: &Path, says: impl Fn(&serde_json::Value) -> Says + Send + Sync + 'static) -> Self {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
            let _ = std::fs::remove_file(path);
            let listener = tokio::net::UnixListener::bind(path).unwrap();
            let (asked, says) = (Arc::new(std::sync::Mutex::new(Vec::new())), Arc::new(says));
            let open = Arc::new(std::sync::Mutex::new(Vec::new()));
            let task = tokio::spawn({
                let (asked, open) = (asked.clone(), open.clone());
                async move {
                    while let Ok((stream, _)) = listener.accept().await {
                        let (asked, says) = (asked.clone(), says.clone());
                        let conn = tokio::spawn(async move {
                            let (rd, mut wr) = tokio::io::split(stream);
                            let mut lines = tokio::io::BufReader::new(rd).lines();
                            while let Ok(Some(line)) = lines.next_line().await {
                                let v: serde_json::Value = serde_json::from_str(&line).unwrap();
                                let op = v["op"].as_str().unwrap_or_default().to_string();
                                asked.lock().unwrap().push(op.clone());
                                let result = match says(&v) {
                                    Says::Answer(r) => r,
                                    Says::Nothing => continue,
                                    Says::Dies => return,
                                };
                                let reply = serde_json::json!({ "id": v["id"], "ok": true, "result": result });
                                if wr.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
                                    return;
                                }
                            }
                        });
                        open.lock().unwrap().push(conn.abort_handle());
                    }
                }
            });
            FakeDaemon { path: path.to_path_buf(), asked, task, open }
        }

        /// Stops it (as a daemon gone, its connections closed), saying what it was asked.
        fn stop(self) -> Vec<String> {
            self.task.abort();
            for conn in self.open.lock().unwrap().drain(..) {
                conn.abort();
            }
            let _ = std::fs::remove_file(&self.path);
            self.asked.lock().unwrap().clone()
        }
    }

    /// This session's record of `body` sent to `to` as `id`, as the daemon gives it.
    #[cfg(unix)]
    fn record(id: &str, to: &str, body: &str) -> serde_json::Value {
        record_at(id, to, body, util::now_ms())
    }

    /// The session the tests send from: its key, and its address as its messages are recorded from.
    #[cfg(unix)]
    const ME: Sender<'static> = Sender { key: "claude-code:1", address: Some("me/a") };

    #[cfg(unix)]
    fn record_at(id: &str, to: &str, body: &str, at: i64) -> serde_json::Value {
        record_from(id, "me/a", to, body, at)
    }

    #[cfg(unix)]
    fn record_from(id: &str, from: &str, to: &str, body: &str, at: i64) -> serde_json::Value {
        serde_json::json!({
            "message": {"id": id, "from": from, "from_agent": null, "from_repo": null, "to": to, "via": null,
                        "reply_to": null, "body": body, "wake": true, "sent_at": at},
            "direction": "outgoing", "sender": {"person": "me"}, "requested_recipient": to,
            "recipient": {"person": "chunlin"}, "delivered_session": null, "selection": null, "selection_reason": null,
            "delivery_method": null, "status": "queued", "stage": "queued", "read_at": null, "root_id": id,
            "attachments": [], "timeline": []
        })
    }

    /// What the daemon answers `messages` with, of `rows`, by the request's filter: from `since` to `until`, newest
    /// first, a page of them.
    #[cfg(unix)]
    fn page(rows: &[serde_json::Value], req: &serde_json::Value) -> Says {
        let f = &req["filter"];
        let at = |r: &&serde_json::Value| r["message"]["sent_at"].as_i64().unwrap();
        let mut kept: Vec<&serde_json::Value> = rows
            .iter()
            .filter(|r| {
                f["since"].as_i64().is_none_or(|s| at(r) >= s) && f["until"].as_i64().is_none_or(|u| at(r) <= u)
            })
            .collect();
        kept.sort_by_key(|r| std::cmp::Reverse(at(r)));
        let (offset, limit) = (f["offset"].as_u64().unwrap_or(0) as usize, f["limit"].as_u64().unwrap_or(100) as usize);
        Says::Answer(serde_json::json!(kept.into_iter().skip(offset).take(limit).collect::<Vec<_>>()))
    }

    #[cfg(unix)]
    fn sent_as(id: &str, to: &str) -> serde_json::Value {
        serde_json::json!({ "ids": [id], "recipients": [{ "address": to, "state": "pushed", "note": "" }] })
    }

    /// RN29-03: a daemon killed once it was asked to send, before it said: the send may have gone (it kept the message,
    /// and sends it when it is back), so it is never said to be "not sent", nor sent again while this machine's record
    /// says it went; one the daemon never took (no record once one is back) is sent then. One that never got to a
    /// daemon is "not sent", and may go again.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_send_whose_daemon_went_before_it_said_isnt_sent_again_while_its_record_says_it_went() {
        let d = std::env::temp_dir().join(format!("rn-at-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&d).unwrap();
        let (sock, ledger) = (d.join("d.sock"), Ledger { dir: d.join("sends") });
        let pick = picks(&dir(vec![row("chunlin", "laptop", "warehouse", "idle", 1)])).remove(0);
        let to = pick.address.clone();
        let link = Link::at(sock.clone());
        let send = |body: &'static str| deliver(&link, ME, &pick, "chunlin-warehouse".into(), body, &ledger, None);

        // Asked, then killed: may have gone.
        let killed = FakeDaemon::start(&sock, |_| Says::Dies);
        let r = send("hi").await;
        assert!(r.send && !r.ok && r.maybe_sent, "{r:?}");
        assert!(r.text.starts_with("结果不确定") && !r.text.contains("没有发出"), "{}", r.text);
        assert_eq!(killed.stop(), ["send"]);
        // Back, with it in its record: not sent again, now or the next time.
        let (t, kept) = (to.clone(), vec![record("01M", &to, "hi")]);
        let back = FakeDaemon::start(&sock, move |v| match v["op"].as_str() {
            Some("messages") => page(&kept, v),
            _ => Says::Answer(sent_as("01X", &t)),
        });
        for _ in 0..2 {
            let again = send("hi").await;
            assert!(again.ok && again.duplicate && again.id.as_deref() == Some("01M"), "{again:?}");
        }
        assert_eq!(back.stop(), ["messages"]);

        // Killed before it kept it: once back, with no record of it, it is sent.
        let killed = FakeDaemon::start(&sock, |_| Says::Dies);
        assert!(send("again").await.maybe_sent);
        killed.stop();
        let t = to.clone();
        let back = FakeDaemon::start(&sock, move |v| match v["op"].as_str() {
            Some("messages") => page(&[], v),
            _ => Says::Answer(sent_as("01N", &t)),
        });
        // Tried twice at once (a host's mod, then its hook): sent by one of them.
        let (one, other) = tokio::join!(send("again"), send("again"));
        let sent: Vec<&Receipt> = [&one, &other].into_iter().filter(|r| r.ok).collect();
        assert_eq!(sent.len(), 1, "{one:?} / {other:?}");
        assert!(!sent[0].duplicate && sent[0].id.as_deref() == Some("01N"), "{sent:?}");
        assert!([&one, &other].iter().any(|r| r.maybe_sent && !r.ok), "{one:?} / {other:?}");
        let mut asked = back.stop();
        asked.sort();
        assert_eq!(asked, ["messages", "messages", "send"]);
        // While no daemon can be asked, one that may have gone isn't sent either.
        let killed = FakeDaemon::start(&sock, |_| Says::Dies);
        assert!(send("third").await.maybe_sent);
        killed.stop();
        let r = send("third").await;
        assert!(r.maybe_sent && !r.ok && r.text.starts_with("结果不确定"), "{r:?}");

        // No daemon to ask at all: not sent, and it may go again.
        let r = send("never").await;
        assert!(r.send && !r.ok && !r.maybe_sent && r.text.starts_with("没有发出"), "{r:?}");
        let key = ledger.key(ME.key, &to, "never");
        assert!(matches!(ledger.claim(&key).await, Claim::Mine));
        let _ = std::fs::remove_dir_all(d);
    }

    /// #101 review: whether a send that may have gone went is read from every message this machine sent since, not
    /// only the latest ten (`Request::Sent`'s): the session may have sent more since it came back, and the one it kept is
    /// still there. Read page by page; past what it reads, it isn't known, and isn't sent.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_send_that_may_have_gone_is_looked_for_among_all_sent_since_not_the_latest_ten() {
        let d = std::env::temp_dir().join(format!("rn-at-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&d).unwrap();
        let (sock, ledger) = (d.join("d.sock"), Ledger { dir: d.join("sends") });
        let pick = picks(&dir(vec![row("chunlin", "laptop", "warehouse", "idle", 1)])).remove(0);
        let to = pick.address.clone();
        let link = Link::at(sock.clone());
        let send = |body: &'static str| deliver(&link, ME, &pick, "chunlin-warehouse".into(), body, &ledger, None);
        // Each: sent, its daemon killed before it said; back, having kept it, and `others` sent after it.
        let cases: [(&'static str, usize, bool); 3] =
            [("ten after", 10, true), ("a page after", 600, true), ("too many", 2001, false)];
        for (body, others, found) in cases {
            let killed = FakeDaemon::start(&sock, |_| Says::Dies);
            assert!(send(body).await.maybe_sent);
            killed.stop();
            let t0 = util::now_ms();
            let mut rows = vec![record_at("01ORIG", &to, body, t0)];
            rows.extend((1..=others).map(|i| record_at(&format!("01O{i}"), &to, &format!("other {i}"), t0 + 1)));
            let latest: Vec<serde_json::Value> = rows[1..].iter().take(10).cloned().collect();
            let t = to.clone();
            let back = FakeDaemon::start(&sock, move |v| match v["op"].as_str() {
                Some("messages") => page(&rows, v),
                // The latest ten, which don't have it.
                Some("sent") => Says::Answer(serde_json::json!(latest.clone())),
                _ => Says::Answer(sent_as("01NEW", &t)),
            });
            tokio::time::sleep(Duration::from_millis(5)).await;
            let r = send(body).await;
            let asked = back.stop();
            assert!(!asked.contains(&"send".to_string()), "{body}: sent again: {asked:?}");
            if found {
                assert!(r.ok && r.duplicate && r.id.as_deref() == Some("01ORIG"), "{body}: {r:?}");
            } else {
                assert!(r.maybe_sent && !r.ok && r.text.starts_with("结果不确定"), "{body}: {r:?}");
                assert_eq!(asked.len(), PAGES as usize, "{asked:?}");
            }
        }
        let _ = std::fs::remove_dir_all(d);
    }

    /// #101 review: a record is taken for a send that may have gone only when it is from the session that sent it, as
    /// that session was then. The same words to the same address from another session are that one's message, never
    /// this one's: taking it would credit this one with its id and leave this one unsent. So it is unclear: neither said
    /// to be sent nor sent again. A session back from a restart under another name still finds its own; one whose
    /// address the daemon didn't say has none taken for it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_send_that_may_have_gone_is_known_only_by_its_own_sessions_record() {
        let d = std::env::temp_dir().join(format!("rn-at-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&d).unwrap();
        let (sock, ledger) = (d.join("d.sock"), Ledger { dir: d.join("sends") });
        let pick = picks(&dir(vec![row("chunlin", "laptop", "warehouse", "idle", 1)])).remove(0);
        let to = pick.address.clone();
        let link = Link::at(sock.clone());
        let send = |by: Sender<'static>, body: &'static str| {
            deliver(&link, by, &pick, "chunlin-warehouse".into(), body, &ledger, None)
        };
        let a = Sender { key: "claude-code:a", address: Some("me/a") };
        // Each: sent by `by`, its daemon killed before it said; back, with `rows`; tried again as `again`.
        let renamed = Sender { key: "claude-code:a", address: Some("me/a-2") };
        let unknown = Sender { key: "claude-code:c", address: None };
        let now = util::now_ms();
        // What a case is: its name, who sent it, who tries it again, the words, the records kept (id, from), and the id
        // it went as, if it did.
        type Case = (
            &'static str,
            Sender<'static>,
            Sender<'static>,
            &'static str,
            Vec<(&'static str, &'static str)>,
            Option<&'static str>,
        );
        let cases: [Case; 3] = [
            // Another session (b) sent the same words there since: not this one's.
            ("another session", a, a, "好的", vec![("01B", "me/b")], None),
            // Back under another name: its own, recorded from the name it had, is found among another's.
            ("renamed", a, renamed, "收到", vec![("01B2", "me/b"), ("01A", "me/a")], Some("01A")),
            // Who sent it wasn't said: none taken for it.
            ("no address", unknown, unknown, "嗯", vec![("01C", "me/c")], None),
        ];
        for (case, by, again, body, kept, went) in cases {
            let killed = FakeDaemon::start(&sock, |_| Says::Dies);
            assert!(send(by, body).await.maybe_sent, "{case}");
            killed.stop();
            let rows: Vec<serde_json::Value> =
                kept.iter().map(|(id, from)| record_from(id, from, &to, body, now + 1)).collect();
            let t = to.clone();
            let back = FakeDaemon::start(&sock, move |v| match v["op"].as_str() {
                Some("messages") => page(&rows, v),
                _ => Says::Answer(sent_as("01NEW", &t)),
            });
            tokio::time::sleep(Duration::from_millis(5)).await;
            let r = send(again, body).await;
            assert_eq!(back.stop(), ["messages"], "{case}: asked to send it again");
            match went {
                Some(id) => assert!(r.ok && r.duplicate && r.id.as_deref() == Some(id), "{case}: {r:?}"),
                None => assert!(
                    r.maybe_sent && !r.ok && r.id.is_none() && r.text.starts_with("结果不确定"),
                    "{case}: {r:?}"
                ),
            }
        }
        let _ = std::fs::remove_dir_all(d);
    }

    /// One the daemon didn't say in time of, with no record of it yet: may have gone, and tried again (its daemon
    /// still there, maybe still at it) it isn't sent while that can't be told; once its record is there, it went.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_send_not_said_in_time_is_looked_up_before_it_goes_again() {
        let d = std::env::temp_dir().join(format!("rn-at-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&d).unwrap();
        let (sock, ledger) = (d.join("d.sock"), Ledger { dir: d.join("sends") });
        let pick = picks(&dir(vec![row("chunlin", "laptop", "warehouse", "idle", 1)])).remove(0);
        let to = pick.address.clone();
        let link = Link::at(sock.clone());
        let send = || deliver(&link, ME, &pick, "chunlin-warehouse".into(), "slow", &ledger, None);
        let recorded = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (seen, kept) = (recorded.clone(), record("01S", &to, "slow"));
        let slow = FakeDaemon::start(&sock, move |v| match v["op"].as_str() {
            Some("sent" | "messages") if seen.load(std::sync::atomic::Ordering::SeqCst) => {
                page(std::slice::from_ref(&kept), v)
            }
            Some("sent" | "messages") => Says::Answer(serde_json::json!([])),
            _ => Says::Nothing,
        });
        let r = send().await;
        assert!(r.maybe_sent && !r.ok && r.text.starts_with("结果不确定"), "{r:?}");
        let again = send().await;
        assert!(again.maybe_sent && !again.ok && again.text.contains("上一次"), "{again:?}");
        recorded.store(true, std::sync::atomic::Ordering::SeqCst);
        let went = send().await;
        assert!(went.ok && went.duplicate && went.id.as_deref() == Some("01S"), "{went:?}");
        assert_eq!(slow.stop(), ["send", "sent", "messages", "messages"]);
        let _ = std::fs::remove_dir_all(d);
    }

    /// rn50: a prompt hook's host stops waiting at its time and hands the prompt to its model, while the daemon sends
    /// what it was handed all the same, so both went out. The picks are looked up only in what leaves a send its time
    /// after it, and with less than that left, not at all.
    #[test]
    fn a_lookup_leaves_a_send_its_time_before_its_hook_runs_out() {
        assert_eq!(lookup_time(None), Some(LOOKUP));
        assert_eq!(lookup_time(Some(Duration::from_secs(9))), Some(LOOKUP));
        assert_eq!(lookup_time(Some(Duration::from_secs(6))), Some(Duration::from_millis(1500)));
        assert_eq!(lookup_time(Some(AFTER_HANDING + Duration::from_millis(100))), None);
        assert_eq!(lookup_time(Some(Duration::ZERO)), None);
    }

    /// rn50: with less left before its hook runs out than a send takes once handed over, it isn't handed over: "not
    /// sent", true then, and it may go again. With enough, it goes as ever. One whose earlier send may have gone isn't
    /// sent again in too little time either.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_send_that_cant_be_through_before_its_hook_runs_out_isnt_begun() {
        let d = std::env::temp_dir().join(format!("rn-at-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&d).unwrap();
        let (sock, ledger) = (d.join("d.sock"), Ledger { dir: d.join("sends") });
        let pick = picks(&dir(vec![row("chunlin", "laptop", "warehouse", "idle", 1)])).remove(0);
        let to = pick.address.clone();
        let link = Link::at(sock.clone());
        let send = |body: &'static str, left: Duration| {
            let deadline = Some(tokio::time::Instant::now() + left);
            deliver(&link, ME, &pick, "chunlin-warehouse".into(), body, &ledger, deadline)
        };
        let (short, enough) = (AFTER_HANDING - Duration::from_millis(100), Duration::from_secs(9));
        let t = to.clone();
        let daemon = FakeDaemon::start(&sock, move |v| match v["op"].as_str() {
            Some("messages") => page(&[], v),
            _ => Says::Answer(sent_as("01M", &t)),
        });
        let r = send("hi", short).await;
        assert!(r.send && !r.ok && !r.maybe_sent && r.text == format!("没有发出：{TOO_SLOW}"), "{r:?}");
        let r = send("hi", enough).await;
        assert!(r.ok && !r.duplicate && r.id.as_deref() == Some("01M"), "{r:?}");
        assert_eq!(daemon.stop(), ["send"]);

        // One that may have gone (its daemon went before it said), its daemon back with no record of it.
        let killed = FakeDaemon::start(&sock, |_| Says::Dies);
        assert!(send("again", enough).await.maybe_sent);
        killed.stop();
        let t = to.clone();
        let back = FakeDaemon::start(&sock, move |v| match v["op"].as_str() {
            Some("messages") => page(&[], v),
            _ => Says::Answer(sent_as("01N", &t)),
        });
        tokio::time::sleep(Duration::from_millis(5)).await;
        let r = send("again", short).await;
        assert!(r.maybe_sent && !r.ok && r.text.contains("上一次"), "{r:?}");
        let r = send("again", enough).await;
        assert!(r.ok && !r.duplicate && r.id.as_deref() == Some("01N"), "{r:?}");
        assert_eq!(back.stop(), ["messages", "messages", "send"]);
        let _ = std::fs::remove_dir_all(d);
    }

    #[tokio::test]
    async fn the_same_message_from_the_same_session_is_claimed_once() {
        let dir = std::env::temp_dir().join(format!("reason-network-at-{}", ulid::Ulid::generate()));
        let ledger = Ledger { dir: dir.clone() };
        let key = ledger.key("claude-code:1", "a@m/b", "hi");
        assert_ne!(key, ledger.key("claude-code:2", "a@m/b", "hi"));
        assert!(matches!(ledger.claim(&key).await, Claim::Mine));
        let r = Receipt { send: true, ok: true, id: Some("01M".into()), text: "sent".into(), ..Default::default() };
        ledger.done(&key, &r);
        assert!(matches!(ledger.claim(&key).await, Claim::Done(ref d) if d.id.as_deref() == Some("01M")));
        // A failed send may be tried again.
        let other = ledger.key("claude-code:1", "a@m/b", "again");
        assert!(matches!(ledger.claim(&other).await, Claim::Mine));
        ledger.release(&other);
        assert!(matches!(ledger.claim(&other).await, Claim::Mine));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn own_text_unwraps_agy_user_request_blocks() {
        let wrapped =
            "<USER_REQUEST>\n@alice hello\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\ntime: now\n</ADDITIONAL_METADATA>";
        assert_eq!(own_text(wrapped, false), Some("@alice hello"));
        let non_wrapper = "Explain <USER_REQUEST>\nhi\n</USER_REQUEST> in detail";
        assert_eq!(own_text(non_wrapper, false), Some(non_wrapper));
    }

    /// Projects on a machine without a front desk (such as a headless Grok cloud node, one's own or a teammate's)
    /// appear in `shown` and in Codex's `.rn/` address files, while machines with a desk still show one row for the
    /// machine and nickname search still finds only the device row.
    #[test]
    fn deskless_cloud_projects_appear_in_shown_and_address_files() {
        let mut local_reason = row("me", "mine", "reason", "idle", 1);
        local_reason.person_name = Some("春林".into());
        let mut own_diao_yan = row("me", "grok-cloud", "diao-yan", "idle", 1);
        own_diao_yan.members =
            Some(vec![ProjectSession { name: "grok-bot".into(), agent: "grok".into(), status: "idle".into() }]);
        let own_ni_xiang = row("me", "grok-cloud", "ni-xiang", "idle", 1);
        let own_laptop_side = row("me", "laptop", "side", "idle", 1);
        let mut chen_zentor = row("chen", "mbp", "zentor", "idle", 2);
        chen_zentor.person_name = Some("陈汉斌".into());
        let mut chen_grok = row("chen", "grok-cloud", "grok", "idle", 1);
        chen_grok.members =
            Some(vec![ProjectSession { name: "grok-bot".into(), agent: "grok".into(), status: "idle".into() }]);

        let mut d = dir(vec![local_reason, own_diao_yan, own_ni_xiang, own_laptop_side, chen_zentor, chen_grok]);
        let mut here = machine("me", "mine", true);
        here.is_me = true;
        d.machines = vec![
            here,
            machine("me", "grok-cloud", false),
            machine("me", "laptop", true),
            machine("chen", "mbp", true),
            machine("chen", "grok-cloud", false),
        ];

        let all = picks(&d);
        let rows = shown(&all);
        let handles: Vec<(&str, &str)> = rows.iter().map(|p| (p.handle.as_str(), p.address.as_str())).collect();
        assert_eq!(
            handles,
            [
                ("chen@mbp", "chen@mbp"),
                ("chen-grok", "chen@grok-cloud/grok"),
                ("me@laptop", "me@laptop"),
                ("me-diao-yan", "me@grok-cloud/diao-yan"),
                ("me-ni-xiang", "me@grok-cloud/ni-xiang"),
                ("me-reason", "me@mine/reason"),
            ]
        );
        // Typing a person's nickname still finds only their device row, not cloud projects.
        let found = |q: &str| search(&rows, q).into_iter().map(|p| p.handle).collect::<Vec<_>>();
        assert_eq!(found("陈汉斌"), ["chen@mbp"]);
        assert_eq!(found("diao-yan"), ["me-diao-yan"]);
        assert_eq!(found("grok"), ["chen-grok", "me-diao-yan", "me-ni-xiang"]);

        // Codex address files include cloud projects and route picked mentions to the cloud project.
        let root = std::env::temp_dir().join(format!("reason-network-at-cloud-{}", ulid::Ulid::generate()));
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let manifest = root.join("address-files.json");
        crate::address_files::sync(&manifest, std::slice::from_ref(&project), &[], None, &all, &BTreeMap::new());
        let mut files: Vec<String> = std::fs::read_dir(project.join(".rn"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with('.'))
            .collect();
        files.sort();
        assert_eq!(
            files,
            ["chen-grok", "me-diao-yan", "me-ni-xiang", "me-reason", "春林（me@laptop）", "陈汉斌（chen@mbp）"]
        );
        let ctx = Context { cwd: Some(project.clone()), manifest: Some(manifest.clone()), ..Default::default() };
        assert_eq!(
            send_of(read(".rn/me-diao-yan 帮我调研这个方案", &all, &ctx)),
            ("me@grok-cloud/diao-yan".into(), "me-diao-yan".into(), "帮我调研这个方案".into())
        );
        // Use forward slashes (no Windows `\\?\` verbatim prefix or unescaped backslashes in Markdown link syntax).
        let mention_path = project.join(".rn/me-diao-yan").to_string_lossy().replace('\\', "/");
        let mention = format!("[me-diao-yan](codex-file-mention://{mention_path}) 帮我调研");
        assert_eq!(
            send_of(read(&mention, &all, &ctx)),
            ("me@grok-cloud/diao-yan".into(), "me-diao-yan".into(), "帮我调研".into())
        );

        // Same project name on local and cloud machines gets distinct `@machine` files.
        let mut dup = d;
        dup.sessions.push(row("me", "grok-cloud", "reason", "idle", 1));
        let dup_all = picks(&dup);
        let dup_names: Vec<(String, String)> = crate::address_files::names(&dup_all, &BTreeMap::new());
        assert!(dup_names.contains(&("me-reason@mine".into(), "me@mine/reason".into())), "{dup_names:?}");
        assert!(dup_names.contains(&("me-reason@grok-cloud".into(), "me@grok-cloud/reason".into())), "{dup_names:?}");
        let _ = std::fs::remove_dir_all(root);
    }
}
