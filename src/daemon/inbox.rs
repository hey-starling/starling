//! Human decisions on the unassigned inbox: messages to a project here, with status `inbox` and no session, from a
//! teammate or from a session here.
use super::{Daemon, Inner};
use crate::{
    proto::*,
    store::{MessageRoute, Why},
    util,
};
use anyhow::{Result, anyhow, bail};
use std::sync::Arc;

impl Daemon {
    pub(super) fn inbox_record(&self, g: &Inner, id: &str) -> Result<MessageRecord> {
        let lang = self.lang();
        let r =
            g.store.record_by_id(id)?.ok_or_else(|| anyhow!("{}", lang.pick("找不到这条消息", "Message not found")))?;
        let local =
            r.sender.machine.as_deref() == Some(self.machine.as_str()) && r.sender.machine == r.recipient.machine;
        if (r.direction != Direction::Incoming && !local) || r.status != "inbox" || r.delivered_session.is_some() {
            bail!(
                "{}",
                lang.pick(
                    "这条消息已处理，或不在收件箱，请刷新后重试",
                    "This message was already handled or is no longer in the inbox; refresh and try again",
                )
            );
        }
        if r.sender.team != g.team.as_ref().map(|t| t.id.clone()) {
            bail!(
                "{}",
                lang.pick(
                    "这条消息属于之前的团队，不能在当前团队里处理",
                    "This message belongs to a previous team and cannot be handled here",
                )
            );
        }
        if r.recipient.person != self.person || r.recipient.machine.as_ref().is_some_and(|m| m != &self.machine) {
            bail!("{}", lang.pick("这条消息不属于本机收件箱", "This message does not belong to this machine's inbox"));
        }
        Ok(r)
    }

    pub(super) async fn inbox_assign(self: &Arc<Self>, id: &str, session: &str) -> Result<Recipient> {
        let lang = self.lang();
        let _action = self.inbox_actions.lock().await;
        let mut g = self.lock_inner();
        let r = self.inbox_record(&g, id)?;
        let key = g
            .live
            .iter()
            .find(|(_, l)| self.addr(&l.name) == session && l.reg.tier != Tier::None)
            .map(|(k, _)| k.clone())
            .ok_or_else(|| {
                anyhow!(
                    "{}",
                    lang.pick("这个会话已不在线，请重新选择", "This session is no longer online; choose another")
                )
            })?;
        let cfg = self.cfg();
        let project = cfg.project_of(&g.live[&key].reg.cwd, &g.live[&key].dirs);
        // A conversation with the desk goes to that session from now on: bound to it first, or nothing is handed.
        let bound = self.reception_assign(&g, id, &key)?;
        let assigned = g
            .store
            .route_message(
                id,
                &MessageRoute {
                    recipient_project: r.recipient.project.clone().or_else(|| project.map(|p| p.name())),
                    delivered_session: Some(session.into()),
                    selection: Some("manual".into()),
                    reason: Some(Why::new("manual", "用户从收件箱选择了这个会话")),
                },
            )
            .and_then(|_| {
                let why =
                    Why::new("assigned_by_person", "用户已选择接收会话，等待会话查收；尚无交付或模型已看到的证据");
                g.store.status(id, "assigned", util::now_ms(), &why)
            });
        if let Err(e) = assigned {
            if let Some(b) = &bound {
                self.reception_unassign(&g, b);
            }
            return Err(e);
        }
        let sender = r.sender.person.clone();
        let mut msg = r.message;
        msg.to = session.into();
        // The person's own choice (`manual`): it wakes the session as its sender asked (`effective_wake`).
        let (state, note) = self.hand(&mut g, &key, &msg);
        // What else of that conversation waits here goes with it.
        for more in bound.map(|b| b.more).unwrap_or_default() {
            let why = Why::new("assigned_thread", format!("more in the conversation the person gave {session}"))
                .with("session", session);
            g.store.route_message(
                &more.id,
                &MessageRoute {
                    recipient_project: r.recipient.project.clone(),
                    delivered_session: Some(session.into()),
                    selection: Some("thread".into()),
                    reason: Some(why.clone()),
                },
            )?;
            g.store.status(&more.id, "assigned", util::now_ms(), &why)?;
            self.hand(&mut g, &key, &Message { to: session.into(), ..more });
        }
        // What its sender sent on in that exchange, waiting beside it (`inbox_thread`), goes with it, oldest first.
        let waiting =
            MessageFilter { inbox: true, person: Some(sender.clone()), limit: Some(500), ..Default::default() };
        let mut waiting = g.store.messages(&waiting)?;
        waiting.reverse();
        for later in waiting {
            if later.sender.person != sender || later.message.id == id || !self.follows(&g, &later.message, id)? {
                continue;
            }
            let why = Why::new("assigned_thread", format!("more in the exchange the person gave {session}"))
                .with("session", session);
            g.store.route_message(
                &later.message.id,
                &MessageRoute {
                    recipient_project: later.recipient.project.clone(),
                    delivered_session: Some(session.into()),
                    selection: Some("thread".into()),
                    reason: Some(why.clone()),
                },
            )?;
            g.store.status(&later.message.id, "assigned", util::now_ms(), &why)?;
            let mut more = later.message;
            more.to = session.into();
            self.hand(&mut g, &key, &more);
        }
        drop(g);
        self.arrived.notify_waiters();
        Ok(Recipient {
            address: session.into(),
            state,
            note,
            expect: None,
            no_reply: false,
            delivered_session: Some(session.into()),
        })
    }

    /// Starts a session of the message's project for it (`start_by_person`), the person's other way to hand it to one.
    /// The exchange's first message waiting in the inbox goes first, and what its sender sent on in it after: a session
    /// given only the later ones wouldn't know how the exchange began.
    #[cfg(all(test, unix))] // The tests that start fake agents are.
    pub(super) async fn inbox_start(self: &Arc<Self>, id: &str) -> Result<()> {
        self.inbox_start_in(id, None).await
    }

    /// `inbox_start`, in `project` when its person picked one (`Request::InboxStart::project`): for a conversation with
    /// the desk whose project isn't chosen yet, checked to be one its sender may have it go to (`desk_candidates`), and
    /// chosen for it; picking it grants nothing more than that. None for one without a project: they are to pick one.
    pub(super) async fn inbox_start_in(self: &Arc<Self>, id: &str, project: Option<&str>) -> Result<()> {
        let _action = self.inbox_actions.lock().await;
        self.inbox_start_locked(&mut self.lock_inner(), id, project, None)?;
        self.arrived.notify_waiters();
        Ok(())
    }

    pub(super) fn inbox_start_locked(
        self: &Arc<Self>,
        g: &mut Inner,
        id: &str,
        project: Option<&str>,
        only: Option<super::spawn::Agent>,
    ) -> Result<()> {
        let mut r = self.inbox_record(g, id)?;
        // A conversation with the desk: its reception, resumed or started (`reception_by_person`), with all of it, in the
        // project picked for it when it had none.
        if let Some(conv) = self.inbox_conversation_any(g, id) {
            let conv = self.in_picked_project(g, conv, project, only)?;
            let msgs = self.conversation_inbox(g, &conv.id);
            let because = r.route_reason_code.clone().unwrap_or_else(|| "no_session".into());
            self.reception_by_person(g, &conv, msgs, &because, only)?;
            return Ok(());
        }
        let lang = self.lang();
        if r.recipient.project.is_none() {
            let picked = project.ok_or_else(|| anyhow!("{}", lang.pick("请先选项目", "Pick a project first")))?;
            let allowed = self.inbox_picks_as(g, id, only).unwrap_or_default();
            anyhow::ensure!(
                allowed.iter().any(|p| p.name == picked),
                "{}",
                lang.pick(
                    format!("{picked} 不是这位发送者可以交给的项目，或本机无法启动所选 Agent"),
                    format!("{picked} is not available for this sender, or its agent cannot be started here"),
                )
            );
            // The normal start below persists the selected project together with routing; a rejected choice writes nothing.
            r.recipient.project = Some(picked.into());
        }
        let project_name = r.recipient.project.clone().ok_or_else(|| {
            anyhow!(
                "{}",
                lang.pick(
                    "这条消息不属于本机的哪个项目，没法新开会话",
                    "This message does not belong to a local project"
                )
            )
        })?;
        let chosen = self.person_start(g, &r.message, &project_name).map(|start| start.agent);
        let first = self.before(g, &r.message)?.into_iter().rev().find(|up| {
            up.sender.person == r.sender.person
                && up.recipient.project.as_deref() == Some(project_name.as_str())
                && self.inbox_record(g, &up.message.id).is_ok()
                && self.person_start(g, &up.message, &project_name).map(|start| start.agent) == chosen
        });
        if let Some(first) = first {
            r = first;
        }
        if let Some(picked) = project
            && r.recipient.project.as_deref() != Some(picked)
        {
            bail!(
                "{}",
                lang.pick(
                    format!("这条消息不属于 {picked}，没法在那里新开会话"),
                    format!("This message does not belong to {picked}"),
                )
            );
        }
        let project = r.recipient.project.clone().ok_or_else(|| {
            anyhow!(
                "{}",
                lang.pick(
                    "这条消息不属于本机的哪个项目，没法新开会话",
                    "This message does not belong to a local project"
                )
            )
        })?;
        let because = r.route_reason_code.clone().unwrap_or_else(|| "no_session".into());
        let waiting = MessageFilter {
            inbox: true,
            person: Some(r.sender.person.clone()),
            limit: Some(500),
            ..Default::default()
        };
        let mut waiting = g.store.messages(&waiting)?;
        waiting.reverse();
        let mut msgs = vec![r.message.clone()];
        for later in waiting {
            if later.sender.person == r.sender.person
                && later.message.id != r.message.id
                && later.recipient.project.as_deref() == Some(project.as_str())
                && self.person_start(g, &later.message, &project).map(|start| start.agent) == chosen
                && self.follows(g, &later.message, &r.message.id)?
            {
                msgs.push(later.message);
            }
        }
        self.start_by_person(g, msgs, &project, &because, only)?;
        Ok(())
    }

    pub(super) async fn inbox_reply(self: &Arc<Self>, id: &str, body: &str) -> Result<SendResult> {
        let lang = self.lang();
        let _action = self.inbox_actions.lock().await;
        let r = self.inbox_record(&self.lock_inner(), id)?;
        if is_group(&r.message.from) || !r.message.from.contains('/') {
            bail!("{}", lang.pick("这条消息没有可回复的会话地址", "This message has no replyable session address"));
        }
        let to = match &r.sender.machine {
            Some(machine) => format!("{}@{machine}", r.message.from),
            None => r.message.from.clone(),
        };
        let from = self.terminal().await;
        // `send` records it as the person's answer to what waited in the inbox (`person_reply`).
        let sent = self.send(from, &to, body, Some(id.into()), true, false, None, Vec::new()).await?;
        if sent.recipients.iter().all(|r| r.state == "refused") {
            bail!(
                "{}",
                lang.pick(
                    "回复被拒绝，消息仍保留在收件箱；可在消息页查看原因",
                    "Reply was refused; the message remains in your inbox",
                )
            );
        }
        Ok(sent)
    }

    pub(super) async fn inbox_ignore(&self, id: &str) -> Result<()> {
        let _action = self.inbox_actions.lock().await;
        let g = self.lock_inner();
        self.inbox_record(&g, id)?;
        g.store.status(id, "ignored", util::now_ms(), &Why::new("ignored_by_person", "用户忽略了这条收件箱消息"))?;
        self.reception_ignored(&g, id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, git::GitInfo};
    fn reg(key: &str, name: &str) -> SessionReg {
        SessionReg { agent: "cli".into(), name: Some(name.into()), ..SessionReg::at(key, "/work/api") }
    }
    fn seed(d: &Daemon, id: &str, from: &str) {
        let mut msg = Message {
            id: id.into(),
            from_agent: Some("cli".into()),
            from_repo: Some("source".into()),
            sent_at: util::now_ms(),
            ..Message::plain(from, d.addr("api"), "测试来信")
        };
        let g = d.inner.lock().unwrap();
        let context = d.message_context(
            &g,
            &msg,
            Direction::Incoming,
            Some(d.machine.clone()),
            Some(d.machine.clone()),
            msg.to.clone(),
        );
        g.store.record(&mut msg, false, false, &context).unwrap();
        g.store
            .route_message(id, &MessageRoute { recipient_project: Some("api".into()), ..Default::default() })
            .unwrap();
        g.store.status(id, "inbox", util::now_ms(), &Why::new("no_session", "no active session")).unwrap();
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn manual_assignment_and_ignore_compete_atomically_with_automatic_routing() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        let manual = d.register(None, reg("cli:manual", "manual"), GitInfo::default()).unwrap().address;
        let automatic = d.register(None, reg("cli:automatic", "automatic"), GitInfo::default()).unwrap().address;
        for ignore in [false, true] {
            for i in 0..32 {
                let id = format!("race-{ignore}-{i}");
                seed(&d, &id, "bob/peer");
                let ready = Arc::new(std::sync::Barrier::new(2));
                let (other, message, address, gate) = (d.clone(), id.clone(), automatic.clone(), ready.clone());
                let routed = tokio::task::spawn_blocking(move || {
                    gate.wait();
                    let g = other.inner.lock().unwrap();
                    let r = g.store.record_by_id(&message).unwrap().unwrap();
                    if r.status != "inbox" || r.delivered_session.is_some() {
                        return false;
                    }
                    g.store
                        .route_message(
                            &message,
                            &MessageRoute {
                                delivered_session: Some(address),
                                selection: Some("automatic".into()),
                                ..Default::default()
                            },
                        )
                        .unwrap();
                    let why = Why::new("only_session", "automatic routing won the race");
                    g.store.status(&message, "assigned", util::now_ms(), &why).unwrap();
                    true
                });
                ready.wait();
                let result =
                    if ignore { d.inbox_ignore(&id).await } else { d.inbox_assign(&id, &manual).await.map(|_| ()) };
                let auto_won = routed.await.unwrap();
                assert_ne!(auto_won, result.is_ok(), "only one decision may consume an inbox record");
                let r = d.inner.lock().unwrap().store.record_by_id(&id).unwrap().unwrap();
                if auto_won {
                    assert_eq!(r.delivered_session.as_deref(), Some(automatic.as_str()));
                    assert_eq!(r.selection.as_deref(), Some("automatic"));
                } else if ignore {
                    assert_eq!(r.status, "ignored");
                    assert!(r.delivered_session.is_none());
                } else {
                    assert_eq!(r.delivered_session.as_deref(), Some(manual.as_str()));
                    assert_eq!(r.selection.as_deref(), Some("manual"));
                }
            }
        }
    }

    #[tokio::test]
    async fn manual_assignment_updates_history_and_the_existing_mailbox_once() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        let target = d.register(None, reg("cli:target", "target"), GitInfo::default()).unwrap();
        seed(&d, "route", "bob/peer");
        assert!(d.inbox_assign("route", "bob/remote").await.is_err());
        let result = d
            .handle(0, Request::InboxAssign { message_id: "route".into(), session: target.address.clone() })
            .await
            .unwrap();
        assert_eq!(result["state"], "queued");
        assert!(d.inbox_assign("route", &target.address).await.is_err());
        assert!(d.inbox_ignore("route").await.is_err());
        let g = d.inner.lock().unwrap();
        let r = g.store.record_by_id("route").unwrap().unwrap();
        assert_eq!(r.status, "assigned");
        assert_eq!(r.requested_recipient, d.addr("api"));
        assert_eq!(r.delivered_session, Some(target.address.clone()));
        assert_eq!(r.selection.as_deref(), Some("manual"));
        assert!(r.selection_reason.unwrap().contains("用户"));
        assert_eq!(r.delivery_method.as_deref(), Some("pull"));
        assert_eq!(g.store.unread(&target.address).unwrap().len(), 1);
    }
    #[tokio::test]
    async fn ignore_only_changes_status_and_keeps_the_message() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        seed(&d, "ignore", "bob/peer");
        d.handle(0, Request::InboxIgnore { message_id: "ignore".into() }).await.unwrap();
        assert!(d.inbox_ignore("ignore").await.is_err());
        let g = d.inner.lock().unwrap();
        let r = g.store.record_by_id("ignore").unwrap().unwrap();
        assert_eq!(r.status, "ignored");
        assert_eq!(r.message.body, "测试来信");
        assert!(r.delivered_session.is_none());
        assert_eq!(r.timeline.last().unwrap().status, "ignored");
        assert!(g.store.unread(&d.addr("api")).unwrap().is_empty());
        assert_eq!(g.store.thread("ignore").unwrap().len(), 1);
    }
    #[tokio::test]
    async fn a_human_reply_keeps_the_thread_and_duplicate_actions_are_rejected() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        let peer = d.register(None, reg("cli:peer", "peer"), GitInfo::default()).unwrap();
        seed(&d, "question", &peer.address);
        let (a, b) = tokio::join!(d.inbox_reply("question", "我来回复"), d.inbox_reply("question", "重复回复"));
        assert!(a.is_ok());
        assert!(b.is_err());
        let sent = a.unwrap();
        let g = d.inner.lock().unwrap();
        let reply = g.store.record_by_id(&sent.ids[0]).unwrap().unwrap();
        assert_eq!(reply.message.from, d.addr("terminal"));
        assert_eq!(reply.message.reply_to.as_deref(), Some("question"));
        assert_eq!(reply.root_id, "question");
        assert_eq!(reply.direction, Direction::Outgoing);
        assert_eq!(g.store.record_by_id("question").unwrap().unwrap().status, "replied");
        assert_eq!(g.store.thread("question").unwrap().len(), 2);
    }
    /// A daemon for `key`'s machine in `team`, with the project `/work/<project>`.
    fn on_machine(key: &iroh::SecretKey, team: &crate::network::team::TeamState, project: &str) -> Arc<Daemon> {
        let inbox = std::env::temp_dir().join(format!("reason-network-inbox-{}", ulid::Ulid::generate()));
        let store = crate::store::Store::open(std::path::Path::new(":memory:"), inbox).unwrap();
        store.set("team", &serde_json::to_string(team).unwrap()).unwrap();
        let project = crate::config::Project::at(format!("/work/{project}"));
        Arc::new(Daemon::with(Config { projects: vec![project], ..Config::default() }, store, key.clone()).unwrap())
    }

    #[tokio::test]
    async fn a_direct_reply_joins_the_thread_on_both_machines_and_a_forged_one_does_not() {
        use iroh::SecretKey;
        let (alice, bob, carol, laptop) =
            (SecretKey::generate(), SecretKey::generate(), SecretKey::generate(), SecretKey::generate());
        let mut team = crate::network::team::TeamState::found("acme", "alice", "studio", &alice);
        team.put_member(&alice, bob.public(), "bob", "xps", true);
        team.put_member(&alice, carol.public(), "carol", "pad", true);
        team.put_member(&alice, laptop.public(), "alice", "laptop", true);
        let (a, b) = (on_machine(&alice, &team, "quiet"), on_machine(&bob, &team, "spring"));
        let session = |key: &str, name: &str| SessionReg { cwd: "/work/spring".into(), ..reg(key, name) };
        let asker = b.register(None, session("cli:asker", "spring-worker"), GitInfo::default()).unwrap();
        let other = b.register(None, session("cli:other", "other-worker"), GitInfo::default()).unwrap();
        // bob's session asks alice's project quiet, which has no session: alice's inbox.
        let mut question = Message {
            from_agent: Some("cli".into()),
            from_project: Some("spring".into()),
            sent_at: util::now_ms(),
            ..Message::plain(asker.address.clone(), "alice/quiet", "能看下吗")
        };
        {
            let g = b.inner.lock().unwrap();
            let context = b.message_context(
                &g,
                &question,
                Direction::Outgoing,
                Some(b.machine.clone()),
                Some(a.machine.clone()),
                question.to.clone(),
            );
            g.store.record(&mut question, false, false, &context).unwrap();
            g.store.outbox_add(&alice.public().to_string(), &question).unwrap();
        }
        let (state, note) = a.receive(bob.public(), question.clone()).unwrap();
        assert_eq!(state, "inbox");
        b.outbox_done(&question.id, &state, &note);
        // alice answers from the GUI as herself, as `inbox_reply` records it for bob's machine (a test has no network).
        let mut reply = Message {
            id: ulid::Ulid::generate().to_string(),
            from: a.addr("terminal"),
            from_project: None,
            to: asker.address.clone(),
            reply_to: Some(question.id.clone()),
            body: "我来回复".into(),
            sent_at: question.sent_at + 1,
            ..question.clone()
        };
        {
            let g = a.inner.lock().unwrap();
            let to = format!("{}@{}", asker.address, b.machine);
            let context = a.message_context(
                &g,
                &reply,
                Direction::Outgoing,
                Some(a.machine.clone()),
                Some(b.machine.clone()),
                to,
            );
            g.store.record(&mut reply, false, false, &context).unwrap();
            g.store.note_reply(&reply.id).unwrap();
            g.store.person_reply(&reply.id, &question.id, &a.person).unwrap();
        }
        // Only alice, as herself, from the machine asked, to the session that asked, joins its thread.
        let forged = |from: &str, to: &str| Message {
            id: ulid::Ulid::generate().to_string(),
            from: from.into(),
            to: to.into(),
            ..reply.clone()
        };
        for (machine, m) in [
            (carol.public(), forged("carol/terminal", &asker.address)),
            (laptop.public(), forged("alice/terminal", &asker.address)),
            (alice.public(), forged("alice/helper", &asker.address)),
            (alice.public(), forged("alice/terminal", &other.address)),
        ] {
            assert_ne!(b.receive(machine, m.clone()).unwrap().0, "refused");
            let g = b.inner.lock().unwrap();
            assert_eq!(g.store.record_by_id(&m.id).unwrap().unwrap().root_id, m.id);
            assert_eq!(g.store.record_by_id(&question.id).unwrap().unwrap().status, "inbox");
        }
        assert_ne!(b.receive(alice.public(), reply.clone()).unwrap().0, "refused");
        for (d, direction) in [(&a, Direction::Incoming), (&b, Direction::Outgoing)] {
            let g = d.inner.lock().unwrap();
            let thread: Vec<String> = g.store.thread(&reply.id).unwrap().into_iter().map(|r| r.message.id).collect();
            assert_eq!(thread, [question.id.clone(), reply.id.clone()], "on {}", d.machine);
            let original = g.store.record_by_id(&question.id).unwrap().unwrap();
            assert_eq!((original.direction, original.status.as_str()), (direction, "replied"), "on {}", d.machine);
            assert_eq!(g.store.record_by_id(&reply.id).unwrap().unwrap().root_id, question.id);
        }
        let g = b.inner.lock().unwrap();
        let answered = g.store.record_by_id(&reply.id).unwrap().unwrap();
        assert_eq!(answered.delivered_session.as_deref(), Some(asker.address.as_str()));
    }

    #[tokio::test]
    async fn reply_failure_leaves_the_inbox_action_available() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        seed(&d, "question", "bob/missing");
        assert!(d.inbox_reply("question", "").await.is_err());
        assert!(d.inbox_reply("question", "hello").await.is_err());
        assert_eq!(d.inner.lock().unwrap().store.record_by_id("question").unwrap().unwrap().status, "inbox");
        d.inbox_ignore("question").await.unwrap();
    }
    #[tokio::test]
    async fn actions_only_accept_an_unassigned_incoming_message_on_this_machine() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        seed(&d, "wrong", "bob/peer");
        {
            let g = d.inner.lock().unwrap();
            g.store
                .status("wrong", "held", util::now_ms(), &Why::new("held_for_approval", "held for approval"))
                .unwrap();
        }
        assert!(d.inbox_ignore("wrong").await.is_err());
        assert!(d.inbox_ignore("unknown").await.is_err());
    }
}
