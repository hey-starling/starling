use super::*;
use crate::{
    config::Config,
    feishu::tests::{binding, message_response, server, token_response},
    proto::{Direction, Message, MessageFilter, Request},
    util,
};

fn ready_binding() -> Feishu {
    Feishu { ready: true, ..binding() }
}

fn daemon(feishu: Option<Feishu>) -> Arc<Daemon> {
    let d = super::super::test_daemon(Config { person: Some("alex".into()), feishu, ..Default::default() });
    super::super::test_team(&d);
    let team = d.team_id().unwrap();
    d.lock_inner().store.attention_messages(&team, &d.person, &d.machine).unwrap();
    Arc::new(d)
}

fn seed(d: &Daemon, id: &str, status: &str, notify: bool) -> Message {
    let mut msg = Message {
        id: id.into(),
        notify,
        sent_at: util::now_ms(),
        from_agent: Some("codex".into()),
        ..Message::plain("bob/api", d.addr("api"), "Approve the production deploy?")
    };
    let g = d.lock_inner();
    let context =
        d.message_context(&g, &msg, Direction::Incoming, Some("xps".into()), Some(d.machine.clone()), msg.to.clone());
    g.store.record(&mut msg, status == "held", true, &context).unwrap();
    g.store.status(id, status, util::now_ms(), &Why::new("no_session", "waiting for the person")).unwrap();
    msg
}

async fn listed(d: &Arc<Daemon>, inbox: bool) -> Vec<MessageRecord> {
    serde_json::from_value(
        d.handle(0, Request::Messages { filter: MessageFilter { inbox, ..Default::default() } }).await.unwrap(),
    )
    .unwrap()
}

/// The pre-send assertions use the existing display APIs: reverting the channel filter makes this fail before any
/// provider request is made, rather than because a new receipt type is absent.
#[tokio::test]
async fn an_explicit_notification_waits_for_feishu_without_popping_up_locally() {
    let d = daemon(Some(ready_binding()));
    let msg = seed(&d, "01FEISHUWAIT", "inbox", true);
    let (shown, _) = d.notify(&msg, &d.lock_inner());
    assert!(!shown, "waiting for Feishu is not evidence that a notification was shown");
    assert!(listed(&d, true).await.is_empty(), "do not create a second local pending item before Feishu answers");
    assert!(d.attention().unwrap().items.is_empty(), "the island must not flash before Feishu answers");
    assert!(d.banners(Some(true), &[]).unwrap().is_empty(), "do not queue a duplicate local banner");
    let history = listed(&d, false).await;
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].message.id, msg.id);
    assert_eq!(history[0].status, "inbox", "the underlying request is not approved or answered");
    assert!(history[0].read_at.is_none());
}

#[tokio::test]
async fn feishu_success_finishes_only_the_notification_and_failure_falls_back() {
    for (id, response, success) in [
        ("01FEISHUOK", (200, message_response()), true),
        ("01FEISHUFAIL", (400, json!({"code":999,"msg":"fixture refused"})), false),
    ] {
        let (client, served) = server(vec![(200, token_response()), response]).await;
        let mut raw = super::super::test_daemon(Config {
            person: Some("alex".into()),
            feishu: Some(ready_binding()),
            ..Default::default()
        });
        raw.feishu_client = client;
        super::super::test_team(&raw);
        let d = Arc::new(raw);
        let team = d.team_id().unwrap();
        d.lock_inner().store.attention_messages(&team, &d.person, &d.machine).unwrap();
        let msg = seed(&d, id, "inbox", true);
        let loop_task = tokio::spawn(d.clone().feishu_loop());
        tokio::time::timeout(Duration::from_secs(30), async {
            while d.lock_inner().store.notification_channel(id).unwrap().is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the provider response must choose a channel");
        loop_task.abort();
        let _ = loop_task.await;
        let requests = served.await.unwrap();
        assert_eq!(requests.len(), 2, "one token request and one real notification send");
        let history = listed(&d, false).await;
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].status, "inbox");
        assert!(history[0].read_at.is_none());
        assert!(history[0].message.approval.is_none());
        assert_eq!(listed(&d, true).await.is_empty(), success);
        assert_eq!(d.attention().unwrap().items.is_empty(), success);
        assert_eq!(
            history[0].timeline.last().unwrap().evidence_kind.as_deref(),
            Some(if success { "feishu_notified" } else { "feishu_failed" })
        );
        let notice = d.feishu_notices().unwrap().into_iter().find(|n| n.message_id == msg.id).unwrap();
        // Loss of the loop's in-memory attempts cannot produce another send after either durable outcome.
        *d.feishu.lock().unwrap() = State::default();
        assert!(!d.feishu_notice_needed(&notice).unwrap());
    }
}

#[tokio::test]
async fn an_unconfigured_notification_uses_peerly_and_later_setup_does_not_resend_it() {
    let d = daemon(None);
    let msg = seed(&d, "01LOCALFIRST", "inbox", true);
    let _ = d.notify(&msg, &d.lock_inner());
    assert_eq!(d.lock_inner().store.notification_channel(&msg.id).unwrap(), Some(NotificationChannel::Peerly));
    assert_eq!(listed(&d, true).await.len(), 1);
    assert_eq!(d.attention().unwrap().items.len(), 1);
    let mut cfg = (*d.cfg()).clone();
    cfg.feishu = Some(ready_binding());
    *d.cfg.write().unwrap() = Arc::new(cfg);
    let notice = d.feishu_notices().unwrap().into_iter().find(|n| n.message_id == msg.id).unwrap();
    assert!(!d.feishu_notice_needed(&notice).unwrap());
    assert_eq!(listed(&d, true).await.len(), 1);
}

#[tokio::test]
async fn a_sent_notification_keeps_approval_pending_and_unbinding_restores_its_local_entry() {
    let binding = ready_binding();
    let d = daemon(Some(binding.clone()));
    let msg = seed(&d, "01PENDINGAPPROVAL", "held", true);
    let notice = d.feishu_notices().unwrap().into_iter().find(|n| n.message_id == msg.id).unwrap();
    d.finish_feishu_notice(&notice, &binding, true).unwrap();
    assert!(d.attention().unwrap().items.is_empty());
    {
        let g = d.lock_inner();
        let record = g.store.record_by_id(&msg.id).unwrap().unwrap();
        assert_eq!(record.status, "held");
        assert!(record.read_at.is_none());
        assert!(g.store.held().unwrap().iter().any(|m| m.id == msg.id), "notification success is not approval");
    }
    let mut cfg = (*d.cfg()).clone();
    cfg.feishu = None;
    *d.cfg.write().unwrap() = Arc::new(cfg);
    d.refresh_local_notifications().unwrap();
    assert_eq!(d.attention().unwrap().items.len(), 1, "the old Feishu card no longer opens after unlinking");
    assert_eq!(d.lock_inner().store.record_by_id(&msg.id).unwrap().unwrap().status, "held");
}

#[tokio::test]
async fn ordinary_requests_are_not_hidden_by_explicit_notification_routing() {
    let d = daemon(Some(ready_binding()));
    let msg = seed(&d, "01ORDINARY", "inbox", false);
    seed(&d, "01ORDINARYHELD", "held", false);
    seed(&d, "01ORDINARYHOST", "held_by_host", false);
    assert_eq!(listed(&d, true).await.len(), 1);
    assert_eq!(d.attention().unwrap().items.len(), 3);
    assert!(
        d.feishu_notices().unwrap().is_empty(),
        "ordinary inbox/held messages without notify must not push to Feishu"
    );
    assert!(d.lock_inner().store.notification_channel(&msg.id).unwrap().is_none());
}

#[tokio::test]
async fn local_inbox_pagination_counts_visible_requests_after_hidden_notifications() {
    let d = daemon(Some(ready_binding()));
    for n in 0..3 {
        seed(&d, &format!("00VISIBLE{n}"), "inbox", false);
    }
    for n in 0..501 {
        seed(&d, &format!("99HIDDEN{n:03}"), "inbox", true);
    }
    let page: Vec<MessageRecord> = serde_json::from_value(
        d.handle(
            0,
            Request::Messages {
                filter: MessageFilter { inbox: true, limit: Some(1), offset: 1, ..Default::default() },
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(page.len(), 1, "hidden notifications must not consume the visible page's offset or limit");
    assert_eq!(page[0].message.id, "00VISIBLE1");
    assert_eq!(d.lock_inner().store.record_by_id("99HIDDEN500").unwrap().unwrap().status, "inbox");
}

#[test]
fn routing_an_explicit_notification_does_not_choose_peerly_before_feishu_can_send() {
    let d = daemon(Some(ready_binding()));
    let msg = seed(&d, "01ROUTINGNOTIFY", "routing", true);
    let g = d.lock_inner();
    assert!(d.defer_local_notification(&g, &msg.id).unwrap());
    assert!(g.store.notification_channel(&msg.id).unwrap().is_none());
    g.store.status(&msg.id, "inbox", util::now_ms(), &Why::new("no_session", "routing finished")).unwrap();
    drop(g);
    let notice = d.feishu_notices().unwrap().into_iter().find(|n| n.message_id == msg.id).unwrap();
    assert!(d.feishu_notice_needed(&notice).unwrap());
    assert!(d.attention().unwrap().items.is_empty());
}
