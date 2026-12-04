//! Native Reason rows. The scroll document retains every item; only the window estimate is limited to six rows.
use super::bars::counter_tint;
use super::icon::{self, Icon, reduce_motion};
use super::style::{button_title, color, paint_button, rect};
use crate::desktop::island::card::{
    Badge, Interaction, badge, can_mark_viewed, card_summary, display_title, go, message_details, outgoing, primary,
    primary_enabled, read_on_close, refusal, resend, row_has_summary, shown_time, status_line, time_lines,
};
use crate::desktop::island::presentation::Signal;
use crate::desktop::island::time::{card_time, countdown};
use crate::i18n::Lang;
use crate::proto::{AttentionAction, AttentionItem, AttentionRevision};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Bool},
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSAnimatablePropertyContainer, NSAnimationContext, NSBorderType, NSBox, NSBoxType, NSButton,
    NSFont, NSLineBreakMode, NSScrollView, NSTextAlignment, NSTextField, NSTitlePosition, NSView,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

const ROW_HEIGHT: f64 = 60.0;
const SUMMARY_ROW_HEIGHT: f64 = 78.0;
const DETAILS_MAX_HEIGHT: f64 = 180.0;
const ROW_GAP: f64 = 4.0;
/// Where a row's title and status line begin: past its icon.
const TEXT: f64 = 40.0;
/// How long a reminder that arrived in the open list stands out.
const FLASH: Duration = Duration::from_millis(1600);
/// How long rows take to move where a detail opening or closing puts them (`layout`, animated over 0.2 s), and a
/// little more: until then their frames say where they will be, not where they are on screen.
const SETTLE: Duration = Duration::from_millis(300);

enum Event {
    Act(Interaction),
    Details(String),
}

/// Received messages go to their one destination; choices, failures and outgoing messages show details.
fn row_click(item: &AttentionItem) -> Event {
    match go(item) {
        Some(action) if !outgoing(item) => Event::Act(action),
        _ => Event::Details(item.id.clone()),
    }
}

/// The chevron always toggles details, except the outbox entry, which opens its secondary list.
fn details_click(item: &AttentionItem) -> Event {
    match item.action {
        AttentionAction::Outbox { .. } => Event::Act(Interaction::Outbox),
        _ => Event::Details(item.id.clone()),
    }
}

struct TargetIvars {
    item: AttentionItem,
    sender: Sender<Event>,
}

define_class!(
    // SAFETY: The document only changes the coordinate direction used by native scrolling.
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[name = "ReasonIslandRowsDocument"]
    struct Document;

    unsafe impl NSObjectProtocol for Document {}

    impl Document {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }
    }
);

define_class!(
    // SAFETY: Labels remain accessible text but leave pointer events to the native row button beneath them.
    #[unsafe(super = NSTextField)]
    #[thread_kind = MainThreadOnly]
    #[name = "ReasonIslandRowLabel"]
    struct RowLabel;

    unsafe impl NSObjectProtocol for RowLabel {}

    impl RowLabel {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> Option<&NSView> { None }
    }
);

define_class!(
    // SAFETY: All selectors have native NSButton sender signatures and execute on the main thread.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = TargetIvars]
    #[name = "ReasonIslandRowTarget"]
    struct Target;

    unsafe impl NSObjectProtocol for Target {}

    impl Target {
        #[unsafe(method(open:))]
        fn open(&self, _sender: &NSButton) {
            let _ = self.ivars().sender.send(row_click(&self.ivars().item));
        }

        #[unsafe(method(details:))]
        fn details(&self, _sender: &NSButton) {
            let _ = self.ivars().sender.send(details_click(&self.ivars().item));
        }

        #[unsafe(method(viewed:))]
        fn viewed(&self, _sender: &NSButton) {
            let item = &self.ivars().item;
            if can_mark_viewed(item) {
                let _ = self.ivars().sender.send(Event::Act(Interaction::Viewed { updates: item.updates.clone() }));
            }
        }

        #[unsafe(method(approve:))]
        fn approve(&self, _sender: &NSButton) {
            let item = &self.ivars().item;
            if let Some((_, action)) = primary(item, Lang::Zh) && primary_enabled(item)
            {
                let _ = self.ivars().sender.send(Event::Act(action));
            }
        }

        #[unsafe(method(reject:))]
        fn reject(&self, _sender: &NSButton) {
            if let Some((_, refusal)) = refusal(&self.ivars().item, Lang::Zh) {
                let _ = self.ivars().sender.send(Event::Act(refusal));
            }
        }

        #[unsafe(method(resend:))]
        fn resend(&self, _sender: &NSButton) {
            if let Some(action) = resend(&self.ivars().item) {
                let _ = self.ivars().sender.send(Event::Act(action));
            }
        }
    }
);

impl Target {
    fn new(mtm: MainThreadMarker, item: AttentionItem, sender: Sender<Event>) -> Retained<Self> {
        let allocated = Self::alloc(mtm).set_ivars(TargetIvars { item, sender });
        // SAFETY: NSObject's initializer accepts this newly allocated subclass.
        unsafe { msg_send![super(allocated), init] }
    }
}

fn label(mtm: MainThreadMarker, text: &str, size: f64, tint: u32, lines: isize) -> Retained<RowLabel> {
    // SAFETY: RowLabel only changes hit testing and otherwise retains NSTextField initialization behavior.
    let label: Retained<RowLabel> = unsafe { msg_send![RowLabel::alloc(mtm), initWithFrame: rect(0.0, 0.0, 1.0, 1.0)] };
    label.setStringValue(&NSString::from_str(text));
    label.setFont(Some(&NSFont::systemFontOfSize(size)));
    label.setTextColor(Some(&color(tint)));
    label.setEditable(false);
    label.setSelectable(false);
    label.setBezeled(false);
    label.setDrawsBackground(false);
    label.setMaximumNumberOfLines(lines);
    label.setLineBreakMode(if lines == 1 {
        NSLineBreakMode::ByTruncatingTail
    } else {
        NSLineBreakMode::ByWordWrapping
    });
    if let Some(cell) = label.cell() {
        cell.setWraps(lines != 1);
        cell.setScrollable(false);
    }
    label
}

fn button(mtm: MainThreadMarker, target: &Target, title: &str, action: objc2::runtime::Sel) -> Retained<NSButton> {
    // SAFETY: Target implements each selector with the native NSButton sender signature.
    let button =
        unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str(title), Some(target), Some(action), mtm) };
    button.setBordered(false);
    button.setFont(Some(&NSFont::systemFontOfSize(13.0)));
    button
}

struct Row {
    item: AttentionItem,
    lang: Lang,
    view: Retained<Document>,
    background: Retained<NSBox>,
    open: Retained<NSButton>,
    icon: Icon,
    chevron: Retained<NSButton>,
    title: Retained<RowLabel>,
    metadata: Retained<RowLabel>,
    summary: Retained<RowLabel>,
    timestamp: Retained<RowLabel>,
    details_scroll: Retained<NSScrollView>,
    details_doc: Retained<Document>,
    details: Retained<RowLabel>,
    viewed: Retained<NSButton>,
    approve: Retained<NSButton>,
    reject: Retained<NSButton>,
    resend: Retained<NSButton>,
    _target: Retained<Target>,
    height: f64,
}

impl Row {
    fn new(mtm: MainThreadMarker, item: AttentionItem, sender: Sender<Event>, lang: Lang) -> Self {
        let target = Target::new(mtm, item.clone(), sender);
        // SAFETY: Document only overrides isFlipped and uses NSView's ordinary frame initializer.
        let view: Retained<Document> =
            unsafe { msg_send![Document::alloc(mtm), initWithFrame: rect(0.0, 0.0, 1.0, ROW_HEIGHT)] };
        view.setWantsLayer(true);
        // SAFETY: wantsLayer supplies a CALayer when present; clipping keeps a collapsing detail inside its row.
        unsafe {
            let layer: Option<Retained<AnyObject>> = msg_send![&*view, layer];
            if let Some(layer) = layer {
                let _: () = msg_send![&*layer, setMasksToBounds: Bool::YES];
            }
        }
        let background = NSBox::initWithFrame(NSBox::alloc(mtm), view.bounds());
        background.setBoxType(NSBoxType::Custom);
        background.setTitlePosition(NSTitlePosition::NoTitle);
        background.setBorderWidth(0.0);
        background.setCornerRadius(10.0);
        background.setFillColor(&color(0x0d0d0f));
        view.addSubview(&background);
        let heading = display_title(&item, lang);
        let open = button(mtm, &target, "", sel!(open:));
        open.setToolTip(Some(&NSString::from_str(&format!("{heading}\n{}", time_lines(&item, lang)))));
        view.addSubview(&open);
        let icon = Icon::new(mtm, &view);
        let title = label(mtm, &heading, 13.0, 0xe5e5e5, 1);
        title.setToolTip(Some(&NSString::from_str(&heading)));
        view.addSubview(&title);
        let metadata = label(mtm, &status_line(&item, lang), 11.0, 0x808080, 1);
        view.addSubview(&metadata);
        let summary_text = card_summary(&item);
        let summary = label(mtm, &summary_text, 12.0, 0xb3b3b3, 1);
        summary.setHidden(!row_has_summary(&item));
        summary.setToolTip(Some(&NSString::from_str(&item.body)));
        view.addSubview(&summary);
        let timestamp = label(mtm, &card_time(shown_time(&item), crate::util::now_ms(), lang), 11.0, 0x808080, 1);
        timestamp.setToolTip(Some(&NSString::from_str(&time_lines(&item, lang))));
        timestamp.setAlignment(NSTextAlignment::Right);
        view.addSubview(&timestamp);
        let chevron = button(mtm, &target, "›", sel!(details:));
        chevron.setAccessibilityLabel(Some(&NSString::from_str(&if lang.is_en() {
            format!("Expand message details: {heading}")
        } else {
            format!("展开消息详情：{heading}")
        })));
        button_title(&chevron, "›", 0x808080);
        view.addSubview(&chevron);
        let details_scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0.0, 0.0, 1.0, 1.0));
        details_scroll.setBorderType(NSBorderType::NoBorder);
        details_scroll.setDrawsBackground(false);
        details_scroll.setHasVerticalScroller(false);
        details_scroll.setHasHorizontalScroller(false);
        details_scroll.setAutohidesScrollers(true);
        details_scroll.contentView().setDrawsBackground(false);
        // SAFETY: Document only overrides isFlipped and uses NSView's ordinary frame initializer.
        let details_doc: Retained<Document> =
            unsafe { msg_send![Document::alloc(mtm), initWithFrame: rect(0.0, 0.0, 1.0, 1.0)] };
        let details = label(mtm, &message_details(&item, lang), 13.0, 0xd4d4d4, 0);
        details_doc.addSubview(&details);
        details_scroll.setDocumentView(Some(&details_doc));
        view.addSubview(&details_scroll);
        let viewed_title = lang.pick("知道了", "Got it");
        let viewed = button(mtm, &target, viewed_title, sel!(viewed:));
        viewed.setWantsLayer(true);
        button_title(&viewed, viewed_title, 0xe5e5e5);
        paint_button(&viewed, false, true);
        viewed.setAccessibilityLabel(Some(&NSString::from_str(&if lang.is_en() {
            format!("Mark as read: {heading}")
        } else {
            format!("知道了，标为已查看：{heading}")
        })));
        view.addSubview(&viewed);
        let yes = primary(&item, lang).map_or("", |(text, _)| text);
        let no = refusal(&item, lang).map_or("", |(text, _)| text);
        let approve = button(mtm, &target, yes, sel!(approve:));
        approve.setWantsLayer(true);
        approve.setAccessibilityLabel(Some(&NSString::from_str(&format!("{yes}{}{heading}", lang.pick("：", ": ")))));
        view.addSubview(&approve);
        let reject = button(mtm, &target, no, sel!(reject:));
        reject.setWantsLayer(true);
        reject.setAccessibilityLabel(Some(&NSString::from_str(&format!("{no}{}{heading}", lang.pick("：", ": ")))));
        view.addSubview(&reject);
        let resend = button(mtm, &target, lang.pick("重发", "Resend"), sel!(resend:));
        resend.setWantsLayer(true);
        resend.setAccessibilityLabel(Some(&NSString::from_str(&if lang.is_en() {
            format!("Resend failed message: {heading}")
        } else {
            format!("重发失败消息：{heading}")
        })));
        view.addSubview(&resend);
        Self {
            item,
            lang,
            view,
            background,
            open,
            icon,
            chevron,
            title,
            metadata,
            summary,
            timestamp,
            details_scroll,
            details_doc,
            details,
            viewed,
            approve,
            reject,
            resend,
            _target: target,
            height: ROW_HEIGHT,
        }
    }

    fn header_height(&self) -> f64 {
        if row_has_summary(&self.item) { SUMMARY_ROW_HEIGHT } else { ROW_HEIGHT }
    }

    fn layout(&mut self, width: f64, y: f64, expanded: bool, busy: bool, animate: bool) {
        let lang = self.lang;
        let header_height = self.header_height();
        let text_width = (width - 24.0).max(1.0);
        let was_visible = !self.details_scroll.isHidden() && self.details_scroll.alphaValue() > 0.0;
        let natural_height = if expanded || (animate && was_visible) {
            self.details
                .cell()
                .map_or(0.0, |cell| cell.cellSizeForBounds(rect(0.0, 0.0, text_width, 1e7)).height.ceil())
        } else {
            0.0
        };
        let body_height = natural_height.min(DETAILS_MAX_HEIGHT);
        let overflows = natural_height > DETAILS_MAX_HEIGHT + 1.0;
        let viewed = expanded && can_mark_viewed(&self.item);
        let primary = primary(&self.item, lang).map(|(text, _)| text);
        let refusal = refusal(&self.item, lang).map(|(text, _)| text);
        let resend = resend(&self.item).is_some();
        self.height = header_height
            + if expanded {
                body_height + if viewed || primary.is_some() || resend { 50.0 } else { 12.0 }
            } else {
                0.0
            };
        position(&self.view, rect(0.0, y, width, self.height), animate);
        position(&self.background, rect(0.0, 0.0, width, self.height), animate);
        self.open.setFrame(rect(0.0, 0.0, width - 40.0, header_height));
        self.open.setEnabled(!busy);
        self.icon.set_frame(rect(12.0, (header_height - icon::SIZE) / 2.0, icon::SIZE, icon::SIZE));
        self.title.setFrame(rect(TEXT, 10.0, (width - 52.0 - TEXT).max(1.0), 20.0));
        self.summary.setFrame(rect(TEXT, 51.0, (width - 52.0 - TEXT).max(1.0), 18.0));
        let now = crate::util::now_ms();
        self.place_time(width, now);
        self.icon.show(badge(&self.item, now), now, reduce_motion());
        self.chevron.setFrame(rect(width - 40.0, (header_height - 28.0) / 2.0, 28.0, 28.0));
        self.chevron.setEnabled(!busy);
        button_title(&self.chevron, if expanded { "⌄" } else { "›" }, 0x808080);
        let heading = display_title(&self.item, lang);
        let disclosure = if matches!(self.item.action, AttentionAction::Outbox { .. }) {
            lang.pick("打开发件箱", "Open Outbox").to_string()
        } else if lang.is_en() {
            format!("{} message details: {heading}", if expanded { "Collapse" } else { "Expand" })
        } else {
            format!("{}消息详情：{heading}", if expanded { "收起" } else { "展开" })
        };
        self.chevron.setAccessibilityLabel(Some(&NSString::from_str(&disclosure)));
        let row_action = if go(&self.item).is_some() && !outgoing(&self.item) {
            format!("{}{}{heading}", primary.unwrap_or(lang.pick("查看详情", "View details")), lang.pick("：", ": "))
        } else {
            disclosure
        };
        self.open.setAccessibilityLabel(Some(&NSString::from_str(&row_action)));
        self.details_scroll.setHasVerticalScroller(overflows);
        self.details_scroll.setFrame(rect(12.0, header_height, text_width, body_height));
        self.details_doc.setFrame(rect(0.0, 0.0, text_width, natural_height.max(body_height)));
        self.details.setFrame(rect(0.0, 0.0, text_width, natural_height));
        if expanded && !was_visible {
            self.details_scroll.contentView().scrollToPoint(NSPoint::new(0.0, 0.0));
            self.details_scroll.reflectScrolledClipView(&self.details_scroll.contentView());
        }
        if animate && (expanded || was_visible) {
            if !was_visible {
                self.details_scroll.setAlphaValue(0.0);
            }
            self.details_scroll.setHidden(false);
            self.details_scroll.animator().setAlphaValue(if expanded { 1.0 } else { 0.0 });
        } else {
            self.details_scroll.setAlphaValue(if expanded { 1.0 } else { 0.0 });
            self.details_scroll.setHidden(!expanded);
        }
        self.details.setAccessibilityElement(expanded);
        self.viewed.setFrame(rect(width - 84.0, header_height + body_height + 10.0, 72.0, 28.0));
        self.viewed.setHidden(!viewed);
        self.viewed.setEnabled(!busy);
        paint_button(&self.viewed, false, !busy);
        button_title(&self.viewed, lang.pick("知道了", "Got it"), if busy { 0x808080 } else { 0xe5e5e5 });
        // A message that can't be started now keeps its main choice, greyed out; turning it away still can be done.
        let enabled = primary_enabled(&self.item);
        let mut x = 12.0;
        for (button, title, primary) in [
            (&self.approve, primary, true),
            (&self.reject, refusal, false),
            (&self.resend, resend.then_some(lang.pick("重发", "Resend")), false),
        ] {
            button.setHidden(!expanded || title.is_none());
            let Some(title) = title else { continue };
            let usable = !busy && (enabled || !primary);
            button.setEnabled(usable);
            paint_button(button, primary, usable);
            button_title(
                button,
                title,
                match (usable, primary) {
                    (false, _) => 0x808080,
                    (true, true) => 0x000000,
                    (true, false) => 0xe5e5e5,
                },
            );
            // As wide as its words, and no narrower than a two-character choice.
            let width = button.cell().map_or(0.0, |cell| cell.cellSize().width.ceil() + 28.0).max(72.0);
            button.setFrame(rect(x, header_height + body_height + 10.0, width, 28.0));
            x += width + 8.0;
        }
    }

    /// What the row's time says at `now` (ms), in what color: the time left on a message Claude Code drops soon,
    /// counted down as the collapsed island does, else its card's time.
    fn time(&self, now: i64) -> (String, u32) {
        match badge(&self.item, now) {
            Some(Badge::Expiring { until }) => (countdown(until, now), counter_tint(Signal::Expiring { until })),
            _ => (card_time(shown_time(&self.item), now, self.lang), 0x808080),
        }
    }

    /// Puts the row's time at its right, as wide as what it says, and its status line in the room left beside it.
    fn place_time(&self, width: f64, now: i64) {
        let (text, tint) = self.time(now);
        self.timestamp.setStringValue(&NSString::from_str(&text));
        self.timestamp.setTextColor(Some(&color(tint)));
        let time_width = self.timestamp.cell().map_or(110.0, |cell| cell.cellSize().width.ceil()).max(36.0);
        self.timestamp.setFrame(rect(width - 52.0 - time_width, 32.0, time_width, 18.0));
        self.metadata.setFrame(rect(TEXT, 32.0, (width - 64.0 - TEXT - time_width).max(1.0), 18.0));
    }

    /// Brings the row's icon and time up to `now` (ms): a countdown goes on by the second, and a held message starts
    /// expiring by the clock.
    fn refresh(&mut self, now: i64, reduce_motion: bool) {
        self.icon.show(badge(&self.item, now), now, reduce_motion);
        if self.timestamp.stringValue().to_string() != self.time(now).0 {
            self.place_time(self.view.frame().size.width, now);
        }
    }

    fn paint_buttons(&self) {
        for (button, primary) in
            [(&self.approve, true), (&self.reject, false), (&self.resend, false), (&self.viewed, false)]
        {
            if !button.isHiddenOrHasHiddenAncestor() {
                paint_button(button, primary, button.isEnabled());
            }
        }
    }
}

pub(super) struct Rows {
    mtm: MainThreadMarker,
    lang: Lang,
    scroll: Retained<NSScrollView>,
    document: Retained<Document>,
    rows: Vec<Row>,
    expanded: Option<String>,
    hovered: Option<String>,
    /// Whether the pointer was over the list since its rows were last replaced (rows not under it go darker).
    pointed: bool,
    /// Rows of reminders that arrived while the list was open, and since when they stand out.
    flashed: HashMap<String, Instant>,
    /// Until when rows are still moving where the last animated layout put them: none counts as seen meanwhile.
    settling: Option<Instant>,
    busy: bool,
    /// What cards whose details closed were read for (`read_on_close`), to mark viewed (`Interaction::Read`).
    read: Vec<AttentionRevision>,
    sender: Sender<Event>,
    events: Receiver<Event>,
}

impl Rows {
    pub(super) fn new(mtm: MainThreadMarker, parent: &NSView, lang: Lang) -> Self {
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0.0, 0.0, 1.0, 1.0));
        scroll.setBorderType(NSBorderType::NoBorder);
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(false);
        scroll.setHasHorizontalScroller(false);
        scroll.setAutohidesScrollers(true);
        scroll.contentView().setDrawsBackground(false);
        // SAFETY: Document only overrides isFlipped and uses NSView's ordinary frame initializer.
        let document: Retained<Document> =
            unsafe { msg_send![Document::alloc(mtm), initWithFrame: rect(0.0, 0.0, 1.0, 1.0)] };
        scroll.setDocumentView(Some(&document));
        parent.addSubview(&scroll);
        let (sender, events) = channel();
        Self {
            mtm,
            lang,
            scroll,
            document,
            rows: vec![],
            expanded: None,
            hovered: None,
            pointed: false,
            flashed: HashMap::new(),
            settling: None,
            busy: false,
            read: Vec::new(),
            sender,
            events,
        }
    }

    pub(super) fn set_lang(&mut self, lang: Lang) {
        if self.lang == lang {
            return;
        }
        self.lang = lang;
        let items: Vec<AttentionItem> = self.rows.iter().map(|row| row.item.clone()).collect();
        for row in std::mem::take(&mut self.rows) {
            row.view.removeFromSuperview();
        }
        self.update(&items);
    }

    pub(super) fn update(&mut self, items: &[AttentionItem]) {
        if self.rows.iter().map(|row| &row.item).eq(items.iter())
            && self.rows.iter().all(|row| row.lang == self.lang)
            && self.rows.iter().all(|row| row.timestamp.stringValue().to_string() == row.time(crate::util::now_ms()).0)
        {
            return;
        }
        let anchor = self.anchor();
        let mut old: HashMap<_, _> = std::mem::take(&mut self.rows)
            .into_iter()
            .map(|row| ((row.item.id.clone(), row.item.revision), row))
            .collect();
        self.rows = items
            .iter()
            .map(|item| {
                if let Some(row) = old.remove(&(item.id.clone(), item.revision)) {
                    if row.item == *item && row.lang == self.lang {
                        return row;
                    }
                    // Native targets capture the whole item. Replace changed content even at the same revision.
                    row.view.removeFromSuperview();
                }
                let row = Row::new(self.mtm, item.clone(), self.sender.clone(), self.lang);
                self.document.addSubview(&row.view);
                row
            })
            .collect();
        for row in old.into_values() {
            row.view.removeFromSuperview();
        }
        if !self.rows.iter().any(|row| Some(&row.item.id) == self.expanded.as_ref()) {
            self.expanded = None;
        }
        self.layout(anchor, false);
        self.hovered = None;
        self.pointed = false;
        self.flashed.retain(|id, _| self.rows.iter().any(|row| &row.item.id == id));
        self.paint();
    }

    /// Makes these rows stand out a moment: reminders that arrived while the list was open.
    pub(super) fn flash(&mut self, ids: &[String], now: Instant) {
        if ids.is_empty() {
            return;
        }
        self.flashed.extend(ids.iter().map(|id| (id.clone(), now)));
        self.paint();
    }

    /// Ends the highlights that have had their moment, and brings each row's icon and time up to the clock.
    pub(super) fn tick(&mut self, now: Instant) {
        let before = self.flashed.len();
        self.flashed.retain(|_, at| now.saturating_duration_since(*at) < FLASH);
        if self.flashed.len() != before {
            self.paint();
        }
        let (clock, reduce_motion) = (crate::util::now_ms(), reduce_motion());
        for row in &mut self.rows {
            row.refresh(clock, reduce_motion);
        }
    }

    /// Opens this row's details and scrolls them into view: the whole message, from a card that shows four lines.
    pub(super) fn expand(&mut self, id: &str) {
        if self.rows.iter().any(|row| row.item.id == id) {
            self.set_expanded(Some(id.to_string()));
            self.layout((Some(id.to_string()), 0.0, 0.0), false);
        }
    }

    /// The island closed: the details of an archived session's card open in it were read, and close
    /// (`read_on_close`). Any other's stay open for when it opens again.
    pub(super) fn closed(&mut self) {
        let open = self.rows.iter().find(|row| Some(&row.item.id) == self.expanded.as_ref());
        if open.is_some_and(|row| read_on_close(&row.item).is_some()) {
            let anchor = self.anchor();
            self.set_expanded(None);
            self.layout(anchor, false);
        }
    }

    /// Opens `expanded`'s details (none: closes them), closing any other's: what that card was read for, it is.
    fn set_expanded(&mut self, expanded: Option<String>) {
        if self.expanded != expanded
            && let Some(row) = self.rows.iter().find(|row| Some(&row.item.id) == self.expanded.as_ref())
            && let Some(updates) = read_on_close(&row.item)
        {
            self.read.extend(updates);
        }
        self.expanded = expanded;
    }

    fn paint(&self) {
        for row in &self.rows {
            let tint = if Some(&row.item.id) == self.hovered.as_ref() {
                0x161616
            } else if self.flashed.contains_key(&row.item.id) {
                0x2a2216
            } else if self.pointed {
                0x000000
            } else {
                0x0d0d0f
            };
            row.background.setFillColor(&color(tint));
        }
    }

    pub(super) fn set_frame(&mut self, frame: NSRect) {
        if self.scroll.frame() != frame {
            let anchor = self.anchor();
            let width_changed = self.scroll.frame().size.width != frame.size.width;
            self.scroll.setFrame(frame);
            if width_changed {
                self.layout(anchor, false);
            } else {
                // A window-height adjustment must not cancel the detail animation already in flight.
                self.update_document(anchor);
            }
        }
    }

    pub(super) fn set_hidden(&self, hidden: bool) {
        self.scroll.setHidden(hidden);
    }

    pub(super) fn scroll_to_top(&self) {
        self.scroll.contentView().scrollToPoint(NSPoint::new(0.0, 0.0));
        self.scroll.reflectScrolledClipView(&self.scroll.contentView());
    }

    pub(super) fn set_alpha(&self, alpha: f64) {
        self.scroll.setAlphaValue(alpha);
    }

    pub(super) fn set_busy(&mut self, busy: bool) {
        if self.busy != busy {
            self.busy = busy;
            self.layout(self.anchor(), false);
        }
    }

    /// The rows its person can see: each whose header (its title and status line) is at least half in view of the
    /// list. None while the list is hidden, or while rows still move where a detail opening or closing put them: their
    /// frames are where they will be, not where they are (`settled`); once they are there, the island looks again.
    pub(super) fn visible(&self) -> Vec<String> {
        if self.scroll.isHidden() || self.scroll.alphaValue() <= 0.0 || !settled(self.settling, Instant::now()) {
            return Vec::new();
        }
        let clip = self.scroll.contentView().bounds();
        let rows = self.rows.iter().map(|row| (row.item.id.as_str(), row.view.frame().origin.y));
        in_view(rows, clip.origin.y, clip.size.height)
    }

    /// The button a row offers message `message_id`'s main choice on, one waiting in the inbox: where the menu of its
    /// projects hangs from.
    pub(super) fn choice(&self, message_id: &str) -> Option<Retained<NSButton>> {
        let of =
            |row: &&Row| matches!(&row.item.action, AttentionAction::Inbox { message_id: id, .. } if id == message_id);
        self.rows.iter().find(of).map(|row| row.approve.clone())
    }

    pub(super) fn content_height(&self) -> f64 {
        self.rows.iter().take(6).map(|row| row.height + ROW_GAP).sum::<f64>()
            - if self.rows.is_empty() { 0.0 } else { ROW_GAP }
    }

    pub(super) fn next_action(&mut self) -> Option<Interaction> {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Act(action) => return Some(action),
                Event::Details(id) => {
                    if !self.rows.iter().any(|row| row.item.id == id) {
                        continue;
                    }
                    let anchor = self.anchor();
                    self.set_expanded(if self.expanded.as_ref() == Some(&id) { None } else { Some(id) });
                    self.layout(anchor, true);
                }
            }
        }
        // Kept while an action is under way: never dropped as a click then is.
        (!self.busy && !self.read.is_empty()).then(|| Interaction::Read { updates: std::mem::take(&mut self.read) })
    }

    pub(super) fn pointer(&mut self, window_point: Option<NSPoint>) {
        let hovered = window_point.filter(|_| !self.scroll.isHidden()).and_then(|point| {
            let local = self.scroll.convertPoint_fromView(point, None);
            if !contains(self.scroll.bounds(), local) {
                return None;
            }
            let point = self.document.convertPoint_fromView(point, None);
            self.rows.iter().find(|row| contains(row.view.frame(), point)).map(|row| row.item.id.clone())
        });
        // Moving between buttons in the same row still changes their hover backgrounds.
        for row in &self.rows {
            if Some(&row.item.id) == hovered.as_ref() || Some(&row.item.id) == self.hovered.as_ref() {
                row.paint_buttons();
            }
        }
        if hovered != self.hovered {
            self.hovered = hovered;
            self.pointed = true;
            self.paint();
        }
    }

    fn anchor(&self) -> (Option<String>, f64, f64) {
        let y = self.scroll.contentView().bounds().origin.y;
        let row = self.rows.iter().find(|row| row.view.frame().origin.y + row.height > y);
        (row.map(|row| row.item.id.clone()), row.map_or(0.0, |row| y - row.view.frame().origin.y), y)
    }

    fn layout(&mut self, anchor: (Option<String>, f64, f64), animate: bool) {
        if animate {
            self.settling = Some(Instant::now() + SETTLE);
            NSAnimationContext::beginGrouping();
            let context = NSAnimationContext::currentContext();
            context.setDuration(0.2);
            context.setAllowsImplicitAnimation(true);
            // SAFETY: AppKit loads QuartzCore, and this selector accepts the native timing function object.
            unsafe {
                if let Some(class) = AnyClass::get(c"CAMediaTimingFunction") {
                    let timing: Retained<AnyObject> =
                        msg_send![class, functionWithName: &*NSString::from_str("easeInEaseOut")];
                    let _: () = msg_send![&*context, setTimingFunction: &*timing];
                }
            }
        }
        let width = self.scroll.contentSize().width.max(1.0);
        let mut y = 0.0;
        for row in &mut self.rows {
            row.layout(width, y, self.expanded.as_ref() == Some(&row.item.id), self.busy, animate);
            y += row.height + ROW_GAP;
        }
        self.update_document(anchor);
        if animate {
            NSAnimationContext::endGrouping();
        }
    }

    fn update_document(&self, anchor: (Option<String>, f64, f64)) {
        let height = self.rows.iter().map(|row| row.height + ROW_GAP).sum::<f64>()
            - if self.rows.is_empty() { 0.0 } else { ROW_GAP };
        self.document.setFrameSize(NSSize::new(
            self.scroll.contentSize().width.max(1.0),
            height.max(self.scroll.contentSize().height),
        ));
        let desired = self
            .rows
            .iter()
            .find(|row| Some(&row.item.id) == anchor.0.as_ref())
            .map_or(anchor.2, |row| row.view.frame().origin.y + anchor.1);
        let clip = self.scroll.contentView();
        clip.scrollToPoint(NSPoint::new(0.0, desired.clamp(0.0, (height - clip.bounds().size.height).max(0.0))));
        self.scroll.reflectScrolledClipView(&clip);
    }
}

fn position(view: &NSView, frame: NSRect, animate: bool) {
    if animate {
        view.animator().setFrame(frame);
    } else {
        view.setFrame(frame);
    }
}

/// Whether rows are where their frames say, an animated layout that moved them (`settling`: until when) over.
fn settled(settling: Option<Instant>, now: Instant) -> bool {
    settling.is_none_or(|until| now >= until)
}

/// Of rows beginning at the heights given (in the list, top down), those whose header is at least half within the
/// part of the list in view, `height` from `top`.
fn in_view<'a>(rows: impl IntoIterator<Item = (&'a str, f64)>, top: f64, height: f64) -> Vec<String> {
    rows.into_iter()
        .filter(|(_, y)| (y + ROW_HEIGHT).min(top + height) - y.max(top) >= ROW_HEIGHT / 2.0)
        .map(|(id, _)| id.to_string())
        .collect()
}

fn contains(frame: NSRect, point: NSPoint) -> bool {
    point.x >= frame.origin.x
        && point.x < frame.origin.x + frame.size.width
        && point.y >= frame.origin.y
        && point.y < frame.origin.y + frame.size.height
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::AttentionRevision;

    #[test]
    fn message_rows_go_to_their_destination_and_expand_only_when_needed() {
        let mut item = AttentionItem {
            id: "session:codex:original".into(),
            revision: 7,
            updates: vec![
                AttentionRevision { message_id: "record".into(), revision: 7 },
                AttentionRevision { message_id: "reply".into(), revision: 9 },
            ],
            title: String::new(),
            summary: None,
            project: None,
            body: String::new(),
            status: "replied".into(),
            at: 0,
            sent_at: 0,
            session: None,
            sender: None,
            recipient: None,
            pending: false,
            interrupt: false,
            reminders: Vec::new(),
            action: AttentionAction::Unavailable { reason: "original session unknown".into(), archived: false },
            deadline: None,
            note: None,
        };
        assert!(matches!(row_click(&item), Event::Details(id) if id == item.id));
        item.action = AttentionAction::Session {
            message_id: "record".into(),
            agent: "codex".into(),
            session_id: "original-session".into(),
            blocked: Some("后台处理中".into()),
        };
        assert!(matches!(row_click(&item), Event::Details(id) if id == item.id), "nothing to open now");
        let AttentionAction::Session { blocked, .. } = &mut item.action else { unreachable!() };
        *blocked = None;
        let Event::Act(Interaction::Session { message_id, agent, session_id, updates: clicked }) = row_click(&item)
        else {
            panic!("an unviewed message opens its original session")
        };
        assert_eq!((message_id.as_str(), agent.as_str(), session_id.as_str()), ("record", "codex", "original-session"));
        assert!(matches!(details_click(&item), Event::Details(id) if id == item.id), "the chevron never navigates");
        item.updates.push(AttentionRevision { message_id: "later".into(), revision: 10 });
        assert_eq!(clicked.len(), 2, "a click carries the content revisions from its own snapshot");
        for agent in ["codex", "claude-code"] {
            item.action = AttentionAction::Session {
                message_id: "record".into(),
                agent: agent.into(),
                session_id: "original-session".into(),
                blocked: None,
            };
            for status in ["new_message", "new_reply", "held_by_host"] {
                item.status = status.into();
                item.pending = status == "held_by_host";
                assert!(matches!(row_click(&item), Event::Act(Interaction::Session { .. })), "{agent}: {status}");
            }
            item.pending = false;
            for status in ["expired", "rejected"] {
                item.status = status.into();
                assert!(matches!(row_click(&item), Event::Details(id) if id == item.id), "failures show why");
            }
        }
        item.status = "ask".into();
        item.action = AttentionAction::Ask { request_id: "ask-id".into() };
        assert!(matches!(row_click(&item), Event::Act(Interaction::Ask { request_id }) if request_id == "ask-id"));
        assert!(matches!(details_click(&item), Event::Details(id) if id == item.id));
        // Two choices, or none: the details show them, a click never lets a message in by itself.
        for action in [AttentionAction::Held { message_id: "record".into() }, AttentionAction::Info] {
            item.action = action;
            assert!(matches!(row_click(&item), Event::Details(id) if id == item.id));
        }
        // One waiting in the inbox, its project to pick: its details offer the projects, never a click by itself.
        item.action = AttentionAction::Inbox {
            message_id: "record".into(),
            agent: String::new(),
            resume: false,
            projects: vec![crate::proto::ProjectPick { name: "api".into(), agent: "codex".into() }],
            blocked: None,
        };
        assert!(matches!(row_click(&item), Event::Details(id) if id == item.id));
        item.id = "outbox:record".into();
        item.status = "outbox_waiting".into();
        item.action = AttentionAction::Session {
            message_id: "record".into(),
            agent: "codex".into(),
            session_id: "original-session".into(),
            blocked: None,
        };
        assert!(
            matches!(row_click(&item), Event::Details(id) if id == item.id),
            "outgoing messages keep their actions in details"
        );
        item.id = "outbox".into();
        item.action = AttentionAction::Outbox { items: Vec::new() };
        assert!(matches!(row_click(&item), Event::Act(Interaction::Outbox)));
        assert!(matches!(details_click(&item), Event::Act(Interaction::Outbox)));
    }

    /// The list presents the rows its person can see: each with at least half its header in view, however far the
    /// list is scrolled; not those below or above it.
    #[test]
    fn only_rows_half_in_view_or_more_are_seen() {
        let step = ROW_HEIGHT + ROW_GAP;
        let rows: Vec<(String, f64)> = (0..8).map(|n| (format!("r{n}"), n as f64 * step)).collect();
        let at = |top: f64, height: f64| in_view(rows.iter().map(|(id, y)| (id.as_str(), *y)), top, height);
        // Six rows' room, unscrolled: the first six.
        assert_eq!(at(0.0, 6.0 * step - ROW_GAP), ["r0", "r1", "r2", "r3", "r4", "r5"]);
        // Room for two and a bit: the third shows less than half its header.
        assert_eq!(at(0.0, 2.0 * step + ROW_HEIGHT / 2.0 - 1.0), ["r0", "r1"]);
        assert_eq!(at(0.0, 2.0 * step + ROW_HEIGHT / 2.0), ["r0", "r1", "r2"]);
        // Scrolled down by three and a half rows: the fourth shows less than half.
        assert_eq!(at(3.5 * step, 2.0 * step), ["r4", "r5"]);
        assert!(at(0.0, 0.0).is_empty(), "a list with no room shows none");
    }

    /// While rows move where a detail opening or closing puts them, their frames are where they will be: none counts
    /// as seen until the move is over (`SETTLE`, longer than its 0.2 s). The island closed meanwhile presents nothing
    /// at all (`Island::present` looks only while it is open).
    #[test]
    fn rows_moving_count_as_seen_only_once_they_are_there() {
        let moved = Instant::now();
        let settling = Some(moved + SETTLE);
        assert!(settled(None, moved), "nothing moving");
        assert!(SETTLE > Duration::from_millis(200), "longer than the animation");
        for after in [0, 10, 120, 299] {
            assert!(!settled(settling, moved + Duration::from_millis(after)), "{after} ms in: still moving");
        }
        assert!(settled(settling, moved + SETTLE));
    }
}
