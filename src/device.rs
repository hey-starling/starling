//! Teammates' machines as one place to send to: a machine whose front desk takes messages (`MachineInfo::desk`) is
//! messaged as a whole, and its desk picks the project, asking the sender which they mean when it isn't clear. How such
//! a machine is called and shown is decided here, once, for the team list, the `@` lists and the address files alike.
//!
//! A message to one goes to `person@machine`: that machine alone, by its key there, whatever else its person has or gets
//! later. What it is called beside that (what follows `@`) is `person` while its person has one machine, else
//! `person@machine`. It is shown by its person's account (`chenhanbin1101`), after their nickname where they have one
//! (`陈汉斌（chenhanbin1101）`), with its machine's where they have more than one (`陈汉斌（chenhanbin1101 · xps）`); or by
//! the name the machine goes by, where its person gave it one (`[device] label`, `MachineInfo::label`): alone only where
//! it is exactly their account, else always beside whose it is (`陈汉斌的个人电脑（陈汉斌 · chenhanbin1101）`), as anyone
//! may call their machine anything, and anyone may take any nickname, another's name included. So the account, which
//! nobody else has, is always there. Any looser rule is to be reviewed for impersonation first. A name only shows: what
//! is sent to is never read off one.

use crate::{proto::*, util};

/// A machine's desk, as an address names it (`person/-lead`): no project or session is called so (`daemon::desk::LEAD`).
const LEAD: &str = "-lead";

/// A teammate's machine to message as a whole.
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    pub person: String,
    pub machine: String,
    /// What a message to it is sent to: `person@machine` (`person@machine/-lead` where a project or session on it has
    /// its person's name).
    pub address: String,
    /// What it is called: `person`, or (where its person has more than one machine, or a project or session goes by
    /// their name) its address. Sent to as it is, it reaches this machine's desk, never a project.
    pub name: String,
    /// How it is shown (`陈汉斌（chenhanbin1101）`, `陈汉斌（chenhanbin1101 · xps）`, `chenhanbin1101`).
    pub shown: String,
    /// Its person's nickname, where a machine of theirs says it (`util::person_name`).
    pub person_name: Option<String>,
    /// The name the machine goes by, where its person gave it one.
    pub label: Option<String>,
    pub online: bool,
    /// One of the asking person's own other machines.
    pub mine: bool,
}

/// The machines in `d` that take messages as a whole, but this one: a session here messages a project here.
pub fn devices(d: &Directory) -> Vec<Device> {
    // A person's nickname, where a row of theirs says it: never another's account (`Directory::nickname`).
    let written = |person: &str| {
        d.sessions.iter().filter(|s| s.person == person).find_map(|s| d.nickname(person, s.person_name.as_deref()))
    };
    let machines_of = |person: &str| d.machines.iter().filter(|m| m.person == person).count();
    // Whether a project or session in the directory (anywhere, or on one machine) is called `name`: a message to that
    // name would be taken for either, so it is refused (`daemon::directory::resolve`), and a computer isn't called so.
    let is_project_or_session = |name: &str, on: Option<(&str, &str)>| {
        d.sessions
            .iter()
            .filter(|s| on.is_none_or(|(p, m)| s.person == p && s.machine == m))
            .any(|s| s.name == name || s.members.iter().flatten().any(|member| member.name == name))
    };
    let mut out: Vec<Device> = d
        .machines
        .iter()
        .filter(|m| m.desk && !m.is_me)
        .map(|m| {
            let several = machines_of(&m.person) > 1;
            let person_name = written(&m.person);
            let shown = match (&m.label, &person_name) {
                // Exactly their account, which nobody else goes by: alone.
                (Some(label), _) if *label == m.person => label.clone(),
                // Beside whose it is: their nickname, and the account they go by, which nobody else does.
                (Some(label), Some(written)) if label != written => format!("{label}（{written} · {}）", m.person),
                (Some(label), None) => format!("{label}（{}）", m.person),
                // As they are shown anywhere (a label that is only their nickname adds nothing to it): their nickname
                // never alone, as others may have it too; with the machine where they have more than one.
                (_, written) => {
                    let whose = if several { format!("{} · {}", m.person, m.machine) } else { m.person.clone() };
                    match written {
                        Some(w) => format!("{w}（{whose}）"),
                        None if several => format!("{}（{}）", m.person, m.machine),
                        None => m.person.clone(),
                    }
                }
            };
            // `person@machine`; where a project or session on that very machine has its person's name too, its desk by
            // name (`person@machine/-lead`), which no project or session can be called.
            let address = match is_project_or_session(&m.person, Some((&m.person, &m.machine))) {
                false => format!("{}@{}", m.person, m.machine),
                true => format!("{}@{}/{}", m.person, m.machine, LEAD),
            };
            // `person` alone where that names only this: their one computer, and no project or session.
            let alone = !several && !is_project_or_session(&m.person, None);
            Device {
                person: m.person.clone(),
                machine: m.machine.clone(),
                name: if alone { m.person.clone() } else { address.clone() },
                address,
                shown,
                person_name,
                label: m.label.clone(),
                online: m.online,
                mine: m.person == d.person,
            }
        })
        .collect();
    // Shown alike: two machines given the same name. Each is shown with what tells it apart (the name it is sent to by),
    // so none is taken for another.
    let alike: Vec<bool> = out.iter().map(|a| out.iter().filter(|b| b.shown == a.shown).count() > 1).collect();
    for (dev, alike) in out.iter_mut().zip(alike) {
        if alike {
            dev.shown = format!("{}（{}）", dev.shown, dev.name);
        }
    }
    out
}

/// The name a machine goes by as teammates are told it (`[device] label`): plain text on one line, as a nickname is
/// (`util::plain_name`), at most 40 characters; none where nothing is left.
pub fn label(said: &str) -> Option<String> {
    Some(util::plain_name(said, 40)).filter(|l| !l.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn machine(person: &str, machine: &str, desk: bool) -> MachineInfo {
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

    fn written(person: &str, name: &str) -> SessionInfo {
        SessionInfo {
            address: format!("{person}/api"),
            name: "api".into(),
            person: person.into(),
            machine: "m".into(),
            agent: "project".into(),
            cwd: "api".into(),
            repo: None,
            branch: None,
            status: "idle".into(),
            since: None,
            doing: None,
            tier: Tier::Pull,
            unread: 0,
            is_me: false,
            sessions: Some(0),
            project: None,
            members: None,
            person_name: Some(name.into()),
        }
    }

    fn dir(machines: Vec<MachineInfo>, sessions: Vec<SessionInfo>) -> Directory {
        Directory {
            team: Some("t".into()),
            person: "me".into(),
            machine: "here".into(),
            machines,
            sessions,
            invite_line: None,
        }
    }

    fn shown(d: &Directory) -> Vec<(String, String, String)> {
        devices(d).into_iter().map(|v| (v.name, v.address, v.shown)).collect()
    }

    /// Only machines whose desk takes messages, never this one; one machine of a person's goes by the person, and two
    /// each by its machine, shown with it.
    #[test]
    fn only_machines_with_a_desk_are_devices_and_two_of_a_persons_go_by_their_machine() {
        let mut me = machine("me", "here", true);
        me.is_me = true;
        let d = dir(
            vec![
                me,
                machine("me", "laptop", true),
                machine("alex", "mbp", true),
                machine("bob", "xps", false),
                machine("chen", "xps", true),
                machine("chen", "air", true),
                machine("dan", "pc", true),
                machine("dan", "old", false),
            ],
            vec![written("chen", "陈")],
        );
        let s = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
        assert_eq!(
            shown(&d),
            vec![
                s("me@laptop", "me@laptop", "me（laptop）"),
                s("alex", "alex@mbp", "alex"),
                s("chen@xps", "chen@xps", "陈（chen · xps）"),
                s("chen@air", "chen@air", "陈（chen · air）"),
                // A second machine with no desk still makes the one with it go by its machine: a message to `dan`
                // may come to mean either once that one has one too.
                s("dan@pc", "dan@pc", "dan（pc）"),
            ]
        );
        assert!(devices(&d)[0].mine && !devices(&d)[1].mine);
    }

    /// A computer is never called what a project or session in the directory is: where one goes by its person's name,
    /// it is called by its address (`bob@xps`), and where one on that very computer does, by its desk
    /// (`bob@xps/-lead`), which nothing else can be called. Else by its person's name, as before.
    #[test]
    fn a_computer_is_never_called_what_a_project_or_session_is() {
        let row = |person: &str, machine: &str, name: &str| SessionInfo {
            person: person.into(),
            machine: machine.into(),
            name: name.into(),
            ..written(person, "x")
        };
        let names = |sessions: Vec<SessionInfo>| -> Vec<(String, String)> {
            let d = dir(vec![machine("bob", "xps", true), machine("carol", "mini", true)], sessions);
            devices(&d).into_iter().map(|v| (v.name, v.address)).collect()
        };
        let s = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(names(vec![]), [s("bob", "bob@xps"), s("carol", "carol@mini")]);
        // carol's project is called bob.
        assert_eq!(names(vec![row("carol", "mini", "bob")]), [s("bob@xps", "bob@xps"), s("carol", "carol@mini")]);
        // A session of carol's is (a member of one of her projects).
        let mut project = row("carol", "mini", "garden");
        project.members =
            Some(vec![ProjectSession { name: "bob".into(), agent: "codex".into(), status: "idle".into() }]);
        assert_eq!(names(vec![project])[0], s("bob@xps", "bob@xps"));
        // bob's own project on that computer is called bob.
        assert_eq!(names(vec![row("bob", "xps", "bob")])[0], s("bob@xps/-lead", "bob@xps/-lead"));
    }

    /// Two people of the same nickname are told apart by their accounts, always beside it; a machine's own name shows
    /// in place of its person's nickname, beside both.
    #[test]
    fn people_of_the_same_nickname_are_told_apart_by_their_accounts() {
        let d = dir(
            vec![machine("wanglei", "mbp", true), machine("wanglei2", "pc", true), machine("alice", "air", true)],
            vec![written("wanglei", "王磊"), written("wanglei2", "王磊"), written("alice", "王磊")],
        );
        let names: Vec<String> = devices(&d).into_iter().map(|v| v.shown).collect();
        assert_eq!(names, ["王磊（wanglei）", "王磊（wanglei2）", "王磊（alice）"]);
        let labelled = |person: &str, machine_name: &str, label: &str| {
            let mut m = machine(person, machine_name, true);
            m.label = Some(label.into());
            m
        };
        let d = dir(
            vec![
                labelled("wanglei", "mbp", "王磊的个人电脑"),
                machine("wanglei2", "pc", true),
                labelled("bob", "xps", "Bob's workstation"),
                labelled("eve", "pc", "王磊的个人电脑"),
            ],
            vec![written("wanglei", "王磊"), written("wanglei2", "王磊")],
        );
        let names: Vec<String> = devices(&d).into_iter().map(|v| v.shown).collect();
        assert_eq!(
            names,
            [
                "王磊的个人电脑（王磊 · wanglei）",
                "王磊（wanglei2）",
                "Bob's workstation（bob）",
                "王磊的个人电脑（eve）"
            ]
        );
        // A label is plain text, as a nickname is: nothing in it reads as an account beside it.
        assert_eq!(label("  陈汉斌的\n个人电脑 "), Some("陈汉斌的 个人电脑".into()));
        assert_eq!(label("陈汉斌的电脑（陈汉斌 · chenhanbin1101）"), Some("陈汉斌的电脑 陈汉斌 chenhanbin1101".into()));
        assert_eq!(label("a\u{202E}b"), Some("ab".into()));
        assert_eq!(label(" \t "), None);
        assert_eq!(label(&"长".repeat(60)).map(|l| l.chars().count()), Some(40));
    }

    /// A machine's own name shows alone only where it is exactly its person's account, which nobody else has. Their
    /// nickname, which others may have too, is never alone: a label that is only that shows as they do anywhere, and any
    /// other label shows beside whose it is, their nickname and account.
    #[test]
    fn a_label_is_shown_alone_only_where_it_is_exactly_its_persons_account() {
        let labelled = |person: &str, label: &str| {
            let mut m = machine(person, "pc", true);
            m.label = Some(label.into());
            m
        };
        let shown = |label_of: (&str, &str), others: &[&str], written_names: &[(&str, &str)]| {
            let mut machines = vec![labelled(label_of.0, label_of.1)];
            machines.extend(others.iter().map(|p| machine(p, "other", false)));
            let rows = written_names.iter().map(|(p, n)| written(p, n)).collect();
            devices(&dir(machines, rows)).remove(0).shown
        };
        let chen = [("chen", "陈"), ("chenhanbin1101", "陈汉斌")];
        // Exactly their account: alone.
        assert_eq!(shown(("chenhanbin1101", "chenhanbin1101"), &["chen"], &chen), "chenhanbin1101");
        assert_eq!(shown(("bob", "bob"), &[], &[]), "bob");
        // Their nickname: as they are shown anywhere, beside their account.
        assert_eq!(shown(("chenhanbin1101", "陈汉斌"), &["chen"], &chen), "陈汉斌（chenhanbin1101）");
        // Anything else beside whose it is, their own name and more included.
        assert_eq!(
            shown(("chenhanbin1101", "陈汉斌的个人电脑"), &["chen"], &chen),
            "陈汉斌的个人电脑（陈汉斌 · chenhanbin1101）"
        );
        assert_eq!(shown(("bob", "Bob"), &[], &[]), "Bob（bob）");
        // A prefix of another's name, with them in the team or not.
        assert_eq!(shown(("chen", "陈汉斌的个人电脑"), &["chenhanbin1101"], &chen), "陈汉斌的个人电脑（陈 · chen）");
        assert_eq!(shown(("chen", "陈汉斌的个人电脑"), &[], &chen[..1]), "陈汉斌的个人电脑（陈 · chen）");
        assert_eq!(shown(("al", "alex 的电脑"), &["alex"], &[]), "alex 的电脑（al）");
        assert_eq!(shown(("bob", "bobby's laptop"), &[], &[]), "bobby's laptop（bob）");
        // Another's account spelled out with what parts names, or a longer one.
        for label in ["al-ex", "al ex", "al'ex", "al_ex 的电脑", "a.l.e.x", "alex"] {
            assert_eq!(shown(("al", label), &["alex"], &[]), format!("{label}（al）"));
        }
        assert_eq!(shown(("bob", "bob-smith's"), &["bob-smith"], &[]), "bob-smith's（bob）");
        assert_eq!(shown(("chen", "陈 汉斌"), &[], &chen[..1]), "陈 汉斌（陈 · chen）");
        // Another's nickname, which two have: never alone either.
        let wang = [("wanglei", "王磊"), ("wanglei2", "王磊")];
        assert_eq!(shown(("wanglei2", "王磊"), &["wanglei"], &wang), "王磊（wanglei2）");
        assert_eq!(shown(("eve", "王磊"), &["wanglei"], &wang), "王磊（eve）");
        // The review's two: beside 陈汉斌's machine and alex's, in one list.
        let team = dir(
            vec![labelled("chen", "陈汉斌的个人电脑"), machine("chenhanbin1101", "mbp", true)],
            chen.iter().map(|(p, n)| written(p, n)).collect(),
        );
        let names: Vec<String> = devices(&team).into_iter().map(|v| v.shown).collect();
        assert_eq!(names, ["陈汉斌的个人电脑（陈 · chen）", "陈汉斌（chenhanbin1101）"]);
        let team = dir(vec![labelled("al", "alex 的电脑"), machine("alex", "mbp", true)], Vec::new());
        let names: Vec<String> = devices(&team).into_iter().map(|v| v.shown).collect();
        assert_eq!(names, ["alex 的电脑（al）", "alex"]);
        // A nickname that reads as nobody's account is still shown, beside theirs.
        let d = dir(vec![machine("alex", "mbp", true)], vec![written("alex", "王磊")]);
        assert_eq!(devices(&d)[0].shown, "王磊（alex）");
    }
}
