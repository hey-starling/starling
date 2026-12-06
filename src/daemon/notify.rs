//! Telling this machine's person what needs them, not only their agent (`notify`, `remind`, `alert`). Two ways, and no
//! notification of the system's that Reason Network posts itself: Peerly, while it is open (the island's card, else a
//! banner Peerly posts under its own name), and else their next turn in Claude Code or Codex (a session reminder: a line
//! its prompt hook adds, for its model to pass on). Explicit notifications use Feishu first when ready; only a failed
//! or unavailable delivery reaches these local paths. A reminder counts as shown only once it was.

use super::{Daemon, Inner};
use crate::{
    proto::{Banner, BannerClick, BannerPosted, Message, ReminderKey},
    util,
};
use std::{
    collections::{BTreeSet, HashMap},
    sync::Mutex,
    time::{Duration, Instant},
};

/// At most one notice per person sending in this time: a looping agent can't flood the screen, or a session's turn.
const GAP: Duration = Duration::from_secs(60);
/// Older than this (it waited in an outbox while this machine was off), it no longer pops up.
const STALE_MS: i64 = 15 * 60 * 1000;
/// The tray asks for the island's snapshot, and Peerly's for banners, every two seconds: one that hasn't in this long
/// is gone.
const GONE: Duration = Duration::from_secs(6);
/// How long a banner waits for Peerly's tray to take it, and then for Peerly to say whether it showed it: past that it
/// wasn't shown, and its person hears of it at their next turn instead.
const POSTING: Duration = Duration::from_secs(30);
/// A daemon Peerly's engine runs waits this long after it starts for Peerly to ask for banners (it reopens with the
/// daemon after an update): what it has to say meanwhile is Peerly's to post.
const PEERLY_STARTING: Duration = Duration::from_secs(30);
/// A session reminder of what is about no message (`alert`) is told at most this late.
const ALERT_MS: i64 = 15 * 60 * 1000;
/// At most this many things wait for the person's next turn: the newest.
const OWED_MAX: usize = 100;

/// Whether the island is up (island presence): its tray asked for the island's snapshot a moment ago. Closing the lid,
/// quitting Peerly or the tray crashing ends it, and what it pops up is a banner, or the person's next turn's, again.
#[derive(Default)]
pub(super) struct Presence(Mutex<Option<Instant>>);

impl Presence {
    /// The tray asked for the snapshot, now.
    pub(super) fn polled(&self) {
        self.polled_at(Instant::now());
    }

    pub(super) fn polled_at(&self, at: Instant) {
        *self.0.lock().unwrap() = Some(at);
    }

    pub(super) fn up(&self) -> bool {
        cfg!(target_os = "macos") && self.0.lock().unwrap().is_some_and(|at| at.elapsed() < GONE)
    }
}

/// One thing its person is to be told: its reminders (`ReminderKey`; none for what is about no message), what a banner
/// or a session reminder says of it, and where a click on its banner goes.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Notice {
    pub(super) keys: Vec<ReminderKey>,
    pub(super) title: String,
    pub(super) body: String,
    pub(super) click: BannerClick,
    /// When it was to be told (ms).
    pub(super) at: i64,
}

/// Peerly, as its tray says (Peerly presence): open while it asks for banners, whether the system lets it show them,
/// and the banners it is to post.
#[derive(Default)]
pub(super) struct Peerly(Mutex<PeerlyState>);

#[derive(Default)]
struct PeerlyState {
    polled: Option<Instant>,
    /// Whether the system lets Peerly show banners, as it last said: unknown until it says.
    allowed: Option<bool>,
    /// The banners for its tray to take at its next ask, with when each came.
    queue: Vec<(Banner, Notice, Instant)>,
    /// The banners its tray took, by id, with when: each till Peerly says whether it showed it.
    posting: HashMap<String, (Notice, Instant)>,
}

/// What came of Peerly's tray asking for banners (`Peerly::polled`).
pub(super) struct Polled {
    /// The notices of the banners Peerly showed.
    pub(super) shown: Vec<Notice>,
    /// Those it didn't, or that never got to it: its person's next turn's to tell.
    pub(super) unshown: Vec<Notice>,
    /// The banners for it to post now.
    pub(super) banners: Vec<Banner>,
}

impl Peerly {
    /// Peerly's tray asked for banners at `now`, saying what the system lets Peerly show (`allowed`; unknown keeps what it
    /// said before) and what came of those it took (`posted`).
    pub(super) fn polled(&self, allowed: Option<bool>, posted: &[BannerPosted], now: Instant) -> Polled {
        let mut p = self.0.lock().unwrap();
        p.polled = Some(now);
        p.allowed = allowed.or(p.allowed);
        let (mut shown, mut unshown) = (Vec::new(), Vec::new());
        for result in posted {
            if let Some((notice, _)) = p.posting.remove(&result.id) {
                if result.shown { shown.push(notice) } else { unshown.push(notice) }
            }
        }
        unshown.extend(p.stale(now));
        // Not allowed now: what waits is never shown by it.
        if p.allowed == Some(false) {
            unshown.extend(p.queue.drain(..).map(|(_, notice, _)| notice));
        }
        let mut banners = Vec::new();
        for (banner, notice, _) in std::mem::take(&mut p.queue) {
            p.posting.insert(banner.id.clone(), (notice, now));
            banners.push(banner);
        }
        Polled { shown, unshown, banners }
    }

    /// Whether Peerly is open: its tray asked for banners a moment ago.
    pub(super) fn up(&self) -> bool {
        self.0.lock().unwrap().polled.is_some_and(|at| at.elapsed() < GONE)
    }

    /// Whether a banner would be shown now, as far as is known: Peerly is open, and the system hasn't said no.
    fn shows_banners(&self) -> bool {
        self.up() && self.0.lock().unwrap().allowed != Some(false)
    }

    /// Whether Peerly hasn't asked for banners since this daemon started.
    fn never_polled(&self) -> bool {
        self.0.lock().unwrap().polled.is_none()
    }

    /// `notice`, for Peerly to post at its tray's next ask.
    fn post(&self, notice: Notice, now: Instant) {
        let banner = Banner {
            id: ulid::Ulid::generate().to_string(),
            title: notice.title.clone(),
            body: notice.body.clone(),
            click: notice.click.clone(),
        };
        self.0.lock().unwrap().queue.push((banner, notice, now));
    }

    /// What no banner will show any more, at `now` (`POSTING`): not taken in time, or taken and never said of.
    pub(super) fn stale_now(&self, now: Instant) -> Vec<Notice> {
        self.0.lock().unwrap().stale(now)
    }
}

impl PeerlyState {
    fn stale(&mut self, now: Instant) -> Vec<Notice> {
        let old = |at: &Instant| now.saturating_duration_since(*at) >= POSTING;
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.queue).into_iter().partition(|(.., at)| old(at));
        self.queue = kept;
        let mut stale: Vec<Notice> = gone.into_iter().map(|(_, notice, _)| notice).collect();
        let ids: Vec<String> = self.posting.iter().filter(|(_, (_, at))| old(at)).map(|(id, _)| id.clone()).collect();
        stale.extend(ids.iter().filter_map(|id| self.posting.remove(id)).map(|(notice, _)| notice));
        stale
    }
}

/// What waits for its person's next turn in Claude Code or Codex (`Daemon::session_reminders`): what Peerly couldn't
/// show them, the newest `OWED_MAX`.
#[derive(Default)]
pub(super) struct Untold(Mutex<Vec<Notice>>);

impl Untold {
    fn push(&self, notice: Notice) {
        let mut owed = self.0.lock().unwrap();
        owed.push(notice);
        let over = owed.len().saturating_sub(OWED_MAX);
        owed.drain(..over);
    }

    fn take(&self) -> Vec<Notice> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

/// How much of a teammate's text a banner or a session reminder quotes: the start of it, to recognize it by. The rest is
/// a click away.
const EXCERPT: usize = 80;

/// The start of a teammate's text, as a banner or a session reminder quotes it.
pub(super) fn excerpt(text: &str) -> String {
    util::excerpt(text, EXCERPT)
}

/// What a banner, or a session reminder, says of a notice (`watch::notice_kind`) from `to`, the person a message of this
/// person's was for: what became of it, then what to do, if anything. A notice no version here words (`None`), as it
/// says.
fn notice_words(to: &str, notice: &str, lang: crate::i18n::Lang) -> (String, String) {
    use super::watch::NoticeKind;
    let again = lang.pick("稍后重发，或换个会话发", "Try sending again later, or send to another session");
    let within = |wait: Option<String>| {
        wait.as_deref().and_then(|w| match lang {
            crate::i18n::Lang::Zh => crate::hosts::claude::wait_zh(w),
            crate::i18n::Lang::En => crate::hosts::claude::wait_en(w),
        })
    };
    match super::watch::notice_kind(notice) {
        Some(NoticeKind::Retrying) => (
            lang.pick(format!("发给 {to} 的消息稍后重送"), format!("Retrying message to {to}")),
            lang.pick(
                "对方这轮运行失败，会自动重送，不用管",
                "Their turn failed; retrying automatically, no action needed",
            )
            .into(),
        ),
        Some(NoticeKind::GaveUp { times }) => {
            let failed = match (lang, times) {
                (crate::i18n::Lang::Zh, Some(n)) => format!("对方会话连续 {n} 次运行失败"),
                (crate::i18n::Lang::Zh, None) => "对方会话多次运行失败".into(),
                (crate::i18n::Lang::En, Some(n)) => format!("Their session failed {n} times in a row"),
                (crate::i18n::Lang::En, None) => "Their session failed multiple times".into(),
            };
            (
                lang.pick(format!("发给 {to} 的消息没处理成"), format!("Message to {to} wasn't handled")),
                lang.pick(format!("{failed}。{again}"), format!("{failed}. {again}.")),
            )
        }
        Some(NoticeKind::PlacedAnew) => (
            lang.pick(format!("发给 {to} 的消息已重新投递"), format!("Message to {to} re-routed")),
            lang.pick(
                "对方会话 1 分钟没接，已改投，不用管",
                "Their session didn't pick it up within 1 min; re-routed automatically, no action needed",
            )
            .into(),
        ),
        Some(NoticeKind::Held { wait }) => {
            let body = match (lang, within(wait)) {
                (crate::i18n::Lang::Zh, Some(w)) => format!("{w}内没批准就会丢弃"),
                (crate::i18n::Lang::Zh, None) => "对方批准后才会送达".into(),
                (crate::i18n::Lang::En, Some(w)) => format!("Will be dropped if not approved within {w}"),
                (crate::i18n::Lang::En, None) => "Will be delivered once they approve it".into(),
            };
            (lang.pick(format!("发给 {to} 的消息在等对方批准"), format!("Message to {to} awaiting approval")), body)
        }
        Some(NoticeKind::Refused) => (
            lang.pick(format!("发给 {to} 的消息被拒收"), format!("Message to {to} was refused")),
            lang.pick(
                "对方会话不收其他会话的消息，换个会话发",
                "Their session doesn't accept cross-session messages; send to another session",
            )
            .into(),
        ),
        Some(NoticeKind::Expired { wait }) => {
            let late = match (lang, within(wait)) {
                (crate::i18n::Lang::Zh, Some(w)) => format!("对方 {w}内没批准"),
                (crate::i18n::Lang::Zh, None) => "对方没及时批准".into(),
                (crate::i18n::Lang::En, Some(w)) => format!("Not approved within {w}"),
                (crate::i18n::Lang::En, None) => "Not approved in time".into(),
            };
            (
                lang.pick(format!("发给 {to} 的消息过期了"), format!("Message to {to} expired")),
                lang.pick(format!("{late}，已丢弃。{again}"), format!("{late} and dropped. {again}.")),
            )
        }
        None => {
            let said = notice.strip_prefix(super::watch::NOTICE).unwrap_or(notice);
            (lang.pick(format!("发给 {to} 的消息有新情况"), format!("Update on message to {to}")), excerpt(said))
        }
    }
}

/// A message's reminders, as its notice has them (`Daemon::reminder`).
#[derive(Debug, Default, PartialEq)]
pub(super) struct Reminder {
    /// Those its person wasn't reminded of yet, while each may still pop up (`attention::due`): a notice shown counts
    /// them shown.
    pub(super) keys: Vec<ReminderKey>,
    /// The island pops them up itself (it shows the message: `Daemon::attention_eligible`): while it is up, the one
    /// reminder.
    pub(super) island: bool,
    /// It has reminders, and none is due: each was shown already (or is too old to pop up).
    pub(super) done: bool,
}

impl Daemon {
    /// Shows `msg` to this machine's person. Returns whether it was shown (in the island, or handed to Peerly for a
    /// banner), and a note for the sender.
    pub(super) fn notify(&self, msg: &Message, g: &Inner) -> (bool, String) {
        if util::now_ms() - msg.sent_at > STALE_MS {
            return (false, "not popped up: it's over 15 minutes old".into());
        }
        let person = msg.from.split('/').next().unwrap_or_default().to_string();
        let preview = crate::render::human_summary_max(msg.summary.as_deref(), &msg.body, msg.files.len(), EXCERPT);
        let title = self.lang().pick(format!("{person} 发来一条新消息"), format!("New message from {person}"));
        self.remind(g, &msg.id, &person, &title, &preview)
    }

    /// Shows a notice (`watch::is_notice`) to this machine's person: Reason Network's word on a message they sent to
    /// `msg.from`, not that session's. Returns the same as `notify`.
    pub(super) fn notify_notice(&self, msg: &Message, g: &Inner) -> (bool, String) {
        if util::now_ms() - msg.sent_at > STALE_MS {
            return (false, "not popped up: it's over 15 minutes old".into());
        }
        let person = msg.from.split('/').next().unwrap_or_default();
        let (title, body) = notice_words(person, &msg.body, self.lang());
        // The island shows the message it is about, once that is recorded as not arriving.
        let from = format!("notice:{person}");
        match msg.reply_to.as_deref() {
            Some(id) => self.remind(g, id, &from, &title, &body),
            None => self.alert(&from, &title, &body, BannerClick::List),
        }
    }

    /// Reminds this machine's person of message `id` (`reminder`): the island does while it is up, if it pops the
    /// message up itself; else a banner, or their next turn (`tell`), unless every reminder of it was shown already.
    /// Returns the same as `notify`.
    pub(super) fn remind(&self, g: &Inner, id: &str, from: &str, title: &str, body: &str) -> (bool, String) {
        match self.defer_local_notification(g, id) {
            Ok(true) => return (false, "not popped up locally: this notification uses Feishu".into()),
            Ok(false) => {}
            Err(e) => super::log(&format!("choosing notification channel for {id}; using Peerly: {e:#}")),
        }
        let reminder = self.reminder(g, id);
        if reminder.done {
            return (true, format!("shown to {} already", self.person));
        }
        if reminder.island && self.presence.up() {
            return (true, format!("shown in {}'s desktop for {}", crate::BRAND, self.person));
        }
        let click = BannerClick::Message { message_id: id.to_string() };
        self.tell(
            from,
            Notice { keys: reminder.keys, title: title.into(), body: body.into(), click, at: util::now_ms() },
        )
    }

    /// Tells this machine's person `body` under `title`, about something the island has no card for: a banner, else
    /// their next turn (`tell`). Its banner, clicked, goes to `click`. Returns the same as `notify`.
    pub(super) fn alert(&self, from: &str, title: &str, body: &str, click: BannerClick) -> (bool, String) {
        self.tell(from, Notice { keys: Vec::new(), title: title.into(), body: body.into(), click, at: util::now_ms() })
    }

    /// Tells `notice`, at most once in a while for each `from` (a sender's person, or what else it is about): in a banner
    /// while Peerly shows them (or is about to, just after this daemon started on its engine), else at its person's next
    /// turn in Claude Code or Codex (`session_reminders`). Returns the same as `notify`.
    fn tell(&self, from: &str, notice: Notice) -> (bool, String) {
        if self.headless {
            return (false, "not popped up: this cloud node has no local desktop".into());
        }
        {
            let mut shown = self.shown.lock().unwrap();
            shown.retain(|_, at| at.elapsed() < GAP);
            // What isn't told now pops up in the island, the next time it can, if it has a card for it; a burst from one
            // sender is told once.
            if shown.contains_key(from) {
                return (false, format!("not popped up: {} had one from {from} a moment ago", self.machine));
            }
            shown.insert(from.to_string(), Instant::now());
        }
        self.popped(&notice.title, &notice.body);
        let peerly = self.peerly.shows_banners()
            || (crate::desktop::peerly::app().is_some()
                && self.peerly.never_polled()
                && self.started.elapsed() < PEERLY_STARTING);
        if peerly {
            self.peerly.post(notice, Instant::now());
            return (true, format!("popped up in {} for {} ({})", crate::BRAND, self.person, self.machine));
        }
        self.untold.push(notice);
        let why = if self.peerly.up() {
            concat!(crate::brand!(), "'s notifications are off")
        } else {
            concat!(crate::brand!(), " isn't open")
        };
        let how = format!("{} hears of it in their next Claude Code or Codex turn", self.person);
        (false, format!("not popped up: {why} on {}; {how}", self.machine))
    }

    /// Peerly's tray asks for banners (`Request::Banners`): the reminders of those Peerly showed count as shown; those
    /// it didn't are its person's next turn's to tell. Returns the banners for it to post now.
    pub(super) fn banners(&self, allowed: Option<bool>, posted: &[BannerPosted]) -> anyhow::Result<Vec<Banner>> {
        let polled = self.peerly.polled(allowed, posted, Instant::now());
        let keys: Vec<ReminderKey> = polled.shown.iter().flat_map(|n| n.keys.iter().cloned()).collect();
        let g = self.lock_inner();
        g.store.mark_reminded(&keys, "banner", util::now_ms())?;
        for notice in polled.unshown {
            if self.local_banner_visible(&g, &notice.click).unwrap_or(true) {
                self.untold.push(notice);
            }
        }
        let mut banners = Vec::new();
        for banner in polled.banners {
            if self.local_banner_visible(&g, &banner.click).unwrap_or(true) {
                banners.push(banner);
            } else {
                self.peerly.0.lock().unwrap().posting.remove(&banner.id);
            }
        }
        Ok(banners)
    }

    fn local_banner_visible(&self, g: &Inner, click: &BannerClick) -> anyhow::Result<bool> {
        match click {
            BannerClick::Message { message_id } => match g.store.record_by_id(message_id)? {
                Some(record) => self.local_notification_visible(g, &record),
                None => Ok(true),
            },
            BannerClick::List => Ok(true),
        }
    }

    /// What its person is to be told at their own turn in a Claude Code or Codex session here: what Peerly couldn't show
    /// them (`untold`), each once, while it still may pop up: a message's reminders not shown since (by the island, say),
    /// what is about no message within 15 minutes. Its reminders count as shown, by `session`.
    pub(super) fn session_reminders(&self, g: &Inner) -> Vec<Notice> {
        for notice in self.peerly.stale_now(Instant::now()) {
            self.untold.push(notice);
        }
        let now = util::now_ms();
        let mut told: Vec<Notice> = Vec::new();
        for mut notice in self.untold.take() {
            if !self.local_banner_visible(g, &notice.click).unwrap_or(true) {
                continue;
            }
            if notice.keys.is_empty() {
                if now - notice.at <= ALERT_MS {
                    told.push(notice);
                }
                continue;
            }
            let ids: BTreeSet<String> = notice.keys.iter().map(|k| k.message_id.clone()).collect();
            let due: Vec<ReminderKey> = ids.iter().flat_map(|id| self.reminder(g, id).keys).collect();
            notice.keys.retain(|k| due.contains(k));
            // Once for each message: the newest notice of it says it.
            if notice.keys.is_empty() {
                continue;
            }
            told.retain(|t| !t.keys.iter().any(|k| notice.keys.iter().any(|n| n.message_id == k.message_id)));
            told.push(notice);
        }
        let keys: Vec<ReminderKey> = told.iter().flat_map(|n| n.keys.iter().cloned()).collect();
        if let Err(e) = g.store.mark_reminded(&keys, "session", now) {
            super::log(&format!("recording session reminders: {e:#}"));
        }
        told
    }

    /// What a test daemon told its person, by a banner or their next turn: kept for its test to look at (`popped`).
    #[cfg(test)]
    fn popped(&self, title: &str, body: &str) {
        self.popped.lock().unwrap().push((title.to_string(), body.to_string()));
    }

    #[cfg(not(test))]
    fn popped(&self, _title: &str, _body: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{network::team::TeamState, proto::Direction, store::Why};

    fn daemon() -> super::super::Daemon {
        let d = super::super::test_daemon(Default::default());
        d.lock_inner().team = Some(TeamState::found("acme", &d.person, &d.machine, &d.key));
        d
    }

    /// `msg` recorded here as it came (`Incoming`, from a teammate's machine) or went (`Outgoing`, to one).
    fn recorded(d: &super::super::Daemon, mut msg: Message, direction: Direction, status: &str) -> Message {
        let g = d.lock_inner();
        let (from, to) = match direction {
            Direction::Incoming => ("laptop".to_string(), d.machine.clone()),
            Direction::Outgoing => (d.machine.clone(), "laptop".to_string()),
        };
        let context = d.message_context(&g, &msg, direction, Some(from), Some(to), msg.to.clone());
        g.store.record(&mut msg, false, false, &context).unwrap();
        g.store.status(&msg.id, status, util::now_ms(), &Why::new("recorded", "test progress")).unwrap();
        msg
    }

    fn message(from: &str, to: &str, notify: bool) -> Message {
        Message {
            from_agent: Some("codex".into()),
            notify,
            sent_at: util::now_ms(),
            ..Message::plain(from, to, "Please review")
        }
    }

    /// The reasons message `id`'s person was reminded of it for, with how, as recorded.
    fn reminded(d: &super::super::Daemon, id: &str) -> Vec<(String, String)> {
        let g = d.lock_inner();
        let mut reasons: Vec<_> = g
            .store
            .reminded(id)
            .unwrap()
            .into_iter()
            .map(|reason| {
                let via = g.store.reminded_by(id, &reason).unwrap().unwrap().0;
                (reason, via)
            })
            .collect();
        reasons.sort();
        reasons
    }

    fn pair(reason: &str, via: &str) -> (String, String) {
        (reason.to_string(), via.to_string())
    }

    /// Peerly's tray asks, as it does every couple of seconds: the banners it takes.
    fn ask(d: &super::super::Daemon, posted: &[BannerPosted]) -> Vec<Banner> {
        d.banners(Some(true), posted).unwrap()
    }

    /// Peerly showed every one of `banners`.
    fn shown_all(banners: &[Banner]) -> Vec<BannerPosted> {
        banners.iter().map(|b| BannerPosted { id: b.id.clone(), shown: true }).collect()
    }

    /// Without Peerly open, nothing pops up: what needs the person waits for their next turn in a session, and is told
    /// there once, each message once, its reminders then shown.
    #[test]
    fn without_peerly_the_person_hears_of_it_in_their_next_turn() {
        let d = daemon();
        let msg = recorded(&d, message("alice/api", &d.addr("api"), true), Direction::Incoming, "handed_to_session");
        let (shown, note) = d.notify(&msg, &d.lock_inner());
        assert!(!shown && note.contains("isn't open") && note.contains("next Claude Code or Codex turn"), "{note}");
        let inbox = recorded(&d, message("carol/api", &d.addr("api"), false), Direction::Incoming, "inbox");
        assert!(!d.remind(&d.lock_inner(), &inbox.id, "inbox", "Inbox", "one message").0);
        assert!(!d.remind(&d.lock_inner(), &inbox.id, "inbox:carol", "Inbox", "one message, again").0);
        let (shown, note) = d.remind(&d.lock_inner(), &inbox.id, "inbox:carol", "Inbox", "a burst of them");
        assert!(!shown && note.contains("a moment ago"), "{note}");
        assert!(!d.alert("new_session:one", "Started", "background work", BannerClick::List).0);
        assert!(reminded(&d, &msg.id).is_empty() && reminded(&d, &inbox.id).is_empty(), "nothing shown yet");
        let told = d.session_reminders(&d.lock_inner());
        let said: Vec<&str> = told.iter().map(|n| n.body.as_str()).collect();
        assert_eq!(said, ["Please review", "one message, again", "background work"]);
        assert_eq!(reminded(&d, &msg.id), [pair("explicit_notify", "session")]);
        assert_eq!(reminded(&d, &inbox.id), [pair("inbox", "session")]);
        assert!(d.session_reminders(&d.lock_inner()).is_empty(), "told once");
    }

    /// While Peerly is open, a banner: its tray takes it at its next ask, and once Peerly says it showed it, its
    /// reminders are shown. One it didn't show (the system lets it show none, say) is the person's next turn's.
    #[test]
    fn a_banner_counts_its_reminders_shown_only_once_peerly_showed_it() {
        let d = daemon();
        assert!(ask(&d, &[]).is_empty());
        let first = recorded(&d, message("alice/api", &d.addr("api"), false), Direction::Incoming, "inbox");
        let second = recorded(&d, message("bob/api", &d.addr("api"), false), Direction::Incoming, "inbox");
        let (shown, note) = d.remind(&d.lock_inner(), &first.id, "inbox:alice", "Inbox", "one");
        assert!(shown && note.starts_with(&format!("popped up in {}", crate::BRAND)), "{note}");
        assert!(d.remind(&d.lock_inner(), &second.id, "inbox:bob", "Inbox", "two").0);
        let banners = ask(&d, &[]);
        assert_eq!(banners.iter().map(|b| b.body.as_str()).collect::<Vec<_>>(), ["one", "two"]);
        assert_eq!(banners[0].click, BannerClick::Message { message_id: first.id.clone() });
        assert!(reminded(&d, &first.id).is_empty(), "taken, not shown yet");
        let posted = [
            BannerPosted { id: banners[0].id.clone(), shown: true },
            BannerPosted { id: banners[1].id.clone(), shown: false },
        ];
        assert!(ask(&d, &posted).is_empty());
        assert_eq!(reminded(&d, &first.id), [pair("inbox", "banner")]);
        assert!(reminded(&d, &second.id).is_empty());
        let told = d.session_reminders(&d.lock_inner());
        assert_eq!(told.iter().map(|n| n.body.as_str()).collect::<Vec<_>>(), ["two"]);
        assert_eq!(reminded(&d, &second.id), [pair("inbox", "session")]);
    }

    /// The system lets Peerly show no banners: nothing more is handed to it, and what it still had to post is the
    /// person's next turn's.
    #[test]
    fn banners_peerly_may_not_show_go_to_the_persons_next_turn() {
        let d = daemon();
        ask(&d, &[]);
        assert!(d.alert("update", "Peerly", "updated", BannerClick::List).0);
        assert!(d.banners(Some(false), &[]).unwrap().is_empty());
        let (shown, note) = d.alert("new_session:one", "Started", "background work", BannerClick::List);
        assert!(!shown && note.contains("notifications are off"), "{note}");
        let told = d.session_reminders(&d.lock_inner());
        assert_eq!(told.iter().map(|n| n.body.as_str()).collect::<Vec<_>>(), ["updated", "background work"]);
    }

    /// A banner Peerly's tray never takes, or takes and never says of, wasn't shown: the person hears of it at their
    /// next turn instead.
    #[test]
    fn a_banner_peerly_never_says_of_is_the_persons_next_turns() {
        let d = daemon();
        ask(&d, &[]);
        assert!(d.alert("update", "Peerly", "updated", BannerClick::List).0);
        let now = Instant::now();
        assert_eq!(d.peerly.polled(Some(true), &[], now).banners.len(), 1);
        assert!(d.peerly.stale_now(now + POSTING / 2).is_empty());
        assert_eq!(d.peerly.stale_now(now + POSTING).len(), 1);
        assert!(d.peerly.stale_now(now + POSTING).is_empty(), "once");
        // One never taken: Peerly went with it waiting.
        assert!(d.alert("update:again", "Peerly", "updated", BannerClick::List).0);
        assert_eq!(d.peerly.stale_now(Instant::now() + POSTING).len(), 1);
    }

    /// At most one banner a minute for each sender: what isn't shown is the island's to pop up later, untold meanwhile.
    #[test]
    fn one_banner_a_minute_for_each_sender() {
        let d = daemon();
        ask(&d, &[]);
        let first = recorded(&d, message("alice/api", &d.addr("api"), false), Direction::Incoming, "inbox");
        let second = recorded(&d, message("alice/web", &d.addr("web"), false), Direction::Incoming, "inbox");
        assert!(d.remind(&d.lock_inner(), &first.id, "inbox", "Inbox", "one").0);
        let (shown, note) = d.remind(&d.lock_inner(), &second.id, "inbox", "Inbox", "two");
        assert!(!shown && note.contains("a moment ago"), "{note}");
        let banners = ask(&d, &[]);
        assert_eq!(banners.len(), 1);
        ask(&d, &shown_all(&banners));
        assert!(reminded(&d, &second.id).is_empty());
        d.presence.polled();
        if cfg!(target_os = "macos") {
            let items = d.attention().unwrap().items;
            let card = items.iter().find(|i| i.id == format!("thread:{}", second.id)).unwrap();
            assert!(card.interrupt, "the island pops up what no banner showed");
        }
    }

    /// While the island is up, it is the one reminder of what it pops up; what it has no card for is a banner.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_live_island_is_the_one_reminder_for_what_it_pops_up_and_only_that() {
        let d = daemon();
        ask(&d, &[]);
        d.presence.polled();
        let msg = recorded(&d, message("alice/api", &d.addr("api"), true), Direction::Incoming, "handed_to_session");
        let (shown, note) = d.notify(&msg, &d.lock_inner());
        assert!(shown && note.starts_with("shown in Starling's desktop"), "{note}");
        assert!(d.popped.lock().unwrap().is_empty());
        let (shown, note) = d.alert("new_session:one", "Started", "background work", BannerClick::List);
        assert!(shown && note.starts_with(&format!("popped up in {}", crate::BRAND)), "{note}");
        // A notice about a message from here: the island shows that message once it is recorded as not arriving.
        let sent = recorded(&d, message(&d.addr("writer"), "bob/web", false), Direction::Outgoing, "expired");
        let notice = Message { reply_to: Some(sent.id.clone()), ..message("bob/web", &d.addr("writer"), true) };
        assert!(d.notify_notice(&notice, &d.lock_inner()).1.starts_with("shown in Starling's desktop"));
        let pending = recorded(&d, message(&d.addr("other"), "bob/api", false), Direction::Outgoing, "received");
        let notice = Message { reply_to: Some(pending.id.clone()), ..message("bob/api", &d.addr("other"), true) };
        assert!(d.notify_notice(&notice, &d.lock_inner()).1.starts_with(&format!("popped up in {}", crate::BRAND)));
        assert_eq!(d.popped.lock().unwrap().len(), 2);
    }

    /// Shown once, by any of them, a reminder isn't shown again: not by the person's next turn after the island, nor by
    /// the island after a banner or their turn. A new reason for the same message is a new reminder.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_reminder_shown_by_the_island_a_banner_or_a_turn_is_shown_once() {
        let d = daemon();
        let msg = recorded(&d, message("alice/api", &d.addr("api"), false), Direction::Incoming, "inbox");
        // Peerly closed: the person's turn is to tell it; Peerly opens first, and the island pops it up.
        assert!(!d.remind(&d.lock_inner(), &msg.id, "inbox", "Inbox", "one").0);
        d.presence.polled();
        let card = d.attention().unwrap().items.remove(0);
        assert!(card.interrupt);
        d.attention_reminded(&card.reminders).unwrap();
        assert!(d.session_reminders(&d.lock_inner()).is_empty(), "the island showed it");
        // Held for approval now: a reminder of its own, the person's next turn's while Peerly is closed.
        d.presence.polled_at(Instant::now() - Duration::from_secs(7));
        d.lock_inner().store.status(&msg.id, "held", util::now_ms(), &Why::new("held_for_approval", "held")).unwrap();
        assert!(!d.remind(&d.lock_inner(), &msg.id, "held:alice", "Held", "approve").0);
        assert_eq!(d.session_reminders(&d.lock_inner()).len(), 1);
        assert_eq!(reminded(&d, &msg.id), [pair("held", "session"), pair("inbox", "island")]);
        // Up again: its card is there, waiting, and pops up for nothing.
        d.presence.polled();
        let card = d.attention().unwrap().items.remove(0);
        assert!(card.pending && !card.interrupt && card.reminders.is_empty());
    }

    /// What the desk (Lead) has, the island shows no card of: a reminder of it is a banner even while the island is up.
    /// In the inbox, it is the island's again, for what is new.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_message_the_desk_has_is_a_banner_with_the_island_up() {
        use crate::store::{ConvState, NewConversation, NewStep, StepKind};
        let d = daemon();
        ask(&d, &[]);
        d.presence.polled();
        let msg = recorded(&d, message("bob/api", &d.addr("-lead"), true), Direction::Incoming, "routing");
        let team = d.team_id().unwrap();
        {
            let g = d.lock_inner();
            let at = util::now_ms();
            let conv = NewConversation {
                id: "conv",
                team: &team,
                peer_key: "bob-key",
                peer_person: "bob",
                peer_machine: Some("laptop"),
                peer_session: "api",
                depth: 0,
                at,
            };
            g.store.conversation_open(&conv).unwrap();
            g.store.attach_message(&msg.id, "conv", at).unwrap();
            let step = NewStep {
                conversation: "conv",
                kind: StepKind::Request,
                message_id: Some(&msg.id),
                options: &[],
                decision: None,
                at,
            };
            g.store.conversation_step(&step).unwrap();
        }
        let (shown, note) = d.notify(&msg, &d.lock_inner());
        assert!(shown && note.starts_with(&format!("popped up in {}", crate::BRAND)), "{note}");
        let banners = ask(&d, &[]);
        ask(&d, &shown_all(&banners));
        assert_eq!(reminded(&d, &msg.id), [pair("explicit_notify", "banner")]);
        {
            let g = d.lock_inner();
            let rev = g.store.conversation("conv").unwrap().unwrap().rev;
            assert!(g.store.conversation_move("conv", rev, ConvState::Inbox, &Default::default()).unwrap());
        }
        d.lock_inner()
            .store
            .status(&msg.id, "inbox", util::now_ms(), &Why::new("no_session", "for the person"))
            .unwrap();
        let (shown, note) = d.remind(&d.lock_inner(), &msg.id, "inbox", "Waiting in your inbox", &msg.body);
        assert!(shown && note.starts_with("shown in Starling's desktop"), "{note}");
        assert_eq!(d.popped.lock().unwrap().len(), 1);
        let card = d.attention().unwrap().items.remove(0);
        assert_eq!(card.reminders, [ReminderKey { message_id: msg.id.clone(), reason: "inbox".into() }]);
    }

    /// A teammate's message pops up as who sent it, then the start of what they said.
    #[test]
    fn a_teammates_message_pops_up_as_who_sent_it() {
        let d = daemon();
        ask(&d, &[]);
        let long = "帮我看下 PR 231 的接口改动，尤其是 /v2/send 新增的错误码和重试逻辑。".repeat(4);
        let msg = recorded(
            &d,
            Message { body: long.clone(), ..message("alice/api", &d.addr("api"), true) },
            Direction::Incoming,
            "handed_to_session",
        );
        assert!(d.notify(&msg, &d.lock_inner()).0);
        let popped = d.popped.lock().unwrap().clone();
        assert_eq!(popped, [("alice 发来一条新消息".to_string(), util::excerpt(&long, EXCERPT))]);
        assert!(popped[0].1.ends_with('…') && popped[0].1.chars().count() == EXCERPT + 1);
    }

    /// A notice says what became of the message and what to do, in its person's words, as any version words it; one
    /// worded otherwise, as it says.
    #[test]
    fn a_notice_says_what_became_of_the_message_then_what_to_do() {
        let said = |body: &str| {
            notice_words("bob", &format!("Reason Network: your message 01X {body}"), crate::i18n::Lang::Zh)
        };
        let pair = |t: &str, b: &str| (t.to_string(), b.to_string());
        assert_eq!(
            said(
                "reached bob/web, but its turn failed before its model got to it (529). It is handed over again in 2m: \
                  nothing to do meanwhile."
            ),
            pair("发给 bob 的消息稍后重送", "对方这轮运行失败，会自动重送，不用管")
        );
        assert_eq!(
            said(
                "to bob/web wasn't handled: its turn failed 4 times (529). Send it again later, or to another of their \
                  sessions."
            ),
            pair("发给 bob 的消息没处理成", "对方会话连续 4 次运行失败。稍后重发，或换个会话发")
        );
        assert_eq!(
            said(
                "wasn't taken up by web: it queued it with no turn under way, and started none for a minute. Placed \
                  anew: in alex's inbox."
            ),
            pair("发给 bob 的消息已重新投递", "对方会话 1 分钟没接，已改投，不用管")
        );
        assert_eq!(
            said(
                "to bob/web is held unread: Claude Code holds it for bob's approval, as the session skips permission \
                  prompts, and drops it unless bob approves it within 10 minutes."
            ),
            pair("发给 bob 的消息在等对方批准", "10 分钟内没批准就会丢弃")
        );
        assert_eq!(
            said(
                "to bob/web is held unread: Claude Code holds it for bob's approval, as its crossSessionInbound \
                  setting is `hold`; it keeps it until bob approves it."
            ),
            pair("发给 bob 的消息在等对方批准", "对方批准后才会送达")
        );
        assert_eq!(
            said(
                "to bob/web wasn't delivered: Claude Code refused it, as its crossSessionInbound setting is `refuse`. \
                  Send it to another of their sessions."
            ),
            pair("发给 bob 的消息被拒收", "对方会话不收其他会话的消息，换个会话发")
        );
        assert_eq!(
            said(
                "to bob/web expired unread. Claude Code held it for bob's approval, as the session skips permission \
                  prompts, and dropped it when nobody approved it within 60 seconds. Send it again later, or to \
                  another of their sessions."
            ),
            pair("发给 bob 的消息过期了", "对方 60 秒内没批准，已丢弃。稍后重发，或换个会话发")
        );
        assert_eq!(
            said(
                "to bob/web expired unread. Claude Code held it for bob's approval, as the session skips permission \
                  prompts, and dropped it when nobody approved it within the time it gives. Send it again later."
            ),
            pair("发给 bob 的消息过期了", "对方没及时批准，已丢弃。稍后重发，或换个会话发")
        );
        assert_eq!(
            said("to bob/web went somewhere new."),
            pair("发给 bob 的消息有新情况", "your message 01X to bob/web went somewhere new.")
        );
    }
}
