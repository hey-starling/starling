//! What a card says and what its buttons do, from the daemon's item alone.
use super::time::full_time;
use crate::i18n::Lang;
use crate::proto::{AttentionAction, AttentionItem, AttentionRevision, ProjectPick};

/// What a card's buttons, row or island click ask the tray to do, from that card's available actions.
#[derive(Debug, PartialEq)]
pub enum Interaction {
    /// Opens the island's secondary list of outgoing messages.
    Outbox,
    /// Sends a failed outgoing message again as a new message.
    Resend { message_id: String },
    /// Brings back the approval window that asked.
    Ask { request_id: String },
    /// Shows the session the message reached; once it shows, the card's updates count as viewed.
    Session { message_id: String, agent: String, session_id: String, updates: Vec<AttentionRevision> },
    /// Lets a held message in (`release`), or drops it.
    Settle { message_id: String, release: bool },
    /// Has a session take a message waiting in the inbox: its exchange's, resumed, else a new one of its project, or
    /// of the project its person picked for it (`project`, one of its card's `Pick`).
    Start { message_id: String, project: Option<String> },
    /// Opens a native message link, with an optional project explicitly picked for its Codex handoff.
    OpenMessage { message_id: String, project: Option<String> },
    /// Offers the projects a message waiting in the inbox, its project not chosen yet, may be started in, to pick one
    /// of: the island's own menu, never the tray's. Picking one is `Start` in it; picking grants nothing more.
    Pick { message_id: String, projects: Vec<ProjectPick> },
    /// Clears a message's inbox reminder while keeping its record.
    Ignore { message_id: String },
    /// Marks the card's updates viewed.
    Viewed { updates: Vec<AttentionRevision> },
    /// Marks viewed what its person read in cards' details (`read_on_close`), the island staying as it is: not a click
    /// of theirs, so nothing closes, waits on it, or says it went well.
    Read { updates: Vec<AttentionRevision> },
}

/// What closing a card's details marks viewed: an archived session's card (`AttentionAction::Unavailable::archived`),
/// which opens nothing, counts as viewed once its details were opened, and goes once they close.
pub(super) fn read_on_close(item: &AttentionItem) -> Option<Vec<AttentionRevision>> {
    let archived = matches!(item.action, AttentionAction::Unavailable { archived: true, .. });
    (archived && !outgoing(item) && can_mark_viewed(item)).then(|| item.updates.clone())
}

/// A card's main button: its words and what it does. None when the card only informs.
pub(super) fn primary(item: &AttentionItem, lang: Lang) -> Option<(&'static str, Interaction)> {
    Some(match &item.action {
        AttentionAction::Outbox { .. } => (lang.pick("查看发件箱", "View Outbox"), Interaction::Outbox),
        AttentionAction::Ask { request_id } => {
            (lang.pick("回到原审批窗口", "Open Approval"), Interaction::Ask { request_id: request_id.clone() })
        }
        AttentionAction::Session { message_id, agent, session_id, .. } => (
            match agent.as_str() {
                "codex" => lang.pick("查看 Codex", "Open Codex"),
                crate::hosts::agent::AGY => lang.pick("查看 AGY", "Open AGY"),
                _ if item.status == "held_by_host" => lang.pick("去 CC 批准", "Approve in CC"),
                _ => lang.pick("查看 CC", "Open CC"),
            },
            Interaction::Session {
                message_id: message_id.clone(),
                agent: agent.clone(),
                session_id: session_id.clone(),
                updates: item.updates.clone(),
            },
        ),
        AttentionAction::Held { message_id } => {
            (lang.pick("收下", "Accept"), Interaction::Settle { message_id: message_id.clone(), release: true })
        }
        // One that can't be started now keeps its button, which does nothing (`primary_enabled`); one whose project
        // isn't chosen yet has its projects to pick one of.
        AttentionAction::Inbox { message_id, agent, resume, projects, .. } => {
            let message_id = message_id.clone();
            if !primary_enabled(item) && agent.is_empty() {
                (lang.pick("新开会话", "New Session"), Interaction::Start { message_id, project: None })
            } else if agent.is_empty() {
                (
                    lang.pick("选项目后新开", "Choose Project"),
                    Interaction::Pick { message_id, projects: projects.clone() },
                )
            } else {
                let text = match (*resume, agent.as_str()) {
                    (true, "codex") => lang.pick("继续 Codex 会话", "Resume Codex"),
                    (true, crate::hosts::agent::AGY) => lang.pick("继续 AGY 会话", "Resume AGY"),
                    (true, _) => lang.pick("继续 CC 会话", "Resume CC"),
                    (false, "codex") => lang.pick("新开 Codex 会话", "New Codex Session"),
                    (false, crate::hosts::agent::AGY) => lang.pick("新开 AGY 会话", "New AGY Session"),
                    (false, _) => lang.pick("新开 CC 会话", "New CC Session"),
                };
                (text, Interaction::Start { message_id, project: None })
            }
        }
        AttentionAction::Info | AttentionAction::Unavailable { .. } => return None,
    })
}

/// A card's second button, beside its main one: a held message is refused, while an inbox reminder is cleared. A card
/// with two choices shows them on a click rather than taking either.
pub(super) fn refusal(item: &AttentionItem, lang: Lang) -> Option<(&'static str, Interaction)> {
    match &item.action {
        AttentionAction::Held { message_id } => {
            Some((lang.pick("拒收", "Decline"), Interaction::Settle { message_id: message_id.clone(), release: false }))
        }
        AttentionAction::Inbox { message_id, .. } => {
            Some((lang.pick("忽略提醒", "Ignore"), Interaction::Ignore { message_id: message_id.clone() }))
        }
        _ => None,
    }
}

/// Whether a card's main button does what it says now. Not a message in the inbox that can't be started now: the
/// daemon says why (`AttentionAction::Inbox::blocked`, its card's note), or it has neither an agent to start it in nor
/// projects to pick from. Turning it away (`refusal`) can be done all the same. Nor a session that can't be opened now,
/// the daemon saying why (`AttentionAction::Session::blocked`, where its card names its place).
pub(super) fn primary_enabled(item: &AttentionItem) -> bool {
    match &item.action {
        AttentionAction::Inbox { agent, projects, blocked, .. } => {
            blocked.is_none() && !(agent.is_empty() && projects.is_empty())
        }
        AttentionAction::Session { blocked, .. } => blocked.is_none(),
        _ => true,
    }
}

pub(super) fn can_mark_viewed(item: &AttentionItem) -> bool {
    outbox_items(item).is_none() && !item.pending && !item.updates.is_empty()
}

/// The outgoing messages grouped under the island's single outbox entry.
pub(super) fn outbox_items(item: &AttentionItem) -> Option<&[AttentionItem]> {
    match &item.action {
        AttentionAction::Outbox { items } => Some(items),
        _ => None,
    }
}

/// An individual outgoing message.
pub(super) fn outgoing(item: &AttentionItem) -> bool {
    item.id.starts_with("outbox:")
}

/// Incoming cards name the person who sent their message, never the receiving conversation.
pub(super) fn display_title(item: &AttentionItem, lang: Lang) -> String {
    if outgoing(item) || outbox_items(item).is_some() {
        return item.title.clone();
    }
    let person = item.sender.as_deref().filter(|person| !person.is_empty());
    match (person, item.status == "ask") {
        (Some(person), true) => {
            if lang.is_en() {
                format!("Message from {person}")
            } else {
                format!("{person} 的消息")
            }
        }
        (Some(person), false) => person.into(),
        (None, true) => lang.pick("等待你的决定", "Needs your decision").into(),
        (None, false) => lang.pick("收到消息", "New message").into(),
    }
}

/// One-line human-readable summary for collapsed list rows.
pub(super) fn card_summary(item: &AttentionItem) -> String {
    if outbox_items(item).is_some() {
        return item.body.clone();
    }
    if let Some(summary) = item.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return summary.to_string();
    }
    crate::render::human_summary(None, &item.body, 0)
}

/// Whether a list row shows a one-line summary beneath its status line.
pub(super) fn row_has_summary(item: &AttentionItem) -> bool {
    outbox_items(item).is_none() && !card_summary(item).is_empty()
}

/// Details show the message and its state; identity belongs only in the card heading.
pub(super) fn message_details(item: &AttentionItem, lang: Lang) -> String {
    let mut details = format!(
        "{}\n\n{}{}\n{}",
        item.body,
        lang.pick("状态：", "Status: "),
        status_label(&item.status, lang),
        time_lines(item, lang)
    );
    if let AttentionAction::Unavailable { reason, .. } = &item.action {
        details.push_str(&format!("\n{}{reason}", lang.pick("无法定位：", "Cannot locate: ")));
    }
    details
}

/// Only terminal failures offer a manual resend; waiting sends already retry automatically.
pub(super) fn resend(item: &AttentionItem) -> Option<Interaction> {
    let message_id = item.id.strip_prefix("outbox:")?;
    matches!(item.status.as_str(), "expired" | "rejected")
        .then(|| Interaction::Resend { message_id: message_id.into() })
}

/// The child a banner names, while the root list keeps only the outbox entry.
pub(super) fn outbox_child_of<'a>(item: &'a AttentionItem, message_id: &str) -> Option<&'a AttentionItem> {
    outbox_items(item)?.iter().find(|child| carries_message(child, message_id))
}

/// Whether a card acts on a message, or carries its content or reminder.
pub(super) fn carries_message(item: &AttentionItem, message_id: &str) -> bool {
    let acts_on = match &item.action {
        AttentionAction::Session { message_id: id, .. }
        | AttentionAction::Held { message_id: id }
        | AttentionAction::Inbox { message_id: id, .. } => id == message_id,
        AttentionAction::Outbox { items } => items.iter().any(|child| carries_message(child, message_id)),
        _ => false,
    };
    acts_on
        || item.id == message_id
        || item.id == format!("thread:{message_id}")
        || item.id == format!("outbox:{message_id}")
        || item.updates.iter().any(|u| u.message_id == message_id)
        || item.reminders.iter().any(|k| k.message_id == message_id)
}

/// Messages still waiting for receiving-machine confirmation, and terminal failures, in an outbox entry.
pub(super) fn outbox_counts(item: &AttentionItem) -> (usize, usize) {
    let Some(items) = outbox_items(item) else { return (0, 0) };
    (
        items.iter().filter(|item| item.status == "outbox_waiting").count(),
        items.iter().filter(|item| matches!(item.status.as_str(), "expired" | "rejected")).count(),
    )
}

/// Messages that won't arrive, counted individually inside the outbox as well.
pub(super) fn failed_count(item: &AttentionItem) -> usize {
    if outbox_items(item).is_some() {
        outbox_counts(item).1
    } else {
        usize::from(matches!(item.status.as_str(), "expired" | "rejected"))
    }
}

/// A message that won't arrive, or the outbox carrying one.
pub(super) fn failed(item: &AttentionItem) -> bool {
    failed_count(item) > 0
}

/// Where a click on the collapsed island (`Presentation::first`) or a received message row goes: its one destination,
/// its session or the approval window that asked, as its view button does. None for one with two choices, nowhere to go
/// (now: a session that can't be opened yet, `primary_enabled`), or a message that won't arrive, whose card alone says
/// why: its details show instead.
pub(super) fn go(item: &AttentionItem) -> Option<Interaction> {
    match primary(item, Lang::Zh) {
        Some((_, Interaction::Outbox)) => Some(Interaction::Outbox),
        Some((_, action @ (Interaction::Session { .. } | Interaction::Ask { .. })))
            if !failed(item) && primary_enabled(item) =>
        {
            Some(action)
        }
        _ => None,
    }
}

/// How close a message Claude Code holds is to being dropped when the island starts saying so (ms): its bars, and the
/// icon of its card's row.
pub(super) const EXPIRING_MS: i64 = 2 * 60 * 1000;

/// When the message Claude Code holds on a card waiting for its person is dropped (ms), if that is `EXPIRING_MS` or
/// less after `now`.
pub(super) fn expiring(item: &AttentionItem, now: i64) -> Option<i64> {
    item.deadline.filter(|until| item.pending && *until > now && until - now <= EXPIRING_MS)
}

/// What the icon at the head of a card's row says: what its person is to do about it, in the colors of the collapsed
/// island's bars.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Badge {
    /// A message Claude Code holds is dropped at `until` (ms) unless its person approves it, soon (`expiring`).
    Expiring { until: i64 },
    /// A question about its message waits in its approval window.
    Decide,
    /// A message waits for its person to let it in: Reason holds it, or Claude Code does.
    Approve,
    /// A message waits in the inbox for a session to take it.
    Assign,
    /// A message that won't arrive.
    Failed,
    /// Content not viewed yet.
    Unviewed,
    /// The session its person started for its message is being created.
    Starting,
    /// An outgoing message awaits receiving-machine confirmation and retries automatically.
    Sending,
}

/// A card's icon at `now` (ms). None for one that asks nothing and has nothing new.
pub(super) fn badge(item: &AttentionItem, now: i64) -> Option<Badge> {
    if let Some(until) = expiring(item, now) {
        return Some(Badge::Expiring { until });
    }
    Some(match item.status.as_str() {
        "starting" => Badge::Starting,
        "ask" => Badge::Decide,
        "held" | "held_by_host" => Badge::Approve,
        "inbox" => Badge::Assign,
        _ if failed(item) => Badge::Failed,
        "outbox_waiting" => Badge::Sending,
        _ if can_mark_viewed(item) => Badge::Unviewed,
        _ => return None,
    })
}

/// Incoming cards show their status and any reason an action must wait, without naming the receiving conversation.
pub(super) fn status_line(item: &AttentionItem, lang: Lang) -> String {
    if outbox_items(item).is_some() {
        let (waiting, failed) = outbox_counts(item);
        return match (waiting, failed) {
            (0, failed) => {
                if lang.is_en() {
                    format!("{failed} failed")
                } else {
                    format!("{failed} 条失败")
                }
            }
            (waiting, 0) => {
                if lang.is_en() {
                    format!("{waiting} sending")
                } else {
                    format!("{waiting} 条待发送")
                }
            }
            (waiting, failed) => {
                if lang.is_en() {
                    format!("{waiting} sending · {failed} failed")
                } else {
                    format!("{waiting} 条待发送 · {failed} 条失败")
                }
            }
        };
    }
    if outgoing(item) {
        if let AttentionAction::Session { blocked: Some(why), .. } = &item.action {
            return format!("{} · {why}", status_label(&item.status, lang));
        }
        return item.note.clone().unwrap_or_else(|| status_label(&item.status, lang).into());
    }
    let status = status_label(&item.status, lang);
    let note = match &item.action {
        AttentionAction::Session { blocked: Some(reason), .. }
        | AttentionAction::Inbox { blocked: Some(reason), .. } => Some(reason.as_str()),
        _ => item.note.as_deref(),
    };
    match note.filter(|note| !note.is_empty() && *note != status) {
        Some(note) => format!("{status} · {note}"),
        None => status.into(),
    }
}

pub(super) fn status_label(status: &str, lang: Lang) -> &'static str {
    match status {
        "new_message" => lang.pick("收到新消息", "New message"),
        "new_reply" => lang.pick("收到新回复", "New reply"),
        "inbox" => lang.pick("收件箱待分配", "Waiting in inbox"),
        "held" => lang.pick("收信待批准", "Pending approval"),
        "held_by_host" => lang.pick("CC 暂扣待批准", "Held by CC for approval"),
        "handed_to_session" => lang.pick("已交给接收会话", "Delivered to session"),
        "seen_by_model" => lang.pick("模型已读到消息", "Read by model"),
        "replied" => lang.pick("会话已回复", "Replied"),
        "received" => lang.pick("对方已收下", "Received"),
        "queued" | "routing" => lang.pick("等待投递", "Queued for delivery"),
        "outbox_waiting" => lang.pick("等待送达确认 · 自动重试", "Awaiting confirmation · auto-retrying"),
        "outbox_failed" => lang.pick("发送失败", "Failed to send"),
        "notice" => lang.pick("消息进度提醒", "Progress update"),
        "ask" => lang.pick("等待你的决定", "Needs your decision"),
        "expired" => lang.pick("消息已过期", "Expired"),
        "rejected" => lang.pick("消息已拒绝", "Declined"),
        "turn_failed" => lang.pick("接收回合失败", "Turn failed"),
        "ignored" => lang.pick("已忽略", "Ignored"),
        "starting" => lang.pick("正在创建…", "Starting…"),
        _ => lang.pick("消息记录已更新", "Updated"),
    }
}

/// When a card's message was sent (ms): the time its row and card show. A card from an older daemon, which doesn't
/// say, shows its own time.
pub(super) fn shown_time(item: &AttentionItem) -> i64 {
    if item.sent_at > 0 { item.sent_at } else { item.at }
}

/// What a card's details say of when: its message was sent, and a failure's when it failed.
pub(super) fn time_lines(item: &AttentionItem, lang: Lang) -> String {
    let sep = lang.pick("：", ": ");
    if item.sent_at <= 0 {
        return format!("{}{sep}{}", time_label(item, lang), full_time(item.at, lang));
    }
    let sent = if item.status == "ask" {
        lang.pick("相关消息时间", "Related message")
    } else {
        lang.pick("发出时间", "Sent")
    };
    let sent = format!("{sent}{sep}{}", full_time(item.sent_at, lang));
    match item.status.as_str() {
        "expired" => format!("{sent}\n{}{sep}{}", lang.pick("过期时间", "Expired"), full_time(item.at, lang)),
        "rejected" => format!("{sent}\n{}{sep}{}", lang.pick("拒绝时间", "Declined"), full_time(item.at, lang)),
        _ => sent,
    }
}

/// What a card's own time is the time of, from an older daemon: its message, or the state it is in now.
fn time_label(item: &AttentionItem, lang: Lang) -> &'static str {
    match item.status.as_str() {
        "new_message" | "new_reply" => lang.pick("消息时间", "Message time"),
        "ask" => lang.pick("相关消息时间", "Related message"),
        _ => lang.pick("状态时间", "Updated"),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::proto::AttentionRevision;

    pub(in crate::desktop::island) fn item(id: &str, pending: bool, interrupt: bool) -> AttentionItem {
        AttentionItem {
            id: id.into(),
            revision: 1,
            updates: vec![AttentionRevision { message_id: "message-id".into(), revision: 1 }],
            title: id.into(),
            summary: None,
            project: None,
            body: String::new(),
            status: "inbox".into(),
            at: 1,
            sent_at: 1,
            session: None,
            sender: None,
            recipient: None,
            pending,
            interrupt,
            reminders: Vec::new(),
            deadline: None,
            note: None,
            action: AttentionAction::Session {
                message_id: id.into(),
                agent: "codex".into(),
                session_id: "original-session".into(),
                blocked: None,
            },
        }
    }

    pub(in crate::desktop::island) fn outbox(items: Vec<AttentionItem>) -> AttentionItem {
        let mut group = item("outbox", false, false);
        group.updates.clear();
        group.status = if items.iter().any(failed) { "outbox_failed" } else { "outbox_waiting" }.into();
        group.reminders = items.iter().flat_map(|item| item.reminders.iter().cloned()).collect();
        group.interrupt = items.iter().any(|item| item.interrupt);
        group.action = AttentionAction::Outbox { items };
        group
    }

    #[test]
    fn incoming_titles_name_the_sender_person_without_a_conversation_or_machine() {
        let mut card = item("session:codex:receiver", false, false);
        card.title = "评估灵动岛消息展示".into();
        card.session = Some("chunlin/reason-codex".into());
        card.sender = Some("hanbin".into());
        assert_eq!(display_title(&card, Lang::Zh), "hanbin");
        assert_eq!(display_title(&card, Lang::En), "hanbin");
        card.status = "ask".into();
        assert_eq!(display_title(&card, Lang::Zh), "hanbin 的消息");
        assert_eq!(display_title(&card, Lang::En), "Message from hanbin");
        card.sender = None;
        assert_eq!(display_title(&card, Lang::Zh), "等待你的决定");
        assert_eq!(display_title(&card, Lang::En), "Needs your decision");
        card.status = "new_message".into();
        assert_eq!(
            display_title(&card, Lang::Zh),
            "收到消息",
            "old snapshots never expose the receiving title instead"
        );
        assert_eq!(display_title(&card, Lang::En), "New message");
        card.id = "outbox:sent".into();
        card.title = "发给 hanbin".into();
        assert_eq!(display_title(&card, Lang::Zh), card.title);
        let aggregate = outbox(vec![card]);
        assert_eq!(display_title(&aggregate, Lang::Zh), aggregate.title);
    }

    #[test]
    fn details_show_content_state_and_time_without_identity_metadata() {
        let mut card = item("session:codex:receiver", false, false);
        card.title = "评估灵动岛消息展示".into();
        card.session = Some("chunlin/reason-codex".into());
        card.sender = Some("hanbin".into());
        card.body = "请评估发送者展示。".into();
        for status in ["new_message", "ask", "expired"] {
            card.status = status.into();
            assert_eq!(
                message_details(&card, Lang::Zh),
                format!(
                    "请评估发送者展示。\n\n状态：{}\n{}",
                    status_label(status, Lang::Zh),
                    time_lines(&card, Lang::Zh)
                )
            );
            assert_eq!(
                message_details(&card, Lang::En),
                format!(
                    "请评估发送者展示。\n\nStatus: {}\n{}",
                    status_label(status, Lang::En),
                    time_lines(&card, Lang::En)
                )
            );
        }
        card.action =
            AttentionAction::Unavailable { reason: "原会话已离线，无法打开".into(), archived: false };
        assert!(message_details(&card, Lang::Zh).ends_with("无法定位：原会话已离线，无法打开"));
        assert!(message_details(&card, Lang::En).ends_with("Cannot locate: 原会话已离线，无法打开"));
    }

    #[test]
    fn incoming_status_omits_conversation_addresses_but_keeps_action_reasons() {
        let mut card = item("session:codex:receiver", false, false);
        card.status = "new_message".into();
        card.session = Some("chunlin/reason-codex".into());
        assert_eq!(status_line(&card, Lang::Zh), "收到新消息");
        assert_eq!(status_line(&card, Lang::En), "New message");
        card.note = Some("等待会话接收".into());
        assert_eq!(status_line(&card, Lang::Zh), "收到新消息 · 等待会话接收");
        if let AttentionAction::Session { blocked, .. } = &mut card.action {
            *blocked = Some("后台处理中，处理完才能在 Codex 里打开".into());
        }
        assert_eq!(status_line(&card, Lang::Zh), "收到新消息 · 后台处理中，处理完才能在 Codex 里打开");
        card.status = "inbox".into();
        card.action = AttentionAction::Inbox {
            message_id: "message".into(),
            agent: "codex".into(),
            resume: false,
            projects: Vec::new(),
            blocked: Some("暂时没有可用的项目".into()),
        };
        assert_eq!(status_line(&card, Lang::Zh), "收件箱待分配 · 暂时没有可用的项目");
        card.action = AttentionAction::Info;
        card.status = "starting".into();
        card.note = Some("正在创建…".into());
        assert_eq!(status_line(&card, Lang::Zh), "正在创建…");
    }

    /// What a card's main button does, whatever it says.
    fn primary_does(card: &AttentionItem) -> Option<Interaction> {
        primary(card, Lang::Zh).map(|(_, action)| action)
    }

    /// What its second button does.
    fn refusal_does(card: &AttentionItem) -> Option<Interaction> {
        refusal(card, Lang::Zh).map(|(_, action)| action)
    }

    #[test]
    fn the_outbox_opens_its_own_list_without_acknowledging_or_cancelling_messages() {
        let mut waiting = item("outbox:waiting", false, false);
        waiting.status = "outbox_waiting".into();
        waiting.updates.clear();
        waiting.recipient = Some("hanbin".into());
        assert!(!can_mark_viewed(&waiting));
        assert_eq!(refusal(&waiting, Lang::Zh), None, "a waiting send has no cancellation action");
        assert!(matches!(go(&waiting), Some(Interaction::Session { updates, .. }) if updates.is_empty()));
        let mut failure = item("outbox:failure", false, true);
        failure.status = "expired".into();
        assert!(
            matches!(primary(&failure, Lang::Zh), Some((_, Interaction::Session { updates, .. })) if updates == failure.updates)
        );
        assert!(can_mark_viewed(&failure), "a failure can also be confirmed without opening its session");
        failure.action = AttentionAction::Unavailable { reason: "已归档".into(), archived: true };
        assert_eq!(read_on_close(&failure), None, "closing details never confirms an outgoing failure");
        let mut group = outbox(vec![waiting, failure]);
        assert_eq!(outbox_counts(&group), (1, 1));
        assert_eq!(failed_count(&group), 1);
        assert_eq!(primary_does(&group), Some(Interaction::Outbox));
        assert_eq!(go(&group), Some(Interaction::Outbox), "a failed send opens the secondary list");
        assert_eq!(outbox_child_of(&group, "waiting").map(|item| item.id.as_str()), Some("outbox:waiting"));
        group.updates.push(AttentionRevision { message_id: "failure".into(), revision: 1 });
        assert!(!can_mark_viewed(&group), "the group never offers bulk acknowledgement");
    }

    #[test]
    fn only_failed_outbox_messages_offer_resend_and_opening_carries_the_failure_revision() {
        let mut card = item("outbox:original", false, false);
        for status in ["expired", "rejected"] {
            card.status = status.into();
            assert_eq!(resend(&card), Some(Interaction::Resend { message_id: "original".into() }));
            let Some((_, Interaction::Session { updates, .. })) = primary(&card, Lang::Zh) else { panic!() };
            assert_eq!(updates, card.updates);
            card.updates.push(AttentionRevision { message_id: "later".into(), revision: 2 });
            assert!(updates.len() < card.updates.len(), "the action carries only the clicked snapshot");
        }
        // Its session gone, there is nothing to open: resending it and marking it viewed are left.
        card.action = AttentionAction::Unavailable { reason: "原会话已离线".into(), archived: false };
        assert_eq!(primary(&card, Lang::Zh), None);
        assert_eq!(resend(&card), Some(Interaction::Resend { message_id: "original".into() }));
        assert!(can_mark_viewed(&card));
        card.status = "outbox_waiting".into();
        assert_eq!(resend(&card), None, "waiting sends retry automatically");
        card.status = "rejected".into();
        card.id = "session:codex:original".into();
        assert_eq!(resend(&card), None, "received failures cannot be resent");
    }

    /// A Codex session started here whose turn runs here can't be opened now: its card keeps its button, greyed out;
    /// once its turn is over, it opens.
    #[test]
    fn a_session_that_cannot_be_opened_now_keeps_its_button_greyed_out() {
        let mut card = item("session:codex:original", false, false);
        card.status = "seen_by_model".into();
        let AttentionAction::Session { blocked, .. } = &mut card.action else { unreachable!() };
        *blocked = Some("后台处理中".into());
        assert!(matches!(primary_does(&card), Some(Interaction::Session { .. })));
        assert!(!primary_enabled(&card));
        let AttentionAction::Session { blocked, .. } = &mut card.action else { unreachable!() };
        *blocked = None;
        assert!(primary_enabled(&card));
    }

    #[test]
    fn only_normal_message_updates_can_be_explicitly_marked_viewed() {
        let mut update = item("session:codex:original", false, false);
        assert!(can_mark_viewed(&update));
        update.action = AttentionAction::Unavailable { reason: "旧记录".into(), archived: false };
        assert!(can_mark_viewed(&update), "reading the card does not require a navigable session");
        update.pending = true;
        assert!(!can_mark_viewed(&update));
        update.status = "held_by_host".into();
        assert!(!can_mark_viewed(&update), "CC approval remains until resolved");
        update.pending = false;
        update.status = "replied".into();
        update.revision = 0;
        assert!(can_mark_viewed(&update), "only the captured update revisions determine what can be acknowledged");
        update.updates.clear();
        assert!(!can_mark_viewed(&update), "delivery progress alone has no content to acknowledge");
    }

    #[test]
    fn a_card_offers_what_its_action_can_do_and_only_a_held_or_inbox_message_can_be_turned_away() {
        let mut card = item("session:codex:original", false, false);
        let Some(Interaction::Session { message_id, updates, .. }) = primary_does(&card) else { panic!() };
        assert_eq!((message_id.as_str(), updates), ("session:codex:original", card.updates.clone()));
        card.action = AttentionAction::Session {
            message_id: "m".into(),
            agent: "claude-code".into(),
            session_id: "s".into(),
            blocked: None,
        };
        assert!(matches!(primary_does(&card), Some(Interaction::Session { .. })));
        card.status = "held_by_host".into();
        assert!(matches!(primary_does(&card), Some(Interaction::Session { .. })), "approved in Claude Code");
        card.action = AttentionAction::Ask { request_id: "ask".into() };
        assert_eq!(primary_does(&card), Some(Interaction::Ask { request_id: "ask".into() }));
        assert_eq!(refusal(&card, Lang::Zh), None, "only a held or inbox message has a second choice");
        card.action = AttentionAction::Held { message_id: "m".into() };
        assert_eq!(primary_does(&card), Some(Interaction::Settle { message_id: "m".into(), release: true }));
        assert_eq!(refusal_does(&card), Some(Interaction::Settle { message_id: "m".into(), release: false }));
        card.action = AttentionAction::Inbox {
            message_id: "m".into(),
            agent: "codex".into(),
            resume: false,
            projects: Vec::new(),
            blocked: None,
        };
        assert_eq!(primary_does(&card), Some(Interaction::Start { message_id: "m".into(), project: None }));
        assert_eq!(refusal_does(&card), Some(Interaction::Ignore { message_id: "m".into() }));
        for action in [AttentionAction::Info, AttentionAction::Unavailable { reason: "旧记录".into(), archived: false }]
        {
            card.action = action;
            assert_eq!(
                (primary(&card, Lang::Zh), refusal(&card, Lang::Zh)),
                (None, None),
                "a card that only informs has no buttons"
            );
        }
    }

    /// An archived session's card opens nothing: reading its details is viewing it, marked once they close. No other
    /// card is marked by being read, nor one with nothing new or still waiting on its person.
    #[test]
    fn only_an_archived_sessions_card_is_viewed_by_reading_it() {
        let mut card = item("session:claude-code:original", false, false);
        card.action = AttentionAction::Unavailable { reason: "已归档".into(), archived: true };
        assert_eq!(read_on_close(&card), Some(card.updates.clone()));
        let wire = serde_json::to_value(&card.action).unwrap();
        assert_eq!(wire, serde_json::json!({"kind": "unavailable", "reason": "已归档", "archived": true}));
        card.pending = true;
        assert_eq!(read_on_close(&card), None, "one waiting on its person is theirs to deal with");
        card.pending = false;
        card.updates.clear();
        assert_eq!(read_on_close(&card), None, "nothing new to mark");
        card = item("session:claude-code:original", false, false);
        // From a daemon before archived cards: none is.
        card.action = serde_json::from_value(serde_json::json!({"kind": "unavailable", "reason": "旧记录"})).unwrap();
        assert_eq!(card.action, AttentionAction::Unavailable { reason: "旧记录".into(), archived: false });
        assert_eq!(
            serde_json::to_value(&card.action).unwrap(),
            serde_json::json!({"kind": "unavailable", "reason": "旧记录"})
        );
        for action in [AttentionAction::Info, card.action.clone(), item("x", false, false).action] {
            card.action = action;
            assert_eq!(read_on_close(&card), None);
        }
    }

    /// A message in the inbox whose project isn't chosen yet offers its projects to pick one of; one that can't be
    /// started now keeps its main button, greyed out, and can be ignored all the same.
    #[test]
    fn an_inbox_card_with_no_project_offers_its_projects_or_greys_out_its_button() {
        let mut card = item("thread:root", true, true);
        let projects = vec![ProjectPick { name: "api".into(), agent: "codex".into() }];
        let inbox = |projects: Vec<ProjectPick>, blocked: Option<&str>| AttentionAction::Inbox {
            message_id: "m".into(),
            agent: String::new(),
            resume: false,
            projects,
            blocked: blocked.map(String::from),
        };
        card.action = inbox(projects.clone(), None);
        assert!(primary_enabled(&card));
        let picking = Interaction::Pick { message_id: "m".into(), projects };
        assert_eq!(primary_does(&card), Some(picking));
        assert_eq!(refusal_does(&card), Some(Interaction::Ignore { message_id: "m".into() }));
        for blocked in ["暂时没有可用的项目", "本机没有能新开会话的 Agent"] {
            card.action = inbox(Vec::new(), Some(blocked));
            assert!(!primary_enabled(&card), "{blocked}");
            assert!(primary_does(&card).is_some(), "it keeps its button: {blocked}");
            assert_eq!(refusal_does(&card), Some(Interaction::Ignore { message_id: "m".into() }));
        }
        card.action = inbox(Vec::new(), None);
        assert!(!primary_enabled(&card), "nothing to start it in, nor to pick");
        card.action = AttentionAction::Inbox {
            message_id: "m".into(),
            agent: "claude".into(),
            resume: true,
            projects: Vec::new(),
            blocked: None,
        };
        assert!(primary_enabled(&card));
    }

    /// A click on the collapsed island goes where its card goes only when that is its one place to go: its session,
    /// whether to view it or approve there, or its approval window. Its choices, or why it goes nowhere, show instead.
    #[test]
    fn the_island_goes_only_where_its_card_has_one_place_to_go() {
        let mut card = item("session:codex:original", false, false);
        card.status = "new_message".into();
        assert_eq!(
            go(&card),
            primary(&card, Lang::Zh).map(|(_, action)| action),
            "its session, as its view button does"
        );
        let AttentionAction::Session { blocked, .. } = &mut card.action else { unreachable!() };
        *blocked = Some("后台处理中".into());
        assert_eq!(go(&card), None, "not while it can't be opened: its card says why");
        let AttentionAction::Session { blocked, .. } = &mut card.action else { unreachable!() };
        *blocked = None;
        card.status = "held_by_host".into();
        card.pending = true;
        assert!(matches!(go(&card), Some(Interaction::Session { .. })), "Claude Code is where it is approved");
        card.status = "ask".into();
        card.action = AttentionAction::Ask { request_id: "ask".into() };
        assert_eq!(go(&card), Some(Interaction::Ask { request_id: "ask".into() }), "its window is where it is decided");
        card.action = AttentionAction::Held { message_id: "m".into() };
        assert_eq!(go(&card), None, "letting it in or refusing it is chosen on its card");
        card.action = AttentionAction::Inbox {
            message_id: "m".into(),
            agent: "codex".into(),
            resume: false,
            projects: Vec::new(),
            blocked: None,
        };
        assert_eq!(go(&card), None, "so is starting a session for it or ignoring it");
        card.pending = false;
        for action in [AttentionAction::Info, AttentionAction::Unavailable { reason: "已归档".into(), archived: true }]
        {
            card.action = action;
            assert_eq!(go(&card), None, "nowhere to go: {:?}", card.action);
        }
        card = item("session:codex:original", false, false);
        for status in ["expired", "rejected"] {
            card.status = status.into();
            assert_eq!(go(&card), None, "only its card says why it won't arrive: {status}");
        }
    }

    #[test]
    fn agy_cards_and_inbox_buttons_show_agy_copy() {
        let mut session = item("session:agy:1", false, false);
        session.action = AttentionAction::Session {
            message_id: "m1".into(),
            agent: crate::hosts::agent::AGY.into(),
            session_id: "11111111-1111-4111-8111-111111111111".into(),
            blocked: None,
        };
        assert_eq!(primary(&session, Lang::Zh).map(|(label, _)| label), Some("查看 AGY"));
        assert_eq!(primary(&session, Lang::En).map(|(label, _)| label), Some("Open AGY"));

        let mut inbox_resume = item("inbox-r", true, true);
        inbox_resume.action = AttentionAction::Inbox {
            message_id: "m2".into(),
            agent: crate::hosts::agent::AGY.into(),
            resume: true,
            blocked: None,
            projects: Vec::new(),
        };
        assert_eq!(primary(&inbox_resume, Lang::Zh).map(|(label, _)| label), Some("继续 AGY 会话"));
        assert_eq!(primary(&inbox_resume, Lang::En).map(|(label, _)| label), Some("Resume AGY"));

        let mut inbox_new = item("inbox-n", true, true);
        inbox_new.action = AttentionAction::Inbox {
            message_id: "m3".into(),
            agent: crate::hosts::agent::AGY.into(),
            resume: false,
            blocked: None,
            projects: Vec::new(),
        };
        assert_eq!(primary(&inbox_new, Lang::Zh).map(|(label, _)| label), Some("新开 AGY 会话"));
        assert_eq!(primary(&inbox_new, Lang::En).map(|(label, _)| label), Some("New AGY Session"));
    }

    #[test]
    fn card_summary_prefers_explicit_summary_and_falls_back_to_cleaned_body() {
        let mut card = item("session:codex:receiver", false, true);
        card.sender = Some("hanbin".into());
        card.project = Some("api".into());
        card.status = "inbox".into();
        card.summary = Some("确认 /v2/send 是否保留旧错误码".into());
        card.body = "背景\n\n确认 /v2/send 是否保留旧错误码\n\n更多详细堆栈…".into();
        assert_eq!(card_summary(&card), "确认 /v2/send 是否保留旧错误码");
        assert!(row_has_summary(&card));

        // Fallback when talking to an older daemon without `summary`.
        card.summary = None;
        card.body = "## Context\n\n请帮忙看下 `/Users/alice/work/src/daemon/attention.rs` 的改动。".into();
        assert_eq!(card_summary(&card), "请帮忙看下 attention.rs 的改动。");

        // Aggregated outbox row hides the third summary line because its status line already gives the counts.
        let mut child = item("outbox:1", false, true);
        child.title = "发给 bob".into();
        child.summary = Some("同步测试结果".into());
        child.body = "同步测试结果".into();
        assert!(row_has_summary(&child));
        let group = outbox(vec![child]);
        assert!(!row_has_summary(&group));
    }
}
