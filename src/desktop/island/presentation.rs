//! When the island opens, shows a horizontal reminder toast and closes: hover, clicks, reminders, cooldowns.
use super::card::{
    Interaction, can_mark_viewed, carries_message, expiring, failed, failed_count, go, outbox_counts, outbox_items,
};
use super::time::countdown;
use crate::i18n::Lang;
use crate::proto::{Attention, AttentionItem, ReminderKey};
use std::collections::{BTreeSet, HashSet};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum OpenReason {
    Hover,
    Click,
}

/// One display frame: how often a running transition or the hover delay is sampled.
pub(super) const FRAME: Duration = Duration::from_micros(16_667);
/// The longest wait for input, which is also how late a daemon snapshot can be shown.
const IDLE: Duration = Duration::from_millis(500);
/// At most one reminder toast widens by itself in this time; what comes meanwhile waits for its end.
const COOLDOWN: Duration = Duration::from_secs(60);
/// How long a collapsed horizontal toast stays widened before shrinking back to the calm pill.
const TOAST: Duration = Duration::from_millis(3500);
/// How long a closed island keeps its content laid out, so it can fade out.
const CONTENT_KEPT: Duration = Duration::from_millis(360);
/// How long the pointer rests on the collapsed island before it opens.
const HOVER: Duration = Duration::from_millis(150);
/// How long it rests on the island lying as a line (`Geometry::line`) before the line rises: the line lies where tabs
/// and title bars are clicked, and a pointer on its way to them doesn't stop there.
const RISE: Duration = Duration::from_millis(300);

/// What the collapsed island's icon, indicator and text say: the most urgent of these, one at a time.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Signal {
    /// The daemon stopped answering.
    Connecting,
    /// A message Claude Code holds is dropped at `until` (ms) unless its person approves it, in `EXPIRING_MS` or less.
    Expiring {
        until: i64,
    },
    /// Pending items, waiting for their person.
    Pending(usize),
    /// Messages that won't arrive, not viewed yet.
    Failed(usize),
    /// Cards with unviewed content.
    Unviewed(usize),
    /// Outgoing messages awaiting receiving-machine confirmation. They retry without their person's action.
    Sending(usize),
    Idle,
}

impl Signal {
    /// The words shown on the collapsed island at `now` (ms): compact count/countdown beside a physical notch,
    /// or readable summary inside a floating capsule.
    pub(super) fn counter(self, now: i64, notched: bool, lang: Lang) -> String {
        if notched {
            return match self {
                Signal::Connecting => lang.pick("连接中", "Syncing").into(),
                Signal::Expiring { until } => countdown(until, now),
                Signal::Pending(count) | Signal::Failed(count) | Signal::Unviewed(count) | Signal::Sending(count) => {
                    count.to_string()
                }
                Signal::Idle => String::new(),
            };
        }
        match self {
            Signal::Connecting => lang.pick("连接中", "Connecting").into(),
            Signal::Expiring { until } => {
                if lang.is_en() {
                    format!("Approve · {}", countdown(until, now))
                } else {
                    format!("待批准 · {}", countdown(until, now))
                }
            }
            Signal::Pending(count) => {
                if lang.is_en() {
                    if count == 1 { "1 new message".into() } else { format!("{count} new messages") }
                } else {
                    format!("{count} 条新消息")
                }
            }
            Signal::Failed(count) => {
                if lang.is_en() {
                    format!("{count} failed")
                } else {
                    format!("{count} 条发送失败")
                }
            }
            Signal::Unviewed(count) => {
                if lang.is_en() {
                    format!("{count} unread")
                } else {
                    format!("{count} 条未查看消息")
                }
            }
            Signal::Sending(count) => {
                if lang.is_en() {
                    format!("{count} sending")
                } else {
                    format!("{count} 条发送中")
                }
            }
            Signal::Idle => String::new(),
        }
    }

    /// Whether the collapsed island shows a status dot or glyph indicator for this signal.
    pub(super) fn has_mark(self) -> bool {
        matches!(
            self,
            Signal::Expiring { .. } | Signal::Pending(_) | Signal::Failed(_) | Signal::Unviewed(_) | Signal::Sending(_)
        )
    }
}

/// A brief horizontal reminder shown inside the collapsed 32 pt bar without dropping down over the workspace.
#[derive(Clone, PartialEq, Debug)]
struct Toast {
    item_id: String,
    until: Instant,
}

/// What a click on the island asks of the panel besides opening the list (`Presentation::click`).
#[derive(Debug, PartialEq)]
pub(super) enum Tap {
    /// Goes where the card the island is about goes (`go`), as a click on its row does.
    Go(Interaction),
    /// Opens that card's details in the list: its two choices, or why it can't be opened.
    Details(String),
}

/// How long reminders shown, whose report to the daemon failed, wait to be reported again: twice as long after each
/// failure, up to `REPORT_RETRY_MAX`.
const REPORT_RETRY: Duration = Duration::from_secs(2);
const REPORT_RETRY_MAX: Duration = Duration::from_secs(60);

/// One reminder the island pops up once.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Mark {
    /// One reason to remind its person of one message (`AttentionItem::reminders`): shown once it was presented, in a
    /// visible window (`Presentation::presented`), and the daemon told (`Presentation::reports`).
    Key(ReminderKey),
    /// A card from a daemon from before reminders, as it popped up (its id, status and time): kept here only.
    Card(String, String, i64),
}

/// What of `item` pops up: its reminders, or, from a daemon from before them, the card as it is now. Nothing for one
/// that doesn't interrupt.
fn marks(item: &AttentionItem) -> Vec<Mark> {
    if !item.interrupt {
        Vec::new()
    } else if item.reminders.is_empty() {
        vec![Mark::Card(item.id.clone(), item.status.clone(), item.at)]
    } else {
        item.reminders.iter().cloned().map(Mark::Key).collect()
    }
}

/// The island's state, apart from AppKit. The panel reads the fields it shows; only these methods change them.
#[derive(Default)]
pub(super) struct Presentation {
    pub(super) items: Vec<AttentionItem>,
    pub(super) expanded: bool,
    pub(super) reason: Option<OpenReason>,
    /// Active 32 pt horizontal reminder toast while collapsed.
    toast: Option<Toast>,
    /// The reminders shown: each surfaces once. A daemon's are shown once presented (`presented`); one from before
    /// reminders has its cards shown as they surface, as it always did.
    shown: HashSet<Mark>,
    /// Reminders presented that the daemon is still to be told of (`reports`), and when to tell it next; and those it
    /// is being told of. Each stays shown until the report it went in says it was told (`reported`), whatever
    /// snapshots come meanwhile: one may leave a reminder out for a while (a question about its message, its message
    /// handed to a session for a moment) and bring it back.
    unreported: BTreeSet<ReminderKey>,
    reporting: HashSet<ReminderKey>,
    report_at: Option<Instant>,
    report_retry: Duration,
    last_expansion: Option<Instant>,
    opened_at: Option<Instant>,
    closed_at: Option<Instant>,
    pub(super) hover_since: Option<Instant>,
    hover_left: Option<Instant>,
    pointer_inside: bool,
    /// The daemon stopped answering; the next snapshot ends it.
    pub(super) connecting: bool,
    /// New reminders that came while the toast was up: it stays, and counts them.
    pub(super) more: usize,
    more_before: usize,
    /// When to look again at reminders not shown yet (the cooldown's end, or the pointer leaving).
    retry_at: Option<Instant>,
    /// Reminders not shown yet that the icon already bounced for, or the toast counted: they wait to surface.
    owed: HashSet<Mark>,
    /// Reminders not shown yet whose rows the open list already made stand out: not again.
    listed: HashSet<Mark>,
    /// A reminder arrived or had to wait: the icon pops once for it (`take_bounce`).
    bounce: bool,
}

impl Presentation {
    /// Whether a horizontal reminder toast is currently active while collapsed.
    pub(super) fn toasting(&self) -> bool {
        !self.expanded && self.toast.is_some()
    }

    /// The card id the active horizontal toast is about, if any.
    pub(super) fn toast_id(&self) -> Option<&str> {
        (!self.expanded).then(|| self.toast.as_ref().map(|t| t.item_id.as_str())).flatten()
    }

    /// The card the active horizontal toast is about, if still present.
    pub(super) fn toast_item(&self) -> Option<&AttentionItem> {
        let id = self.toast_id()?;
        self.items.iter().find(|item| item.id == id)
    }

    /// Single-line text shown inside the horizontal toast.
    pub(super) fn toast_text(&self, notched: bool, lang: Lang) -> Option<String> {
        let item = self.toast_item()?;
        if self.more > 0 {
            let total = self.more + 1;
            return Some(if failed(item) {
                if lang.is_en() { format!("{total} messages failed") } else { format!("{total} 条消息未送达") }
            } else if lang.is_en() {
                format!("{total} new messages")
            } else {
                format!("你有 {total} 条新消息")
            });
        }
        if failed(item) {
            return Some(if notched {
                lang.pick("消息发送失败", "Send failed").into()
            } else if let Some(to) = item.recipient.as_deref().filter(|s| !s.is_empty()) {
                if lang.is_en() {
                    format!("Message to {to} failed")
                } else {
                    format!("发给 {to} 的消息发送失败")
                }
            } else {
                lang.pick("有消息未送达", "Message not delivered").into()
            });
        }
        let sender = item.sender.as_deref().filter(|s| !s.is_empty());
        if matches!(item.status.as_str(), "held" | "held_by_host") {
            return Some(if notched {
                lang.pick("有消息待批准", "Needs approval").into()
            } else if let Some(sender) = sender {
                if lang.is_en() {
                    format!("1 pending approval · {sender}")
                } else {
                    format!("你有 1 条待批准 · {sender}")
                }
            } else {
                lang.pick("你有 1 条消息待批准", "1 message pending approval").into()
            });
        }
        Some(if notched {
            lang.pick("你有 1 条新消息", "1 new message").into()
        } else if let Some(sender) = sender {
            if lang.is_en() {
                format!("1 new message · {sender}")
            } else {
                format!("你有 1 条新消息 · {sender}")
            }
        } else {
            lang.pick("你有 1 条新消息", "1 new message").into()
        })
    }

    fn start_toast(&mut self, item_id: String, now: Instant) {
        self.toast = Some(Toast { item_id, until: now + TOAST });
        self.more = 0;
        self.more_before = 0;
        self.bounce = true;
    }

    fn clear_toast(&mut self) {
        self.toast = None;
        self.more = 0;
        self.more_before = 0;
    }

    /// Whether content is still fading in after opening or out after closing.
    pub(super) fn fading(&self, now: Instant) -> bool {
        self.opened_at.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(400))
            || self.closed_at.is_some_and(|at| now.saturating_duration_since(at) < CONTENT_KEPT)
    }

    /// How visible the content is: it fades in over 180 ms, 120 ms after opening, and out over 180 ms on closing.
    pub(super) fn content_alpha(&self, now: Instant) -> f64 {
        let since = |at: Instant| now.saturating_duration_since(at).as_secs_f64();
        if self.expanded {
            self.opened_at.map_or(1.0, |at| ((since(at) - 0.12) / 0.18).clamp(0.0, 1.0))
        } else {
            self.closed_at.map_or(0.0, |at| (1.0 - since(at) / 0.18).clamp(0.0, 1.0))
        }
    }

    /// Whether the content is still laid out: while open, and for a moment after closing, while it fades.
    pub(super) fn keeps_content(&self, now: Instant) -> bool {
        self.expanded || self.closed_at.is_some_and(|at| now.saturating_duration_since(at) < CONTENT_KEPT)
    }

    /// Whether the island is closing: collapsed, its content still fading out.
    pub(super) fn closing(&self, now: Instant) -> bool {
        !self.expanded && self.keeps_content(now)
    }

    /// Whether the icon should pop once for a reminder; each bounce is taken once.
    pub(super) fn take_bounce(&mut self) -> bool {
        std::mem::take(&mut self.bounce)
    }

    /// How long the run loop may wait for input: a frame while something moves or the hover delay runs,
    /// otherwise until the toast timeout or the next look at waiting reminders, at most `IDLE`.
    pub(super) fn wait(&self, now: Instant, moving: bool) -> Duration {
        if moving || self.fading(now) || (!self.expanded && self.hover_since.is_some()) {
            return FRAME;
        }
        [self.toast.as_ref().map(|t| t.until), self.retry_at]
            .into_iter()
            .flatten()
            .min()
            .map_or(IDLE, |at| at.saturating_duration_since(now).clamp(FRAME, IDLE))
    }

    /// Ends an elapsed toast and shows reminders that waited once it is time to look at them again.
    pub(super) fn tick(&mut self, now: Instant) -> Vec<String> {
        if self.hover_since.is_none() && self.toast.as_ref().is_some_and(|t| now >= t.until) {
            self.clear_toast();
        }
        let listed = self.expanded && !self.owed.is_empty();
        if !listed && self.retry_at.is_none_or(|at| now < at) {
            return Vec::new();
        }
        self.retry_at = None;
        self.surface(now)
    }

    /// The daemon's items are unknown until it answers again. A list the person opened stays open to say so;
    /// a horizontal toast goes with its item.
    pub(super) fn disconnect(&mut self, _now: Instant) {
        self.items.clear();
        self.connecting = true;
        self.clear_toast();
    }

    pub(super) fn open(&mut self, reason: OpenReason, now: Instant) {
        self.expanded = true;
        self.reason = Some(reason);
        self.opened_at = Some(now);
        self.closed_at = None;
        self.hover_since = None;
        self.hover_left = None;
        self.clear_toast();
    }

    pub(super) fn close(&mut self, now: Instant) {
        if self.expanded {
            self.closed_at = Some(now);
        }
        self.expanded = false;
        self.reason = None;
        self.hover_since = None;
        self.hover_left = None;
        self.clear_toast();
    }

    /// Where the pointer is: at the collapsed island's place (`closed`, which is the line itself where it lies as one,
    /// `line`), inside the open island (`expanded`), or elsewhere. Resting on the collapsed island opens it; on a line
    /// it rises first (`risen`). Opened so, it stays while the pointer is in it or still at its place: without a notch
    /// that place reaches up past the open island to the top edge.
    pub(super) fn pointer(&mut self, closed: bool, expanded: bool, line: bool, now: Instant) {
        self.pointer_inside = expanded;
        if !self.expanded {
            if closed {
                self.hover_left = None;
                let entered = *self.hover_since.get_or_insert(now);
                let delay = if line && self.toast.is_none() { RISE + HOVER } else { HOVER };
                if now.saturating_duration_since(entered) >= delay {
                    self.open(OpenReason::Hover, now);
                }
            } else if self.hover_since.is_some() {
                let left = *self.hover_left.get_or_insert(now);
                if now.saturating_duration_since(left) >= Duration::from_millis(100) {
                    self.hover_since = None;
                    self.hover_left = None;
                }
            }
            if !closed && self.toast.as_ref().is_some_and(|t| now >= t.until) {
                self.clear_toast();
            }
        } else if self.reason == Some(OpenReason::Hover) && !expanded && !closed {
            self.close(now);
        }
    }

    /// Whether the collapsed island has risen out of its line: either for an active reminder toast, or because the
    /// pointer rested on the line long enough (`RISE`).
    pub(super) fn risen(&self, now: Instant) -> bool {
        !self.expanded
            && (self.toast.is_some() || self.hover_since.is_some_and(|at| now.saturating_duration_since(at) >= RISE))
    }

    /// A click at the island's own place (`closed`), inside the open island (`inside`), or elsewhere, at `now` (`at`,
    /// in ms). On the collapsed island (or active horizontal toast), or at its place atop a list a hover opened, it is
    /// about the toast's card or else the card the island says first (`first`): one with one place to go goes there
    /// (`Tap::Go`), the island as it is until it went; any other has the list open, or stay, as a click opens it, with
    /// that card's details (`Tap::Details`). Elsewhere it closes the island; anywhere else inside, it changes nothing.
    pub(super) fn click(&mut self, closed: bool, inside: bool, now: Instant, at: i64) -> Option<Tap> {
        if !closed || (self.expanded && self.reason != Some(OpenReason::Hover)) {
            if self.expanded && !inside {
                self.close(now);
            } else if !self.expanded {
                self.hover_since = None;
                self.hover_left = None;
            }
            return None;
        }
        let target = self.toast_item().or_else(|| self.first(at));
        if let Some(action) = target.and_then(go) {
            self.clear_toast();
            return Some(Tap::Go(action));
        }
        let details = target.map(|item| Tap::Details(item.id.clone()));
        if self.expanded {
            self.reason = Some(OpenReason::Click);
        } else {
            self.open(OpenReason::Click, now);
        }
        details
    }

    /// Takes the daemon's snapshot. Returns the rows of reminders that came while the list was open, to stand out.
    pub(super) fn update(&mut self, snapshot: Attention) -> Vec<String> {
        self.connecting = false;
        self.items = snapshot.items;
        self.items.sort_by(|a, b| b.pending.cmp(&a.pending).then(b.at.cmp(&a.at)).then(a.id.cmp(&b.id)));
        // What the daemon no longer reminds of is forgotten once it was told: too old to pop up, or its message dealt
        // with. One it isn't told of yet stays shown, whatever this snapshot says. A card from before reminders is kept
        // while it is there at all.
        let ids: HashSet<_> = self.items.iter().map(|item| item.id.as_str()).collect();
        let keys: HashSet<_> = self.items.iter().flat_map(|item| &item.reminders).collect();
        let (unreported, reporting) = (&self.unreported, &self.reporting);
        self.shown.retain(|mark| match mark {
            Mark::Key(key) => keys.contains(key) || unreported.contains(key) || reporting.contains(key),
            Mark::Card(id, ..) => ids.contains(id.as_str()),
        });
        let current: HashSet<Mark> = self.items.iter().flat_map(marks).collect();
        self.owed.retain(|mark| current.contains(mark));
        self.listed.retain(|mark| current.contains(mark));
        if self.toast.as_ref().is_some_and(|t| !ids.contains(t.item_id.as_str())) {
            self.clear_toast();
        }
        let now = Instant::now();
        self.surface(now)
    }

    /// The reminders of `item` not shown yet.
    fn unshown(&self, item: &AttentionItem) -> Vec<Mark> {
        marks(item).into_iter().filter(|mark| !self.shown.contains(mark)).collect()
    }

    /// Surfaces reminders not shown yet, each once: as a 32 pt horizontal toast when nothing is open and none surfaced
    /// in the last minute; in the open list or counted into the active toast; otherwise later, the icon popping now.
    fn surface(&mut self, now: Instant) -> Vec<String> {
        let fresh: Vec<(usize, Vec<Mark>)> = (0..self.items.len())
            .map(|i| (i, self.unshown(&self.items[i])))
            .filter(|(_, marks)| !marks.is_empty())
            .collect();
        let Some(&(first, _)) = fresh.first() else {
            self.count_more();
            return Vec::new();
        };
        let cooling = self.last_expansion.map(|at| at + COOLDOWN).filter(|end| now < *end);
        let mut flashed = Vec::new();
        if self.expanded {
            // An open list shows them: rows not standing out for them yet do now. Those in view are presented.
            for (i, marks) in &fresh {
                if marks.iter().any(|mark| !self.listed.contains(mark) || self.owed.contains(mark)) {
                    flashed.push(self.items[*i].id.clone());
                }
                for mark in marks {
                    self.owed.remove(mark);
                    self.listed.insert(mark.clone());
                }
            }
        } else if let Some(active_id) = self.toast.as_ref().map(|t| t.item_id.clone()) {
            // The active toast counts how many other cards came (`count_more`); they surface after cooldown.
            for (i, marks) in &fresh {
                if self.items[*i].id != active_id {
                    self.more_before += marks.iter().any(|mark| matches!(mark, Mark::Card(..))) as usize;
                    self.owed.extend(marks.iter().filter(|mark| matches!(mark, Mark::Key(_))).cloned());
                }
            }
            if !self.owed.is_empty() {
                self.retry_at = Some(cooling.unwrap_or(now + COOLDOWN));
            }
            self.count_more();
        } else if self.pointer_inside || self.hover_since.is_some() || cooling.is_some() {
            let marks: Vec<&Mark> = fresh.iter().flat_map(|(_, marks)| marks).collect();
            if marks.iter().any(|mark| !self.owed.contains(*mark)) {
                self.bounce = true;
            }
            self.owed.extend(marks.into_iter().cloned());
            self.retry_at = Some(cooling.unwrap_or(now + Duration::from_millis(250)));
            return Vec::new();
        } else {
            let id = self.items[first].id.clone();
            self.start_toast(id, now);
            for (_, marks) in &fresh[1..] {
                self.more_before += marks.iter().any(|mark| matches!(mark, Mark::Card(..))) as usize;
                self.owed.extend(marks.iter().filter(|mark| matches!(mark, Mark::Key(_))).cloned());
            }
            if !self.owed.is_empty() {
                self.retry_at = Some(now + COOLDOWN);
            }
            self.count_more();
            self.last_expansion = Some(now);
        }
        for mark in fresh.into_iter().flat_map(|(_, marks)| marks) {
            if matches!(mark, Mark::Card(..)) {
                self.owed.remove(&mark);
                self.shown.insert(mark);
            }
        }
        flashed
    }

    /// What the active toast says came besides it (`more`): the other cards with reminders of this daemon not shown
    /// yet, as they are now, each once; and those from a daemon from before reminders that came while it was up.
    fn count_more(&mut self) {
        let Some(active_id) = self.toast.as_ref().map(|t| t.item_id.as_str()) else {
            return;
        };
        let waiting = self
            .items
            .iter()
            .filter(|item| item.id != active_id)
            .filter(|item| self.unshown(item).iter().any(|mark| matches!(mark, Mark::Key(_))))
            .count();
        self.more = self.more_before + waiting;
    }

    /// Takes cards `ids` as presented to their person: drawn in a visible window, the open card, or rows in view of
    /// the open list. Their reminders are shown: they don't pop up again, and the daemon is told (`reports`). Nothing
    /// else is: not a cooldown, the bars bouncing, a count, or a snapshot.
    pub(super) fn presented(&mut self, ids: &[String]) {
        let items =
            self.items.iter().flat_map(|item| std::iter::once(item).chain(outbox_items(item).into_iter().flatten()));
        for item in items.filter(|item| ids.contains(&item.id)) {
            for mark in marks(item) {
                self.owed.remove(&mark);
                self.listed.remove(&mark);
                if let Mark::Key(key) = &mark
                    && !self.shown.contains(&mark)
                {
                    self.unreported.insert(key.clone());
                }
                self.shown.insert(mark);
            }
        }
    }

    /// The reports to make now (`Request::AttentionReminded`): the reminders presented that the daemon is to be told
    /// of, taken as being told; the tray makes them in the background, and says how each went (`reported`). After a
    /// failure, each goes alone: one the daemon won't take doesn't hold the others back.
    pub(super) fn reports(&mut self, now: Instant) -> Vec<Vec<ReminderKey>> {
        if self.unreported.is_empty() || self.report_at.is_some_and(|at| now < at) {
            return Vec::new();
        }
        self.report_at = None;
        let keys: Vec<ReminderKey> = std::mem::take(&mut self.unreported).into_iter().collect();
        self.reporting.extend(keys.iter().cloned());
        if self.report_retry.is_zero() { vec![keys] } else { keys.into_iter().map(|key| vec![key]).collect() }
    }

    /// How the report of `keys` went: the daemon told (`told`), they are no longer to be told of, and shown only while
    /// it still has them (`update`); not, they are reported again later, each failure in a row waiting twice as long.
    /// Shown either way: they don't pop up again.
    pub(super) fn reported(&mut self, keys: Vec<ReminderKey>, told: bool, now: Instant) {
        for key in &keys {
            self.reporting.remove(key);
        }
        if told {
            if self.unreported.is_empty() && self.reporting.is_empty() {
                self.report_retry = Duration::ZERO;
            }
            return;
        }
        self.report_retry = (self.report_retry * 2).clamp(REPORT_RETRY, REPORT_RETRY_MAX);
        self.report_at = Some(now + self.report_retry);
        self.unreported.extend(keys);
    }

    pub(super) fn pending(&self) -> usize {
        self.items.iter().filter(|item| item.pending).count()
    }

    pub(super) fn unviewed(&self) -> usize {
        self.items.iter().filter(|item| can_mark_viewed(item)).count()
    }

    pub(super) fn sending(&self) -> usize {
        self.items.iter().map(|item| outbox_counts(item).0).sum()
    }

    pub(super) fn failed(&self) -> usize {
        self.items.iter().map(failed_count).sum()
    }

    /// What the collapsed island says at `now` (ms): connecting, a held message about to be dropped, pending items,
    /// failed messages, unviewed content, outgoing messages awaiting confirmation, else nothing.
    pub(super) fn signal(&self, now: i64) -> Signal {
        if self.connecting {
            return Signal::Connecting;
        }
        let expiring = self.items.iter().filter_map(|item| expiring(item, now)).min();
        match (expiring, self.pending(), self.failed(), self.unviewed(), self.sending()) {
            (Some(until), ..) => Signal::Expiring { until },
            (_, pending, ..) if pending > 0 => Signal::Pending(pending),
            (_, _, failed, ..) if failed > 0 => Signal::Failed(failed),
            (_, _, _, unviewed, _) if unviewed > 0 => Signal::Unviewed(unviewed),
            (.., sending) if sending > 0 => Signal::Sending(sending),
            _ => Signal::Idle,
        }
    }

    /// The card of message `message_id`, as a banner about it names it (`BannerClick::Message`): the one it acts on, or
    /// whose news or reminders it carries.
    pub(super) fn card_of(&self, message_id: &str) -> Option<&AttentionItem> {
        self.items.iter().find(|item| carries_message(item, message_id))
    }

    /// The card the collapsed island is about at `now` (ms): the first of what it says (`signal`) as the list orders
    /// them, the held message dropped soonest when one is about to be. None when it says nothing of a card.
    pub(super) fn first(&self, now: i64) -> Option<&AttentionItem> {
        let mut items = self.items.iter();
        match self.signal(now) {
            Signal::Expiring { until } => items.find(|item| expiring(item, now) == Some(until)),
            Signal::Pending(_) => items.find(|item| item.pending),
            Signal::Failed(_) => items.find(|item| failed(item)),
            Signal::Unviewed(_) => items.find(|item| can_mark_viewed(item)),
            Signal::Sending(_) => items.find(|item| outbox_counts(item).0 > 0),
            Signal::Connecting | Signal::Idle => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::island::card::tests::{item, outbox};
    use crate::proto::{AttentionAction, AttentionRevision};

    #[test]
    fn outgoing_waits_are_quiet_and_failures_count_individually_inside_one_entry() {
        let now = Instant::now();
        let mut waiting = item("outbox:waiting", false, false);
        waiting.status = "outbox_waiting".into();
        waiting.updates.clear();
        let mut failure = item("outbox:failure", false, false);
        failure.status = "rejected".into();
        let mut another_failure = failure.clone();
        another_failure.id = "outbox:another".into();
        let mut incoming = item("incoming", false, false);
        incoming.status = "new_reply".into();
        let mut state = Presentation::default();
        state.update(Attention { language: None, items: vec![outbox(vec![waiting.clone()])] });
        assert!(!state.expanded, "automatic retries never pop up a notification");
        assert_eq!((state.pending(), state.unviewed(), state.sending()), (0, 0, 1));
        assert_eq!(state.signal(0), Signal::Sending(1));
        assert_eq!(state.click(true, false, now, 0), Some(Tap::Go(Interaction::Outbox)));
        state.update(Attention { language: None, items: vec![incoming.clone(), outbox(vec![waiting.clone()])] });
        assert_eq!(state.signal(0), Signal::Unviewed(1), "received content outranks retry status");
        state.update(Attention {
            language: None,
            items: vec![incoming, outbox(vec![waiting, failure, another_failure])],
        });
        assert_eq!(state.items.len(), 2, "outgoing messages keep a single root entry");
        assert_eq!(state.signal(0), Signal::Failed(2));
        assert_eq!(state.first(0).map(|item| item.id.as_str()), Some("outbox"));
        assert_eq!(state.card_of("failure").map(|item| item.id.as_str()), Some("outbox"));
        assert_eq!(state.unviewed(), 1, "outgoing failures are separate from received unread content");
        state.update(Attention { language: None, items: Vec::new() });
        assert_eq!(state.signal(0), Signal::Idle, "delivery confirmation removes the pending send");
    }

    #[test]
    fn presenting_an_outbox_child_reports_only_its_own_reminder() {
        let mut failure = item("outbox:failure", false, true);
        failure.status = "expired".into();
        let key = ReminderKey { message_id: "failure".into(), reason: "expired".into() };
        failure.reminders = vec![key.clone()];
        let mut another = failure.clone();
        another.id = "outbox:another".into();
        another.reminders = vec![ReminderKey { message_id: "another".into(), reason: "expired".into() }];
        let mut state = Presentation::default();
        state.update(Attention { language: None, items: vec![outbox(vec![failure, another])] });
        state.presented(&["outbox:failure".into()]);
        assert_eq!(state.reports(Instant::now()), vec![vec![key]]);
        assert_eq!(state.failed(), 2, "showing the reminder never confirms the failure as viewed");
    }

    /// A banner's message names its card: the one acting on it, its thread's, or one carrying its news or reminders.
    #[test]
    fn a_banners_message_finds_the_card_that_carries_it() {
        let mut state = Presentation::default();
        let mut held = item("thread:held", true, true);
        held.action = AttentionAction::Held { message_id: "held".into() };
        held.updates.clear();
        let mut merged = item("session:codex:s", false, true);
        merged.updates = vec![AttentionRevision { message_id: "news".into(), revision: 2 }];
        merged.reminders = vec![ReminderKey { message_id: "told".into(), reason: "explicit_notify".into() }];
        let mut thread = item("thread:quiet", false, false);
        thread.action = AttentionAction::Info;
        thread.updates.clear();
        state.update(Attention { language: None, items: vec![held, merged, thread] });
        let card = |id: &str| state.card_of(id).map(|item| item.id.clone());
        assert_eq!(card("held").as_deref(), Some("thread:held"));
        assert_eq!(card("news").as_deref(), Some("session:codex:s"));
        assert_eq!(card("told").as_deref(), Some("session:codex:s"));
        assert_eq!(card("quiet").as_deref(), Some("thread:quiet"));
        assert_eq!(card("gone"), None);
    }

    #[test]
    fn hover_and_click_opening_keep_distinct_dismissal_rules() {
        let mut state = Presentation::default();
        let now = Instant::now();
        state.pointer(true, false, false, now);
        state.pointer(false, false, false, now + Duration::from_millis(80));
        state.pointer(true, false, false, now + Duration::from_millis(140));
        state.pointer(true, false, false, now + Duration::from_millis(151));
        assert_eq!(state.reason, Some(OpenReason::Hover));
        state.click(false, true, now + Duration::from_millis(170), 0);
        assert_eq!(state.reason, Some(OpenReason::Hover), "clicking inside an open list does not pin it");
        state.pointer(false, false, false, now + Duration::from_millis(180));
        assert!(!state.expanded);
        state.click(true, false, now + Duration::from_millis(200), 0);
        assert_eq!(state.reason, Some(OpenReason::Click));
        state.pointer(false, false, false, now + Duration::from_secs(1));
        assert!(state.expanded, "a directly clicked list stays open after mouse leave");
        state.click(true, true, now + Duration::from_secs(2), 0);
        assert!(state.expanded, "the opened header is not a toggle-close action");
        state.click(false, false, now + Duration::from_secs(3), 0);
        assert!(!state.expanded, "outside click closes the list");
    }

    #[test]
    fn a_line_rises_for_a_resting_pointer_before_it_opens_and_a_click_through_it_starts_the_rest_over() {
        let ms = Duration::from_millis;
        let mut state = Presentation::default();
        let now = Instant::now();
        state.pointer(true, false, true, now);
        state.pointer(true, false, true, now + ms(299));
        assert!(!state.risen(now + ms(299)) && !state.expanded, "a pointer passing on its way to a tab");
        assert!(state.risen(now + ms(300)));
        state.pointer(true, false, true, now + ms(449));
        assert!(!state.expanded, "risen, it shows its count first");
        state.pointer(true, false, true, now + ms(450));
        assert_eq!(state.reason, Some(OpenReason::Hover));
        assert!(!state.risen(now + ms(450)), "open, nothing is risen");
        state.close(now + ms(500));

        state.pointer(true, false, true, now + ms(1000));
        state.click(false, false, now + ms(1250), 0);
        state.pointer(true, false, true, now + ms(1250));
        assert!(!state.risen(now + ms(1500)), "clicking the tab under the line, its person isn't resting on it");
        assert!(state.risen(now + ms(1550)));
    }

    #[test]
    fn a_list_the_pointer_opened_stays_open_while_it_rests_at_the_islands_place_above_it() {
        let ms = Duration::from_millis;
        let now = Instant::now();
        // Without a notch the open island hangs 6 pt below the top edge: the line lies there, and a full-screen app's
        // menu bar shows only for a pointer pushed against it. The pointer that opened it is still there, outside it.
        for (line, opens) in [(true, RISE + HOVER), (false, HOVER)] {
            let mut state = Presentation::default();
            state.pointer(true, false, line, now);
            state.pointer(true, false, line, now + opens);
            assert_eq!(state.reason, Some(OpenReason::Hover));
            state.pointer(true, false, line, now + opens + ms(16));
            assert!(state.expanded, "the pointer that opened it hasn't left it");
            state.pointer(false, false, line, now + opens + ms(32));
            assert!(!state.expanded, "it leaves both");
        }
    }

    #[test]
    fn idle_lists_remain_available_and_reminders_toast_without_expanding() {
        let now = Instant::now();
        let mut state = Presentation::default();
        state.click(true, false, now, 0);
        state.update(Attention { language: None, items: vec![] });
        assert!(state.expanded && state.items.is_empty(), "the empty list remains usable");
        state.close(now);

        state.items = vec![item("pending", true, true)];
        state.start_toast("pending".into(), now);
        assert!(!state.expanded && state.toasting(), "reminders never pop open a vertical card");
        state.pointer(false, false, false, now + TOAST - Duration::from_millis(1));
        assert!(state.toasting());
        state.pointer(false, false, false, now + TOAST);
        assert!(!state.toasting() && state.pending() == 1, "the toast shrinks back while pending keeps waiting");

        // Resting on an active toast opens the list on hover and clears the toast.
        state.start_toast("pending".into(), now);
        state.pointer(true, false, true, now);
        assert!(state.risen(now), "a toast rises out of a top-edge line right away");
        state.pointer(true, false, true, now + HOVER);
        assert_eq!(state.reason, Some(OpenReason::Hover));
        assert!(!state.toasting());
    }

    #[test]
    fn a_still_island_waits_for_input_and_only_transitions_take_frames() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        let mut state = Presentation::default();
        assert_eq!(state.wait(now, false), IDLE, "an idle collapsed island needs no frames");
        assert_eq!(state.wait(now, true), FRAME, "a running surface motion is drawn every frame");
        state.pointer(true, false, false, now);
        assert_eq!(state.wait(now + ms(100), false), FRAME, "the hover delay is timed without further movement");
        state.pointer(true, false, false, now + ms(150));
        assert!(state.expanded);
        assert_eq!(state.wait(now + ms(300), false), FRAME, "content is still fading in");
        assert_eq!(state.wait(now + ms(600), false), IDLE, "a still pointer over an open list needs no frames");
        state.close(now + ms(600));
        state.items = vec![item("normal", false, false)];
        state.start_toast("normal".into(), now + Duration::from_secs(2));
        assert_eq!(
            state.wait(now + Duration::from_secs(2) + TOAST - ms(200), false),
            ms(200),
            "the toast timeout is the next wake"
        );
        state.close(now + Duration::from_secs(11));
        assert_eq!(state.wait(now + Duration::from_secs(11) + ms(100), false), IDLE);
    }

    /// The island is closing while what it closed on fades, and takes frames all that time: the snapshot it held
    /// meanwhile (`Island::update`) is taken the first frame after.
    #[test]
    fn the_island_is_closing_only_while_its_content_fades_out_and_takes_frames_until_then() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        let mut state = Presentation::default();
        assert!(!state.closing(now), "an island never opened isn't closing");
        state.open(OpenReason::Click, now);
        assert!(!state.closing(now + ms(100)), "an open one isn't either");
        let closed = now + ms(500);
        state.close(closed);
        for at in [closed, closed + ms(200), closed + CONTENT_KEPT - ms(1)] {
            assert!(state.closing(at));
            assert_eq!(state.wait(at, false), FRAME);
        }
        assert!(!state.closing(closed + CONTENT_KEPT));
        assert_eq!(state.wait(closed + CONTENT_KEPT, false), IDLE);
        state.close(now + ms(2000));
        assert!(!state.closing(now + ms(2000)), "closing a closed island starts nothing");
    }

    #[test]
    fn reconnecting_clears_the_connection_notice_without_repeating_an_interrupt() {
        let now = Instant::now();
        let mut state = Presentation::default();
        state.update(Attention { language: None, items: vec![item("inbox", true, true)] });
        assert!(!state.expanded && state.toast_id() == Some("inbox"));
        state.disconnect(now);
        assert!(state.connecting && !state.toasting() && state.items.is_empty(), "the toast leaves with its item");
        state.last_expansion = None;
        state.update(Attention { language: None, items: vec![item("inbox", true, true)] });
        assert!(!state.connecting, "the first snapshot after reconnecting ends the notice");
        assert!(!state.toasting(), "an interrupt already shown does not toast again");
        state.open(OpenReason::Click, now);
        state.disconnect(now);
        assert!(state.connecting && state.reason == Some(OpenReason::Click), "a list the person opened stays open");
        state.update(Attention { language: None, items: vec![item("inbox", true, true)] });
        assert!(!state.connecting && state.expanded && state.items.len() == 1);
    }

    #[test]
    fn only_a_new_interrupt_toasts_and_dismissing_keeps_pending() {
        let mut state = Presentation::default();
        state.update(Attention { language: None, items: vec![item("cc-held", false, false)] });
        assert!(!state.expanded && !state.toasting() && state.pending() == 0);
        state.update(Attention {
            language: None,
            items: vec![item("inbox", true, true), item("cc-held", false, false)],
        });
        assert!(!state.expanded && state.toast_id() == Some("inbox") && state.pending() == 1);
        state.clear_toast();
        state.update(Attention { language: None, items: vec![item("inbox", true, true)] });
        assert!(!state.toasting() && state.pending() == 1, "snapshot refresh must not repeat the toast");
        state.update(Attention { language: None, items: vec![item("ask", true, false), item("inbox", true, true)] });
        assert!(!state.toasting() && state.pending() == 2, "an approval already has its own panel");
        state.update(Attention { language: None, items: vec![] });
        assert!(!state.toasting() && state.pending() == 0);
    }

    #[test]
    fn header_counts_new_content_sessions_separately_from_pending_cards_and_silent_progress() {
        let mut state = Presentation::default();
        let mut progress = item("session:codex:progress", false, false);
        progress.updates.clear();
        let mut incoming = item("session:codex:incoming", false, false);
        incoming.updates.push(AttentionRevision { message_id: "another-message".into(), revision: 2 });
        state
            .update(Attention { language: None, items: vec![progress, incoming, item("thread:pending", true, false)] });
        assert_eq!(state.unviewed(), 1, "multiple message revisions in one session remain one new-content card");
        assert_eq!(state.pending(), 1);
    }

    #[test]
    fn a_passive_message_can_later_need_attention_and_bursts_only_coalesce_toast() {
        let mut state = Presentation::default();
        state.update(Attention { language: None, items: vec![item("message", false, false)] });
        state.update(Attention { language: None, items: vec![item("message", true, true)] });
        assert!(!state.expanded && state.toast_id() == Some("message") && state.pending() == 1);
        state.clear_toast();
        state
            .update(Attention { language: None, items: vec![item("message", true, true), item("second", true, true)] });
        assert!(!state.toasting() && state.pending() == 2, "burst merges toast, not pending items");
        state.last_expansion = Some(Instant::now() - Duration::from_secs(61));
        let mut changed = item("message", true, true);
        changed.status = "held".into();
        changed.at = 2;
        state.update(Attention { language: None, items: vec![changed] });
        assert!(!state.expanded && state.toast_id() == Some("message"), "a later state can toast once");
    }

    #[test]
    fn a_reminder_during_the_cooldown_bounces_and_toasts_when_it_ends() {
        let mut state = Presentation::default();
        state.update(Attention { language: None, items: vec![item("first", false, true)] });
        assert!(state.take_bounce(), "the first toast pops the icon");
        let shown = state.last_expansion.unwrap();
        state.clear_toast();
        state
            .update(Attention { language: None, items: vec![item("first", false, true), item("second", false, true)] });
        assert!(!state.toasting(), "one toast a minute");
        assert!(state.take_bounce(), "the icon says something came");
        let end = state.retry_at.expect("it is looked at again");
        assert_eq!(end, shown + COOLDOWN);
        assert_eq!(state.wait(end - Duration::from_millis(100), false), Duration::from_millis(100));
        state
            .update(Attention { language: None, items: vec![item("first", false, true), item("second", false, true)] });
        assert!(!state.take_bounce(), "it bounces once for it");
        assert!(state.tick(end - Duration::from_millis(1)).is_empty() && !state.toasting());
        state.tick(end);
        assert!(!state.expanded && state.toast_id() == Some("second"), "it waited, it was not dropped");
        state.clear_toast();
        state.last_expansion = None;
        state
            .update(Attention { language: None, items: vec![item("first", false, true), item("second", false, true)] });
        assert!(!state.toasting(), "each shows once");
    }

    #[test]
    fn the_bars_say_the_most_urgent_signal_and_a_held_message_counts_down_its_last_two_minutes() {
        let now = 1_000_000;
        let mut state = Presentation::default();
        assert_eq!(state.signal(now), Signal::Idle);
        let mut unviewed = item("new", false, false);
        unviewed.status = "new_message".into();
        let mut failed = item("failed", false, false);
        failed.status = "expired".into();
        let mut held = item("held", true, true);
        held.status = "held_by_host".into();
        held.deadline = Some(now + 3 * 60 * 1000);
        state.update(Attention { language: None, items: vec![unviewed.clone()] });
        assert_eq!(state.signal(now), Signal::Unviewed(1));
        state.update(Attention { language: None, items: vec![unviewed.clone(), failed.clone()] });
        assert_eq!(state.signal(now), Signal::Failed(1), "a failure outranks unviewed content");
        state.update(Attention { language: None, items: vec![unviewed.clone(), failed.clone(), held.clone()] });
        assert_eq!(state.signal(now), Signal::Pending(1), "three minutes before its drop it only waits");
        let soon = now + 60 * 1000 + 1;
        assert_eq!(state.signal(soon), Signal::Expiring { until: now + 3 * 60 * 1000 });
        assert_eq!(state.signal(now + 3 * 60 * 1000), Signal::Pending(1), "once dropped, the next snapshot says so");
        state.disconnect(Instant::now());
        assert_eq!(state.signal(soon), Signal::Connecting, "nothing is known while the daemon is away");
    }

    /// A click on the collapsed island is about the card it says first: it goes where that card goes, one at a time,
    /// the newest first; a card with choices, or one that won't arrive, opens the list at its details. At the
    /// island's place atop a list a hover opened, a click does the same; elsewhere in it, or atop a card that popped
    /// up, it doesn't.
    #[test]
    fn a_click_on_the_island_goes_where_its_first_card_goes_else_opens_its_details() {
        let (now, at, ms) = (Instant::now(), 1_000_000, Duration::from_millis);
        let card = |id: &str, status: &str, pending: bool, time: i64| {
            let mut card = item(id, pending, false);
            (card.status, card.at) = (status.into(), time);
            card.action = AttentionAction::Session {
                message_id: id.into(),
                agent: "codex".into(),
                session_id: id.into(),
                blocked: None,
            };
            card
        };
        let goes = |tap: Option<Tap>| match tap {
            Some(Tap::Go(Interaction::Session { message_id, .. })) => message_id,
            other => panic!("goes nowhere: {other:?}"),
        };
        let mut state = Presentation::default();
        let (older, newer) = (card("older", "new_message", false, 1), card("newer", "new_reply", false, 2));
        state.update(snapshot(&[older.clone(), newer]));
        assert_eq!(goes(state.click(true, false, now, at)), "newer", "the newest first");
        assert!(!state.expanded, "the island stays as it is until it went");
        state.update(snapshot(std::slice::from_ref(&older)));
        assert_eq!(goes(state.click(true, false, now, at)), "older", "then the next");

        let failed = card("failed", "expired", false, 0);
        state.update(snapshot(&[older.clone(), failed.clone()]));
        assert_eq!(state.click(true, false, now, at), Some(Tap::Details("failed".into())), "only its card says why");
        assert_eq!(state.reason, Some(OpenReason::Click));
        state.close(now);

        let mut held = card("held", "held", true, 5);
        held.action = AttentionAction::Held { message_id: "held".into() };
        state.update(snapshot(&[older.clone(), held.clone()]));
        assert_eq!(
            state.click(true, false, now, at),
            Some(Tap::Details("held".into())),
            "it is let in or refused there"
        );
        state.close(now);
        let mut host = card("host", "held_by_host", true, 1);
        host.deadline = Some(at + 60 * 1000);
        state.update(snapshot(&[held, host]));
        assert_eq!(state.items[0].id, "held");
        assert_eq!(goes(state.click(true, false, now, at)), "host", "one about to be dropped first, to Claude Code");
        let mut ask = card("ask", "ask", true, 6);
        ask.action = AttentionAction::Ask { request_id: "q".into() };
        state.update(snapshot(&[older.clone(), ask]));
        assert_eq!(state.click(true, false, now, at), Some(Tap::Go(Interaction::Ask { request_id: "q".into() })));

        state.update(snapshot(&[]));
        assert_eq!(state.click(true, false, now, at), None);
        assert_eq!(state.reason, Some(OpenReason::Click), "nothing to be about: the list opens");
        state.close(now);

        state.update(snapshot(std::slice::from_ref(&older)));
        state.pointer(true, false, false, now);
        state.pointer(true, false, false, now + ms(150));
        assert_eq!(state.reason, Some(OpenReason::Hover));
        assert_eq!(state.click(false, true, now + ms(200), at), None, "a click elsewhere in the list is its own");
        assert_eq!(goes(state.click(true, true, now + ms(300), at)), "older", "at the island's place it goes");
        state.update(snapshot(&[failed]));
        assert_eq!(state.click(true, true, now + ms(400), at), Some(Tap::Details("failed".into())));
        assert_eq!(state.reason, Some(OpenReason::Click), "and the list stays, as a click opens it");
        assert_eq!(state.click(true, true, now + ms(500), at), None, "a list a click opened stays as it is");
        state.close(now);
        state.items = vec![older];
        state.start_toast("older".into(), now);
        assert_eq!(goes(state.click(true, false, now, at)), "older", "clicking an active toast goes to its card");
        assert!(!state.toasting());
    }

    #[test]
    fn reminders_that_come_while_something_is_open_join_it() {
        let mut state = Presentation::default();
        state.update(Attention { language: None, items: vec![item("first", false, true)] });
        state.update(Attention {
            language: None,
            items: vec![item("first", false, true), item("second", false, true), item("third", false, true)],
        });
        assert_eq!(state.toast_id(), Some("first"), "the toast stays on its message");
        assert_eq!(state.more, 2, "and says how many more came");
        let now = Instant::now();
        state.clear_toast();
        state.open(OpenReason::Click, now);
        let flashed = state.update(Attention {
            language: None,
            items: vec![item("first", false, true), item("fourth", false, true), item("third", false, true)],
        });
        assert_eq!(flashed, vec!["fourth".to_string()], "the open list shows it, standing out");
        assert_eq!(state.reason, Some(OpenReason::Click));
        state.close(now);
        state.last_expansion = None;
        state.update(Attention { language: None, items: vec![item("fourth", false, true)] });
        assert!(!state.toasting(), "what the list showed does not toast again");
    }

    fn key(message_id: &str, reason: &str) -> ReminderKey {
        ReminderKey { message_id: message_id.into(), reason: reason.into() }
    }

    /// A card from this daemon: it toasts for these reminders, each a message and why.
    fn keyed(id: &str, reminders: &[(&str, &str)]) -> AttentionItem {
        let mut card = item(id, true, true);
        card.reminders = reminders.iter().map(|(message, reason)| key(message, reason)).collect();
        card
    }

    fn snapshot(items: &[AttentionItem]) -> Attention {
        Attention { language: None, items: items.to_vec() }
    }

    /// A reminder counts as shown only once it was presented on a visible screen: one that went before being seen
    /// surfaces again. Presented, it is reported once, and doesn't toast again, though the daemon still has it while
    /// the report is on its way.
    #[test]
    fn a_reminder_is_shown_and_reported_only_once_presented() {
        let now = Instant::now();
        let mut state = Presentation::default();
        let card = keyed("thread:a", &[("a", "inbox")]);
        state.update(snapshot(std::slice::from_ref(&card)));
        assert!(!state.expanded && state.toast_id() == Some("thread:a"));
        assert!(state.reports(now).concat().is_empty(), "starting the toast is not showing it");
        state.clear_toast();
        state.last_expansion = None;
        state.update(snapshot(std::slice::from_ref(&card)));
        assert!(state.toasting(), "never presented, it toasts again");
        state.presented(&["thread:a".into()]);
        let report = state.reports(now).concat();
        assert_eq!(report, [key("a", "inbox")]);
        assert!(state.reports(now).concat().is_empty(), "reported once");
        state.clear_toast();
        state.last_expansion = None;
        state.update(snapshot(std::slice::from_ref(&card)));
        assert!(!state.toasting(), "the daemon not told yet, it is shown all the same");
        state.reported(report, true, now);
        state.update(snapshot(&[item("thread:a", true, false)]));
        assert!(state.shown.is_empty(), "the daemon told, it is forgotten");
    }

    /// A card that merges messages (a session's) toasts once for all of them, and presented once, all its reminders
    /// are reported.
    #[test]
    fn a_merged_card_presented_once_covers_all_its_reminders() {
        let now = Instant::now();
        let mut state = Presentation::default();
        let card = keyed("session:codex:s", &[("m1", "explicit_notify"), ("m2", "explicit_notify"), ("m2", "inbox")]);
        state.update(snapshot(&[card]));
        assert!(!state.expanded && state.toast_id() == Some("session:codex:s") && state.more == 0);
        state.presented(&["session:codex:s".into()]);
        let reported = state.reports(now).concat();
        assert_eq!(reported, [key("m1", "explicit_notify"), key("m2", "explicit_notify"), key("m2", "inbox")]);
    }

    /// While a toast is active, `more` counts the other cards that came, each once, however many reminders it has and
    /// however often the daemon is polled. None of them counts as shown: they surface after cooldown, in turn.
    #[test]
    fn more_counts_each_card_not_shown_once_and_they_toast_after() {
        let now = Instant::now();
        let mut state = Presentation::default();
        let a = keyed("a", &[("a", "inbox")]);
        let b = keyed("b", &[("b1", "inbox"), ("b2", "inbox"), ("b2", "explicit_notify")]);
        let c = keyed("c", &[("c", "held")]);
        state.update(snapshot(std::slice::from_ref(&a)));
        assert!(state.take_bounce());
        state.presented(&["a".into()]);
        for _ in 0..3 {
            state.update(snapshot(&[a.clone(), b.clone(), c.clone()]));
            assert_eq!((state.toast_id(), state.more), (Some("a"), 2));
        }
        assert_eq!(state.reports(now).concat(), [key("a", "inbox")], "only what was presented is reported");
        let shown = state.last_expansion.unwrap();
        state.clear_toast();
        state.update(snapshot(&[a.clone(), b.clone(), c.clone()]));
        assert!(!state.toasting() && !state.take_bounce(), "counted already, it does not bounce again for them");
        state.tick(shown + COOLDOWN);
        assert_eq!(state.toast_id(), Some("b"));
        assert_eq!(state.more, 1, "c, after it");
        assert!(state.reports(now).concat().is_empty());
        state.presented(&["b".into()]);
        assert_eq!(state.reports(now).concat().len(), 3);
    }

    /// Waiting for the cooldown's end, or the pointer to leave, only bounces the icon: nothing counts as shown or is
    /// reported.
    #[test]
    fn a_cooldown_or_the_pointer_over_it_shows_nothing() {
        let now = Instant::now();
        let mut state = Presentation::default();
        let (a, b) = (keyed("a", &[("a", "inbox")]), keyed("b", &[("b", "inbox")]));
        state.update(snapshot(std::slice::from_ref(&a)));
        assert!(state.take_bounce());
        state.presented(&["a".into()]);
        state.reports(now).concat();
        state.clear_toast();
        state.update(snapshot(&[a.clone(), b.clone()]));
        assert!(!state.toasting() && state.take_bounce());
        assert!(state.reports(now).concat().is_empty() && !state.shown.contains(&Mark::Key(key("b", "inbox"))));
        state.last_expansion = None;
        state.pointer_inside = true;
        state.update(snapshot(&[a, b]));
        assert!(!state.toasting() && !state.take_bounce(), "bounced for it already");
        assert!(state.reports(now).concat().is_empty());
    }

    /// The open list makes rows of new reminders stand out once, and shows them as its person sees them: the rows in
    /// view are reported, one scrolled into view later then.
    #[test]
    fn the_open_list_reports_the_rows_in_view() {
        let now = Instant::now();
        let mut state = Presentation::default();
        state.open(OpenReason::Click, now);
        let rows = [keyed("a", &[("a", "inbox")]), keyed("b", &[("b", "inbox")]), keyed("c", &[("c", "inbox")])];
        assert_eq!(state.update(snapshot(&rows)), ["a", "b", "c"]);
        state.presented(&["a".into(), "b".into()]);
        assert_eq!(state.reports(now).concat(), [key("a", "inbox"), key("b", "inbox")]);
        assert!(state.update(snapshot(&rows)).is_empty(), "standing out once is enough");
        assert!(state.reports(now).concat().is_empty(), "c isn't in view");
        state.presented(&["c".into()]);
        assert_eq!(state.reports(now).concat(), [key("c", "inbox")]);
        state.close(now);
        state.last_expansion = None;
        state.update(snapshot(&rows));
        assert!(!state.toasting(), "what the list showed does not toast again");
    }

    /// A message's card changing (its inbox card, then its session's) toasts again only for a new reason.
    #[test]
    fn a_message_moving_to_another_card_toasts_only_for_a_new_reason() {
        let mut state = Presentation::default();
        state.update(snapshot(&[keyed("thread:m", &[("m", "inbox")])]));
        state.presented(&["thread:m".into()]);
        state.clear_toast();
        state.last_expansion = None;
        state.update(snapshot(&[keyed("session:codex:s", &[("m", "inbox")])]));
        assert!(!state.toasting(), "moved, the same reminder");
        state.update(snapshot(&[keyed("session:codex:s", &[("m", "held")])]));
        assert!(state.toasting(), "a new reason to remind its person");
    }

    /// A report that failed is made again later, waiting longer after each failure in a row, the toast and what
    /// its person does left as they are; after a failure each reminder goes alone, so one the daemon won't take holds
    /// none of the others back. Told, a reminder is done with.
    #[test]
    fn a_report_that_failed_is_made_again_later_each_reminder_alone() {
        let now = Instant::now();
        let mut state = Presentation::default();
        let card = keyed("a", &[("a", "explicit_notify"), ("a", "inbox")]);
        state.update(snapshot(std::slice::from_ref(&card)));
        state.presented(&["a".into()]);
        let batches = state.reports(now);
        let keys = vec![key("a", "explicit_notify"), key("a", "inbox")];
        assert_eq!(batches, std::slice::from_ref(&keys), "one report for what one toast showed");
        state.reported(keys.clone(), false, now);
        assert!(state.toasting(), "the toast stays");
        assert!(state.reports(now + Duration::from_millis(1999)).is_empty());
        let alone = state.reports(now + REPORT_RETRY);
        assert_eq!(alone, [vec![keys[0].clone()], vec![keys[1].clone()]], "each alone");
        state.reported(alone[0].clone(), true, now);
        state.reported(alone[1].clone(), false, now);
        assert!(state.reports(now + REPORT_RETRY).is_empty(), "twice as long");
        assert_eq!(state.reports(now + REPORT_RETRY * 2), [vec![keys[1].clone()]]);
        state.reported(vec![keys[1].clone()], true, now);
        assert!(state.reports(now + REPORT_RETRY_MAX).is_empty(), "all told");
        state.update(snapshot(&[item("a", true, false)]));
        assert!(state.shown.is_empty(), "told, and no longer reminded of: forgotten");
    }

    /// A reminder presented whose report hasn't come back, or failed, stays shown whatever snapshots come meanwhile:
    /// one may leave it out for a while (a question about its message; its message handed to a session for a moment,
    /// then back in the inbox) and bring it back, and it doesn't toast again. Only once told is it forgotten.
    #[test]
    fn a_reminder_presented_but_not_told_yet_doesnt_toast_again_when_it_comes_back() {
        let now = Instant::now();
        for failed in [false, true] {
            let mut state = Presentation::default();
            let card = keyed("thread:m", &[("m", "inbox")]);
            state.update(snapshot(std::slice::from_ref(&card)));
            state.presented(&["thread:m".into()]);
            let batch = state.reports(now).concat();
            if failed {
                state.reported(batch.clone(), false, now);
            }
            state.clear_toast();
            state.last_expansion = None;
            // A question about it (its card, the question's: no reminders), or handed to a session for a moment.
            let mut asked = item("thread:m", true, false);
            asked.status = "ask".into();
            state.update(snapshot(&[asked]));
            state.update(snapshot(&[item("session:codex:s", false, false)]));
            state.update(snapshot(std::slice::from_ref(&card)));
            assert!(!state.toasting(), "it came back, not told yet: no second toast (failed: {failed})");
            if failed {
                assert_eq!(state.reports(now + REPORT_RETRY).concat(), batch, "reported again");
            }
            state.reported(batch, true, now);
            state.update(snapshot(&[]));
            assert!(state.shown.is_empty(), "told: forgotten once the daemon no longer has it");
        }
    }

    /// `more` counts the other cards with reminders not shown yet as they are now: a card's reminders moving to
    /// another card, two cards merging, a card going, all count as they are; once none is left, none is said.
    #[test]
    fn more_counts_the_other_cards_waiting_as_they_are_now() {
        let mut state = Presentation::default();
        let a = keyed("thread:a", &[("a", "inbox")]);
        state.update(snapshot(std::slice::from_ref(&a)));
        state.presented(&["thread:a".into()]);
        let (b, c) = (keyed("thread:b", &[("b", "inbox")]), keyed("thread:c", &[("c", "inbox")]));
        state.update(snapshot(&[a.clone(), b.clone()]));
        assert_eq!(state.more, 1);
        let moved = keyed("session:codex:b", &[("b", "inbox")]);
        state.update(snapshot(&[a.clone(), moved.clone()]));
        assert_eq!(state.more, 1, "b moved to its session's card: still one");
        state.update(snapshot(&[a.clone(), moved, c.clone()]));
        assert_eq!(state.more, 2);
        let merged = keyed("session:codex:s", &[("b", "inbox"), ("c", "inbox")]);
        state.update(snapshot(&[a.clone(), merged]));
        assert_eq!(state.more, 1, "b and c on one card: one");
        state.update(snapshot(std::slice::from_ref(&a)));
        assert_eq!((state.toast_id(), state.more), (Some("thread:a"), 0), "gone: none");
    }

    /// A daemon from before reminders sends none: its cards toast once as they always surfaced, nothing reported.
    #[test]
    fn a_daemon_from_before_reminders_is_never_reported_to() {
        let now = Instant::now();
        let mut state = Presentation::default();
        state.update(snapshot(&[item("inbox", true, true)]));
        assert!(!state.expanded && state.toasting());
        state.presented(&["inbox".into()]);
        assert!(state.reports(now).concat().is_empty());
        state.clear_toast();
        state.last_expansion = None;
        state.update(snapshot(&[item("inbox", true, true)]));
        assert!(!state.toasting(), "shown as it toasted");
    }

    /// A session its person started being created has its card, which counts nothing and never toasts.
    #[test]
    fn a_session_being_created_is_neither_counted_nor_toasted() {
        let mut state = Presentation::default();
        let mut creating = item("thread:root", false, false);
        creating.status = "starting".into();
        creating.updates.clear();
        creating.action = crate::proto::AttentionAction::Info;
        creating.note = Some("正在创建…".into());
        state.update(snapshot(&[creating]));
        assert!(!state.expanded && !state.toasting() && !state.take_bounce());
        assert_eq!((state.items.len(), state.pending(), state.unviewed()), (1, 0, 0));
    }

    #[test]
    fn signal_counters_and_toasts_render_both_chinese_and_english() {
        let now = 1_000_000;
        assert_eq!(Signal::Connecting.counter(now, false, Lang::Zh), "连接中");
        assert_eq!(Signal::Connecting.counter(now, false, Lang::En), "Connecting");
        assert_eq!(Signal::Pending(1).counter(now, false, Lang::En), "1 new message");
        assert_eq!(Signal::Pending(3).counter(now, false, Lang::En), "3 new messages");
        assert_eq!(Signal::Unviewed(2).counter(now, false, Lang::En), "2 unread");
        assert_eq!(Signal::Failed(1).counter(now, false, Lang::En), "1 failed");
        assert_eq!(Signal::Sending(2).counter(now, false, Lang::En), "2 sending");

        let mut state = Presentation::default();
        let mut msg = item("inbox", true, true);
        msg.sender = Some("alice".into());
        msg.status = "held".into();
        state.update(snapshot(&[msg]));
        assert_eq!(state.toast_text(false, Lang::Zh).as_deref(), Some("你有 1 条待批准 · alice"));
        assert_eq!(state.toast_text(false, Lang::En).as_deref(), Some("1 pending approval · alice"));
        assert_eq!(state.toast_text(true, Lang::En).as_deref(), Some("Needs approval"));
    }
}
