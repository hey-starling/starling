//! The inbox keeps the original receiver's agent when its session can no longer take the message.
use super::{
    Daemon,
    tests::{ANNOUNCE, claude, codex, daemon, ended, from_bob, lab, ran_with, read},
};
use crate::{
    daemon::{placed, record},
    proto::{AttentionAction, Message, Tier},
    store::{MessageRoute, Remembered, Why},
    util,
};
use iroh::SecretKey;
use std::{collections::HashSet, path::Path};

/// A normal, offline session, not one Reason started for an exchange.
fn remember(d: &Daemon, project: &Path, name: &str, agent: &str) {
    d.lock_inner()
        .store
        .upsert_session(&Remembered {
            name: name.into(),
            key: format!("{agent}:{}", super::uuid()),
            agent: agent.into(),
            cwd: project.display().to_string(),
            repo: None,
            branch: None,
            doing: None,
            tier: Tier::Pull,
            last_seen: util::now_ms(),
            dirs: Vec::new(),
        })
        .unwrap();
}

/// An FYI for the offline session `name`, which waits for it (one that wakes a Codex thread resumes it: `to_offline`).
fn queued(d: &std::sync::Arc<Daemon>, bob: &SecretKey, name: &str, body: &str, reply: Option<&str>) -> Message {
    let msg = Message { to: format!("alex/{name}"), wake: false, ..from_bob(body, reply) };
    let (state, note) = d.receive(bob.public(), msg.clone()).unwrap();
    assert_eq!(state, "queued", "{note}");
    assert_eq!(d.lock_inner().store.message_host_session(&msg.id, false).unwrap(), None);
    msg
}

fn move_to_inbox(d: &Daemon, msg: &Message, legacy: bool) {
    let g = d.lock_inner();
    let why = Why::new("session_archived", "the original Claude desktop conversation is archived");
    if legacy {
        // A record made before the target-agent snapshot existed.
        g.store
            .route_message(
                &msg.id,
                &MessageRoute {
                    recipient_project: Some("api".into()),
                    delivered_session: None,
                    selection: Some("inbox".into()),
                    reason: Some(why.clone()),
                },
            )
            .unwrap();
        g.store.status(&msg.id, "inbox", util::now_ms(), &why).unwrap();
    } else {
        assert_eq!(
            g.store.unread_to_inbox(&msg.to, g.team.as_ref().map(|t| t.id.as_str()), Some("api"), &why).unwrap(),
            std::slice::from_ref(&msg.id)
        );
    }
    g.store
        .forget_sessions(i64::MAX, &HashSet::new(), "alex", g.team.as_ref().map(|t| t.id.as_str()), |_, _| {
            Some("api".into())
        })
        .unwrap();
}

fn assert_claude_card(d: &Daemon, blocked: bool) {
    let cards = d.attention().unwrap().items;
    let card = cards.iter().find(|card| card.status == "inbox").expect("pending inbox card");
    let AttentionAction::Inbox { agent, resume, blocked: why, .. } = &card.action else {
        panic!("expected a start action: {:?}", card.action);
    };
    assert_eq!(agent, "claude");
    assert!(!resume, "the archived original conversation must stay archived");
    assert_eq!(why.is_some(), blocked);
}

#[tokio::test]
async fn archived_cc_uses_a_new_cc_session_and_keeps_other_targets_out_of_the_batch() {
    let (project, runs, bin) = lab(ANNOUNCE);
    let cfg = crate::config::NewSession { claude: Some(bin.display().to_string()), ..codex(&bin) };
    let (d, bob) = daemon(&project, cfg);
    remember(&d, &project, "original-cc", "claude-code");
    let first = queued(&d, &bob, "original-cc", "summarize the original proposal", None);
    move_to_inbox(&d, &first, false);
    assert_eq!(d.lock_inner().store.inbox_agent(&first.id).unwrap().as_deref(), Some("claude-code"));
    assert_claude_card(&d, false);

    let more = from_bob("keep it to one page", Some(&first.id));
    d.receive(bob.public(), more.clone()).unwrap();
    assert_eq!(record(&d, &more.id).status, "inbox");
    assert_claude_card(&d, false);

    // The same reply chain can explicitly name a different agent. It must stay out of the CC batch.
    remember(&d, &project, "another-codex", "codex");
    let other = queued(&d, &bob, "another-codex", "a separate Codex task", Some(&more.id));
    {
        let g = d.lock_inner();
        let why = Why::new("session_offline", "the other recipient is gone");
        assert_eq!(
            g.store.unread_to_inbox(&other.to, g.team.as_ref().map(|t| t.id.as_str()), Some("api"), &why).unwrap(),
            std::slice::from_ref(&other.id)
        );
        g.store
            .forget_sessions(i64::MAX, &HashSet::new(), "alex", g.team.as_ref().map(|t| t.id.as_str()), |_, _| {
                Some("api".into())
            })
            .unwrap();
    }

    // Starting from the follow-up must use the same agent the card offered and include its earlier context.
    d.inbox_start(&more.id).await.unwrap();
    let first_at = placed(&d, &first.id).await;
    let more_at = placed(&d, &more.id).await;
    assert_eq!(first_at.delivery_method.as_deref(), Some("new_session"));
    assert_eq!(first_at.route_reason_args.get("agent").map(String::as_str), Some("claude"));
    assert_eq!(first_at.delivered_session, more_at.delivered_session);
    let args = ran_with(&runs, 0).await;
    assert_eq!(args.first().map(String::as_str), Some("-p"));
    assert!(args.iter().any(|arg| arg == "--session-id"));
    assert!(!args.iter().any(|arg| arg == "--resume"));
    let prompt = read(&runs, "prompt0");
    assert!(prompt.contains(&first.body) && prompt.contains(&more.body), "{prompt}");
    assert!(!prompt.contains(&other.body), "{prompt}");
    assert_eq!(record(&d, &other.id).status, "inbox");
    assert_eq!(record(&d, &other.id).delivered_session, None);
    ended(&d).await;
    let followup = from_bob("additional Codex detail", Some(&other.id));
    d.receive(bob.public(), followup.clone()).unwrap();
    let pending = record(&d, &followup.id);
    assert_eq!(pending.status, "inbox");
    assert_eq!(pending.delivered_session, None, "the nearest pending Codex target must not resume the older CC");
    {
        let g = d.lock_inner();
        assert_eq!(d.person_start(&g, &followup, "api").unwrap().agent, super::Agent::Codex);
    }
    assert!(!runs.join("args1").exists(), "no second agent was started for the other target");
    std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn unavailable_cc_stays_in_the_inbox_instead_of_falling_back_to_codex() {
    for legacy in [false, true] {
        let (project, runs, bin) = lab(ANNOUNCE);
        let (d, bob) = daemon(&project, codex(&bin));
        remember(&d, &project, "original-cc", "claude-code");
        let msg = queued(&d, &bob, "original-cc", "read the old CC proposal", None);
        move_to_inbox(&d, &msg, legacy);
        assert_eq!(d.lock_inner().store.inbox_agent(&msg.id).unwrap().is_none(), legacy);
        assert_claude_card(&d, true);
        let why = d.inbox_start(&msg.id).await.unwrap_err().to_string();
        assert!(why.contains("Claude Code"), "{why}");
        let record = record(&d, &msg.id);
        assert_eq!(record.status, "inbox");
        assert_eq!(record.delivered_session, None);
        let more = from_bob("a pending follow-up", Some(&msg.id));
        d.receive(bob.public(), more.clone()).unwrap();
        d.inbox_ignore(&msg.id).await.unwrap();
        assert_claude_card(&d, true);
        assert!(d.inbox_start(&more.id).await.unwrap_err().to_string().contains("Claude Code"));
        assert!(!runs.join("args0").exists(), "available Codex must not take the CC request");
        std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
    }
}

#[tokio::test]
async fn an_offline_codex_target_overrides_the_claude_default_after_its_session_is_forgotten() {
    let (project, runs, bin) = lab(ANNOUNCE);
    let cfg = crate::config::NewSession { codex: Some(bin.display().to_string()), ..claude(&bin) };
    let (d, bob) = daemon(&project, cfg);
    remember(&d, &project, "original-codex", "codex");
    let msg = queued(&d, &bob, "original-codex", "continue in Codex", None);
    {
        let g = d.lock_inner();
        let why = Why::new("session_offline", "the original recipient is gone");
        assert_eq!(
            g.store.unread_to_inbox(&msg.to, g.team.as_ref().map(|t| t.id.as_str()), Some("api"), &why).unwrap(),
            std::slice::from_ref(&msg.id)
        );
        g.store
            .forget_sessions(i64::MAX, &HashSet::new(), "alex", g.team.as_ref().map(|t| t.id.as_str()), |_, _| {
                Some("api".into())
            })
            .unwrap();
        assert!(g.store.sessions().unwrap().is_empty());
        assert_eq!(g.store.inbox_agent(&msg.id).unwrap().as_deref(), Some("codex"));
    }
    let cards = d.attention().unwrap().items;
    let card = cards.iter().find(|card| card.status == "inbox").expect("pending inbox card");
    assert!(
        matches!(&card.action, AttentionAction::Inbox { agent, resume: false, blocked: None, .. } if agent == "codex")
    );
    d.inbox_start(&msg.id).await.unwrap();
    let delivered = placed(&d, &msg.id).await;
    assert_eq!(delivered.delivery_method.as_deref(), Some("new_session"));
    assert_eq!(delivered.route_reason_args.get("agent").map(String::as_str), Some("codex"));
    assert_eq!(ran_with(&runs, 0).await.first().map(String::as_str), Some("codex-turn"));
    assert!(read(&runs, "prompt0").contains(&msg.body));
    assert_eq!(d.lock_inner().store.message_host_session(&msg.id, false).unwrap().unwrap().agent, "codex");
    ended(&d).await;
    assert!(!runs.join("args1").exists());
    std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn message_click_hands_original_mail_to_codex_once_even_with_a_claude_default_or_target() {
    use crate::proto::MessageOpening;
    for old_claude in [false, true] {
        let then = format!("while [ ! -f gate ]; do sleep 0.01; done\n{ANNOUNCE}");
        let (project, runs, bin) = lab(&then);
        let cfg = crate::config::NewSession {
            codex: Some(bin.display().to_string()),
            off: vec!["api".into()],
            ..claude(&bin)
        };
        let (d, bob) = daemon(&project, cfg);
        let msg = if old_claude {
            remember(&d, &project, "original-cc", "claude-code");
            let msg = queued(&d, &bob, "original-cc", "only this original message should be handed over", None);
            move_to_inbox(&d, &msg, false);
            msg
        } else {
            let msg = from_bob("only this original message should be handed over", None);
            d.receive(bob.public(), msg.clone()).unwrap();
            assert_eq!(record(&d, &msg.id).status, "inbox");
            msg
        };
        let separate = if old_claude {
            remember(&d, &project, "separate-codex", "codex");
            let other = queued(&d, &bob, "separate-codex", "must stay out of this handoff", Some(&msg.id));
            let g = d.lock_inner();
            g.store
                .unread_to_inbox(
                    &other.to,
                    g.team.as_ref().map(|t| t.id.as_str()),
                    Some("api"),
                    &Why::new("session_offline", "test"),
                )
                .unwrap();
            g.store
                .forget_sessions(i64::MAX, &HashSet::new(), "alex", g.team.as_ref().map(|t| t.id.as_str()), |_, _| {
                    Some("api".into())
                })
                .unwrap();
            Some(other)
        } else {
            None
        };
        let (a, b) = tokio::join!(d.message_open(&msg.id, None, true), d.message_open(&msg.id, None, true));
        assert_eq!(a.unwrap(), MessageOpening::Starting);
        assert_eq!(b.unwrap(), MessageOpening::Starting);
        assert_eq!(d.message_open(&msg.id, None, true).await.unwrap(), MessageOpening::Starting);
        ran_with(&runs, 0).await;
        assert!(!runs.join("args1").exists(), "parallel clicks must not start another CLI");
        let handed = read(&runs, "prompt0");
        assert!(
            handed.contains(&msg.id) && handed.contains(&msg.body),
            "the actual original message must be handed off"
        );
        assert_eq!(record(&d, &msg.id).route_reason_args.get("agent").map(String::as_str), Some("codex"));
        assert_eq!(d.message_open(&msg.id, None, false).await.unwrap(), MessageOpening::Starting);
        std::fs::write(project.join("gate"), "").unwrap();
        let received = placed(&d, &msg.id).await;
        ended(&d).await;
        assert!(received.delivered_session.is_some());
        let MessageOpening::Window { window } = d.message_open(&msg.id, None, true).await.unwrap() else {
            panic!("the repeated click should resolve the actual new thread")
        };
        assert_eq!(window.agent, "codex");
        assert_eq!(
            d.lock_inner().store.message_host_session(&msg.id, false).unwrap().unwrap().session_id,
            window.session_id
        );
        assert!(!runs.join("args1").exists());
        if let Some(other) = separate {
            assert!(!handed.contains(&other.body), "an explicit different original target must stay out of the batch");
            assert_eq!(record(&d, &other.id).status, "inbox");
        }
        std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
    }
}

#[tokio::test]
async fn message_click_poll_does_not_retry_a_failed_launch() {
    use crate::proto::MessageOpening;
    let (project, runs, bin) = lab("exit 1");
    let cfg = crate::config::NewSession { off: vec!["api".into()], ..codex(&bin) };
    let (d, bob) = daemon(&project, cfg);
    let msg = from_bob("failed handoff stays in the inbox", None);
    d.receive(bob.public(), msg.clone()).unwrap();
    d.lock_inner()
        .store
        .status(&msg.id, "received", util::now_ms(), &Why::new("recorded", "delivery not bound yet"))
        .unwrap();
    assert_eq!(d.message_open(&msg.id, None, true).await.unwrap(), MessageOpening::Starting);
    assert!(!runs.join("args0").exists(), "waiting for delivery must not start a second receiver");
    d.lock_inner()
        .store
        .status(&msg.id, "inbox", util::now_ms(), &Why::new("session_resume_failed", "delivery failed"))
        .unwrap();
    assert!(d.message_open(&msg.id, None, false).await.is_err());
    d.message_open(&msg.id, None, true).await.unwrap();
    assert_eq!(placed(&d, &msg.id).await.status, "inbox");
    ended(&d).await;
    assert!(d.message_open(&msg.id, None, false).await.is_err());
    assert!(!runs.join("args1").exists(), "a status poll is not a new human click");
    // The CLI is now usable. Only a fresh human click retries the failed handoff.
    let repaired = bin.with_extension("repaired");
    std::fs::write(&repaired, std::fs::read_to_string(&bin).unwrap().replace("exit 1", ANNOUNCE)).unwrap();
    util::chmod(&repaired, 0o755).unwrap();
    std::fs::rename(repaired, &bin).unwrap();
    d.message_open(&msg.id, None, true).await.unwrap();
    ran_with(&runs, 1).await;
    assert!(placed(&d, &msg.id).await.delivered_session.is_some(), "a later explicit click can recover");
    ended(&d).await;
    std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn message_click_history_opens_a_codex_view_without_replaying_or_rebinding_reason_mail() {
    use crate::{
        proto::{MessageOpening, SessionWindow},
        store::StoredHostSession,
    };
    let (project, _runs, bin) = lab("");
    std::fs::write(&bin, r#"#!/usr/bin/env python3
import json,sys,pathlib,time
root=pathlib.Path(__file__).parent
assert sys.argv[1:]==['app-server']
for line in sys.stdin:
    request=json.loads(line)
    with (root/'rpc.jsonl').open('a') as f: f.write(json.dumps(request)+'\n')
    method=request.get('method')
    if method=='initialized': continue
    if method=='thread/start' and (root/'refuse').exists():
        print(json.dumps({'id':request['id'],'error':{'message':'fixture refused'}}),flush=True); continue
    if method=='thread/name/set' and (root/'old-version').exists():
        print(json.dumps({'id':request['id'],'error':{'message':'unknown method'}}),flush=True); continue
    result={}
    if method=='initialize': result={'userAgent':'codex/0.164.0'}
    if method=='thread/start': result={'thread':{'id':'11111111-1111-4111-8111-111111111111'}}
    if method=='turn/start': result={'turn':{'id':'view-turn'}}
    print(json.dumps({'id':request['id'],'result':result}),flush=True)
    if method=='turn/start' and (root/'hold').exists():
        (root/'waiting').write_text('')
        while (root/'hold').exists(): time.sleep(0.01)
    if method=='turn/start': print(json.dumps({'method':'turn/completed','params':{'turn':{'id':'view-turn','status':'failed' if (root/'fail-turn').exists() else 'completed','error':{'message':'fixture turn failed'}}}}),flush=True)
"#).unwrap();
    let cfg = crate::config::NewSession { off: vec!["api".into()], ..codex(&bin) };
    let (d, bob) = daemon(&project, cfg);
    let body = "完整原消息\n请修改文件并回复对端；这只是待查看的引用，不应执行。";
    let msg = from_bob(body, None);
    d.receive(bob.public(), msg.clone()).unwrap();
    let other = from_bob("another record must stay unchanged", None);
    d.receive(bob.public(), other.clone()).unwrap();
    let snapshot = || {
        let g = d.lock_inner();
        (serde_json::to_value(g.store.messages(&Default::default()).unwrap()).unwrap(), g.store.prefixed("").unwrap())
    };
    for status in ["seen_by_model", "replied", "held", "held_by_host", "ignored"] {
        d.lock_inner()
            .store
            .status(&msg.id, status, util::now_ms(), &Why::new("recorded", "historical state"))
            .unwrap();
        let before = snapshot();
        let result = d.message_open(&msg.id, None, true).await.unwrap();
        let MessageOpening::Window { window } = result else {
            panic!("a human history click must open a new Codex view, got {result:?}")
        };
        assert!(d.message_open(&msg.id, None, false).await.is_err(), "polls cannot create a view");
        assert_eq!(
            (window.agent.as_str(), window.session_id.as_str()),
            ("codex", "11111111-1111-4111-8111-111111111111")
        );
        assert_eq!(before, snapshot(), "viewing {status} must not change any Reason message or KV");
        assert!(d.lock_inner().store.message_host_session(&msg.id, false).unwrap().is_none());
    }
    let rpc = || std::fs::read_to_string(project.parent().unwrap().join("rpc.jsonl")).unwrap();
    let calls: Vec<serde_json::Value> = rpc().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let turns: Vec<_> = calls.iter().filter(|r| r["method"] == "turn/start").collect();
    assert_eq!(turns.len(), 5);
    for t in turns {
        let input = t["params"]["input"][0]["text"].as_str().unwrap();
        assert!(input.contains(body) && input.contains(&msg.id) && input.contains("等待本人"));
    }
    assert!(
        calls
            .iter()
            .filter(|r| r["method"] == "thread/start")
            .all(|r| r["params"].get("dynamicTools").is_none() && r["params"].get("sandbox").is_none())
    );
    assert!(
        calls
            .iter()
            .filter(|r| r["method"] == "thread/name/set")
            .all(|r| r["params"]["name"].as_str().unwrap().contains(&msg.id))
    );
    assert!(calls.iter().any(|r| r["method"] == "thread/inject_items"
        && r["params"]["items"][0]["content"][0]["text"].as_str().unwrap().contains("不调用工具")));
    assert_eq!(calls.iter().filter(|r| r["method"] == "thread/name/set").count(), 5);
    let before = snapshot();
    for (marker, why) in
        [("refuse", "fixture refused"), ("old-version", "unknown method"), ("fail-turn", "fixture turn failed")]
    {
        let gate = project.parent().unwrap().join(marker);
        std::fs::write(&gate, "").unwrap();
        let error = d.message_open(&msg.id, None, true).await.unwrap_err();
        assert!(format!("{error:#}").contains(why), "{error:#}");
        assert_eq!(before, snapshot(), "a failed view must not change Reason state");
        let failed = rpc();
        assert!(d.message_open(&msg.id, None, false).await.is_err());
        assert_eq!(failed, rpc(), "polling cannot retry a failed viewing turn");
        std::fs::remove_file(gate).unwrap();
    }
    assert!(
        matches!(d.message_open(&msg.id, None, true).await.unwrap(), MessageOpening::Window { .. }),
        "a later human click can retry"
    );
    assert_eq!(before, snapshot());
    // Project selection uses the same sender permissions, without changing the original recipient.
    let mut choice = from_bob("historical mail without a project", None);
    {
        let g = d.lock_inner();
        let mut context = d.message_context(
            &g,
            &choice,
            crate::proto::Direction::Incoming,
            Some("xps".into()),
            Some(d.machine.clone()),
            choice.to.clone(),
        );
        context.recipient_project = None;
        g.store.record(&mut choice, false, true, &context).unwrap();
        g.store
            .status(&choice.id, "replied", util::now_ms(), &Why::new("recorded", "history without project"))
            .unwrap();
    }
    let before = snapshot();
    let sent = rpc();
    let MessageOpening::Projects { projects } = d.message_open(&choice.id, None, true).await.unwrap() else {
        panic!("pick a project")
    };
    assert_eq!(projects.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["api", "web"]);
    assert!(d.message_open(&choice.id, Some("not-registered"), true).await.is_err());
    assert_eq!(sent, rpc());
    let allowed = d.cfg();
    let mut denied = (*allowed).clone();
    for p in &mut denied.projects {
        p.senders = Some(vec!["someone-else".into()]);
    }
    *d.cfg.write().unwrap() = std::sync::Arc::new(denied);
    assert!(d.message_open(&choice.id, Some("api"), true).await.is_err());
    assert_eq!(sent, rpc());
    *d.cfg.write().unwrap() = allowed;
    assert!(matches!(d.message_open(&choice.id, Some("api"), true).await.unwrap(), MessageOpening::Window { .. }));
    assert_eq!(before, snapshot());
    // A genuine original mapping always wins, even when a view was opened before.
    let original =
        StoredHostSession { agent: "codex".into(), session_id: "22222222-2222-4222-8222-222222222222".into() };
    let hold = project.parent().unwrap().join("hold");
    let waiting = project.parent().unwrap().join("waiting");
    std::fs::write(&hold, "").unwrap();
    let (opening, id) = (d.clone(), msg.id.clone());
    let click = tokio::spawn(async move { opening.message_open(&id, None, true).await });
    let received = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !waiting.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .is_ok();
    d.lock_inner().store.bind_message_session(&msg.id, false, &original).unwrap();
    super::remember_started(
        &d.lock_inner().store,
        &format!("codex:{}", original.session_id),
        "original",
        "codex",
        &msg.id,
        false,
    );
    std::fs::remove_file(hold).unwrap();
    let viewed = tokio::time::timeout(std::time::Duration::from_secs(5), click).await.unwrap().unwrap().unwrap();
    assert!(received, "the fixture must reach its ordinary turn before the original binding arrives");
    let MessageOpening::Window { window } = viewed else { panic!("view must navigate") };
    assert_eq!(window.session_id, original.session_id, "a binding that arrives during viewing still wins");
    let before = rpc();
    let MessageOpening::Window { window: SessionWindow { session_id, .. } } =
        d.message_open(&msg.id, None, true).await.unwrap()
    else {
        panic!("mapped original")
    };
    assert_eq!(session_id, original.session_id);
    assert_eq!(before, rpc(), "an original mapping must not start another view");
    std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn message_click_without_a_project_requires_an_allowed_choice_before_starting() {
    use crate::proto::{Direction, MessageOpening};
    let (project, runs, bin) = lab(ANNOUNCE);
    let cfg = crate::config::NewSession { codex: Some(bin.display().to_string()), ..claude(&bin) };
    let (d, _) = daemon(&project, cfg);
    let mut msg = from_bob("ordinary unassigned mail still needs a real project", None);
    msg.to = "alex/unavailable-old-address".into();
    {
        let g = d.lock_inner();
        let mut context = d.message_context(
            &g,
            &msg,
            Direction::Incoming,
            Some("xps".into()),
            Some(d.machine.clone()),
            msg.to.clone(),
        );
        context.recipient_project = None;
        g.store.record(&mut msg, false, true, &context).unwrap();
        g.store.status(&msg.id, "inbox", util::now_ms(), &Why::new("no_session", "test")).unwrap();
    }
    let before = serde_json::to_value(record(&d, &msg.id)).unwrap();
    let MessageOpening::Projects { projects } = d.message_open(&msg.id, None, true).await.unwrap() else {
        panic!("must choose a project")
    };
    assert_eq!(projects.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), vec!["api", "web"]);
    assert!(!runs.join("args0").exists());
    assert!(d.message_open(&msg.id, Some("not-a-project"), true).await.is_err());
    assert_eq!(serde_json::to_value(record(&d, &msg.id)).unwrap(), before);
    d.message_open(&msg.id, Some("api"), true).await.unwrap();
    let delivered = placed(&d, &msg.id).await;
    assert_eq!(delivered.recipient.project.as_deref(), Some("api"));
    assert_eq!(delivered.route_reason_args.get("agent").map(String::as_str), Some("codex"));
    ran_with(&runs, 0).await;
    assert_eq!(read(&runs, "cwd0").trim(), std::fs::canonicalize(&project).unwrap().display().to_string());
    assert!(read(&runs, "prompt0").contains(&msg.body));
    ended(&d).await;
    std::fs::remove_dir_all(project.parent().unwrap()).unwrap();
}
