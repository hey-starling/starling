//! Authenticated Feishu clicks can reopen an existing local desktop thread.
use super::Daemon;
use crate::{
    config::Feishu,
    desktop::{message_link, navigation},
    feishu::callback::{self, CardAction},
    proto::MessageOpening,
};
use anyhow::{Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CardOperation {
    OpenOriginal,
    OpenMessage,
    TestCallback,
    ApproveAsk,
    DenyAsk,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SignedAction {
    operation: CardOperation,
    id: String,
    proof: String,
}

impl CardOperation {
    fn purpose(self) -> &'static str {
        match self {
            Self::OpenOriginal => "open_original",
            Self::OpenMessage => "open_message",
            Self::TestCallback => "test_callback",
            Self::ApproveAsk => "approve_ask",
            Self::DenyAsk => "deny_ask",
        }
    }
}

impl Daemon {
    fn feishu_action_proof(&self, binding: &Feishu, operation: CardOperation, id: &str) -> Result<blake3::Hash> {
        ensure!(message_link::url(id).is_some(), "飞书卡片消息地址无效");
        let team = match operation {
            CardOperation::OpenOriginal | CardOperation::OpenMessage => {
                self.team_id().ok_or_else(|| anyhow!("源电脑已离开团队"))?
            }
            CardOperation::ApproveAsk | CardOperation::DenyAsk => self.team_id().unwrap_or_default(),
            CardOperation::TestCallback => String::new(),
        };
        // TODO(brand): cryptographic KDF context string must remain unchanged so existing Feishu card actions still verify.
        let key = blake3::derive_key("Reason Network Feishu card action v1", &self.key.to_bytes());
        let input = format!("{}\0{}\0{team}\0{}\0{id}", binding.app_id, binding.open_id, operation.purpose());
        Ok(blake3::keyed_hash(&key, input.as_bytes()))
    }

    pub(super) fn feishu_signed_action(&self, binding: &Feishu, operation: CardOperation, id: &str) -> Result<Value> {
        let proof = self.feishu_action_proof(binding, operation, id)?.to_hex().to_string();
        Ok(serde_json::to_value(SignedAction { operation, id: id.into(), proof })?)
    }

    fn verify_feishu_action(&self, binding: &Feishu, event: CardAction) -> Result<SignedAction> {
        ensure!(
            binding.app_id == event.app_id
                && binding.open_id == event.operator_open_id
                && !event.event_id.is_empty()
                && event.open_message_id.starts_with("om_")
                && self.cfg().feishu.as_ref().is_some_and(|current| same_credentials(current, binding)),
            "飞书卡片仅可由已绑定的本人操作"
        );
        let action: SignedAction = serde_json::from_value(event.value).map_err(|_| anyhow!("飞书卡片操作无效"))?;
        let proof = blake3::Hash::from_hex(&action.proof).map_err(|_| anyhow!("飞书卡片操作无效"))?;
        ensure!(
            self.feishu_action_proof(binding, action.operation, &action.id)? == proof,
            "这张卡片不属于当前的源电脑或团队"
        );
        Ok(action)
    }

    /// Shared session checks cover local ownership, archive, host identity and terminal-only sessions.
    pub(super) async fn feishu_original_link(self: &Arc<Self>, id: &str) -> Result<navigation::DesktopLink> {
        let MessageOpening::Window { window } = self.message_open(id, None, false).await? else {
            return Err(anyhow!("原会话仍在交接"));
        };
        navigation::desktop_link(&window)?.ok_or_else(|| anyhow!("原会话无法从桌面应用打开"))
    }

    pub(super) async fn handle_feishu_callback(self: &Arc<Self>, binding: &Feishu, event: CardAction) -> Value {
        self.handle_feishu_callback_with(binding, event, crate::desktop::peerly::open_message).await
    }

    async fn handle_feishu_callback_with(
        self: &Arc<Self>,
        binding: &Feishu,
        event: CardAction,
        open_message: impl AsyncFnOnce(&str) -> Result<()>,
    ) -> Value {
        let reply = |content: &'static str| json!({"toast":{"type":"error","content":content}});
        let Ok(action) = self.verify_feishu_action(binding, event) else {
            return reply("这张卡片无法验证，请在源电脑查看。");
        };
        match action.operation {
            CardOperation::TestCallback => {
                if self.complete_feishu_callback_test(binding, &action.id).await.is_err() {
                    return reply("这张测试卡已失效，请在源电脑重新发送。");
                }
            }
            CardOperation::ApproveAsk | CardOperation::DenyAsk => {
                let lang = self.lang();
                let enabled = self
                    .cfg()
                    .feishu
                    .as_ref()
                    .is_some_and(|current| current.callback_ready && same_credentials(current, binding));
                if !enabled {
                    return reply(lang.pick(
                        "飞书连接已变更，请在源电脑操作。",
                        "Feishu connection changed; respond on the source computer.",
                    ));
                }
                let approved = matches!(action.operation, CardOperation::ApproveAsk);
                if !self.resolve_ask(&action.id, approved).await {
                    return reply(
                        lang.pick("这条审批已处理或已过期。", "This approval was already handled or expired."),
                    );
                }
                return json!({
                    "toast": {
                        "type": "success",
                        "content": if approved {
                            lang.pick("已批准，正在执行。", "Approved; proceeding.")
                        } else {
                            lang.pick("已拒绝。", "Denied.")
                        }
                    }
                });
            }
            CardOperation::OpenOriginal | CardOperation::OpenMessage => {
                // Older cards promised to open an existing thread only.
                let original = match action.operation {
                    CardOperation::OpenOriginal => {
                        let Ok(link) = self.feishu_original_link(&action.id).await else {
                            return reply("当前无法打开原会话，请在源电脑查看。");
                        };
                        Some(link)
                    }
                    CardOperation::OpenMessage => None,
                    CardOperation::TestCallback | CardOperation::ApproveAsk | CardOperation::DenyAsk => unreachable!(),
                };
                // Recheck after resolution. A disconnect, rebind or team change may have raced the click.
                let enabled = self
                    .cfg()
                    .feishu
                    .as_ref()
                    .is_some_and(|current| current.callback_ready && same_credentials(current, binding));
                let valid = blake3::Hash::from_hex(&action.proof)
                    .ok()
                    .zip(self.feishu_action_proof(binding, action.operation, &action.id).ok())
                    .is_some_and(|(given, expected)| given == expected);
                if !enabled || !valid {
                    return reply("连接或团队已变更，请在源电脑查看。");
                }
                let opened = match original {
                    Some(link) => navigation::open_desktop_link(link).await,
                    // The same native click handles a just-arrived message, a project pick, and an existing thread.
                    None => open_message(&action.id).await,
                };
                if opened.is_err() {
                    return reply("源电脑无法打开这条消息，请在源电脑查看。");
                }
            }
        }
        json!({})
    }

    pub(super) async fn feishu_callback_loop(self: Arc<Self>) {
        if !cfg!(target_os = "macos") {
            return;
        }
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let Some(binding) = self.feishu_callback_binding() else { continue };
            let watch_binding = async {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    if !self.feishu_callback_binding().is_some_and(|current| same_credentials(&current, &binding)) {
                        return;
                    }
                }
            };
            let daemon = self.clone();
            let callback_binding = binding.clone();
            let listen = callback::run(&binding, move |event| {
                let daemon = daemon.clone();
                let binding = callback_binding.clone();
                async move { daemon.handle_feishu_callback(&binding, event).await }
            });
            tokio::select! {
                _ = watch_binding => {}
                result = listen => {
                    if result.is_err() {
                        super::log("Feishu callback connection failed");
                    }
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    }
}

pub(super) fn same_credentials(a: &Feishu, b: &Feishu) -> bool {
    a.app_id == b.app_id && a.app_secret == b.app_secret && a.open_id == b.open_id
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::{
        config::Config,
        proto::{Direction, Message},
        store::Why,
        util,
    };

    #[tokio::test]
    async fn a_signed_inbox_card_click_dispatches_the_same_message_to_peerly() {
        let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let binding = Feishu { ready: true, callback_ready: true, ..crate::feishu::tests::binding() };
        let d = Arc::new(super::super::test_daemon(Config { feishu: Some(binding.clone()), ..Default::default() }));
        super::super::test_team(&d);
        let mut message =
            Message { id: id.into(), notify: true, ..Message::plain("bob/api", d.addr("all"), "a request") };
        {
            let g = d.lock_inner();
            let context = d.message_context(
                &g,
                &message,
                Direction::Incoming,
                Some("xps".into()),
                Some(d.machine.clone()),
                message.to.clone(),
            );
            g.store.record(&mut message, false, true, &context).unwrap();
            g.store.status(id, "inbox", util::now_ms(), &Why::new("recorded", "unassigned")).unwrap();
        }
        let notice = d.feishu_notices().unwrap().pop().expect("the pending message should be notified");
        let card = d.feishu_notification_card(&binding, &notice, true).await;
        let signed = card["body"]["elements"][2]["behaviors"][0]["value"].clone();
        assert_eq!(signed["operation"], "open_message");
        let event = |operator: &str, value| CardAction {
            event_id: "event-1".into(),
            app_id: binding.app_id.clone(),
            operator_open_id: operator.into(),
            open_message_id: "om_test".into(),
            value,
        };
        let dispatched = std::cell::RefCell::new(Vec::new());
        let dispatch = async |message_id: &str| {
            dispatched.borrow_mut().push(message_id.to_owned());
            Ok(())
        };

        let wrong_person = d.handle_feishu_callback_with(&binding, event("ou_other", signed.clone()), dispatch).await;
        assert_eq!(wrong_person["toast"]["type"], "error");
        let mut wrong_proof = signed.clone();
        wrong_proof["proof"] = json!("0".repeat(64));
        let rejected = d.handle_feishu_callback_with(&binding, event(&binding.open_id, wrong_proof), dispatch).await;
        assert_eq!(rejected["toast"]["type"], "error");

        let legacy = d.feishu_signed_action(&binding, CardOperation::OpenOriginal, id).unwrap();
        let original_only = d.handle_feishu_callback_with(&binding, event(&binding.open_id, legacy), dispatch).await;
        assert_eq!(original_only["toast"]["type"], "error");
        assert!(dispatched.borrow().is_empty());

        let opened = d.handle_feishu_callback_with(&binding, event(&binding.open_id, signed.clone()), dispatch).await;
        assert_eq!(opened, json!({}));
        assert_eq!(*dispatched.borrow(), [id]);

        let mut cfg = (*d.cfg()).clone();
        cfg.feishu.as_mut().unwrap().callback_ready = false;
        d.set_config(cfg);
        let disabled = d.handle_feishu_callback_with(&binding, event(&binding.open_id, signed), dispatch).await;
        assert_eq!(disabled["toast"]["type"], "error");
        assert_eq!(*dispatched.borrow(), [id]);
        assert!(d.spawned.lock().unwrap().is_empty());
        assert_eq!(super::super::record(&d, id).status, "inbox");
    }

    #[tokio::test]
    async fn a_signed_approve_ask_callback_resolves_the_active_ask_once() {
        let request_id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let binding = Feishu { ready: true, callback_ready: true, ..crate::feishu::tests::binding() };
        let d = Arc::new(super::super::test_daemon(Config { feishu: Some(binding.clone()), ..Default::default() }));
        super::super::test_team(&d);
        d.asks.lock().unwrap().insert(
            "codex:1".into(),
            super::super::ask::Asking {
                question: "升级本机 Peerly？".into(),
                raw_question: "升级本机 Peerly？".into(),
                request_id: request_id.into(),
                panel_pid: None,
                about: None,
                request: None,
                waiting: 1,
                resolved: false,
                answer: None,
                taken: false,
            },
        );
        let approve = d.feishu_signed_action(&binding, CardOperation::ApproveAsk, request_id).unwrap();
        let event = |operator: &str, value| CardAction {
            event_id: "event-approve-1".into(),
            app_id: binding.app_id.clone(),
            operator_open_id: operator.into(),
            open_message_id: "om_test".into(),
            value,
        };
        let dispatch = async |_: &str| Ok(());

        let wrong = d.handle_feishu_callback_with(&binding, event("ou_other", approve.clone()), dispatch).await;
        assert_eq!(wrong["toast"]["type"], "error");
        assert!(!d.asks.lock().unwrap()["codex:1"].resolved);

        let ok = d.handle_feishu_callback_with(&binding, event(&binding.open_id, approve.clone()), dispatch).await;
        assert_eq!(ok["toast"]["type"], "success");
        {
            let asks = d.asks.lock().unwrap();
            assert!(asks["codex:1"].resolved);
            assert!(matches!(asks["codex:1"].answer, Some((super::super::ask::Answer::Approved(_), _))));
        }

        let second = d.handle_feishu_callback_with(&binding, event(&binding.open_id, approve), dispatch).await;
        assert_eq!(second["toast"]["type"], "error");
    }

    #[tokio::test]
    async fn ask_reuses_single_feishu_notice_with_approve_deny_buttons_and_expires_when_unanswered() {
        let request_id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let msg_id = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
        let binding = Feishu { ready: true, callback_ready: true, ..crate::feishu::tests::binding() };
        let d = Arc::new(super::super::test_daemon(Config { feishu: Some(binding.clone()), ..Default::default() }));
        super::super::test_team(&d);

        // An ordinary local ask without `about` must NOT generate a Feishu notification.
        d.asks.lock().unwrap().insert(
            "codex:local".into(),
            super::super::ask::Asking {
                question: "本地普通提问？".into(),
                raw_question: "本地普通提问？".into(),
                request_id: "01ARZ3NDEKTSV4RRFFQ69G5FAX".into(),
                panel_pid: None,
                about: None,
                request: None,
                waiting: 0,
                resolved: false,
                answer: None,
                taken: false,
            },
        );
        assert!(d.feishu_notices().unwrap().is_empty(), "local ask without about must not push to Feishu");

        // A teammate-triggered ask with `about` reuses the single Feishu notice and swaps its buttons to Approve/Deny.
        let mut message = Message { id: msg_id.into(), ..Message::plain("bob/api", d.addr("all"), "请升级 Peerly") };
        {
            let g = d.lock_inner();
            let context = d.message_context(
                &g,
                &message,
                Direction::Incoming,
                Some("xps".into()),
                Some(d.machine.clone()),
                message.to.clone(),
            );
            g.store.record(&mut message, false, true, &context).unwrap();
            g.store.status(msg_id, "received", util::now_ms(), &Why::new("recorded", "delivered")).unwrap();
        }
        d.asks.lock().unwrap().insert(
            "codex:1".into(),
            super::super::ask::Asking {
                question: "升级本机 Peerly？".into(),
                raw_question: "升级本机 Peerly？".into(),
                request_id: request_id.into(),
                panel_pid: None,
                about: Some(msg_id.into()),
                request: None,
                waiting: 0,
                resolved: false,
                answer: None,
                taken: false,
            },
        );

        let notices = d.feishu_notices().unwrap();
        assert_eq!(notices.len(), 1, "one teammate ask must produce exactly one Feishu notice");
        assert_eq!(notices[0].message_id, msg_id, "message_id must remain the real message id");
        let card = d.feishu_notification_card(&binding, &notices[0], true).await;
        assert_eq!(card["body"]["elements"][2]["behaviors"][0]["value"]["operation"], "approve_ask");
        assert_eq!(card["body"]["elements"][3]["behaviors"][0]["value"]["operation"], "deny_ask");
        let guidance = card["body"]["elements"][1]["text"]["content"].as_str().unwrap();
        assert!(guidance.contains("无需回到电脑") || guidance.contains("without returning to your computer"), "{card}");

        d.clone().expire_ask("codex:1".into(), request_id.into(), Duration::from_millis(1)).await;
        assert!(!d.asks.lock().unwrap().contains_key("codex:1"), "expired Feishu-only ask must be removed");
    }
}
