//! A person's explicit retry of a failed message. The original remains in history; the retry gets its own ID.
use super::{Daemon, directory::Pin};
use crate::{files, proto::*};
use anyhow::{Result, anyhow, ensure};
use std::{path::Path, sync::Arc};

impl Daemon {
    pub(super) async fn message_resend(self: &Arc<Self>, id: &str) -> Result<SendResult> {
        let lang = self.lang();
        let _action = self.inbox_actions.lock().await;
        let saved = format!("message-resend:{id}");
        let (original, from, updates, typed, accepted, pin) = {
            let g = self.lock_inner();
            let brand = crate::BRAND;
            let team = g.team.as_ref().ok_or_else(|| {
                anyhow!("{}", lang.pick(format!("当前未加入 {brand} 团队"), format!("Not in a {brand} team")))
            })?;
            let r = g
                .store
                .record_by_id(id)?
                .ok_or_else(|| anyhow!("{}", lang.pick("找不到这条消息", "Message not found")))?;
            ensure!(
                r.direction == Direction::Outgoing
                    && r.sender.team.as_deref() == Some(team.id.as_str())
                    && r.sender.person == self.person
                    && r.sender.machine.as_deref() == Some(self.machine.as_str()),
                "{}",
                lang.pick(
                    "只能重发本机当前团队发出的消息",
                    "Only outgoing messages from this machine in the current team can be resent"
                )
            );
            ensure!(
                matches!(r.status.as_str(), "expired" | "rejected"),
                "{}",
                lang.pick("这条消息没有发送失败，无需重发", "This message did not fail and does not need resending")
            );
            let accepted: Option<SendResult> = g.store.get(&saved)?.map(|s| serde_json::from_str(&s)).transpose()?;
            let from = g.store.sender_session_key(id)?;
            let updates = g
                .store
                .attention_messages(&team.id, &self.person, &self.machine)?
                .into_iter()
                .filter(|(r, _, unviewed)| r.message.id == id && *unviewed)
                .map(|(_, revision, _)| AttentionRevision { message_id: id.into(), revision })
                .collect::<Vec<_>>();
            let typed = g.store.typed(id)?;
            let pin = if accepted.is_some() {
                None
            } else {
                let machines: Vec<_> = team
                    .active()
                    .filter(|m| {
                        m.person == r.recipient.person && Some(m.machine.as_str()) == r.recipient.machine.as_deref()
                    })
                    .collect();
                let [machine] = machines.as_slice() else {
                    return Err(anyhow!(
                        "{}",
                        lang.pick(
                            "无法确定原接收机器，请选择收件人重新发送",
                            "Cannot identify the original receiving machine; pick a recipient and send again",
                        )
                    ));
                };
                Some(if machine.endpoint == self.key.public() { Pin::Here } else { Pin::Machine(machine.endpoint) })
            };
            (r, from, updates, typed, accepted, pin)
        };
        let parent =
            original.message.reply_to.as_deref().filter(|_| from.as_deref().is_some_and(super::projects::is_terminal));
        let sent = match accepted {
            // Even after a restart, a second click finishes acknowledgement of the already accepted attempt.
            Some(sent) => sent,
            None => {
                let from = from.ok_or_else(|| {
                    anyhow!(
                        "{}",
                        lang.pick(
                            "找不到原发送会话，请从会话中重新发送",
                            "Original sending session not found; resend from that session",
                        )
                    )
                })?;
                // A manifest without its saved payload is never resent as if it were the original attachment.
                let attachments = resend_files(&original, &self.blobs(), lang)?;
                let sent = self
                    .send_on(
                        from,
                        &original.message.to,
                        &original.message.body,
                        original.message.summary.clone(),
                        original.message.reply_to.clone(),
                        original.message.wake,
                        original.message.notify,
                        None,
                        attachments,
                        pin,
                        Some(&original),
                        None,
                        None,
                    )
                    .await?;
                ensure!(
                    !sent.ids.is_empty(),
                    "{}",
                    lang.pick(
                        "原接收机器暂时无法接收，请稍后重发",
                        "The receiving machine is currently unreachable; retry later"
                    )
                );
                // Persist before acknowledgement so a later failed view write cannot cause another delivery.
                self.lock_inner().store.set(&saved, &serde_json::to_string(&sent)?)?;
                sent
            }
        };
        let g = self.lock_inner();
        if typed {
            g.store.mark_typed(&sent.ids)?;
        }
        if let Some(parent) = parent {
            for id in &sent.ids {
                g.store.person_reply(id, parent, &self.person)?;
            }
        }
        g.store.mark_attention_viewed_batch(&updates)?;
        Ok(sent)
    }
}

fn resend_files(r: &MessageRecord, blobs: &Path, lang: crate::i18n::Lang) -> Result<Vec<Attachment>> {
    let missing = || {
        anyhow!(
            "{}",
            lang.pick(
                "原附件已不在本机保留，请重新选择附件发送",
                "Original attachments are no longer kept locally; re-attach and send again"
            )
        )
    };
    ensure!(r.message.files.len() == r.attachments.len(), "{}", missing());
    let mut out = Vec::with_capacity(r.attachments.len());
    for (file, manifest) in r.message.files.iter().zip(&r.attachments) {
        let mut file = match &file.path {
            Some(path) => {
                files::read(std::slice::from_ref(path), Path::new("/"), blobs).map_err(|_| missing())?.remove(0)
            }
            None => file.clone(),
        };
        ensure!(file.name == manifest.name && file.bytes() == manifest.bytes, "{}", missing());
        file.path = None;
        out.push(file);
    }
    files::check(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Config,
        git::GitInfo,
        network::team::TeamState,
        store::{RecordContext, Why},
        util,
    };

    const SOURCE: &str = "codex:4c6d8a10-0000-4000-8000-000000000001";
    const HOST: &str = "4c6d8a10-0000-4000-8000-000000000001";

    fn daemon() -> Arc<Daemon> {
        let d = Arc::new(super::super::test_daemon(Config { person: Some("alex".into()), ..Default::default() }));
        d.lock_inner().team = Some(TeamState::found("acme", &d.person, &d.machine, &d.key));
        let team = d.team_id().unwrap();
        d.lock_inner().store.attention_messages(&team, &d.person, &d.machine).unwrap();
        d
    }

    fn register(d: &Arc<Daemon>, key: &str, name: &str, host: Option<&str>) -> Registered {
        register_in(d, key, name, host, "/work/api")
    }

    fn register_in(d: &Arc<Daemon>, key: &str, name: &str, host: Option<&str>, cwd: &str) -> Registered {
        static NEXT_CONN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        d.register(
            Some(NEXT_CONN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)),
            SessionReg {
                agent: if host.is_some() { "codex".into() } else { "cli".into() },
                agent_session_id: host.map(str::to_string),
                name: Some(name.into()),
                ..SessionReg::at(key, cwd)
            },
            GitInfo::default(),
        )
        .unwrap()
    }

    fn record(d: &Daemon, id: &str) -> MessageRecord {
        d.lock_inner().store.record_by_id(id).unwrap().unwrap()
    }

    fn reject(d: &Daemon, id: &str) {
        d.lock_inner().store.status(id, "rejected", util::now_ms(), &Why::new("peer_refused", "refused")).unwrap();
    }

    #[tokio::test]
    async fn a_retry_preserves_the_original_sender_reply_files_and_flags_even_offline() {
        let d = daemon();
        let source = register(&d, SOURCE, "source", Some(HOST));
        let target = register(&d, "cli:target", "target", None);
        let parent = d
            .send("cli:target".into(), &source.address, "question", None, false, false, None, Vec::new())
            .await
            .unwrap()
            .ids[0]
            .clone();
        let sent = d
            .send(
                SOURCE.into(),
                &target.address,
                "answer",
                Some(parent.clone()),
                false,
                true,
                None,
                vec![Attachment { name: "notes.md".into(), content: "original file".into(), ..Default::default() }],
            )
            .await
            .unwrap();
        let id = &sent.ids[0];
        reject(&d, id);
        {
            let mut g = d.lock_inner();
            g.store.mark_typed(std::slice::from_ref(id)).unwrap();
            g.live.remove(SOURCE);
        }
        // A different live session with the old display name must not become the sender of this retry.
        register(&d, "cli:namesake", "other", None);
        d.lock_inner().live.get_mut("cli:namesake").unwrap().name = source.name;
        let retry = d.message_resend(id).await.unwrap();
        assert_eq!(retry.ids.len(), 1);
        assert_ne!(retry.ids[0], *id);
        let r = record(&d, &retry.ids[0]);
        assert_eq!(
            (r.message.from.as_str(), r.message.reply_to.as_deref()),
            (source.address.as_str(), Some(parent.as_str()))
        );
        assert_eq!((r.message.body.as_str(), r.message.wake, r.message.notify), ("answer", false, true));
        assert_eq!((r.attachments[0].name.as_str(), r.attachments[0].bytes), ("notes.md", "original file".len()));
        let team = d.team_id().unwrap();
        {
            let g = d.lock_inner();
            assert_eq!(g.store.sender_session_key(&retry.ids[0]).unwrap().as_deref(), Some(SOURCE));
            assert_eq!(g.store.message_host_session(&retry.ids[0], true).unwrap().unwrap().session_id, HOST);
            assert!(g.store.typed(&retry.ids[0]).unwrap());
            assert!(!g.live.contains_key(SOURCE), "resending never registers a fake live session");
            assert!(
                !g.store
                    .attention_messages(&team, &d.person, &d.machine)
                    .unwrap()
                    .iter()
                    .any(|(r, _, _)| r.message.id == *id)
            );
        }
        assert_eq!(
            d.message_resend(id).await.unwrap().ids,
            retry.ids,
            "a stale second click reuses the accepted retry"
        );
    }

    #[tokio::test]
    async fn only_failed_local_outgoing_messages_in_the_current_team_can_be_resent() {
        let d = daemon();
        register(&d, SOURCE, "source", Some(HOST));
        let target = register(&d, "cli:target", "target", None);
        let id =
            d.send(SOURCE.into(), &target.address, "message", None, false, false, None, Vec::new()).await.unwrap().ids
                [0]
            .clone();
        assert!(d.message_resend(&id).await.unwrap_err().to_string().contains("没有发送失败"));
        reject(&d, &id);
        {
            let mut g = d.lock_inner();
            g.team = Some(TeamState::found("different", &d.person, &d.machine, &d.key));
        }
        assert!(d.message_resend(&id).await.unwrap_err().to_string().contains("当前团队"));
        let team = d.team_id().unwrap();
        let template = record(&d, &id).message;
        for (id, direction, person, machine) in [
            ("incoming", Direction::Incoming, "alex", d.machine.clone()),
            ("remote", Direction::Outgoing, "alex", "other-machine".into()),
            ("teammate", Direction::Outgoing, "bob", d.machine.clone()),
        ] {
            let mut msg = Message { id: id.into(), from: format!("{person}/source"), ..template.clone() };
            let context = RecordContext {
                direction,
                team: Some(team.clone()),
                sender_machine: Some(machine),
                sender_key: None,
                recipient_machine: Some(d.machine.clone()),
                requested_recipient: target.address.clone(),
                sender_project: None,
                recipient_project: None,
            };
            d.lock_inner().store.record(&mut msg, false, false, &context).unwrap();
            reject(&d, id);
            assert!(d.message_resend(id).await.unwrap_err().to_string().contains("只能重发本机"), "{id}");
        }
    }

    #[tokio::test]
    async fn a_retry_does_not_drop_missing_attachments_or_bypass_a_disabled_project() {
        let d = daemon();
        register(&d, SOURCE, "source", Some(HOST));
        let target = register(&d, "cli:target", "target", None);
        let send =
            |attachments| d.send(SOURCE.into(), &target.address, "message", None, false, false, None, attachments);
        let id = send(vec![Attachment { name: "notes.md".into(), content: "original".into(), ..Default::default() }])
            .await
            .unwrap()
            .ids[0]
            .clone();
        reject(&d, &id);
        d.lock_inner().store.sweep_files(util::now_ms() + files::KEEP_UNREAD_MS + 1).unwrap();
        assert!(d.message_resend(&id).await.unwrap_err().to_string().contains("原附件"));
        assert!(d.lock_inner().store.get(&format!("message-resend:{id}")).unwrap().is_none());
        let id = send(Vec::new()).await.unwrap().ids[0].clone();
        reject(&d, &id);
        *d.cfg.write().unwrap() = Arc::new(Config { person: Some("alex".into()), ..Default::default() });
        assert!(d.message_resend(&id).await.unwrap_err().to_string().contains("项目已停用"));
    }

    #[tokio::test]
    async fn resending_one_failed_group_recipient_does_not_repeat_successful_deliveries() {
        let d = daemon();
        let project =
            |path: &str| crate::config::Project { wake: false, pick: false, ..crate::config::Project::at(path) };
        *d.cfg.write().unwrap() = Arc::new(Config {
            person: Some("alex".into()),
            projects: vec![project("/work/api"), project("/work/web")],
            ..Default::default()
        });
        let source = d.terminal().await;
        let one = register_in(&d, "cli:one", "one", None, "/work/api");
        let two = register_in(&d, "cli:two", "two", None, "/work/web");
        let sent = d.send(source, "*", "group message", None, false, false, None, Vec::new()).await.unwrap();
        assert_eq!(sent.ids.len(), 2);
        let id = sent.ids.iter().find(|id| record(&d, id).message.to == one.address).unwrap();
        reject(&d, id);
        let retry = d.message_resend(id).await.unwrap();
        assert_eq!(retry.ids.len(), 1);
        assert_eq!(record(&d, &retry.ids[0]).message.to, one.address);
        assert_eq!(
            d.lock_inner().store.unread_count(&two.address).unwrap(),
            1,
            "the successful recipient sees no duplicate"
        );
    }

    #[tokio::test]
    async fn a_cached_attempt_finishes_acknowledgement_without_requiring_the_original_sender() {
        let d = daemon();
        register(&d, SOURCE, "source", Some(HOST));
        let target = register(&d, "cli:target", "target", None);
        let accepted =
            d.send(SOURCE.into(), &target.address, "message", None, false, false, None, Vec::new()).await.unwrap();
        let id = &accepted.ids[0];
        reject(&d, id);
        {
            let mut g = d.lock_inner();
            g.live.remove(SOURCE);
            g.store.set(&format!("message-resend:{id}"), &serde_json::to_string(&accepted).unwrap()).unwrap();
        }
        assert_eq!(d.message_resend(id).await.unwrap().ids, accepted.ids);
        let team = d.team_id().unwrap();
        assert!(
            !d.lock_inner()
                .store
                .attention_messages(&team, &d.person, &d.machine)
                .unwrap()
                .iter()
                .any(|(r, _, _)| r.message.id == *id)
        );
    }
}
