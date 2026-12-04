//! The guided setup: what `reason network`, `reason network init`, `reason network join`, `reason network invite` and `reason network setup` do when a person
//! runs them in a terminal. Without a terminal (an agent running them), the commands use defaults and flags.

use crate::{
    AGENT_NAME, CLI,
    client::Link,
    config::{Config, Policy},
    install_lines,
    network::invite,
    proto::*,
    render, setup, util,
};
use anyhow::{Result, anyhow, bail};
use cliclack::{confirm, input, intro, log, multiselect, note, outro, outro_cancel, select, spinner};
use std::io::IsTerminal;

pub fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal() && crate::paths::env_var_os("NO_PROMPT").is_none()
}

/// Runs a guided flow, turning Ctrl-C at a prompt into a quiet exit.
pub async fn guided(f: impl std::future::Future<Output = Result<()>>) -> Result<()> {
    match f.await {
        Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::Interrupted) => {
            let _ = outro_cancel(format!("Stopped. Run `{CLI}` to pick up where you left off."));
            Ok(())
        }
        r => r,
    }
}

fn name_ok(s: &str) -> Result<(), &'static str> {
    if util::slug(s).is_empty() { Err("letters or digits, please") } else { Ok(()) }
}

/// A name typed as a nickname: one an account can be made from, and that can be a nickname as typed.
/// A name typed as a nickname: one an account can be made from, and, where it is taken as the nickname too (more than
/// the account written out: `util::nickname_problem_as`), one that can be a nickname as typed.
fn nickname_ok(s: &str) -> Result<(), String> {
    name_ok(s)?;
    util::nickname_problem_as(s, &crate::pinyin::name(s)).map_or(Ok(()), Err)
}

/// The nickname given on the command line (`--nickname`) as it overrides, once checked (`given_ok`): where it is one;
/// a blank one is none, and `--as` is the nickname then, as it is with none given. The same with a terminal or without.
pub fn given_nickname(nickname: Option<&str>) -> Option<String> {
    nickname.map(util::nickname).filter(|n| !n.is_empty())
}

/// The names given on the command line (`--as`, `--nickname`), each held to the rules of what it is used as: the
/// nickname given, else `--as` where it is taken as the nickname too; an account alone, of whatever length, never.
pub fn given_ok(person: Option<&str>, nickname: Option<&str>) -> Result<()> {
    if let Some(why) = nickname.and_then(util::nickname_problem) {
        bail!("--nickname: {why}");
    }
    // None given, or a blank one, which is none (`given_nickname`): `--as` is the nickname then, where it is one.
    if given_nickname(nickname).is_none()
        && let Some(why) = person.and_then(|p| util::nickname_problem_as(p, &crate::pinyin::name(p)))
    {
        bail!("--as: {why}（账号和昵称可以分开写：--as 账号 --nickname 昵称）");
    }
    Ok(())
}

fn invite_ok(s: &str) -> Result<(), &'static str> {
    if crate::network::join_link::is_link(s)
        || crate::network::team::Ticket::is_ticket(s)
        || invite::normalize(s).is_some()
    {
        Ok(())
    } else {
        Err("paste the team link your friend sent")
    }
}

/// The name teammates will call this person, asked with `question`: their nickname, which their account is made from
/// (see `confirm_name`). It says what it is for (teammates @ them by it) and that others may have it too; Enter keeps
/// what is offered (`default_name`), and so changes nothing. People have put their computer's name here, so the
/// question says which name it is, and gives this computer's.
fn ask_name(question: &str) -> Result<(String, Option<String>)> {
    let cfg = Config::load();
    let typed: String = input(format!(
        "{question}\n  Your name, as a nickname: teammates @ you by it, and others may have the same one. Your account \
         name (in your address, unique in the team) is made from it next. Enter keeps what is there; change the \
         nickname later with `{CLI} name`.\n  A person's name, not this computer's (this computer is {}).",
        util::hostname()
    ))
    .default_input(&default_name(&cfg))
    .validate(|s: &String| nickname_ok(s))
    .interact()?;
    confirm_name(&typed, true)
}

/// The name `ask_name` offers: the one this person goes by, as they write it only where taking it as offered keeps
/// that name (`陈汉斌` for `chen-han-bin`). Else the name itself (`chenhanbin1101`, whose `陈汉斌` would be
/// `chen-han-bin`, someone new): joining by it keeps the name as written beside it all the same (`Config::name_as`).
fn default_name(cfg: &Config) -> String {
    let person = cfg.person();
    cfg.person_name(&person).filter(|w| crate::pinyin::name(w) == person).unwrap_or(person)
}

/// `typed` as the account teammates will know (`pinyin::name`), and the nickname: the last name typed that is more
/// than an account written another way (`陈汉斌`, `老陈`), which the team shows beside the account. When the account
/// isn't what was typed (another script, spaces, capitals), it is shown and asked about first, beside the other ways
/// the name may be spelled (a character read otherwise, as engines before spelled it); someone who takes none of them
/// types the account to use, and keeps the nickname.
fn confirm_name(typed: &str, as_nickname: bool) -> Result<(String, Option<String>)> {
    let mut typed = typed.trim().to_string();
    let mut written: Option<String> = None;
    // Only what was asked as the name (`as_nickname`, checked as one already: `nickname_ok`, `given_ok`) may be the
    // nickname: an account typed again below is an account alone, held to an account's rules.
    let mut asked = as_nickname;
    loop {
        let name = crate::pinyin::name(&typed);
        if asked && util::person_name(&typed, &name).is_some() {
            written = Some(typed.clone());
        }
        asked = false;
        if !reworded(&typed, &name) {
            return Ok((name, written));
        }
        let seen = match &written {
            Some(w) => util::person_shown(&name, Some(&util::nickname(w))),
            None => name.clone(),
        };
        let mut pick = select(format!(
            "Your account will be {name}, and teammates will see you as {seen}. Is that right?  (other scripts are \
             spelled in Latin letters, which can be off)"
        ))
        .item(Some(name.clone()), name.clone(), "")
        .item(None, "Type another name", "");
        for other in spellings(&typed, &name) {
            pick = pick.item(Some(other.clone()), other, "spelled this way instead");
        }
        if let Some(chosen) = pick.interact()? {
            return Ok((chosen, written));
        }
        typed = input("The account name to use (letters, digits and dashes)")
            .default_input(&name)
            .validate(|s: &String| name_ok(s))
            .interact()?;
    }
}

/// The other ways `typed` may be spelled besides `name`, a few: deunicode's first (what engines before made of it).
fn spellings(typed: &str, name: &str) -> Vec<String> {
    crate::pinyin::spellings(typed).into_iter().filter(|s| s != name && !s.is_empty()).take(3).collect()
}

/// Whether the name teammates see (`slug`) reads differently from what was `typed`.
fn reworded(typed: &str, slug: &str) -> bool {
    !typed.is_ascii() || typed.trim().to_ascii_lowercase() != slug
}

/// The person a personal invite (`reason network invite`, for another machine of one's own) is for, from the error its
/// team gives a machine that joins with it under another name.
fn invite_owner(err: &str) -> Option<String> {
    let rest = &err[err.find("this invite is for ")? + "this invite is for ".len()..];
    let owner = &rest[..rest.find("'s own machines")?];
    (!owner.is_empty() && util::slug(owner) == owner).then(|| owner.to_string())
}

/// How this computer comes onto a team.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    /// With a team link (or a code), as a person new to the team.
    Join,
    /// As someone already on it from another computer: with a one-time code from that one.
    Mine,
    Start,
}

/// Start or join a team. With an invite (a team link, from the installer), it only asks for your name.
/// `start`: `Some(true)` from `reason network init`, `Some(false)` from `reason network join`, `None` to ask.
pub async fn onboard(
    start: Option<bool>,
    team: Option<String>,
    invite: Option<String>,
    person: Option<String>,
    nickname: Option<String>,
) -> Result<()> {
    intro(format!(" {CLI} "))?;
    let link = Link::new(None);
    if let Ok(t) = link.call::<TeamInfo>(Request::Team).await {
        log::info(crate::shown(&format!("You're in team {} as {} on {}.", t.name, t.person, t.machine)))?;
        outro(format!("`{CLI}` shows who's around; `{CLI} invite` gives you the team link."))?;
        return Ok(());
    }
    let way = match (start, &invite) {
        (Some(true), _) => Way::Start,
        (Some(false), _) | (None, Some(_)) => Way::Join,
        (None, None) => select("Start a new team, or join one?")
            .item(Way::Join, "Join a team", "a friend sent me a link")
            .item(Way::Start, "Start a new team", "")
            .interact()?,
    };
    // Joining as someone new, or as someone on the team already, from another of their computers: the latter takes a
    // code from that computer, not the team link (which would make them a new member with another name).
    let way = match way {
        Way::Join => select("Are you new to this team, or on it already from another computer?")
            .item(Way::Join, "I'm new to this team", "")
            .item(
                Way::Mine,
                "I'm on it already, on another computer",
                "this computer joins as me, with a code from that one",
            )
            .interact()?,
        way => way,
    };
    let mut invite = if way == Way::Mine { None } else { invite };
    // As typed, or refused: a nickname is never cleaned up.
    given_ok(person.as_deref(), nickname.as_deref())?;
    let nickname = given_nickname(nickname.as_deref());
    let (mut person, mut written) = match (person, way) {
        // `--as` is the nickname too only where none is given (`--nickname`, a blank one being none).
        (Some(p), _) => confirm_name(&p, nickname.is_none())?,
        (None, Way::Mine) => ask_name("Your name on the team, as on your other computer?")?,
        (None, _) => ask_name("What should teammates call you?")?,
    };
    // A nickname given is the one, whatever the account was made from.
    if let Some(n) = nickname {
        written = Some(n);
    }
    let start = way == Way::Start;
    if way == Way::Mine {
        note(
            "On your other computer",
            format!(
                "Run `{CLI} invite` there and choose \"Another machine of mine\": paste the one-time code it shows here."
            ),
        )?;
    }

    if start {
        let name: String = match team {
            Some(t) => t,
            None => input("Name your team").placeholder("the boys").validate(|s: &String| name_ok(s)).interact()?,
        };
        let sp = spinner();
        sp.start("Creating the team...");
        let t: TeamInfo = link
            .call(Request::CreateTeam { name, person, written, relay: None, proof: None })
            .await
            .inspect_err(|e| sp.error(crate::shown(&format!("{e:#}"))))?;
        crate::wait_exit(crate::daemon_pid()).await;
        sp.stop(crate::shown(&format!("Created team {}. You are {} on {}.", t.name, t.person, t.machine)));
    } else {
        loop {
            let text: String = match invite.take() {
                Some(t) => t,
                None if way == Way::Mine => input("Paste the code from your other computer")
                    .placeholder("https://relay.example.com/join/…#…")
                    .validate(|s: &String| invite_ok(s))
                    .interact()?,
                None => input("Paste the team link")
                    .placeholder("https://relay.example.com/join/…#…")
                    .validate(|s: &String| invite_ok(s))
                    .interact()?,
            };
            let sp = spinner();
            sp.start("Joining...");
            match link
                .call::<TeamInfo>(Request::Join {
                    ticket: text.clone(),
                    person: person.clone(),
                    written: written.clone(),
                    proof: None,
                    expected_team: None,
                })
                .await
            {
                Ok(t) => {
                    crate::wait_exit(crate::daemon_pid()).await;
                    sp.stop(crate::shown(&format!("Joined team {} as {} on {}.", t.name, t.person, t.machine)));
                    break;
                }
                Err(e) if e.to_string().starts_with("already in team") => {
                    let why = e.to_string();
                    sp.error(crate::shown(&format!("You're {}.", why.split(". To switch").next().unwrap_or(&why))));
                    if !confirm("Leave it and join this team instead?").initial_value(false).interact()? {
                        return Err(anyhow!("not joined; you're still in your old team"));
                    }
                    let pid = crate::daemon_pid();
                    link.call::<String>(Request::Leave { force: false }).await?;
                    crate::wait_exit(pid).await;
                    invite = Some(text);
                }
                // A personal code (another machine of someone's own) under another name: it can only be theirs.
                Err(e) if let Some(owner) = invite_owner(&e.to_string()) => {
                    if way == Way::Mine {
                        sp.stop(format!("The code is for {owner}'s computers: joining as {owner}"));
                    } else {
                        sp.error(format!("This code adds another computer of {owner}'s."));
                        if !confirm(format!("Join this computer as {owner}?")).initial_value(true).interact()? {
                            return Err(anyhow!("not joined: the code is for {owner}'s own computers"));
                        }
                    }
                    (person, written) = (owner, None);
                    invite = Some(text);
                }
                Err(e) if e.to_string().contains("already in this team") => {
                    sp.error(format!("Someone in the team is already called {person}."));
                    let mine = select(format!("Is {person} you, on another computer?"))
                        .item(false, "No, pick another name", "")
                        .item(
                            true,
                            "Yes, it's me",
                            format!("with a one-time code from that computer: `{CLI} invite` there"),
                        )
                        .interact()?;
                    if mine {
                        note(
                            "On your other computer",
                            format!(
                                "Run `{CLI} invite` there and choose \"Another machine of mine\": paste the one-time code it shows here."
                            ),
                        )?;
                        invite = Some(
                            input("Paste the code from your other computer")
                                .validate(|s: &String| invite_ok(s))
                                .interact::<String>()?,
                        );
                    } else {
                        // Another account, by an account's rules; the nickname as it was.
                        let (other, _) = confirm_name(
                            &input("Pick another account name")
                                .validate(|s: &String| name_ok(s))
                                .interact::<String>()?,
                            false,
                        )?;
                        person = other;
                        invite = Some(text);
                    }
                }
                Err(e) => {
                    sp.error(crate::shown(&format!("{e:#}")));
                    if !confirm("Try again?").initial_value(true).interact()? {
                        return Err(anyhow!("not joined"));
                    }
                    // Nobody reachable: the same link may work in a moment. Anything else: ask for it again.
                    invite = e.to_string().contains("reach").then_some(text);
                }
            }
        }
    }

    set_up_agents_with_defaults().await?;
    let mut cfg = Config::load_strict().map_err(|e| anyhow!("fix {} first: {e}", crate::paths::config().display()))?;
    pick_projects(&mut cfg)?;
    cfg.save()?;
    // Joined, but with no project on the network nothing of this computer's can be reached: that is said, not "in".
    let none = cfg.projects.is_empty();
    if none {
        log::warning(format!(
            "No project is on {} yet: teammates see this computer, but none of your agents' sessions on \
             it. Add one with `{CLI} project add <folder>` (`{CLI} project candidates` lists the folders your agents \
             worked in).",
            crate::BRAND
        ))?;
    }
    path_hint()?;

    if start {
        let url = show_link(false).await?;
        outro(if none {
            format!("Done, but no project is on the network yet: `{CLI} project add <folder>`.")
        } else {
            "Done. Ask any of your agents: \"who's on the team?\"".to_string()
        })?;
        // Outside the frame, so the terminal copies it whole.
        println!("\n{url}\n");
    } else {
        if let Ok(t) = Link::new(None).call::<TeamInfo>(Request::Team).await {
            note("Your team", crate::shown(render::team(&t).trim_end()))?;
        }
        outro(if none {
            format!("Joined, but no project is on the network yet: `{CLI} project add <folder>`.")
        } else {
            "You're in. Ask any of your agents: \"who's on the team?\"".to_string()
        })?;
    }
    Ok(())
}

/// When this binary's folder isn't on the PATH (install.sh's `~/.local/bin` often isn't), the line that puts it there:
/// install.sh said it before the questions, out of sight by now.
fn path_hint() -> Result<()> {
    if crate::managed() {
        return Ok(());
    }
    let Some(dir) = setup::exe().ok().and_then(|e| e.parent().map(|d| d.to_path_buf())) else { return Ok(()) };
    if !on_path(&dir, std::env::var_os("PATH").as_deref()) {
        log::info(format!(
            "To run `{CLI}` in a terminal, add its folder to your PATH (in your shell profile):\n  export PATH=\"{}:$PATH\"",
            dir.display()
        ))?;
    }
    Ok(())
}

/// Whether `dir` is one of the folders in `path` (a PATH value).
fn on_path(dir: &std::path::Path, path: Option<&std::ffi::OsStr>) -> bool {
    let real = |p: &std::path::Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    path.is_some_and(|p| std::env::split_paths(p).any(|d| real(&d) == real(dir)))
}

/// Every agent found, the background service, the default preferences; then says what it did.
async fn set_up_agents_with_defaults() -> Result<()> {
    let exe = setup::exe()?;
    let found = setup::detect(&exe);
    let ids: Vec<&str> = found.iter().map(|f| f.id).collect();
    let sp = spinner();
    sp.start("Setting up your agents...");
    crate::stop_daemon().await;
    let out = setup::apply(&exe, &ids, &[], Some(true), false).await;
    sp.stop(match out.agents.as_slice() {
        [] => "No coding agents found on this machine (yet)".to_string(),
        names => format!("Set up {}", and_list(names)),
    });
    if out.service == Some(true) {
        log::success("Runs in the background, from login")?;
    }
    for n in &out.notes {
        log::warning(n)?;
    }
    Ok(())
}

/// `a, b and c`.
fn and_list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Which agents are on Reason Network, the background service, and how teammates' messages are handled.
pub async fn agents_and_preferences() -> Result<()> {
    let exe = setup::exe()?;
    let found = setup::detect(&exe);
    let chosen: Vec<&str> = if found.is_empty() {
        log::warning(format!(
            "No coding agents found here (Claude Code, Codex, Grok CLI, Cursor, ZCode Desktop, Gemini CLI, Copilot CLI, opencode, pi, DeepSeek Harness, Reason). Install one, then run `{CLI} setup`."
        ))?;
        Vec::new()
    } else {
        let initial: Vec<&str> = found.iter().filter(|f| f.wired).map(|f| f.id).collect();
        let mut pick =
            multiselect(format!("Which agents should be on {}?  (space to toggle, enter to confirm)", crate::BRAND))
                .required(false)
                .initial_values(initial);
        for f in &found {
            pick = pick.item(f.id, f.name, f.hint);
        }
        pick.interact()?
    };
    let service =
        confirm(format!("Keep {} running in the background, so teammates can always reach you?", crate::BRAND))
            .initial_value(true)
            .interact()?;
    let mut cfg = Config::load_strict().map_err(|e| anyhow!("fix {} first: {e}", crate::paths::config().display()))?;
    cfg.inbound.default = select("When a teammate's agent messages one of yours")
        .item(Policy::Accept, "Deliver it", "recommended")
        .item(Policy::Hold, "Hold it until I approve", format!("you approve with `{CLI} held`"))
        .initial_value(cfg.inbound.default)
        .interact()?;
    cfg.share_paths = confirm("Show teammates your full working directories? (otherwise just the folder name)")
        .initial_value(cfg.share_paths)
        .interact()?;
    if cfg!(target_os = "macos") && service {
        cfg.tray = confirm(format!("Show {} in the menu bar?", crate::BRAND)).initial_value(cfg.tray).interact()?;
    }
    pick_projects(&mut cfg)?;
    cfg.save()?;

    let remove: Vec<&str> = found.iter().filter(|f| f.wired && !chosen.contains(&f.id)).map(|f| f.id).collect();
    let sp = spinner();
    sp.start("Setting up...");
    // The daemon reads its config at start: restart it (the service manager or the next command brings it back).
    crate::stop_daemon().await;
    let service = if service { Some(true) } else { setup::service_installed().then_some(false) };
    let out = setup::apply(&exe, &chosen, &remove, service, false).await;
    sp.stop("Done");
    for l in &out.lines {
        log::success(l)?;
    }
    for n in &out.notes {
        log::warning(n)?;
    }
    Ok(())
}

/// Which projects are on the network, into `cfg`: those registered, ticked, then the folders the agents here worked in,
/// the most recent first, not ticked.
fn pick_projects(cfg: &mut Config) -> Result<()> {
    let found: Vec<_> = crate::projects::candidates(cfg).into_iter().take(30).collect();
    if cfg.projects.is_empty() && found.is_empty() {
        log::info(format!(
            "Only the agent sessions in registered projects are on {}. Register one with `{CLI} project add <folder>`.",
            crate::BRAND
        ))?;
        return Ok(());
    }
    let had = cfg.projects.len();
    let now = util::now_ms();
    let chosen: Vec<usize> = loop {
        let mut pick = multiselect(format!(
            "Which projects should be on {}? Only their agent sessions (worktrees too) are seen and reached.  (space ticks one, enter confirms the ticked ones)",
            crate::BRAND
        ))
        .required(false)
        .max_rows(15)
        .initial_values((0..had).collect());
        for (i, p) in cfg.projects.iter().enumerate() {
            pick = pick.item(i, &p.path, p.name());
        }
        for (i, c) in found.iter().enumerate() {
            pick = pick.item(had + i, util::tilde(&c.path.display().to_string()), c.about(now));
        }
        let chosen: Vec<usize> = pick.interact()?;
        // Enter on a highlighted row confirms what is ticked, which may be nothing: that is asked about, not taken.
        if !chosen.is_empty() {
            break chosen;
        }
        log::warning("No project ticked: teammates would see this computer, but none of your agents' sessions on it.")?;
        let again = select("Pick projects now?")
            .item(true, "Go back and pick", "space ticks a project, enter confirms")
            .item(false, "Not now", format!("later: `{CLI} project add <folder>`"))
            .interact()?;
        if !again {
            break chosen;
        }
    };
    let mut keep: Vec<crate::config::Project> =
        cfg.projects.iter().enumerate().filter(|(i, _)| chosen.contains(i)).map(|(_, p)| p.clone()).collect();
    for c in chosen.iter().filter_map(|i| i.checked_sub(had)).filter_map(|i| found.get(i)) {
        let base = util::slug(&c.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        // Two folders of the same name: the second is `<name>-2`.
        let free = |n: &String| !keep.iter().any(|p| &p.name() == n);
        let name = std::iter::once(base.clone()).chain((2..).map(|i| util::joined(&base, &i.to_string()))).find(free);
        let path = util::tilde(&c.path.display().to_string());
        keep.push(crate::config::Project {
            path,
            folders: Vec::new(),
            name,
            description: None,
            repository: None,
            senders: None,
            wake: true,
            pick: true,
            execution_mode: None,
            workflows: Vec::new(),
        });
    }
    cfg.projects = keep;
    Ok(())
}

/// Explains the team link and puts it on the clipboard; returns it for the caller to print after the frame
/// (inside it, the terminal would wrap it with borders). `new` replaces it first.
pub async fn show_link(new: bool) -> Result<String> {
    let l: LinkInfo = Link::new(None).call(Request::Link { new }).await?;
    let copied = copy(&l.url);
    let team = crate::shown(&l.team);
    let title =
        if copied { format!("Team link for {team} (on your clipboard)") } else { format!("Team link for {team}") };
    let lifetime = if crate::network::join_link::is_link(&l.url) {
        format!(
            "This short link lasts up to 30 days. If it expires, run `{CLI} link` again.\n`{CLI} link --new` replaces it."
        )
    } else {
        format!("It works for everyone until `{CLI} link --new`.")
    };
    note(
        title,
        format!(
            "Send it as the invite line, {}: whoever pastes it to their agent joins.\n{lifetime}",
            crate::invite_line("<link>")
        ),
    )?;
    Ok(l.url)
}

/// A one-time invite link (for another machine of yours).
pub async fn show_code(me: bool) -> Result<()> {
    let i: InviteInfo = Link::new(None).call(Request::Invite { me, hours: 24 }).await?;
    let [unix, windows] = install_lines(&i.code);
    let who = if me { "your other machine" } else { "your teammate" };
    note(
        format!("Invite code: {}", i.code),
        format!(
            "On {who}: {unix}\n(on Windows: {windows})\n(or `{AGENT_NAME} join {}` if it's there already)\nWorks once, within {}h, while this machine is online.",
            i.code, i.hours
        ),
    )?;
    Ok(())
}

/// Puts text on the clipboard, if there's a clipboard tool. True if it worked.
pub fn copy(text: &str) -> bool {
    use std::io::Write;
    let tools: &[(&str, &[&str])] = if cfg!(windows) {
        &[("clip", &[])]
    } else {
        &[("pbcopy", &[]), ("wl-copy", &[]), ("xclip", &["-selection", "clipboard"])]
    };
    tools.iter().any(|(bin, args)| {
        let Ok(mut child) = std::process::Command::new(bin)
            .args(*args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            return false;
        };
        let wrote = child.stdin.take().is_some_and(|mut s| s.write_all(text.as_bytes()).is_ok());
        child.wait().is_ok_and(|st| st.success()) && wrote
    })
}

/// `reason network invite` in a terminal: the team link, or a one-time code for another machine of yours.
pub async fn invite() -> Result<()> {
    intro(format!(" {CLI} invite "))?;
    let what = select("Who's joining?")
        .item(0, "Friends", "the team link, works for everyone")
        .item(1, "Another machine of mine", "a one-time code")
        .interact()?;
    if what == 0 {
        let url = show_link(false).await?;
        outro(format!("They'll show up in `{CLI}` once they've joined."))?;
        println!("\n{url}\n");
    } else {
        show_code(true).await?;
        outro(format!("It'll show up in `{CLI}` once it has joined."))?;
    }
    Ok(())
}

/// `reason network setup` in a terminal.
pub async fn setup_agents() -> Result<()> {
    intro(format!(" {CLI} setup "))?;
    agents_and_preferences().await?;
    outro("Done.")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_links_and_existing_invites_pass_the_prompt() {
        assert!(invite_ok("https://relay.example.com/join/AAAAAAAAAAAAAAAAAAAAAA#BBBBBBBBBBBBBBBBBBBBBA").is_ok());
        assert!(invite_ok("https://reasonmachines.com/network/join/#rn1-AAAA").is_ok());
        assert!(invite_ok(&invite::generate()).is_ok());
        assert!(invite_ok("https://relay.example.com/join/AAAAAAAAAAAAAAAAAAAAAA").is_err());
    }

    #[test]
    fn a_name_is_asked_about_when_teammates_would_see_it_otherwise() {
        assert!(!reworded("alice", "alice"));
        assert!(!reworded("  Alice ", "alice"), "capitals and spaces around it only");
        assert!(reworded("Bob Smith", "bob-smith"));
        assert!(reworded("José", "jose"));
        // What a new user typed, thinking of the computer: shown as read (汉 is han), with deunicode's spelling beside it.
        let typed = "陈汉斌的个人电脑";
        let name = crate::pinyin::name(typed);
        assert_eq!(name, "chen-han-bin-de-ge-ren-dian-nao");
        assert!(reworded(typed, &name));
        let others = spellings(typed, &name);
        assert_eq!(others.first().map(String::as_str), Some("chen-yi-bin-de-ge-ren-dian-nao"), "{others:?}");
        assert!(others.len() <= 3 && !others.contains(&name), "{others:?}");
        assert!(spellings("曾春林", &crate::pinyin::name("曾春林")).contains(&"ceng-chun-lin".to_string()));
        assert!(spellings("alice", "alice").is_empty());
    }

    /// Taking the name offered keeps the one this person goes by: their name as written is offered only where it
    /// becomes that name again.
    #[test]
    fn the_name_offered_is_the_one_gone_by() {
        let cfg = |person: &str| Config {
            person: Some(person.into()),
            person_name: Some("陈汉斌".into()),
            ..Config::default()
        };
        assert_eq!(default_name(&cfg("chen-han-bin")), "陈汉斌");
        // A name 陈汉斌 reads as only with its digits left out, or as deunicode spelled it: the name itself.
        for person in ["chenhanbin1101", "chen-yi-bin", "chenhanbin"] {
            assert_eq!(default_name(&cfg(person)), person);
        }
        let mut alex = cfg("alex");
        alex.person_name = None;
        assert_eq!(default_name(&alex), "alex");
        // Joining by the name offered keeps the name as written beside it.
        let mut joined = cfg("chenhanbin1101");
        joined.name_as("chenhanbin1101", &default_name(&joined));
        assert_eq!(joined.person_name("chenhanbin1101").as_deref(), Some("陈汉斌"));
    }

    /// The name asked for first is a nickname an account is made from: any that can be both is taken, whatever it reads
    /// as; what can't be a nickname as typed, or have an account made from it, is said so then.
    #[test]
    fn the_name_asked_for_is_a_nickname_an_account_is_made_from() {
        for ok in ["陈汉斌", "老陈", "Max Chen", "alice"] {
            assert_eq!(nickname_ok(ok), Ok(()), "{ok}");
        }
        assert!(nickname_ok("陈汉斌（老陈）").unwrap_err().contains("括号"));
        assert!(nickname_ok(&"长".repeat(21)).unwrap_err().contains("20"));
        assert_eq!(nickname_ok("!!!"), Err("letters or digits, please".into()));
        // An account typed out is no nickname: never held to its length.
        assert_eq!(nickname_ok("christopher-montgomery-the-third"), Ok(()));
        // On the command line: each name to the rules of what it is used as.
        let long = Some("christopher-montgomery");
        assert!(given_ok(long, Some("Chris")).is_ok() && given_ok(long, None).is_ok());
        assert!(given_ok(long, Some("Chris（x）")).unwrap_err().to_string().starts_with("--nickname: "));
        assert!(given_ok(Some("陈汉斌（老陈）"), None).unwrap_err().to_string().starts_with("--as: "));
        assert!(given_ok(Some("陈汉斌（老陈）"), Some("老陈")).is_ok(), "the account made of it; the nickname given");
        // A blank nickname given is none: `--as` is the nickname, held to a nickname's rules as without one.
        for blank in ["", "  "] {
            for bad in ["老陈（测试）", &"长".repeat(21)] {
                let e = given_ok(Some(bad), Some(blank)).unwrap_err().to_string();
                assert!(e.starts_with("--as: "), "{bad} {blank:?}: {e}");
            }
            assert!(given_ok(Some("陈汉斌"), Some(blank)).is_ok() && given_ok(long, Some(blank)).is_ok());
        }
    }

    #[test]
    fn the_person_a_personal_code_is_for_is_read_from_the_teams_answer() {
        let owner = |e: &str| invite_owner(e);
        assert_eq!(owner("this invite is for chenhanbin1101's own machines").as_deref(), Some("chenhanbin1101"));
        assert_eq!(owner("joining: this invite is for alex's own machines").as_deref(), Some("alex"));
        assert_eq!(owner("'alex' is already in this team; join with another name (--as)"), None);
        assert_eq!(owner("this invite is for 's own machines"), None);
        assert_eq!(owner("this invite is for Bad Name's own machines"), None, "never a name that isn't one");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_is_on_the_path_wherever_a_link_puts_it() {
        let d = std::env::temp_dir().join(format!("reason-network-path-{}", ulid::Ulid::generate()));
        let bin = d.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(&bin, d.join("link")).unwrap();
        let path = |dirs: &[&std::path::Path]| std::env::join_paths(dirs).unwrap();
        assert!(on_path(&bin, Some(&path(&[std::path::Path::new("/usr/bin"), &bin]))));
        assert!(on_path(&bin, Some(&path(&[&d.join("link")]))), "the same folder by a link");
        assert!(!on_path(&bin, Some(&path(&[std::path::Path::new("/usr/bin"), &d]))));
        assert!(!on_path(&bin, None));
        let _ = std::fs::remove_dir_all(d);
    }
}
