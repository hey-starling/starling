use super::*;
use crate::daemon::{block, record};
use crate::{
    config::{Config, Policy, Project},
    network::net::{Presence, Remote},
    network::team::TeamState,
    proto::{MessageFilter, SessionReg, Tier},
    render::{self, Origin},
    store::{NewReception, RecordContext, StepKind},
};
use iroh::SecretKey;
use ulid::Ulid;

fn project(path: &str, description: Option<&str>) -> Project {
    Project { description: description.map(Into::into), ..Project::at(path) }
}

/// A daemon whose desk takes messages, with these projects (and `edit` made to its config), in a team with bob (on
/// xps) and carol (on mini).
fn desk_with(projects: Vec<Project>, edit: impl FnOnce(&mut Config)) -> (Arc<Daemon>, SecretKey, SecretKey) {
    let mut cfg = Config { projects, ..Config::default() };
    cfg.lead.enabled = true;
    edit(&mut cfg);
    let d = Arc::new(super::super::test_daemon(cfg));
    let (bob, carol) = (SecretKey::generate(), SecretKey::generate());
    let mut team = TeamState::found("acme", &d.person, &d.machine, &d.key);
    team.put_member(&d.key, bob.public(), "bob", "xps", true);
    team.put_member(&d.key, carol.public(), "carol", "mini", true);
    d.inner.lock().unwrap().team = Some(team);
    (d, bob, carol)
}

fn two() -> Vec<Project> {
    vec![project("/work/api", None), project("/work/web", Some("the web app"))]
}

fn to_desk(d: &Daemon, from: &str, body: &str, reply_to: Option<&str>) -> Message {
    Message {
        from_agent: Some("codex".into()),
        reply_to: reply_to.map(String::from),
        sent_at: util::now_ms(),
        ..Message::plain(from, format!("{}/{LEAD}", d.person), body)
    }
}

fn conv(d: &Daemon, id: &str) -> Conversation {
    d.lock_inner().store.conversation(id).unwrap().expect("a conversation")
}

/// What the desk said in conversation `id`, oldest first.
fn said(d: &Daemon, id: &str) -> Vec<MessageRecord> {
    let records = d.lock_inner().store.conversation_records(id).unwrap();
    records
        .into_iter()
        .filter(|r| r.direction == Direction::Outgoing && r.sender.session.as_deref() == Some(LEAD))
        .collect()
}

/// The desk asks the sender of conversation `id` which of all its candidates they mean, as the Lead may decide.
fn ask_which(d: &Arc<Daemon>, id: &str) -> MessageRecord {
    let mut g = d.lock_inner();
    let c = g.store.conversation(id).unwrap().unwrap();
    let msg = g.store.record_by_id(id).unwrap().unwrap().message;
    let ask = d.lead_ask(&g, &c, &msg).unwrap();
    let ids = ask.candidates.iter().map(|c| c.id.clone()).collect();
    let why = Why::new("lead_clarifying", "it could be about either");
    let verdict = LeadVerdict::Clarify { text: "你问的是哪个项目？".into(), ids, why };
    d.desk_apply(&mut g, &c, &msg, Daemon::desk_check(&ask, verdict), false).unwrap().expect("done");
    drop(g);
    said(d, id).pop().expect("the desk asked")
}

/// A machine with one project takes a question to it there; with no agent here to start its reception, it waits in the
/// inbox, its project chosen. No reply is made up for it from what was said before.
#[test]
fn a_question_to_a_machine_with_one_project_is_that_projects() {
    let (d, bob, _) = desk_with(vec![project("/work/api", None)], |_| {});
    let m = to_desk(&d, "bob/web-codex", "how is the parser going?", None);
    let (state, note) = d.receive(bob.public(), m.clone()).unwrap();
    assert_eq!(state, "inbox", "{note}");
    let c = conv(&d, &m.id);
    assert_eq!((c.state, c.project.map(|p| p.name)), (ConvState::Inbox, Some("api".into())));
    assert_eq!(
        (c.peer_key, c.peer_person.as_str(), c.peer_session.as_str()),
        (bob.public().to_string(), "bob", "bob/web-codex")
    );
    let r = record(&d, &m.id);
    assert_eq!(
        (r.status.as_str(), r.recipient.project.as_deref(), r.route_reason_code.as_deref()),
        ("inbox", Some("api"), Some("new_session_no_agent"))
    );
    assert_eq!((r.message.reply_to, r.delivered_session), (None, None));
    let steps: Vec<StepKind> = d.lock_inner().store.conversation_steps(&m.id).unwrap().iter().map(|s| s.kind).collect();
    assert_eq!(steps, [StepKind::Request]);
}

/// A question no project here takes is refused at once, saying why; the person isn't bothered with it.
#[test]
fn a_question_no_project_takes_is_refused_saying_why() {
    let mut closed = project("/work/api", None);
    closed.senders = Some(vec!["carol".into()]);
    let (d, bob, _) = desk_with(vec![closed], |_| {});
    let m = to_desk(&d, "bob/web-codex", "how is the parser going?", None);
    let (state, note) = d.receive(bob.public(), m.clone()).unwrap();
    assert_eq!(state, "refused");
    assert!(note.contains("no project"), "{note}");
    assert_eq!(conv(&d, &m.id).state, ConvState::Failed);
    let r = record(&d, &m.id);
    assert_eq!((r.status.as_str(), r.route_reason_code.as_deref()), ("rejected", Some("lead_no_project")));
    assert!(said(&d, &m.id).is_empty(), "the refusal says it");
    assert!(d.popped.lock().unwrap().is_empty());
}

/// With several projects and no model to decide, the person decides: it waits in their inbox, no project chosen, and
/// no session working in either project gets it, not even between its steps. (1.0.17 checklist A6, the desk's side.)
#[test]
fn with_several_projects_and_no_lead_the_person_decides() {
    let (d, bob, _) = desk_with(two(), |_| {});
    let working: Vec<String> = [("codex:api", "/work/api"), ("codex:web", "/work/web")]
        .into_iter()
        .map(|(k, cwd)| SessionReg { tier: Tier::Push, ..SessionReg::at(k, cwd) })
        .map(|s| d.register(Some(1), s, Default::default()).unwrap().address)
        .collect();
    let m = to_desk(&d, "bob/web-codex", "how is it going?", None);
    let (state, note) = d.receive(bob.public(), m.clone()).unwrap();
    assert_eq!(state, "received", "{note}");
    assert_eq!((conv(&d, &m.id).state, record(&d, &m.id).status.as_str()), (ConvState::Routing, "routing"));
    block(d.desk_dispatch(&m.id)).unwrap();
    let c = conv(&d, &m.id);
    assert_eq!((c.state, c.project), (ConvState::Inbox, None));
    let r = record(&d, &m.id);
    let placed = (r.status.as_str(), r.recipient.project.as_deref(), r.delivered_session.as_deref());
    assert_eq!(placed, ("inbox", None, None));
    assert_eq!(r.route_reason_code.as_deref(), Some("lead_unavailable"));
    let inbox = d.lock_inner().store.messages(&MessageFilter { inbox: true, ..Default::default() }).unwrap();
    assert_eq!(inbox.iter().map(|r| r.message.id.as_str()).collect::<Vec<_>>(), [m.id.as_str()]);
    for address in &working {
        assert!(d.lock_inner().store.unread(address).unwrap().is_empty(), "{address} got it");
    }
}

/// The desk asks which project, as its own address, of the session that asked; the answer naming one by its number
/// goes on the same conversation, and that project is chosen.
#[test]
fn the_desk_asks_which_project_and_the_answer_chooses_it() {
    let (d, bob, _) = desk_with(two(), |_| {});
    let m = to_desk(&d, "bob/web-codex", "how is it going?", None);
    d.receive(bob.public(), m.clone()).unwrap();
    let asked = ask_which(&d, &m.id);
    let c = conv(&d, &m.id);
    assert_eq!((c.state, c.rounds), (ConvState::Clarifying, 1));
    assert_eq!((asked.message.from, asked.message.to.as_str()), (format!("{}/{LEAD}", d.person), "bob/web-codex"));
    assert_eq!(asked.message.reply_to.as_deref(), Some(m.id.as_str()));
    let outbox = d.lock_inner().store.outbox_for(&bob.public().to_string(), 0, util::now_ms()).unwrap();
    let sent = outbox.iter().find(|o| o.id == asked.message.id).expect("it goes to bob's machine");
    let tag = sent.desk.clone().unwrap();
    assert_eq!((tag.conversation.as_deref(), tag.kind.as_deref()), (Some(m.id.as_str()), Some("clarify")));
    assert_eq!(d.lock_inner().store.desk_tag(&asked.message.id).unwrap(), Some(tag), "its record keeps it");
    assert!(asked.message.body.contains("1. api\n2. web：the web app"), "{}", asked.message.body);
    assert_eq!(asked.recipient.machine.as_deref(), Some("xps"));
    let r = record(&d, &m.id);
    assert_eq!((r.status.as_str(), r.route_reason_code.as_deref()), ("routing", Some("lead_routing")));
    // Kept with the decision, all of it: sent again after a restart, it is the same message, once.
    let kept = d
        .lock_inner()
        .store
        .conversation_steps(&m.id)
        .unwrap()
        .into_iter()
        .find(|s| s.kind == StepKind::Clarify)
        .unwrap();
    assert_eq!(kept.message_id.as_deref(), Some(asked.message.id.as_str()));
    assert_eq!(kept.decision.as_ref().unwrap()["body"].as_str(), Some(asked.message.body.as_str()));
    d.desk_resume().unwrap();
    assert_eq!(said(&d, &m.id).len(), 1);

    let a = to_desk(&d, "bob/web-codex", "第二个", Some(&asked.message.id));
    let (state, note) = d.receive(bob.public(), a.clone()).unwrap();
    assert_eq!(state, "received", "{note}");
    assert_eq!(conv(&d, &m.id).state, ConvState::Routing);
    assert_eq!(d.lock_inner().store.conversation_of(&a.id).unwrap().as_deref(), Some(m.id.as_str()));
    block(d.desk_dispatch(&m.id)).unwrap();
    let c = conv(&d, &m.id);
    assert_eq!((c.state, c.project.map(|p| p.name)), (ConvState::Inbox, Some("web".into())));
    for id in [&m.id, &a.id] {
        let r = record(&d, id);
        assert_eq!((r.status.as_str(), r.recipient.project.as_deref()), ("inbox", Some("web")));
    }
    let steps: Vec<StepKind> = d.lock_inner().store.conversation_steps(&m.id).unwrap().iter().map(|s| s.kind).collect();
    assert_eq!(steps, [StepKind::Request, StepKind::Clarify, StepKind::ClarifyAnswer]);
}

/// Another machine can't join a conversation by naming one of its messages: its message begins one of its own.
#[test]
fn another_machine_cant_join_a_conversation_by_its_ids() {
    let (d, bob, carol) = desk_with(two(), |_| {});
    let m = to_desk(&d, "bob/web-codex", "how is it going?", None);
    d.receive(bob.public(), m.clone()).unwrap();
    let asked = ask_which(&d, &m.id);
    let c = to_desk(&d, "carol/ops-codex", "2", Some(&asked.message.id));
    d.receive(carol.public(), c.clone()).unwrap();
    assert_eq!(conv(&d, &m.id).state, ConvState::Clarifying, "bob's conversation is as it was");
    let theirs = conv(&d, &c.id);
    assert_eq!((theirs.peer_person.as_str(), theirs.state), ("carol", ConvState::Routing));
    assert_eq!(d.lock_inner().store.conversation_of(&c.id).unwrap().as_deref(), Some(c.id.as_str()));
}

/// Without a reply id, a question while another of its machine's is going on is the Lead's to place, one project or
/// several: with no Lead, the person decides.
#[test]
fn a_question_without_a_reply_id_beside_another_is_the_leads_to_place() {
    let (d, bob, _) = desk_with(vec![project("/work/api", None)], |_| {});
    let first = to_desk(&d, "bob/web-codex", "how is the parser going?", None);
    d.receive(bob.public(), first.clone()).unwrap();
    let next = to_desk(&d, "bob/web-codex", "and the migration?", None);
    let (state, _) = d.receive(bob.public(), next.clone()).unwrap();
    assert_eq!((state.as_str(), conv(&d, &next.id).state), ("received", ConvState::Routing));
    block(d.desk_dispatch(&next.id)).unwrap();
    let c = conv(&d, &next.id);
    assert_eq!((c.state, c.project), (ConvState::Inbox, None));
    assert_eq!(record(&d, &next.id).route_reason_code.as_deref(), Some("lead_unavailable"));
    assert_eq!(conv(&d, &first.id).project.map(|p| p.name), Some("api".into()), "the first is its own");
}

/// The same message again (its machine sending it again) is kept once, in one conversation.
#[test]
fn a_message_sent_again_is_one_conversation() {
    let (d, bob, _) = desk_with(two(), |_| {});
    let m = to_desk(&d, "bob/web-codex", "how is it going?", None);
    d.receive(bob.public(), m.clone()).unwrap();
    let (_, note) = d.receive(bob.public(), m.clone()).unwrap();
    assert_eq!(note, "already recorded");
    let all = d.lock_inner().store.conversations_in(&ConvState::ALL, None).unwrap();
    assert_eq!(all.len(), 1);
}

/// With the desk off, a message to it is refused as to a name nothing here goes by, as older engines refuse it.
#[test]
fn with_the_desk_off_it_is_refused_as_unknown() {
    let (d, bob, _) = desk_with(two(), |c| c.lead.enabled = false);
    let m = to_desk(&d, "bob/web-codex", "how is it going?", None);
    let (state, _) = d.receive(bob.public(), m.clone()).unwrap();
    assert_eq!(state, "refused");
    let r = record(&d, &m.id);
    assert_eq!(r.timeline.last().and_then(|s| s.evidence_kind.as_deref()), Some("refused_unknown"));
    assert!(d.lock_inner().store.conversation(&m.id).unwrap().is_none());
}

/// A question its sender never answers expires, and they are told so; the person isn't.
#[test]
fn an_unanswered_question_expires_and_its_sender_is_told() {
    let (d, bob, _) = desk_with(two(), |c| c.lead.clarify_hours = 0);
    let m = to_desk(&d, "bob/web-codex", "how is it going?", None);
    d.receive(bob.public(), m.clone()).unwrap();
    ask_which(&d, &m.id);
    std::thread::sleep(Duration::from_millis(5));
    d.desk_expire().unwrap();
    assert_eq!(conv(&d, &m.id).state, ConvState::Expired);
    let r = record(&d, &m.id);
    assert_eq!((r.status.as_str(), r.route_reason_code.as_deref()), ("expired", Some("lead_expired")));
    let told = said(&d, &m.id).pop().unwrap();
    assert!(told.message.body.contains("已过期"), "{}", told.message.body);
    let outbox = d.lock_inner().store.outbox_for(&bob.public().to_string(), 0, util::now_ms()).unwrap();
    let sent = outbox.iter().find(|o| o.id == told.message.id).expect("it goes to bob's machine");
    assert_eq!(sent.desk.as_ref().and_then(|t| t.kind.as_deref()), Some("expired"));
    assert!(d.popped.lock().unwrap().is_empty());
    // Expired once.
    d.desk_expire().unwrap();
    assert_eq!(said(&d, &m.id).len(), 2);
}

/// What the desk decided to say and hadn't sent when it stopped is sent once it starts again, as it was kept, once;
/// what went into its record but not the outbox goes into the outbox; what its machine took isn't sent again.
#[test]
fn what_the_desk_hadnt_sent_is_sent_after_a_restart() {
    let (d, bob, _) = desk_with(two(), |_| {});
    let m = to_desk(&d, "bob/web-codex", "how is it going?", None);
    d.receive(bob.public(), m.clone()).unwrap();
    let c = conv(&d, &m.id);
    let id = lead_id(&m.id, "clarify", 1, 1_700_000_000_000);
    let decision = json!({
        "id": id, "at": 1_700_000_000_000i64, "body": "which one?", "reply_to": m.id,
        "to": "bob/web-codex", "peer": bob.public().to_string(), "kind": "clarify",
    });
    {
        let g = d.lock_inner();
        let step = NewStep {
            conversation: &m.id,
            kind: StepKind::Clarify,
            message_id: Some(&id),
            options: &[],
            decision: Some(&decision),
            at: 1,
        };
        assert!(
            g.store.conversation_decide(&m.id, c.rev, ConvState::Clarifying, &ConvChange::default(), &step).unwrap()
        );
    }
    assert!(said(&d, &m.id).is_empty());
    let queued = |d: &Daemon| {
        let outbox = d.lock_inner().store.outbox_for(&bob.public().to_string(), 0, util::now_ms()).unwrap();
        outbox.into_iter().filter(|o| o.id == id).count()
    };
    d.desk_resume().unwrap();
    d.desk_resume().unwrap();
    let sent = said(&d, &m.id);
    assert_eq!(sent.iter().map(|r| r.message.id.as_str()).collect::<Vec<_>>(), [id.as_str()]);
    assert_eq!((sent[0].message.body.as_str(), sent[0].message.sent_at), ("which one?", 1_700_000_000_000));
    assert_eq!(queued(&d), 1);
    // Kept but not queued (it stopped in between): queued now.
    d.lock_inner().store.outbox_remove_for_test(&id);
    d.desk_resume().unwrap();
    assert_eq!(queued(&d), 1);
    // Its machine took it: not queued again.
    d.lock_inner().store.outbox_remove_for_test(&id);
    d.lock_inner().store.status(&id, "received", util::now_ms(), &Why::new("peer_received", "taken")).unwrap();
    d.desk_resume().unwrap();
    assert_eq!(queued(&d), 0);
}

/// A conversation's message waiting to be placed isn't placed the way other project messages are after a restart: a
/// session of the project never gets it so.
#[test]
fn a_conversations_message_isnt_routed_as_a_projects() {
    let (d, bob, _) = desk_with(vec![project("/work/api", None)], |_| {});
    d.register(Some(1), SessionReg::at("codex:1", "/work/api"), Default::default()).unwrap();
    let m = to_desk(&d, "bob/web-codex", "how is it going?", None);
    d.receive(bob.public(), m.clone()).unwrap();
    {
        let g = d.lock_inner();
        let route = MessageRoute {
            recipient_project: Some("api".into()),
            selection: Some("new_session".into()),
            ..Default::default()
        };
        g.store.route_message(&m.id, &route).unwrap();
        g.store.status(&m.id, "routing", util::now_ms(), &Why::new("new_session", "starting")).unwrap();
    }
    block(d.dispatch(&m.id)).unwrap();
    let r = record(&d, &m.id);
    assert_eq!((r.status.as_str(), r.delivered_session), ("routing", None));
}

/// A request to a machine's desk says how deep it comes: from a session a person opened, not at all; from one started
/// for a message, one deep; from a reception, one deeper than its conversation. A reception's answer names its
/// conversation.
#[test]
fn what_a_session_sends_a_desk_says_how_deep_it_comes() {
    let (d, _, _) = desk_with(two(), |_| {});
    let g = d.lock_inner();
    assert_eq!(d.desk_tag(&g, "codex:person", "bob/-lead"), None);
    crate::daemon::spawn::remember_started(&g.store, "codex:started", "api-started", "codex", "01M", false);
    assert_eq!(d.desk_tag(&g, "codex:started", "bob/-lead").map(|t| t.depth), Some(1));
    let opened = NewConversation {
        id: "01C",
        team: "t",
        peer_key: "k",
        peer_person: "bob",
        peer_machine: None,
        peer_session: "bob/web-codex",
        depth: 1,
        at: 1,
    };
    g.store.conversation_open(&opened).unwrap();
    let api = ProjectRef { path: "/work/api".into(), name: "api".into() };
    let reserve = NewReception {
        conversation: "01C",
        project: &api,
        agent: "codex",
        kind: ReceptionKind::Started,
        start_key: "starting:01C",
        session_key: Some("codex:r1"),
    };
    g.store.reception_reserve(&reserve).unwrap();
    assert_eq!(d.desk_tag(&g, "codex:r1", "carol/-lead").map(|t| t.depth), Some(2));
    let answer = d.desk_tag(&g, "codex:r1", "bob/web-codex").unwrap();
    assert_eq!((answer.conversation.as_deref(), answer.kind.as_deref()), (Some("01C"), Some("answer")));
    assert_eq!(d.desk_tag(&g, "codex:r1", "carol/web-codex"), None);
}

/// What a reception is handed says only what can be checked: it is a reception, with no one to approve anything, and
/// what its project's config lets it answer. What any other session is handed says what it always did.
#[test]
fn a_reception_is_told_what_is_so_of_it() {
    let (d, _, _) = desk_with(two(), |_| {});
    let msgs = [to_desk(&d, "bob/web-codex", "how is it going?", None)];
    let reception = |answering| {
        render::for_agent(
            &msgs,
            |_| Origin::Reception {
                sender: Box::new(Origin::Machine("xps".into())),
                conversation: "01C".into(),
                project: "api".into(),
                answering,
            },
            Some("codex"),
            false,
        )
    };
    let on = reception(true);
    assert!(on.contains("这是自动接待会话，不提供交互式审批") && on.contains("「api」的自动回答配置已启用"), "{on}");
    assert!(on.contains("同事的 agent（机器 xps）"));
    assert!(on.contains("都不算额外的批准"));
    for unsaid in ["先征得", "用户未在场可用 ask_user", "不在场", "已授权"] {
        assert!(!on.contains(unsaid), "{unsaid}: {on}");
    }
    let off = reception(false);
    assert!(off.contains("没有启用自动回答") && !off.contains("配置已启用"), "{off}");
    let other = render::for_agent(&msgs, |_| Origin::Machine("xps".into()), Some("codex"), false);
    assert!(other.contains("先征得本对话用户同意"), "{other}");
}

/// A teammate who has a machine whose engine takes messages to it is messaged there by their name, or that machine's;
/// one whose engines are older hears so, with the projects to message instead; one with several hears to name one;
/// this computer's own projects are named as they are.
#[test]
fn a_person_is_messaged_at_their_machines_desk() {
    let (d, bob, carol) = desk_with(two(), |_| {});
    let takes = || Remote {
        presence: Presence { features: vec![FEATURE.into()], ..Default::default() },
        last_seen: 0,
        online: true,
    };
    let mut remotes = HashMap::new();
    remotes.insert(bob.public(), takes());
    remotes.insert(carol.public(), Remote::default());
    let desk_of = |to: &str, remotes: &HashMap<EndpointId, Remote>| {
        let g = d.lock_inner();
        d.resolve(&g, remotes, to, None, None).map(|t| match t.as_slice() {
            [super::super::directory::Target::Remote { address, machine, project, .. }] => {
                (address.clone(), *machine, *project)
            }
            _ => panic!("one machine"),
        })
    };
    for to in ["bob", "bob@xps", "bob/-lead"] {
        assert_eq!(desk_of(to, &remotes).unwrap(), ("bob/-lead".into(), bob.public(), false), "{to}");
    }
    // By their name, a teammate whose machines don't take it is messaged as before: the same answer as without desks.
    let older = desk_of("carol", &remotes).unwrap_err().to_string();
    assert_eq!(older, "messages go to agent sessions, and carol has none on Starling right now");
    // Naming their desk: told why it can't be, without saying which it is.
    let named = desk_of("carol/-lead", &remotes).unwrap_err().to_string();
    assert!(named.contains("还不能直接发给 carol 的电脑（mini）：Starling 版本较旧，或者没有开启"), "{named}");
    let mine = desk_of(&d.person.clone(), &remotes).unwrap_err().to_string();
    assert!(mine.contains("messages go to a project"), "{mine}");
    // A second machine of bob's that takes them too.
    let air = SecretKey::generate();
    d.inner.lock().unwrap().team.as_mut().unwrap().put_member(&d.key, air.public(), "bob", "air", true);
    remotes.insert(air.public(), takes());
    let many = desk_of("bob", &remotes).unwrap_err().to_string();
    assert!(many.contains("bob@xps") && many.contains("bob@air"), "{many}");
    assert_eq!(desk_of("bob@air", &remotes).unwrap().1, air.public());
}

/// A teammate's reception answering what was sent to their machine's desk is an answer to it: kept in its exchange,
/// and for the session that asked.
#[test]
fn a_receptions_answer_to_what_was_sent_to_a_desk_is_an_answer() {
    let (d, _, _) = desk_with(two(), |_| {});
    let key = "codex:asker";
    d.register(
        Some(1),
        SessionReg { agent: "codex".into(), name: Some("asker".into()), ..SessionReg::at(key, "/work/api") },
        Default::default(),
    )
    .unwrap();
    let team = d.lock_inner().team.as_ref().unwrap().id.clone();
    let context = |direction, sender: &str, recipient: &str| RecordContext {
        direction,
        team: Some(team.clone()),
        sender_machine: Some(sender.into()),
        sender_key: None,
        recipient_machine: Some(recipient.into()),
        requested_recipient: "bob".into(),
        sender_project: None,
        recipient_project: None,
    };
    let mut q = to_desk(&d, &d.addr("asker"), "how is it going?", None);
    q.to = format!("bob/{LEAD}");
    let mut a = to_desk(&d, "bob/api-reception", "the parser is done", Some(&q.id));
    a.to = d.addr("asker");
    {
        let g = d.lock_inner();
        g.store.record(&mut q, false, false, &context(Direction::Outgoing, &d.machine, "xps")).unwrap();
        g.store.sent_from_session(&q.id, key).unwrap();
        g.store.record(&mut a, false, true, &context(Direction::Incoming, "xps", &d.machine)).unwrap();
    }
    assert_eq!(record(&d, &a.id).root_id, q.id);
    let g = d.lock_inner();
    let (answers, asker) = d.answered(&g, "bob/api-reception", None, Some("xps"), Some(&q.id)).unwrap().unwrap();
    assert_eq!((answers, asker.key.as_str()), (q.id.clone(), key));
    assert!(
        d.answered(&g, "bob/api-reception", None, Some("mini"), Some(&q.id)).unwrap().is_none(),
        "not from another machine"
    );
}

/// A message to the desk held for the person's approval is taken as it would have been arriving, once let in.
#[test]
fn a_held_message_to_the_desk_is_taken_once_let_in() {
    let (d, bob, _) = desk_with(vec![project("/work/api", None)], |c| {
        c.inbound.people.insert("bob".into(), Policy::Hold);
    });
    let m = to_desk(&d, "bob/web-codex", "how is it going?", None);
    let (state, _) = d.receive(bob.public(), m.clone()).unwrap();
    assert_eq!(state, "held");
    assert!(d.lock_inner().store.conversation(&m.id).unwrap().is_none());
    d.settle(std::slice::from_ref(&m.id), true).unwrap();
    let c = conv(&d, &m.id);
    assert_eq!((c.state, c.project.map(|p| p.name)), (ConvState::Inbox, Some("api".into())));
}

/// An answer to the desk's question names a project by its number or by its name, if it names only one.
#[test]
fn an_answer_names_a_project_by_number_or_name() {
    let offered: Vec<ProjectOption> = ["api", "web-app", "ops"]
        .iter()
        .enumerate()
        .map(|(i, n)| ProjectOption {
            n: i as u32 + 1,
            path: format!("/work/{n}"),
            name: n.to_string(),
            line: String::new(),
        })
        .collect();
    let named = |s: &str| answer_option(s, &offered).map(|o| o.name.as_str());
    assert_eq!(named("2"), Some("web-app"));
    assert_eq!(named(" 3。"), Some("ops"));
    assert_eq!(named("第二个"), Some("web-app"));
    assert_eq!(named("第1项"), Some("api"));
    assert_eq!(named("就是 web app 那个"), Some("web-app"));
    assert_eq!(named("API"), Some("api"));
    assert_eq!(named("api 和 ops 都不是"), None);
    assert_eq!(named("第五个"), None);
    assert_eq!(named("随便"), None);
    assert_eq!(
        (chinese_digit(0, '十'), chinese_digit(10, '二'), chinese_digit(2, '十')),
        (Some(10), Some(12), Some(20))
    );
    // Remote overflow / wrap-around inputs must return None instead of panicking or wrapping to a valid option.
    assert_eq!(chinese_digit(u32::MAX / 10 + 1, '十'), None);
    assert_eq!(chinese_digit(u32::MAX, '一'), None);
    assert_eq!(named("第99999999999999999999个"), None);
    assert_eq!(named("第十十十十十十十十十十个"), None);
    assert_eq!(named("第4294967297个"), None);
}

/// What the desk says is named by what it is, so made again it is the same message; each is a ULID as written.
#[test]
fn what_the_desk_says_is_named_by_what_it_is() {
    let a = lead_id("01C", "clarify", 1, 1_700_000_000_000);
    assert_eq!(a, lead_id("01C", "clarify", 1, 1_700_000_000_000));
    assert_ne!(a, lead_id("01C", "clarify", 2, 1_700_000_000_000));
    assert_ne!(a, lead_id("01D", "clarify", 1, 1_700_000_000_000));
    assert!(Ulid::from_string(&a).is_ok_and(|u| u.to_string() == a && u.timestamp_ms() == 1_700_000_000_000));
}

/// What history a session may search: a reception, its conversation's project; any other, the project it works in;
/// one in none, none.
#[test]
fn a_session_searches_the_history_of_its_project() {
    let (d, _, _) = desk_with(two(), |_| {});
    let session = |key: &str, cwd: &str| SessionReg { agent: "codex".into(), ..SessionReg::at(key, cwd) };
    d.register(Some(1), session("codex:web", "/work/web/src"), Default::default()).unwrap();
    d.register(Some(2), session("codex:r1", "/work/web"), Default::default()).unwrap();
    {
        let g = d.lock_inner();
        let opened = NewConversation {
            id: "01C",
            team: "t",
            peer_key: "k",
            peer_person: "bob",
            peer_machine: None,
            peer_session: "bob/web-codex",
            depth: 0,
            at: 1,
        };
        g.store.conversation_open(&opened).unwrap();
        let api = ProjectRef { path: "/work/api".into(), name: "api".into() };
        let reserve = NewReception {
            conversation: "01C",
            project: &api,
            agent: "codex",
            kind: ReceptionKind::Started,
            start_key: "starting:01C",
            session_key: Some("codex:r1"),
        };
        g.store.reception_reserve(&reserve).unwrap();
    }
    let r1 = crate::store::ReceptionChange { native_id: Some("r1"), ..Default::default() };
    d.lock_inner().store.reception_update("01C", &r1).unwrap();
    let scope = d.history_scope("codex:r1");
    assert_eq!(scope.project.map(|p| (p.name, p.path)), Some(("api".into(), "/work/api".into())));
    assert_eq!((scope.reception.as_deref(), scope.receptions), (Some("01C"), vec!["r1".to_string()]));
    let scope = d.history_scope("codex:web");
    assert_eq!((scope.project.map(|p| p.name), scope.reception), (Some("web".into()), None));
    assert_eq!(d.history_scope("codex:nobody"), crate::proto::HistoryScope::default());
}

/// A project whose receptions don't answer by themselves, or a request that came through more sessions nobody watches
/// than this machine takes, is chosen, and waits in the inbox for the person: no reception is asked for.
#[test]
fn a_project_that_doesnt_answer_and_a_request_too_deep_wait_for_the_person() {
    let (d, bob, _) = desk_with(vec![project("/work/api", None)], |c| c.lead.answer_off = vec!["api".into()]);
    let m = to_desk(&d, "bob/web-codex", "how is it going?", None);
    assert_eq!(d.receive(bob.public(), m.clone()).unwrap().0, "inbox");
    let r = record(&d, &m.id);
    assert_eq!(
        (r.recipient.project.as_deref(), r.route_reason_code.as_deref()),
        (Some("api"), Some("reception_answer_off"))
    );
    let (d, bob, _) = desk_with(vec![project("/work/api", None)], |_| {});
    let mut deep = to_desk(&d, "bob/web-codex", "asked on behalf of another", None);
    deep.desk = Some(DeskTag { depth: 2, ..Default::default() });
    assert_eq!(d.receive(bob.public(), deep.clone()).unwrap().0, "inbox");
    assert_eq!(record(&d, &deep.id).route_reason_code.as_deref(), Some("reception_depth"));
    assert_eq!(conv(&d, &deep.id).depth, 2);
}

/// With the desk turned off, what goes on a conversation it took still goes on it; a new one is refused as unknown.
#[test]
fn with_the_desk_off_its_conversations_go_on() {
    let (d, bob, _) = desk_with(two(), |_| {});
    let m = to_desk(&d, "bob/web-codex", "how is it going?", None);
    d.receive(bob.public(), m.clone()).unwrap();
    let asked = ask_which(&d, &m.id);
    let mut cfg = (*d.cfg()).clone();
    cfg.lead.enabled = false;
    *d.cfg.write().unwrap() = Arc::new(cfg);
    let answer = to_desk(&d, "bob/web-codex", "1", Some(&asked.message.id));
    assert_eq!(d.receive(bob.public(), answer.clone()).unwrap().0, "received");
    assert_eq!(conv(&d, &m.id).state, ConvState::Routing);
    let fresh = to_desk(&d, "bob/web-codex", "something else", None);
    assert_eq!(d.receive(bob.public(), fresh).unwrap().0, "refused");
}

/// After a restart, a message of a conversation a reception took that hadn't been handed to it goes where the
/// reception says (until receptions start sessions: the inbox), not to a session of the project.
#[test]
fn a_bound_conversations_message_left_unhanded_goes_where_its_reception_says() {
    let (d, bob, _) = desk_with(vec![project("/work/api", None)], |_| {});
    let m = to_desk(&d, "bob/web-codex", "how is it going?", None);
    d.receive(bob.public(), m.clone()).unwrap();
    let c = conv(&d, &m.id);
    let later = to_desk(&d, "bob/web-codex", "and now?", None);
    {
        let g = d.lock_inner();
        let api = ProjectRef { path: "/work/api".into(), name: "api".into() };
        g.store
            .conversation_move(
                &m.id,
                c.rev,
                ConvState::Bound,
                &ConvChange { project: Some(&api), ..Default::default() },
            )
            .unwrap();
        let mut l = later.clone();
        let context =
            d.message_context(&g, &l, Direction::Incoming, Some("xps".into()), Some(d.machine.clone()), l.to.clone());
        g.store
            .record(&mut l, false, false, &RecordContext { sender_key: Some(bob.public().to_string()), ..context })
            .unwrap();
        g.store.attach_message(&l.id, &m.id, util::now_ms()).unwrap();
        d.desk_hold(&g, &l.id, routing()).unwrap();
    }
    d.desk_resume().unwrap();
    let r = record(&d, &later.id);
    assert_eq!((r.status.as_str(), r.recipient.project.as_deref()), ("inbox", Some("api")));
    assert_eq!(conv(&d, &m.id).state, ConvState::Inbox);
}

/// A reply links to what was sent to a desk only from that person's machine it was sent to, naming it: not from
/// another of their machines, not by a guessed id, and never as a guess for a message that names nothing.
#[test]
fn a_reply_links_to_what_was_sent_to_a_desk_only_as_it_should() {
    let (d, _, _) = desk_with(two(), |_| {});
    let key = "codex:asker";
    d.register(
        Some(1),
        SessionReg { agent: "codex".into(), name: Some("asker".into()), ..SessionReg::at(key, "/work/api") },
        Default::default(),
    )
    .unwrap();
    let air = SecretKey::generate();
    d.inner.lock().unwrap().team.as_mut().unwrap().put_member(&d.key, air.public(), "bob", "air", true);
    let team = d.lock_inner().team.as_ref().unwrap().id.clone();
    let context = |direction, sender: &str, recipient: &str| RecordContext {
        direction,
        team: Some(team.clone()),
        sender_machine: Some(sender.into()),
        sender_key: None,
        recipient_machine: Some(recipient.into()),
        requested_recipient: "bob".into(),
        sender_project: None,
        recipient_project: None,
    };
    let mut q = to_desk(&d, &d.addr("asker"), "how is it going?", None);
    q.to = format!("bob/{LEAD}");
    {
        let g = d.lock_inner();
        g.store.record(&mut q, false, false, &context(Direction::Outgoing, &d.machine, "xps")).unwrap();
        g.store.sent_from_session(&q.id, key).unwrap();
    }
    let reply = |from: &str, reply_to: Option<&str>, machine: &str| {
        let mut a = to_desk(&d, from, "an answer", reply_to);
        a.to = d.addr("asker");
        let g = d.lock_inner();
        let ctx = context(Direction::Incoming, machine, &d.machine);
        g.store.record(&mut a, false, true, &ctx).unwrap();
        let answered = d.answered(&g, from, None, Some(machine), reply_to).unwrap().map(|(id, _)| id);
        (g.store.record_by_id(&a.id).unwrap().unwrap().root_id == q.id, answered)
    };
    // From the machine it was sent to, naming it: linked, and for the session that asked.
    assert_eq!(reply("bob/api-reception", Some(&q.id), "xps"), (true, Some(q.id.clone())));
    // From another of bob's machines.
    assert_eq!(reply("bob/api-reception", Some(&q.id), "air"), (false, None));
    // A guessed id.
    let guessed = Ulid::generate().to_string();
    assert_eq!(reply("bob/api-reception", Some(&guessed), "xps"), (false, None));
    // Naming nothing: no answer to the desk is guessed for it.
    assert_eq!(reply("bob/api-reception", None, "xps"), (false, None));
}

/// A message the Lead finds follows another conversation takes the rest of its own along: none of them stays with the
/// desk once that conversation is no longer the desk's.
#[test]
fn what_follows_another_conversation_takes_all_of_its_own_along() {
    let (d, bob, _) = desk_with(two(), |_| {});
    let other = to_desk(&d, "bob/web-codex", "how is the parser going?", None);
    d.receive(bob.public(), other.clone()).unwrap();
    block(d.desk_dispatch(&other.id)).unwrap();
    assert_eq!(conv(&d, &other.id).state, ConvState::Inbox);
    let m1 = to_desk(&d, "bob/web-codex", "and that other thing?", None);
    d.receive(bob.public(), m1.clone()).unwrap();
    let asked = ask_which(&d, &m1.id);
    let m2 = to_desk(&d, "bob/web-codex", "the parser one, as I said", Some(&asked.message.id));
    d.receive(bob.public(), m2.clone()).unwrap();
    {
        let mut g = d.lock_inner();
        let c = g.store.conversation(&m1.id).unwrap().unwrap();
        let why = Why::new("lead_follow_up", "it goes on the parser question");
        let step = Step::FollowUp { conversation: other.id.clone(), why };
        d.desk_apply(&mut g, &c, &m2, step, false).unwrap().expect("done");
    }
    assert_eq!(conv(&d, &m1.id).state, ConvState::Merged);
    for id in [&m1.id, &m2.id] {
        let r = record(&d, id);
        assert_eq!(r.status, "inbox", "{id}");
        assert_eq!(d.lock_inner().store.conversation_of(id).unwrap().as_deref(), Some(other.id.as_str()));
    }
}

/// The Lead names projects as they were numbered when it was asked: the project it meant is the one chosen, however
/// the config changed while it decided.
#[test]
fn the_project_the_lead_meant_is_chosen_whatever_changed_while_it_decided() {
    let (d, bob, _) = desk_with(two(), |_| {});
    let m = to_desk(&d, "bob/web-codex", "how is the web app?", None);
    d.receive(bob.public(), m.clone()).unwrap();
    let ask = {
        let g = d.lock_inner();
        let c = g.store.conversation(&m.id).unwrap().unwrap();
        d.lead_ask(&g, &c, &m).unwrap()
    };
    let web = ask.candidates.iter().find(|c| c.name == "web").unwrap().clone();
    // A project registered ahead of the others meanwhile: `p2` would now be api.
    let mut cfg = (*d.cfg()).clone();
    cfg.projects.insert(0, project("/work/ops", None));
    *d.cfg.write().unwrap() = Arc::new(cfg);
    let verdict = LeadVerdict::Project { id: web.id.clone(), why: Why::new("lead_project", "about the web app") };
    {
        let mut g = d.lock_inner();
        let c = g.store.conversation(&m.id).unwrap().unwrap();
        d.desk_apply(&mut g, &c, &m, Daemon::desk_check(&ask, verdict), false).unwrap().expect("done");
    }
    assert_eq!(conv(&d, &m.id).project.map(|p| p.path), Some(web.path.clone()));
    // One taken off meanwhile: as good as no answer.
    let n = to_desk(&d, "bob/web-codex", "and ops?", None);
    d.receive(bob.public(), n.clone()).unwrap();
    let ask = {
        let g = d.lock_inner();
        let c = g.store.conversation(&n.id).unwrap().unwrap();
        d.lead_ask(&g, &c, &n).unwrap()
    };
    let ops = ask.candidates.iter().find(|c| c.name == "ops").unwrap().clone();
    let mut cfg = (*d.cfg()).clone();
    cfg.projects.retain(|p| p.path != "/work/ops");
    *d.cfg.write().unwrap() = Arc::new(cfg);
    let verdict = LeadVerdict::Project { id: ops.id, why: Why::new("lead_project", "about ops") };
    {
        let mut g = d.lock_inner();
        let c = g.store.conversation(&n.id).unwrap().unwrap();
        d.desk_apply(&mut g, &c, &n, Daemon::desk_check(&ask, verdict), false).unwrap().expect("done");
    }
    let c = conv(&d, &n.id);
    assert_eq!((c.state, c.project), (ConvState::Inbox, None));
}

/// What a message of a conversation says of where it came from depends on who is handed it: its conversation's own
/// reception (by its key, working in its project, or as reserved before it has one) is told what a reception is; any
/// other session, one the person handed the conversation to included, what every session is told; a batch that
/// isn't all of that conversation, too. Where it came from is said the same way either way.
#[test]
fn what_a_conversations_message_says_depends_on_who_is_handed_it() {
    let (d, bob, _) = desk_with(two(), |_| {});
    let session = |key: &str, cwd: &str| SessionReg { agent: "codex".into(), ..SessionReg::at(key, cwd) };
    for (key, cwd) in [("codex:r1", "/work/api"), ("codex:work", "/work/api"), ("codex:astray", "/work/web")] {
        d.register(Some(1), session(key, cwd), Default::default()).unwrap();
    }
    let m = to_desk(&d, "bob/web-codex", "how is it going?", None);
    let other = to_desk(&d, "bob/web-codex", "something else", None);
    d.receive(bob.public(), m.clone()).unwrap();
    d.receive(bob.public(), other.clone()).unwrap();
    let api = ProjectRef { path: "/work/api".into(), name: "api".into() };
    let reserve = |conversation: &'static str, kind, session_key: &'static str| NewReception {
        conversation,
        project: &api,
        agent: "codex",
        kind,
        start_key: "starting:x",
        session_key: Some(session_key),
    };
    {
        let g = d.lock_inner();
        let mid: &'static str = Box::leak(m.id.clone().into_boxed_str());
        let oid: &'static str = Box::leak(other.id.clone().into_boxed_str());
        g.store.reception_reserve(&reserve(mid, ReceptionKind::Started, "codex:r1")).unwrap();
        g.store.reception_reserve(&reserve(oid, ReceptionKind::Assigned, "codex:work")).unwrap();
    }
    let g = d.lock_inner();
    let is_reception = |key: &str, msg: &Message| matches!(d.origin_to(&g, key, msg), Origin::Reception { .. });
    assert!(is_reception("codex:r1", &m));
    assert!(!is_reception("codex:work", &m), "a session of the project that isn't its reception");
    assert!(!is_reception("codex:work", &other), "one the person handed it to");
    assert!(!is_reception("codex:r1", &other), "another conversation's message");
    // A reception's key on a session working in another project isn't its reception.
    let elsewhere: &'static str = Box::leak(m.id.clone().into_boxed_str());
    drop(g);
    {
        let g = d.lock_inner();
        let mut moved = reserve(elsewhere, ReceptionKind::Started, "codex:astray");
        moved.conversation = Box::leak(format!("{elsewhere}-x").into_boxed_str());
        g.store.reception_reserve(&moved).unwrap();
    }
    let g = d.lock_inner();
    assert!(d.reception_role(&g, "codex:astray").is_none());
    // Before it has a key of its own: its conversation's reception, as reserved.
    let reserved = g.store.reception(&m.id).unwrap();
    assert!(matches!(d.received_origin(&g, reserved.as_ref(), &m), Origin::Reception { .. }));
    // What it is told, the same for its first message, more, a retry and a reminder at its turn's end.
    let to_reception = |msg: &Message| d.origin_to(&g, "codex:r1", msg);
    let one = std::slice::from_ref(&m);
    let texts = [
        render::for_agent(one, to_reception, Some("codex"), false),
        render::unanswered(one, to_reception, Some("codex"), false),
        render::again(one, to_reception, "it failed", Some("codex"), false),
    ];
    for text in &texts {
        assert!(text.contains("「api」的自动回答配置已启用") && text.contains("同事的 agent（机器 xps）"), "{text}");
        assert!(!text.contains("先征得"), "{text}");
    }
    let mixed = render::for_agent(&[m.clone(), other.clone()], to_reception, Some("codex"), false);
    assert!(mixed.contains("先征得") && !mixed.contains("自动回答配置"), "{mixed}");
    let plain = render::for_agent(one, |msg| d.origin_to(&g, "codex:work", msg), Some("codex"), false);
    assert!(plain.contains("先征得") && plain.contains("同事的 agent（机器 xps）"), "{plain}");
}

/// One project only, the Lead failing (no answer, or one it may not give) still leaves it to the person: the only
/// project is chosen without the Lead, never as what its failure falls back on.
#[test]
fn the_lead_failing_with_one_project_leaves_it_to_the_person() {
    let (d, bob, _) = desk_with(vec![project("/work/api", None)], |_| {});
    let first = to_desk(&d, "bob/web-codex", "how is the parser going?", None);
    d.receive(bob.public(), first.clone()).unwrap();
    let next = to_desk(&d, "bob/web-codex", "and the migration?", None);
    d.receive(bob.public(), next.clone()).unwrap();
    let ask = {
        let g = d.lock_inner();
        let c = g.store.conversation(&next.id).unwrap().unwrap();
        d.lead_ask(&g, &c, &next).unwrap()
    };
    assert_eq!(ask.candidates.len(), 1);
    let failed = LeadVerdict::Unavailable { why: Why::new("lead_unavailable", "no answer in time") };
    let wrong = LeadVerdict::Project { id: "p9".into(), why: Why::new("lead_project", "a project there isn't") };
    for verdict in [failed, wrong] {
        assert!(matches!(Daemon::desk_check(&ask, verdict), Step::Unavailable { .. }));
    }
    block(d.desk_dispatch(&next.id)).unwrap();
    let c = conv(&d, &next.id);
    assert_eq!((c.state, c.project), (ConvState::Inbox, None));
}

/// A conversation given up on after the Lead took it up (its sender asked as often as they may be, or no project
/// taking it any more) ends, and its sender is told why, with the projects they may message instead; the person isn't
/// told, and nothing waits in their inbox. (1.0.17 checklist A5, A7.)
#[test]
fn a_conversation_given_up_on_tells_its_sender_and_not_the_person() {
    let (d, bob, _) = desk_with(two(), |_| {});
    let sent_to_bob = |id: &str| {
        let outbox = d.lock_inner().store.outbox_for(&bob.public().to_string(), 0, util::now_ms()).unwrap();
        outbox.into_iter().find(|o| o.id == id).expect("it goes to bob's machine")
    };
    // Asked as often as it may be ([lead] max_rounds): the Lead asking once more gives it up.
    let m = to_desk(&d, "bob/web-codex", "how is it going?", None);
    d.receive(bob.public(), m.clone()).unwrap();
    {
        let mut g = d.lock_inner();
        let c = g.store.conversation(&m.id).unwrap().unwrap();
        let change = ConvChange { rounds: Some(d.cfg().lead.max_rounds), ..Default::default() };
        assert!(g.store.conversation_move(&m.id, c.rev, ConvState::Routing, &change).unwrap());
        let c = g.store.conversation(&m.id).unwrap().unwrap();
        let ask = d.lead_ask(&g, &c, &m).unwrap();
        let ids = ask.candidates.iter().map(|c| c.id.clone()).collect();
        let verdict =
            LeadVerdict::Clarify { text: "哪个？".into(), ids, why: Why::new("lead_clarifying", "still unclear") };
        d.desk_apply(&mut g, &c, &m, Daemon::desk_check(&ask, verdict), false).unwrap().expect("done");
    }
    let c = conv(&d, &m.id);
    assert_eq!((c.state, c.why.map(|w| w.code)), (ConvState::Failed, Some("lead_rounds_out".into())));
    let r = record(&d, &m.id);
    assert_eq!((r.status.as_str(), r.route_reason_code.as_deref()), ("rejected", Some("lead_rounds_out")));
    let told = said(&d, &m.id).pop().expect("its sender is told");
    assert_eq!((told.message.to.as_str(), told.message.reply_to.as_deref()), ("bob/web-codex", Some(m.id.as_str())));
    let person = d.person.clone();
    assert!(told.message.body.contains(&format!("{person}/api、{person}/web")), "{}", told.message.body);
    assert_eq!(sent_to_bob(&told.message.id).desk.and_then(|t| t.kind).as_deref(), Some("declined"));
    // No project taking it any more, found once the Lead took it up: told so.
    let n = to_desk(&d, "bob/web-codex", "and the docs?", None);
    d.receive(bob.public(), n.clone()).unwrap();
    {
        let mut g = d.lock_inner();
        let c = g.store.conversation(&n.id).unwrap().unwrap();
        let why = Why::new("lead_no_project", "no project takes it");
        d.desk_apply(&mut g, &c, &n, Step::Fail(why), false).unwrap().expect("done");
    }
    assert_eq!(conv(&d, &n.id).state, ConvState::Failed);
    let told = said(&d, &n.id).pop().expect("its sender is told");
    assert!(told.message.body.contains("没有能接待这个问题的项目"), "{}", told.message.body);
    assert_eq!(sent_to_bob(&told.message.id).desk.and_then(|t| t.kind).as_deref(), Some("declined"));
    // The person: nothing popped up, nothing in the inbox.
    assert!(d.popped.lock().unwrap().is_empty());
    let inbox = d.lock_inner().store.messages(&MessageFilter { inbox: true, ..Default::default() }).unwrap();
    assert!(inbox.is_empty(), "{inbox:?}");
}

/// A machine with no registered project at all accepts a question to its desk into the built-in projectless workspace:
/// with no agent available here, it waits in the inbox (and notifies the person) instead of being refused. Direct
/// addressing of `-no-project` is still refused, and `-no-project` in config is ignored as odd.
#[test]
fn a_machine_with_no_project_uses_projectless_workspace_and_falls_back_to_inbox_without_an_agent() {
    let mut cfg = Config::default();
    cfg.lead.enabled = true;
    let d = Arc::new(super::super::test_daemon_as_is(cfg));
    let bob = crate::daemon::test_team(&d);
    let m = to_desk(&d, "bob/web-codex", "how is it going?", None);
    let (state, note) = d.receive(bob.public(), m.clone()).unwrap();
    assert_eq!(state, "inbox", "{note}");
    let c = conv(&d, &m.id);
    assert_eq!(c.state, ConvState::Inbox);
    assert_eq!(c.project.as_ref().map(|p| p.name.as_str()), Some(crate::config::NO_PROJECT_NAME));
    assert_eq!(record(&d, &m.id).route_reason_code.as_deref(), Some("new_session_no_agent"));
    let inbox = d.lock_inner().store.messages(&MessageFilter { inbox: true, ..Default::default() }).unwrap();
    assert_eq!(inbox.iter().map(|r| r.message.id.as_str()).collect::<Vec<_>>(), [m.id.as_str()]);

    // Teammates can never address the internal `-no-project` name directly.
    let direct = Message {
        from_agent: Some("codex".into()),
        sent_at: util::now_ms(),
        ..Message::plain("bob/web-codex", format!("{}/{}", d.person, crate::config::NO_PROJECT_NAME), "hi")
    };
    let (state, note) = d.receive(bob.public(), direct.clone()).unwrap();
    assert_eq!(state, "refused", "{note}");
    assert_eq!(record(&d, &direct.id).status, "rejected");
    assert!(note.contains("has no project or session called '-no-project'"), "{note}");

    // A config entry attempting to use the reserved internal name is rejected as odd.
    let forged = Config {
        projects: vec![Project { name: Some(crate::config::NO_PROJECT_NAME.into()), ..Project::at("/work/fake") }],
        ..Config::default()
    };
    assert_eq!(forged.odd_projects().len(), 1);
}

/// What the desk held (`routing`) and hands to a reception that is on goes out of `routing` as it is handed over, as
/// any message placed late does: when it follows a conversation the Lead found it goes on, and after a restart.
#[test]
fn what_the_desk_held_leaves_routing_once_its_reception_takes_it() {
    let (d, bob, _) = desk_with(two(), |_| {});
    let reg = SessionReg {
        agent_session_id: Some("r1".into()),
        name: Some("api-r1".into()),
        ..SessionReg::at("codex:r1", "/work/api")
    };
    let address = d.register(Some(1), reg, Default::default()).unwrap().address;
    // A conversation its reception took, and is on.
    let x = to_desk(&d, "bob/web-codex", "how is the parser going?", None);
    d.receive(bob.public(), x.clone()).unwrap();
    {
        let g = d.lock_inner();
        let api = ProjectRef { path: "/work/api".into(), name: "api".into() };
        let c = g.store.conversation(&x.id).unwrap().unwrap();
        let change = ConvChange { project: Some(&api), ..Default::default() };
        assert!(g.store.conversation_move(&x.id, c.rev, ConvState::Bound, &change).unwrap());
        let reserve = NewReception {
            conversation: &x.id,
            project: &api,
            agent: "codex",
            kind: ReceptionKind::Started,
            start_key: "starting:x",
            session_key: Some("codex:r1"),
        };
        g.store.reception_reserve(&reserve).unwrap();
        let running = crate::store::ReceptionChange {
            state: Some(crate::store::ReceptionState::Running),
            native_id: Some("r1"),
            ..Default::default()
        };
        g.store.reception_update(&x.id, &running).unwrap();
        super::super::spawn::remember_started(&g.store, "codex:r1", "api-r1", "codex", &x.id, false);
    }
    // Another of bob's, asked about and answered: both held by the desk, then found to go on the first.
    let m1 = to_desk(&d, "bob/web-codex", "and that other thing?", None);
    d.receive(bob.public(), m1.clone()).unwrap();
    let asked = ask_which(&d, &m1.id);
    let m2 = to_desk(&d, "bob/web-codex", "the parser one, as I said", Some(&asked.message.id));
    d.receive(bob.public(), m2.clone()).unwrap();
    {
        let mut g = d.lock_inner();
        let c = g.store.conversation(&m1.id).unwrap().unwrap();
        let step =
            Step::FollowUp { conversation: x.id.clone(), why: Why::new("lead_follow_up", "the parser question") };
        d.desk_apply(&mut g, &c, &m2, step, false).unwrap().expect("done");
    }
    for id in [&m1.id, &m2.id] {
        let r = record(&d, id);
        assert_ne!(r.status, "routing", "{id}: {:?}", r.timeline);
        assert_eq!(r.delivered_session.as_deref(), Some(address.as_str()), "{id}");
    }
    // Held when the daemon stopped, the conversation bound: handed to its reception, out of routing too.
    let late = to_desk(&d, "bob/web-codex", "one more thing", None);
    d.receive(bob.public(), late.clone()).unwrap();
    {
        let g = d.lock_inner();
        let c = g.store.conversation(&late.id).unwrap().unwrap();
        let merged = ConvChange { merged_into: Some(&x.id), ..Default::default() };
        g.store.conversation_move(&late.id, c.rev, ConvState::Merged, &merged).unwrap();
        g.store.move_message(&late.id, &late.id, &x.id, util::now_ms()).unwrap();
        assert_eq!(g.store.record_by_id(&late.id).unwrap().unwrap().status, "routing");
    }
    d.desk_resume().unwrap();
    let r = record(&d, &late.id);
    assert_ne!(r.status, "routing", "{:?}", r.timeline);
    assert_eq!(r.delivered_session.as_deref(), Some(address.as_str()));
}

/// What a reception is told of a message from its conversation's sender is the same on every way it is handed one,
/// though the message was sent to it by its name and isn't put in the conversation yet: its first prompt, more while
/// it is on, more once it has ended (its resume), a retry, and the reminder at its turn's end; never the ordinary words
/// with `ask_user` offered. From another machine, or to a session the person handed the conversation to, the ordinary
/// words. (1.0.17 A/B R1.)
#[test]
fn a_reception_is_told_the_same_on_every_way_it_is_handed_its_senders_mail() {
    let (d, bob, carol) = desk_with(two(), |_| {});
    let session =
        |key: &str, cwd: &str| SessionReg { agent: "claude-code".into(), tier: Tier::Push, ..SessionReg::at(key, cwd) };
    for (key, cwd) in [("claude-code:r1", "/work/api"), ("claude-code:work", "/work/api")] {
        d.register(Some(1), session(key, cwd), Default::default()).unwrap();
    }
    let first = to_desk(&d, "bob/web-codex", "how is the parser going?", None);
    d.receive(bob.public(), first.clone()).unwrap();
    let api = ProjectRef { path: "/work/api".into(), name: "api".into() };
    let reserve = |conversation: &'static str, kind, session_key: &'static str| NewReception {
        conversation,
        project: &api,
        agent: "claude-code",
        kind,
        start_key: "starting:x",
        session_key: Some(session_key),
    };
    let conv: &'static str = Box::leak(first.id.clone().into_boxed_str());
    d.lock_inner().store.reception_reserve(&reserve(conv, ReceptionKind::Started, "claude-code:r1")).unwrap();
    // Sent to the reception by its name, as its sender answers what it said: in no conversation.
    let recorded = |from: &SecretKey, person: &str, machine: &str| {
        let g = d.lock_inner();
        let mut m = to_desk(&d, &format!("{person}/web-codex"), "and the migration?", Some(&first.id));
        m.to = d.addr("api-claude-r1");
        let context = RecordContext {
            sender_key: Some(from.public().to_string()),
            ..d.message_context(
                &g,
                &m,
                Direction::Incoming,
                Some(machine.into()),
                Some(d.machine.clone()),
                m.to.clone(),
            )
        };
        g.store.record(&mut m, false, true, &context).unwrap();
        assert_eq!(g.store.conversation_of(&m.id).unwrap(), None);
        m
    };
    let next = recorded(&bob, "bob", "xps");
    let elsewhere = recorded(&carol, "carol", "mini");
    let note = render::reception_note("api", true);
    let reception = |text: &str| {
        assert!(text.contains(&note), "{text}");
        assert!(!text.contains("可用 ask_user") && !text.contains("先征得"), "{text}");
    };
    let ordinary = |text: &str| assert!(text.contains("先征得") && !text.contains("自动回答配置"), "{text}");
    let g = d.lock_inner();
    let one = std::slice::from_ref(&next);
    let to_reception = |m: &Message| d.origin_to(&g, "claude-code:r1", m);
    // Its first prompt, by its conversation's reception as reserved.
    let reserved = g.store.reception(conv).unwrap();
    reception(&render::for_agent(one, |m| d.received_origin(&g, reserved.as_ref(), m), Some("claude-code"), false));
    // More while it is on, a retry, the reminder at its turn's end.
    reception(&render::for_agent(one, to_reception, Some("claude-code"), false));
    reception(&render::again(one, to_reception, "its turn failed", Some("claude-code"), false));
    reception(&render::unanswered(one, to_reception, Some("claude-code"), false));
    drop(g);
    // Once it has ended, resumed for it: by its key, not on here.
    d.lock_inner().live.remove("claude-code:r1");
    let g = d.lock_inner();
    reception(&render::for_agent(one, |m| d.origin_to(&g, "claude-code:r1", m), Some("claude-code"), false));
    // From another machine: the ordinary words, to the reception too; and to a session of the person's.
    ordinary(&render::for_agent(
        std::slice::from_ref(&elsewhere),
        |m| d.origin_to(&g, "claude-code:r1", m),
        Some("claude-code"),
        false,
    ));
    ordinary(&render::for_agent(one, |m| d.origin_to(&g, "claude-code:work", m), Some("claude-code"), false));
}

/// The way the 1.0.17 A/B found it: a reception that has ended, resumed for its sender's answer sent to it by its name,
/// is told what a reception is, not offered `ask_user`. (1.0.17 A/B R1.) Its fake agent is a shell script, as the other
/// tests that start sessions have it.
#[cfg(unix)]
#[tokio::test]
async fn a_reception_resumed_for_an_answer_to_it_by_name_is_told_what_it_is() {
    use super::super::spawn::tests::{claude, ended, given, lab, ran_with, read};
    use crate::daemon::placed;
    let (project, runs, bin) = lab("exit 0");
    let p = Project { path: project.display().to_string(), ..self::project("/x", None) };
    let mut cfg =
        Config { person: Some("alex".into()), projects: vec![p], new_session: claude(&bin), ..Config::default() };
    cfg.lead.enabled = true;
    let d = Arc::new(super::super::test_daemon(cfg));
    let bob = crate::daemon::test_team(&d);
    let first = to_desk(&d, "bob/web-codex", "what does api do?", None);
    d.receive(bob.public(), first.clone()).unwrap();
    let address = placed(&d, &first.id).await.delivered_session.expect("its reception took it");
    ran_with(&runs, 0).await;
    ended(&d).await;
    let mut next = to_desk(&d, "bob/web-codex", "and its tests?", Some(&first.id));
    next.to = address;
    d.receive(bob.public(), next.clone()).unwrap();
    ran_with(&runs, 1).await;
    ended(&d).await;
    // Told it apart from the message, which its person reads as its sender wrote it.
    let prompt = given(&runs, 1);
    assert!(prompt.starts_with("Starling resumed this session"), "{prompt}");
    assert!(read(&runs, "prompt1").starts_with(render::BUBBLE_HEAD), "{prompt}");
    assert!(read(&runs, "prompt1").contains(&next.body), "{prompt}");
    assert!(prompt.contains(&render::reception_note("api", true)), "{prompt}");
    assert!(!prompt.contains("可用 ask_user") && !prompt.contains("先征得"), "{prompt}");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// When `Step::Project` routes to a live session (`Route::Session`) or waits for a slot (`Route::Wait`), every
/// waiting message in the conversation is placed—not just `waiting[0]`.
#[test]
fn desk_apply_project_places_all_waiting_messages_for_session_and_wait() {
    let (d, bob, _) = desk_with(two(), |_| {});
    let m1 = to_desk(&d, "bob/web-codex", "first question", None);
    d.receive(bob.public(), m1.clone()).unwrap();
    let m2 = to_desk(&d, "bob/web-codex", "second detail", Some(&m1.id));
    d.receive(bob.public(), m2.clone()).unwrap();
    // Register a live reception for this conversation so `reception_route` returns `Route::Session`.
    let key = "codex:r-live";
    let sess = d
        .register(Some(1), SessionReg { tier: Tier::Pull, ..SessionReg::at(key, "/work/api") }, Default::default())
        .unwrap();
    {
        let mut g = d.lock_inner();
        let pref = ProjectRef { path: real_path("/work/api"), name: "api".into() };
        let reserve = NewReception {
            conversation: &m1.id,
            project: &pref,
            agent: "codex",
            kind: ReceptionKind::Assigned,
            start_key: "starting:test",
            session_key: Some(key),
        };
        assert!(g.store.reception_reserve(&reserve).unwrap());
        let c = g.store.conversation(&m1.id).unwrap().unwrap();
        let step = Step::Project { path: pref.path, why: Why::new("lead_project", "about api") };
        d.desk_apply(&mut g, &c, &m2, step, false).unwrap().expect("applied");
    }
    for id in [&m1.id, &m2.id] {
        let r = record(&d, id);
        assert_eq!(r.status, "received", "{id}: {:?}", r.timeline);
        assert_eq!(r.delivered_session.as_deref(), Some(sess.address.as_str()), "{id}");
    }

    // Also verify `Route::Away` places every waiting message out of `routing`.
    let m3 = to_desk(&d, "bob/web-codex", "away first", None);
    d.receive(bob.public(), m3.clone()).unwrap();
    let m4 = to_desk(&d, "bob/web-codex", "away second", Some(&m3.id));
    d.receive(bob.public(), m4.clone()).unwrap();
    d.lock_inner().live.remove(key);
    {
        let mut g = d.lock_inner();
        let pref = ProjectRef { path: real_path("/work/api"), name: "api".into() };
        let reserve = NewReception {
            conversation: &m3.id,
            project: &pref,
            agent: "codex",
            kind: ReceptionKind::Assigned,
            start_key: "starting:away",
            session_key: Some(key),
        };
        assert!(g.store.reception_reserve(&reserve).unwrap());
        let c = g.store.conversation(&m3.id).unwrap().unwrap();
        let step = Step::Project { path: pref.path, why: Why::new("lead_project", "about api") };
        d.desk_apply(&mut g, &c, &m4, step, false).unwrap().expect("applied");
    }
    for id in [&m3.id, &m4.id] {
        let r = record(&d, id);
        assert_eq!(r.status, "received", "{id}: {:?}", r.timeline);
        assert_eq!(r.delivered_session.as_deref(), Some(sess.address.as_str()), "{id}");
    }
}

/// After `DECIDE_TRIES` consecutive CAS conflicts, `desk_dispatch` falls back to `Step::Unavailable` instead of
/// returning silently with the conversation stuck in `ConvState::Routing`.
#[test]
fn desk_dispatch_falls_back_after_exhausting_cas_retries() {
    let (d, bob, _) = desk_with(two(), |_| {});
    let m = to_desk(&d, "bob/web-codex", "which project is this?", None);
    d.receive(bob.public(), m.clone()).unwrap();
    assert_eq!(conv(&d, &m.id).state, ConvState::Routing);
    // Block the first `DECIDE_TRIES` updates on `conversations` so every in-loop CAS returns Ok(false).
    {
        let g = d.lock_inner();
        g.store
            .exec_test_sql(&format!(
                "CREATE TEMP TABLE cas_blocks (n INTEGER NOT NULL);
                 INSERT INTO cas_blocks VALUES ({DECIDE_TRIES});
                 CREATE TEMP TRIGGER cas_block BEFORE UPDATE ON conversations
                 WHEN (SELECT n FROM cas_blocks) > 0
                 BEGIN
                     UPDATE cas_blocks SET n = n - 1;
                     SELECT RAISE(IGNORE);
                 END;"
            ))
            .unwrap();
    }
    block(d.desk_dispatch(&m.id)).unwrap();
    let c = conv(&d, &m.id);
    assert_eq!(c.state, ConvState::Inbox, "conversation must not stay stuck in Routing");
    let r = record(&d, &m.id);
    assert_eq!(r.status, "inbox");
    assert_eq!(r.route_reason_code.as_deref(), Some("lead_unavailable"));
}
