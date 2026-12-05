//! Local connection UI and notification delivery. Explicit notifications choose Feishu first, then Peerly on failure.
use super::{
    Daemon, Inner,
    feishu_callback::{CardOperation, same_credentials},
};
use crate::{
    config::{self, Feishu},
    feishu::{CardAction, CardContext, Progress},
    paths,
    proto::{MessageRecord, ReminderKey},
    store::{NotificationChannel, Why},
};
use anyhow::{Result, anyhow, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{task::AbortHandle, time::Instant};

#[derive(Default)]
pub(super) struct State {
    attempt: Option<Attempt>,
    attempted: HashMap<String, Instant>,
}
struct Attempt {
    id: String,
    phase: &'static str,
    message: String,
    qr: Option<String>,
    until: Option<Instant>,
    task: Option<AbortHandle>,
    tested: Option<Feishu>,
    callback_path: Option<PathBuf>,
}
impl Drop for Attempt {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Action {
    action: String,
    #[serde(default)]
    id: Option<String>,
}

impl Daemon {
    /// Notification delivery is independent of read, reply and approval state.
    pub(super) fn local_notification_visible(&self, g: &Inner, r: &MessageRecord) -> Result<bool> {
        if !r.message.notify || !self.received_here(r) {
            return Ok(true);
        }
        let binding = self.cfg().feishu.clone().filter(|b| b.ready);
        match g.store.notification_channel(&r.message.id)? {
            Some(NotificationChannel::Peerly) => Ok(true),
            Some(NotificationChannel::Feishu { binding: sent }) => {
                let still_usable = binding.as_ref().is_some_and(|b| notification_binding(b) == sent);
                // A removed binding invalidates its click-to-open card. Pending work needs a local entry again.
                Ok(!still_usable && matches!(r.status.as_str(), "inbox" | "held" | "held_by_host"))
            }
            None => {
                let Some(team) = g.team.as_ref() else { return Ok(true) };
                // Routing can temporarily hide a card. It must not select Peerly before Lead finishes routing it.
                let eligible = !self.feishu_message_keys(r, &team.id, crate::util::now_ms()).is_empty();
                // Do not send old desktop notifications a second time when Feishu is first enabled.
                let already_local = !g.store.reminded(&r.message.id)?.is_empty();
                Ok(binding.is_none() || !eligible || already_local)
            }
        }
    }

    /// Called before a local reminder is queued. A local choice survives later Feishu setup or restart.
    pub(super) fn defer_local_notification(&self, g: &Inner, id: &str) -> Result<bool> {
        let Some(r) = g.store.record_by_id(id)? else { return Ok(false) };
        if !r.message.notify || !self.received_here(&r) {
            return Ok(false);
        }
        if !self.local_notification_visible(g, &r)? {
            return Ok(true);
        }
        let previous = g.store.notification_channel(id)?;
        if previous != Some(NotificationChannel::Peerly) {
            let why = Why::new("notification_peerly", "notification uses Peerly; message handling is unchanged");
            g.store.record_notification_channel(
                id,
                &NotificationChannel::Peerly,
                previous.is_some().then_some(&why),
            )?;
        }
        Ok(false)
    }

    /// Recover a deferred notification when the binding disappears or its sending window ends.
    fn refresh_local_notifications(&self) -> Result<()> {
        let Some(team) = self.team_id() else { return Ok(()) };
        let g = self.lock_inner();
        for r in g.store.notification_messages(&team, &self.person, &self.machine)? {
            if !r.message.notify || !self.received_here(&r) {
                continue;
            }
            if g.store.notification_channel(&r.message.id)? == Some(NotificationChannel::Peerly) {
                continue;
            }
            if self.local_notification_visible(&g, &r)? && !self.defer_local_notification(&g, &r.message.id)? {
                let _ = self.notify(&r.message, &g);
            }
        }
        Ok(())
    }

    fn fallback_pending_notifications(&self) -> Result<()> {
        let Some(team) = self.team_id() else { return Ok(()) };
        let g = self.lock_inner();
        for r in g.store.notification_messages(&team, &self.person, &self.machine)? {
            if !r.message.notify || !self.received_here(&r) || g.store.notification_channel(&r.message.id)?.is_some() {
                continue;
            }
            g.store.record_notification_channel(
                &r.message.id,
                &NotificationChannel::Peerly,
                Some(&Why::new("feishu_failed", "Feishu notification snapshot failed; falling back to Peerly")),
            )?;
            let _ = self.notify(&r.message, &g);
        }
        Ok(())
    }

    fn feishu_notice_needed(&self, notice: &super::attention::FeishuNotice) -> Result<bool> {
        // A later ask is its own request: an earlier message receipt must not swallow it.
        if notice.independent {
            return Ok(true);
        }
        if !notice.requested {
            return Ok(false);
        }
        let g = self.lock_inner();
        let Some(r) = g.store.record_by_id(&notice.message_id)? else { return Ok(false) };
        Ok(g.store.notification_channel(&notice.message_id)?.is_none() && !self.local_notification_visible(&g, &r)?)
    }

    fn finish_feishu_notice(
        &self,
        notice: &super::attention::FeishuNotice,
        binding: &Feishu,
        success: bool,
    ) -> Result<()> {
        if !notice.requested {
            return Ok(());
        }
        let g = self.lock_inner();
        let Some(r) = g.store.record_by_id(&notice.message_id)? else { return Ok(()) };
        if g.store.notification_channel(&notice.message_id)?.is_some() {
            return Ok(());
        }
        let success = success && self.cfg().feishu.as_ref() == Some(binding);
        let (channel, why) = if success {
            (
                NotificationChannel::Feishu { binding: notification_binding(binding) },
                Why::new("feishu_notified", "Feishu accepted the notification; no read, reply or approval is implied"),
            )
        } else {
            (
                NotificationChannel::Peerly,
                Why::new("feishu_failed", "Feishu did not confirm the notification; falling back to Peerly"),
            )
        };
        g.store.record_notification_channel(&notice.message_id, &channel, Some(&why))?;
        if success {
            let Some(team) = g.team.as_ref() else { return Ok(()) };
            let prefix = format!("{}:{}:", team.id, notice.message_id);
            let keys = notice
                .covered
                .iter()
                .filter_map(|key| key.strip_prefix(&prefix))
                .map(|reason| ReminderKey { message_id: notice.message_id.clone(), reason: reason.into() })
                .collect::<Vec<_>>();
            g.store.mark_reminded(&keys, "feishu", crate::util::now_ms())?;
        } else {
            let _ = self.notify(&r.message, &g);
        }
        Ok(())
    }

    pub(super) async fn feishu_action(self: &Arc<Self>, action: Action) -> Result<Value> {
        self.feishu_action_at(action, paths::config()).await
    }
    async fn feishu_action_at(self: &Arc<Self>, action: Action, path: std::path::PathBuf) -> Result<Value> {
        let lang = self.lang();
        match action.action.as_str() {
            "status" => {}
            "begin" | "test" | "callback_upgrade" | "callback_test" => {
                let callback = action.action.starts_with("callback_");
                let test = matches!(action.action.as_str(), "test" | "callback_test");
                let binding = self.cfg().feishu.clone();
                if callback {
                    ensure!(
                        cfg!(target_os = "macos"),
                        "{}",
                        lang.pick("原会话按钮仅支持 macOS 源电脑", "Click-to-open is only supported on macOS")
                    );
                    ensure!(
                        binding.as_ref().is_some_and(|b| b.ready),
                        "{}",
                        lang.pick("请先完成飞书连接测试", "Complete the Feishu connection test first")
                    );
                } else if test {
                    ensure!(
                        binding.is_some(),
                        "{}",
                        lang.pick("请先扫码连接飞书", "Scan the QR code to connect Feishu first")
                    );
                }
                let mut s = self.feishu.lock().unwrap();
                if s.attempt.as_ref().is_some_and(|a| a.task.as_ref().is_some_and(|t| !t.is_finished())) {
                    bail!(
                        "{}",
                        lang.pick(
                            "正在连接或测试，请先取消再重试",
                            "Connection or test in progress; cancel first to retry"
                        )
                    );
                }
                let id = ulid::Ulid::generate().to_string();
                let d = self.clone();
                let task_id = id.clone();
                let callback_path = callback.then(|| path.clone());
                let handle = tokio::spawn(async move {
                    let result = match (callback, test) {
                        (true, true) => d.feishu_callback_test(&task_id).await,
                        (false, true) => d.feishu_test(&task_id).await,
                        _ => d.feishu_register(&task_id, &path, binding.filter(|_| callback)).await,
                    };
                    if let Err(e) = result {
                        d.feishu_update(&task_id, "failed", e.to_string(), None);
                    }
                });
                s.attempt = Some(Attempt {
                    id,
                    phase: if test { "testing" } else { "starting" },
                    message: String::new(),
                    qr: None,
                    until: None,
                    task: Some(handle.abort_handle()),
                    tested: None,
                    callback_path,
                });
            }
            "cancel" => {
                let mut s = self.feishu.lock().unwrap();
                let a = current(&mut s, &action.id, lang)?;
                // A callback can complete while the browser still shows the Cancel button.
                if a.phase != "ready" {
                    if let Some(task) = a.task.take() {
                        task.abort();
                    }
                    a.phase = "cancelled";
                    a.message = lang
                        .pick(
                            "已停止本次连接；已在飞书创建的应用需在飞书后台管理",
                            "Connection cancelled; manage any created app in the Feishu Developer Console",
                        )
                        .into();
                    a.qr = None;
                    a.tested = None;
                }
            }
            "confirm" => {
                let _write = self.project_actions.lock().await;
                let mut s = self.feishu.lock().unwrap();
                let a = current(&mut s, &action.id, lang)?;
                let mut binding = self
                    .cfg()
                    .feishu
                    .clone()
                    .ok_or_else(|| anyhow!("{}", lang.pick("请先扫码连接", "Scan the QR code to connect first")))?;
                ensure!(
                    a.phase == "test_sent" && a.tested.as_ref() == Some(&binding),
                    "{}",
                    lang.pick(
                        "请先成功发送本次绑定的测试卡，并确认发给的是本人",
                        "Send a test card for this connection and verify you received it first",
                    )
                );
                binding.ready = true;
                self.feishu_save(&path, Some(&binding))?;
                a.phase = "ready";
                a.message =
                    lang.pick("已确认本人收到测试卡，通知就绪", "Test card confirmed; notifications are ready").into();
                a.tested = None;
            }
            "disconnect" => {
                let _write = self.project_actions.lock().await;
                {
                    let mut s = self.feishu.lock().unwrap();
                    self.feishu_save(&path, None)?;
                    s.attempt = None;
                    s.attempted.clear();
                }
                self.feishu_client.clear_token().await;
            }
            _ => bail!("{}", lang.pick("不支持的飞书操作", "Unsupported Feishu action")),
        }
        Ok(self.feishu_view())
    }
    fn feishu_save(&self, path: &std::path::Path, binding: Option<&Feishu>) -> Result<()> {
        config::save_feishu(path, binding)?;
        self.set_config(crate::config::Config::load_at(path)?);
        Ok(())
    }
    fn feishu_view(&self) -> Value {
        let s = self.feishu.lock().unwrap();
        let cfg = self.cfg();
        let binding = cfg.feishu.as_ref();
        let a = s.attempt.as_ref();
        let state = a.map(|a| a.phase).unwrap_or(if binding.is_some_and(|b| b.ready) {
            "ready"
        } else if binding.is_some() {
            "bound"
        } else {
            "disconnected"
        });
        json!({"state":state,"id":a.map(|a|&a.id),"message":a.map(|a|&a.message),"qr_svg":a.and_then(|a|a.qr.as_ref()),"expires_in":a.and_then(|a|a.until).map(|t|t.saturating_duration_since(Instant::now()).as_secs()),"bound":binding.is_some(),"ready":binding.is_some_and(|b|b.ready),"callback_ready":binding.is_some_and(|b|b.callback_ready),"callback_supported":cfg!(target_os = "macos"),"approval_url":binding.map(|_|"https://open.feishu.cn/app")})
    }
    fn feishu_update(&self, id: &str, phase: &'static str, message: String, qr: Option<(String, Instant)>) {
        let mut s = self.feishu.lock().unwrap();
        if let Some(a) = s.attempt.as_mut().filter(|a| a.id == id && !matches!(a.phase, "ready" | "cancelled")) {
            a.phase = phase;
            a.message = message;
            a.qr = qr.as_ref().map(|(q, _)| q.clone());
            a.until = qr.map(|(_, t)| t);
        }
    }
    async fn feishu_register(&self, id: &str, path: &std::path::Path, upgrading: Option<Feishu>) -> Result<()> {
        let lang = self.lang();
        let (mut r, prompt) = if let Some(binding) = &upgrading {
            (
                self.feishu_client.begin_callback_upgrade(binding).await?,
                lang.pick(
                    "用大陆飞书扫码，确认给当前机器人添加卡片回调。企业要求审批时请按飞书提示处理。",
                    "Scan with Mainland China Feishu to enable card callbacks for this bot. Follow Feishu prompts if enterprise approval is required.",
                ),
            )
        } else {
            (
                self.feishu_client.begin().await?,
                lang.pick(
                    "用大陆飞书扫码，确认创建本人专用机器人。企业要求审批时请按飞书提示处理。",
                    "Scan with Mainland China Feishu to create your personal bot. Follow Feishu prompts if enterprise approval is required.",
                ),
            )
        };
        self.feishu_update(id, "waiting", prompt.into(), Some((r.qr_svg.clone(), r.until)));
        loop {
            match self.feishu_client.poll(&mut r).await? {
                Progress::Waiting => {}
                Progress::Ended(phase) => {
                    let message = match phase {
                        "expired" => lang.pick("二维码已过期，请重新扫码", "QR code expired; scan again"),
                        "denied" => {
                            lang.pick("已拒绝创建或授权，可重新扫码", "Authorization denied; you can scan again")
                        }
                        _ => lang.pick(
                            "首版仅支持大陆飞书，请使用大陆飞书账号重新扫码",
                            "Only Mainland China Feishu is supported; scan with a Mainland Feishu account",
                        ),
                    };
                    self.feishu_update(id, phase, message.into(), None);
                    return Ok(());
                }
                Progress::Bound(mut binding) => {
                    let _write = self.project_actions.lock().await;
                    let mut s = self.feishu.lock().unwrap();
                    ensure!(
                        s.attempt.as_ref().is_some_and(|a| a.id == id && a.phase == "waiting"),
                        "{}",
                        lang.pick("本次扫码已取消", "Scan was cancelled")
                    );
                    if let Some(expected) = &upgrading {
                        ensure!(
                            self.cfg().feishu.as_ref() == Some(expected),
                            "{}",
                            lang.pick("连接已变更，请重新开始", "Connection changed; start again")
                        );
                        ensure!(
                            binding.app_id == expected.app_id && binding.open_id == expected.open_id,
                            "{}",
                            lang.pick(
                                "扫码返回的机器人或用户与当前绑定不同",
                                "Scanned bot or user does not match the current connection"
                            )
                        );
                        binding.ready = expected.ready;
                        binding.callback_ready = expected.callback_ready;
                    }
                    self.feishu_save(path, Some(&binding))?;
                    let a = s.attempt.as_mut().expect("checked");
                    a.phase = "testing";
                    a.qr = None;
                    a.until = None;
                    a.message = if upgrading.is_some() {
                        lang.pick(
                            "当前机器人已确认，正在发送回调测试卡。",
                            "Bot confirmed; sending callback test card.",
                        )
                        .into()
                    } else {
                        lang.pick(
                            "凭证和本人身份已保存，正在发送测试卡；通知尚未就绪",
                            "Credentials saved; sending test card (notifications not ready yet)",
                        )
                        .into()
                    };
                    break;
                }
            }
        }
        if upgrading.is_some() { self.feishu_callback_test(id).await } else { self.feishu_test(id).await }
    }
    async fn feishu_test(&self, id: &str) -> Result<()> {
        let lang = self.lang();
        let binding =
            self.cfg().feishu.clone().ok_or_else(|| {
                anyhow!("{}", lang.pick("请先扫码连接飞书", "Scan the QR code to connect Feishu first"))
            })?;
        let card = crate::feishu::card(
            &format!("{} 连接测试", crate::BRAND),
            "这是一张无敏感内容的测试卡。请确认此卡由你刚扫码创建的机器人发给本人，然后回本地窗口点“我已收到测试卡”。",
            &self.machine,
            None,
            crate::feishu::CardContext::ConnectionTest,
        );
        self.feishu_client
            .send(&binding, card, id, || {
                self.cfg().feishu.as_ref() == Some(&binding)
                    && self.feishu.lock().unwrap().attempt.as_ref().is_some_and(|a| a.id == id)
            })
            .await?;
        let mut s = self.feishu.lock().unwrap();
        if let Some(a) = s.attempt.as_mut().filter(|a| a.id == id && a.phase == "testing") {
            a.phase = "test_sent";
            a.message = lang
                .pick(
                    "飞书已接受测试卡。确认本人实际收到后，点击下方按钮启用通知。",
                    "Feishu accepted the test card. Once you receive it, click below to enable notifications.",
                )
                .into();
            a.tested = Some(binding);
        }
        Ok(())
    }

    async fn feishu_callback_test(&self, id: &str) -> Result<()> {
        let lang = self.lang();
        let binding = self.cfg().feishu.clone().filter(|b| b.ready).ok_or_else(|| {
            anyhow!("{}", lang.pick("请先完成飞书连接测试", "Complete the Feishu connection test first"))
        })?;
        let action = CardAction {
            label: "验证打开原会话按钮",
            value: self.feishu_signed_action(&binding, CardOperation::TestCallback, id)?,
        };
        let card = crate::feishu::card_action(
            &format!("{} 卡片回调测试", crate::BRAND),
            "请点此按钮验证飞书能把点击送到源电脑。这张测试卡不会打开会话。",
            &self.machine,
            Some(&action),
            CardContext::ConnectionTest,
        );
        self.feishu_client
            .send(&binding, card, id, || {
                self.cfg().feishu.as_ref() == Some(&binding)
                    && self
                        .feishu
                        .lock()
                        .unwrap()
                        .attempt
                        .as_ref()
                        .is_some_and(|a| a.id == id && a.phase == "testing" && a.callback_path.is_some())
            })
            .await?;
        let mut s = self.feishu.lock().unwrap();
        if let Some(a) = s.attempt.as_mut().filter(|a| a.id == id && a.phase == "testing") {
            a.phase = "callback_test_sent";
            a.message = lang
                .pick(
                    "请点飞书测试卡里的按钮。若飞书提示回调未配置，请在开发者后台启用长连接回调并发布。",
                    "Click the button on the Feishu test card. If Feishu says callbacks are not configured, enable long-connection callbacks in the Developer Console and publish.",
                )
                .into();
        }
        Ok(())
    }

    pub(super) fn feishu_callback_binding(&self) -> Option<Feishu> {
        let binding = self.cfg().feishu.clone().filter(|b| b.ready)?;
        let testing = self.feishu.lock().unwrap().attempt.as_ref().is_some_and(|a| {
            a.callback_path.is_some() && matches!(a.phase, "starting" | "waiting" | "testing" | "callback_test_sent")
        });
        (binding.callback_ready || testing).then_some(binding)
    }

    pub(super) async fn complete_feishu_callback_test(&self, original: &Feishu, id: &str) -> Result<()> {
        let lang = self.lang();
        let _write = self.project_actions.lock().await;
        let mut binding =
            self.cfg().feishu.clone().ok_or_else(|| anyhow!("{}", lang.pick("连接已断开", "Disconnected")))?;
        ensure!(
            binding.ready && same_credentials(&binding, original),
            "{}",
            lang.pick("连接已变更", "Connection changed")
        );
        let mut s = self.feishu.lock().unwrap();
        let expired = || anyhow!("{}", lang.pick("测试卡已失效", "Test card expired"));
        let attempt = s.attempt.as_mut().filter(|a| a.id == id).ok_or_else(expired)?;
        let path = attempt.callback_path.as_ref().ok_or_else(expired)?;
        if binding.callback_ready && attempt.phase == "ready" {
            return Ok(());
        }
        ensure!(matches!(attempt.phase, "testing" | "callback_test_sent"), "{}", expired());
        binding.callback_ready = true;
        self.feishu_save(path, Some(&binding))?;
        attempt.phase = "ready";
        attempt.message =
            lang.pick("已收到本人点击，打开原会话按钮已启用。", "Click verified; click-to-open is now enabled.").into();
        Ok(())
    }

    pub(super) async fn feishu_notification_card(
        self: &Arc<Self>,
        binding: &Feishu,
        notice: &super::attention::FeishuNotice,
        peerly_installed: bool,
    ) -> Value {
        if matches!(notice.context, CardContext::Ask)
            && binding.callback_ready
            && let Some(request_id) = notice.ask_request_id.as_deref()
            && let Ok(approve) = self.feishu_signed_action(binding, CardOperation::ApproveAsk, request_id)
            && let Ok(deny) = self.feishu_signed_action(binding, CardOperation::DenyAsk, request_id)
        {
            let lang = self.lang();
            let buttons = [
                crate::feishu::CardButton { label: lang.pick("批准", "Approve"), style: "primary", value: approve },
                crate::feishu::CardButton { label: lang.pick("拒绝", "Deny"), style: "danger", value: deny },
            ];
            return crate::feishu::card_buttons(
                &notice.title,
                &notice.body,
                &self.machine,
                &buttons,
                lang.pick(
                    "点击「批准」或「拒绝」即可直接生效，无需回到电脑。",
                    "Click Approve or Deny to respond directly without returning to your computer.",
                ),
            );
        }
        if !cfg!(target_os = "macos") || !binding.callback_ready {
            return crate::feishu::card(
                &notice.title,
                &notice.body,
                &self.machine,
                notice.link.as_ref(),
                notice.context,
            );
        }
        let action = if let Some(link) = notice.link.as_ref()
            && let Some(id) = crate::desktop::message_link::message_id(&link.url)
        {
            let operation = if peerly_installed {
                Some(CardOperation::OpenMessage)
            } else if self.feishu_original_link(id).await.is_ok() {
                Some(CardOperation::OpenOriginal)
            } else {
                None
            };
            operation
                .and_then(|operation| self.feishu_signed_action(binding, operation, id).ok())
                .map(|value| CardAction { label: link.label, value })
        } else {
            None
        };
        crate::feishu::card_action(&notice.title, &notice.body, &self.machine, action.as_ref(), notice.context)
    }

    pub(super) async fn feishu_loop(self: Arc<Self>) {
        let peerly_installed = crate::desktop::peerly::message_app().is_some();
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if self.refresh_local_notifications().is_err() {
                super::log("notification fallback snapshot failed");
            }
            let Some(binding) = self.cfg().feishu.clone().filter(|b| b.ready) else { continue };
            let d = self.clone();
            let notices = match tokio::task::spawn_blocking(move || d.feishu_notices()).await {
                Ok(Ok(n)) => n,
                _ => {
                    super::log("Feishu notice snapshot failed");
                    if self.fallback_pending_notifications().is_err() {
                        super::log("notification snapshot fallback could not be saved");
                    }
                    continue;
                }
            };
            for notice in notices {
                // Configuration can change while a request is in flight; never start another send for an old binding.
                if self.cfg().feishu.as_ref() != Some(&binding) {
                    break;
                }
                if !self.feishu_notice_needed(&notice).unwrap_or(false) {
                    continue;
                }
                if !claim(&self.feishu, &format!("{}:{}", binding.app_id, notice.key), Instant::now()) {
                    continue;
                }
                for covered in &notice.covered {
                    let _ = claim(&self.feishu, &format!("{}:{covered}", binding.app_id), Instant::now());
                }
                let identity = if notice.requested && !notice.independent {
                    format!("notification:{}", notice.message_id)
                } else {
                    notice.key.clone()
                };
                let uuid = blake3::hash(format!("{}:{}:{identity}", self.key.public(), binding.app_id).as_bytes())
                    .to_hex()[..40]
                    .to_string();
                let card = self.feishu_notification_card(&binding, &notice, peerly_installed).await;
                let success = matches!(
                    tokio::time::timeout(
                        Duration::from_secs(30),
                        self.feishu_client.send(&binding, card, &uuid, || self.cfg().feishu.as_ref() == Some(&binding)),
                    )
                    .await,
                    Ok(Ok(()))
                );
                if self.finish_feishu_notice(&notice, &binding, success).is_err() {
                    // A confirmed delivery can be replayed with the same UUID if its local receipt couldn't be saved.
                    let mut state = self.feishu.lock().unwrap();
                    state.attempted.remove(&format!("{}:{}", binding.app_id, notice.key));
                    for covered in &notice.covered {
                        state.attempted.remove(&format!("{}:{covered}", binding.app_id));
                    }
                    super::log("Feishu notification receipt could not be saved");
                } else if !success {
                    super::log("Feishu notice failed; Peerly remains available");
                }
                // 5 QPS per recipient is a platform ceiling; keep this best-effort loop below it.
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
    }
}
fn notification_binding(binding: &Feishu) -> String {
    blake3::hash(format!("{}\0{}\0{}", binding.app_id, binding.app_secret, binding.open_id).as_bytes())
        .to_hex()
        .to_string()
}
fn current<'a>(s: &'a mut State, id: &Option<String>, lang: crate::i18n::Lang) -> Result<&'a mut Attempt> {
    s.attempt.as_mut().filter(|a| Some(&a.id) == id.as_ref()).ok_or_else(|| {
        anyhow!("{}", lang.pick("连接状态已更新，请刷新后重试", "Connection status changed; refresh and try again"))
    })
}
fn claim(state: &Mutex<State>, key: &str, now: Instant) -> bool {
    let mut s = state.lock().unwrap();
    // Facts are eligible for at most 24 hours. Keep attempts slightly longer, without an offline queue.
    s.attempted.retain(|_, at| now.duration_since(*at) < Duration::from_secs(25 * 3600));
    if s.attempted.contains_key(key) {
        return false;
    }
    s.attempted.insert(key.into(), now);
    true
}

#[cfg(test)]
#[path = "feishu_notifications_tests.rs"]
mod notification_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feishu::tests::{begin_response, binding, credentials, message_response, server, token_response};
    fn action(action: &str, id: Option<String>) -> Action {
        Action { action: action.into(), id }
    }
    async fn phase(d: &Daemon, want: &str) -> Value {
        // This bounds only a state that never comes. Each request starts curl, and on a busy Windows runner four of
        // them took 11 s (run 43222202838), so 8 s ran out before the first one answered.
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let v = d.feishu_view();
                if v["state"] == want {
                    return v;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("wanted {want}, got {}", d.feishu_view()))
    }
    fn folder() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rn-feishu-flow-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
    #[tokio::test]
    async fn feishu_scan_binds_and_tests_but_requires_actual_receipt_confirmation_before_readiness() {
        let dir = folder();
        let path = dir.join("config.toml");
        std::fs::write(&path, "# mine\nperson = 'alex'\nfuture = 7\n").unwrap();
        let (client, served) = server(vec![
            (200, begin_response()),
            (200, credentials()),
            (200, token_response()),
            (200, message_response()),
        ])
        .await;
        let mut d = super::super::test_daemon(Default::default());
        d.feishu_client = client;
        let d = Arc::new(d);
        let v = d.feishu_action_at(action("begin", None), path.clone()).await.unwrap();
        assert_eq!(v["state"], "starting");
        let sent = phase(&d, "test_sent").await;
        assert!(!d.cfg().feishu.as_ref().unwrap().ready);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# mine\nperson = 'alex'\nfuture = 7\n"));
        for secret in ["secret-private", "device-private", "token-private"] {
            assert!(!sent.to_string().contains(secret));
        }
        let id = sent["id"].as_str().map(str::to_string);
        assert!(d.feishu_action_at(action("confirm", Some("stale".into())), path.clone()).await.is_err());
        let ready = d.feishu_action_at(action("confirm", id), path.clone()).await.unwrap();
        assert_eq!(ready["state"], "ready");
        assert!(d.cfg().feishu.as_ref().unwrap().ready);
        assert!(crate::config::Config::load_at(&path).unwrap().feishu.unwrap().ready);
        let requests = served.await.unwrap();
        assert_eq!(requests.len(), 4);
        d.feishu_action_at(action("disconnect", None), path.clone()).await.unwrap();
        assert!(d.cfg().feishu.is_none());
        assert!(!std::fs::read_to_string(path).unwrap().contains("secret-private"));
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[tokio::test]
    async fn feishu_failed_or_cancelled_registration_preserves_existing_binding() {
        for cancel in [false, true] {
            let dir = folder();
            let path = dir.join("config.toml");
            let b = binding();
            config::save_feishu(&path, Some(&b)).unwrap();
            let responses = if cancel {
                vec![(200, begin_response())]
            } else {
                vec![
                    (200, begin_response()),
                    (400, json!({"error":"access_denied","error_description":"secret-private"})),
                ]
            };
            let (client, served) = server(responses).await;
            let mut d =
                super::super::test_daemon(crate::config::Config { feishu: Some(b.clone()), ..Default::default() });
            d.feishu_client = client;
            let d = Arc::new(d);
            let begun = d.feishu_action_at(action("begin", None), path.clone()).await.unwrap();
            if cancel {
                phase(&d, "waiting").await;
                d.feishu_action_at(action("cancel", begun["id"].as_str().map(str::to_string)), path.clone())
                    .await
                    .unwrap();
                assert_eq!(d.feishu_view()["state"], "cancelled");
            } else {
                phase(&d, "denied").await;
            }
            assert_eq!(crate::config::Config::load_at(&path).unwrap().feishu, Some(b.clone()));
            assert_eq!(d.cfg().feishu, Some(b));
            served.await.unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
    #[tokio::test]
    async fn feishu_slow_network_does_not_hold_daemon_locks_and_cancel_stops_the_request() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/token", listener.local_addr().unwrap());
        let client = crate::feishu::Client::test_endpoints(&url);
        let mut d = super::super::test_daemon(crate::config::Config { feishu: Some(binding()), ..Default::default() });
        d.feishu_client = client;
        let d = Arc::new(d);
        let dir = folder();
        let path = dir.join("config.toml");
        let v = d.feishu_action_at(action("test", None), path.clone()).await.unwrap();
        let (mut connection, _) = listener.accept().await.unwrap();
        let mut buf = [0; 4096];
        assert!(connection.read(&mut buf).await.unwrap() > 0);
        let reply = tokio::time::timeout(Duration::from_millis(500), d.handle(0, crate::proto::Request::Version))
            .await
            .unwrap();
        assert!(reply.is_ok());
        assert!(d.lock_inner().store.messages(&Default::default()).is_ok());
        d.feishu_action_at(action("cancel", v["id"].as_str().map(str::to_string)), path).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            // A killed curl closes the connection with a reset on Windows and an end of stream elsewhere.
            while !matches!(connection.read(&mut buf).await, Ok(0) | Err(_)) {}
        })
        .await
        .expect("cancel must drop curl, closing the in-flight request");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn feishu_callback_buttons_require_a_signed_click_from_the_bound_person() {
        use crate::feishu::callback::CardAction as ReceivedAction;

        let dir = folder();
        let path = dir.join("config.toml");
        let binding = Feishu { ready: true, ..binding() };
        config::save_feishu(&path, Some(&binding)).unwrap();
        let (client, served) = server(vec![(200, token_response()), (200, message_response())]).await;
        let mut daemon =
            super::super::test_daemon(crate::config::Config { feishu: Some(binding.clone()), ..Default::default() });
        daemon.feishu_client = client;
        let daemon = Arc::new(daemon);
        assert!(daemon.feishu_callback_binding().is_none(), "send-only bindings do not open a callback connection");
        daemon.feishu_action_at(action("callback_test", None), path.clone()).await.unwrap();
        let sent = phase(&daemon, "callback_test_sent").await;
        assert_eq!(sent["callback_ready"], false);
        assert!(daemon.feishu_callback_binding().is_some(), "the test has to receive a callback");
        let id = sent["id"].as_str().unwrap();
        let signed = daemon.feishu_signed_action(&binding, CardOperation::TestCallback, id).unwrap();
        let event = |operator: &str, value| ReceivedAction {
            event_id: "event-1".into(),
            app_id: binding.app_id.clone(),
            operator_open_id: operator.into(),
            open_message_id: "om_test".into(),
            value,
        };

        let wrong_person = daemon.handle_feishu_callback(&binding, event("ou_other", signed.clone())).await;
        assert_eq!(wrong_person["toast"]["type"], "error");
        let mut tampered = signed.clone();
        tampered["id"] = json!(ulid::Ulid::generate().to_string());
        let bad_proof = daemon.handle_feishu_callback(&binding, event(&binding.open_id, tampered)).await;
        assert_eq!(bad_proof["toast"]["type"], "error");
        assert!(!crate::config::Config::load_at(&path).unwrap().feishu.unwrap().callback_ready);

        let clicked = daemon.handle_feishu_callback(&binding, event(&binding.open_id, signed)).await;
        assert_eq!(clicked, json!({}), "a verified click acknowledges silently");
        let late_cancel = daemon.feishu_action_at(action("cancel", Some(id.into())), path.clone()).await.unwrap();
        assert_eq!(late_cancel["state"], "ready", "the stale browser cannot cancel a completed callback");
        assert_eq!(late_cancel["callback_ready"], true);
        let configured = crate::config::Config::load_at(&path).unwrap().feishu.unwrap();
        assert!(configured.ready && configured.callback_ready);
        assert_eq!(daemon.feishu_view()["callback_ready"], true);
        assert_eq!(served.await.unwrap().len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn feishu_attempts_are_once_per_event_and_independent_of_desktop_reminders() {
        let s = Mutex::new(State::default());
        let now = Instant::now();
        assert!(claim(&s, "app:message:inbox", now));
        assert!(!claim(&s, "app:message:inbox", now));
        assert!(claim(&s, "app:message:held_by_host", now));
        assert!(claim(&s, "other:message:inbox", now));
        assert!(claim(&s, "app:message:inbox", now + Duration::from_secs(25 * 3600)));
    }
}
