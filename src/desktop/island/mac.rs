//! The AppKit panel: draws the island's state, its card and its list, and turns clicks into `Interaction`s.
mod bars;
mod icon;
mod line;
mod menu;
mod mirror;
mod rows;
mod screen;
mod style;
mod tip;

use super::card::{Interaction, go, outbox_child_of, outbox_counts, outbox_items};
use super::geometry::{Geometry, IDLE_CAPSULE, MAX_TOAST_CAPSULE, MIN_NOTCH_EAR, Shape, geometry, home_display};
use super::motion::Motion;
use super::presentation::{OpenReason, Presentation, Signal, Tap};
use super::tip::Tip;
use crate::i18n::Lang;
use crate::proto::{Attention, AttentionItem, ReminderKey};
use icon::Icon;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained,
    runtime::AnyObject, sel,
};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSApplication,
    NSApplicationActivationOptions, NSBackingStoreType, NSBox, NSBoxType, NSButton, NSCellImagePosition, NSColor,
    NSControlSize, NSEvent, NSEventModifierFlags, NSEventType, NSFont, NSFontAttributeName, NSFontWeightMedium,
    NSImage, NSImageScaling, NSImageView, NSPanel, NSStatusWindowLevel, NSTextAlignment, NSTextField, NSTitlePosition,
    NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{
    NSAttributedString, NSData, NSDictionary, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use style::{button_title, color, paint_button, rect};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventPost(tap: u32, event: *const c_void);
}

fn forwards_margin_click(event_window: isize, panel_window: isize, opened: bool, inside: bool, in_panel: bool) -> bool {
    panel_window > 0 && event_window == panel_window && opened && !inside && in_panel
}

/// The subtype of the application-defined event that only ends the run loop's wait early.
const WAKE: i16 = 0x5249;

/// Ends the run loop's wait, once until `next_action` has looked again.
fn wake(mtm: MainThreadMarker, posted: &Cell<bool>) {
    if posted.replace(true) {
        return;
    }
    let event = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
        NSEventType::ApplicationDefined,
        NSPoint::new(0.0, 0.0),
        NSEventModifierFlags::empty(),
        0.0,
        0,
        None,
        WAKE,
        0,
        0,
    );
    match event {
        Some(event) => NSApplication::sharedApplication(mtm).postEvent_atStart(&event, false),
        None => posted.set(false),
    }
}

/// Whether the pointer is in an area the island must sample every frame.
fn near(areas: &[NSRect], point: NSPoint) -> bool {
    areas.iter().any(|&area| area.size.width > 0.0 && contains(area, point))
}

#[derive(Clone, Copy)]
pub enum Event {
    Toggle,
    /// Esc closes the island without marking anything viewed.
    Close,
    Back,
    MouseDown(NSPoint),
}

/// Esc's virtual key code.
const ESCAPE: u16 = 53;
struct ButtonIvars {
    sender: Sender<Event>,
}

define_class!(
    // SAFETY: The panel only changes native keyboard eligibility, without becoming a document window.
    #[unsafe(super = NSPanel)]
    #[thread_kind = MainThreadOnly]
    #[name = "ReasonMessageIslandPanel"]
    struct Panel;
    unsafe impl NSObjectProtocol for Panel {}
    impl Panel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool { true }
        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool { false }
    }
);

define_class!(
    // SAFETY: The shell accepts the user's first click without changing target/action handling.
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[name = "ReasonIslandShell"]
    struct Shell;
    unsafe impl NSObjectProtocol for Shell {}
    impl Shell {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&objc2_app_kit::NSEvent>) -> bool { true }
    }
);

define_class!(
    // SAFETY: These selectors run on the main thread with native NSButton sender signatures.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = ButtonIvars]
    struct Buttons;
    unsafe impl NSObjectProtocol for Buttons {}
    impl Buttons {
        #[unsafe(method(clicked:))]
        fn clicked(&self, sender: &NSButton) {
            let event = match sender.tag() {
                0 => Event::Toggle,
                8 => Event::Back,
                _ => return,
            };
            let _ = self.ivars().sender.send(event);
        }
    }
);
impl Buttons {
    fn new(mtm: MainThreadMarker, sender: Sender<Event>) -> Retained<Self> {
        let allocated = Self::alloc(mtm).set_ivars(ButtonIvars { sender });
        // SAFETY: NSObject's initializer returns this initialized subclass.
        unsafe { msg_send![super(allocated), init] }
    }
}

/// What a click on a Peerly banner about a message did in the island (`Island::reveal`).
pub enum Revealed {
    /// Its card has one place to go, for the tray to take it there, as a click on the collapsed island would.
    Go(Interaction),
    /// The island opened on its card, with its details; or it is busy with an action and does nothing.
    Card,
    /// The island can't show it: no card of it, or no screen to show it on.
    Missing,
}

pub struct Island {
    state: Presentation,
    lang: Lang,
    panel: Retained<Panel>,
    background: Retained<NSBox>,
    header: Retained<NSButton>,
    heading: Retained<NSImageView>,
    outbox_heading: Retained<NSTextField>,
    back: Retained<NSButton>,
    outbox_open: bool,
    counter: Retained<NSTextField>,
    /// The counter's words and color as last drawn.
    counter_drawn: (String, u32),
    /// The status dot or glyph on the collapsed island.
    mark: Icon,
    bars: bars::Bars,
    /// The collapsed island where it lies as a line (`Geometry::line`), drawn instead of its surface.
    line: line::Line,
    body: Retained<NSTextField>,
    empty: Retained<NSImageView>,
    rows: rows::Rows,
    events: Receiver<Event>,
    /// What the project menu picked (`menu::pick`), and the target its items answer, kept while it may answer.
    picks: (Sender<Interaction>, Receiver<Interaction>),
    chooser: Option<Retained<menu::Chooser>>,
    _buttons: Retained<Buttons>,
    monitors: Vec<Retained<AnyObject>>,
    hit_rect: std::rc::Rc<Cell<NSRect>>,
    opened_flag: std::rc::Rc<Cell<bool>>,
    /// Where pointer movement wakes the run loop: the collapsed hover area, or the whole panel when open, and each
    /// mirror's.
    near_area: std::rc::Rc<RefCell<Vec<NSRect>>>,
    woken: std::rc::Rc<Cell<bool>>,
    /// Without the global monitors, the pointer is seen only by sampling it every frame.
    sampled: bool,
    /// Why the last action didn't happen, said for a moment (`Tip`).
    tip: Option<Tip>,
    tip_view: tip::TipView,
    busy: bool,
    layout: Option<Geometry>,
    screen: Option<NSRect>,
    /// The display the island itself is on (`home_display`), and the displays that were on when it was drawn.
    home: Option<u32>,
    hosted: Vec<u32>,
    /// Those of them that showed a menu bar when last looked at (`screen::menu_bars`), and when that was.
    menu_bars: Vec<u32>,
    last_menu_probe: Instant,
    /// The collapsed island on every other display, and the island's own display's, hidden.
    mirrors: Vec<mirror::Mirror>,
    last_screen_probe: Instant,
    motion: Option<Motion>,
    last_expanded: bool,
    /// Whether the content was laid out when last drawn (`Presentation::keeps_content`): once it isn't, the collapsed
    /// island's bubble, text and dot take its place.
    last_kept: bool,
    /// Whether it was risen out of its line when last drawn (`Presentation::risen`).
    last_risen: bool,
    /// Whether a horizontal toast was active when last drawn (`Presentation::toasting`).
    last_toasting: bool,
    /// The collapsed signal text last used to size the capsule/ear, so countdown ticks trigger a smooth resize.
    last_collapsed_words: String,
    rows_height: f64,
    last_buttons: usize,
    /// The daemon's snapshot that came while the island closed (`Presentation::closing`), taken once it has.
    next_snapshot: Option<Attention>,
}

fn contains(rect: NSRect, p: NSPoint) -> bool {
    p.x >= rect.origin.x
        && p.x <= rect.origin.x + rect.size.width
        && p.y >= rect.origin.y
        && p.y <= rect.origin.y + rect.size.height
}

/// The second level stays open even when its last message receives a delivery acknowledgement.
fn list_items(items: &[AttentionItem], outbox: bool) -> &[AttentionItem] {
    if outbox { items.iter().find_map(outbox_items).unwrap_or_default() } else { items }
}

impl Drop for Island {
    fn drop(&mut self) {
        for monitor in &self.monitors {
            // SAFETY: Every handle was returned by AppKit's local/global monitor registration below.
            unsafe { objc2_app_kit::NSEvent::removeMonitor(monitor) };
        }
        self.panel.orderOut(None);
    }
}

/// A transparent panel over the menu bar on every Space, full-screen ones too, that never takes keys unasked.
fn overlay(mtm: MainThreadMarker, frame: NSRect) -> Retained<Panel> {
    let panel: Retained<Panel> = unsafe {
        msg_send![Panel::alloc(mtm), initWithContentRect: frame, styleMask: NSWindowStyleMask::NonactivatingPanel, backing: NSBackingStoreType::Buffered, defer: false]
    };
    // SAFETY: Retained owns this window independently of close/orderOut.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setTitle(&NSString::from_str(concat!(crate::brand!(), " 消息")));
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(false);
    panel.setHidesOnDeactivate(false);
    panel.setBecomesKeyOnlyIfNeeded(true);
    panel.setLevel(NSStatusWindowLevel + 1);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    if let Some(a) = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }) {
        panel.setAppearance(Some(&a));
    }
    panel
}

/// The island's black surface, which `mask_surface` shapes.
fn surface(mtm: MainThreadMarker) -> Retained<NSBox> {
    let background = NSBox::initWithFrame(NSBox::alloc(mtm), rect(0.0, 0.0, 1.0, 1.0));
    background.setBoxType(NSBoxType::Custom);
    background.setTitlePosition(NSTitlePosition::NoTitle);
    background.setBorderWidth(0.0);
    background.setFillColor(&color(0x0d0d0f));
    background.setWantsLayer(true);
    background.setContentViewMargins(NSSize::new(0.0, 0.0));
    background
}

const COLLAPSED_PAD: f64 = 14.0;
const BUBBLE_GAP: f64 = 8.0;
/// The side of the status dot / glyph on the collapsed island.
const MARK: f64 = 12.0;
/// Space between the capsule text and trailing status dot / glyph.
const MARK_GAP: f64 = 6.0;
/// Space between the notch status dot / glyph and its right-aligned count.
const NOTCH_MARK_GAP: f64 = 4.0;

/// The collapsed island's text label (also reused right-aligned in the open list's header).
fn counter_label(mtm: MainThreadMarker, parent: &NSView) -> Retained<NSTextField> {
    let counter = label(mtm, parent, 12.0, 0x999999);
    // SAFETY: NSFontWeightMedium is an immutable AppKit constant.
    counter.setFont(Some(&NSFont::systemFontOfSize_weight(12.0, unsafe { NSFontWeightMedium })));
    counter.setMaximumNumberOfLines(1);
    if let Some(cell) = counter.cell() {
        cell.setTruncatesLastVisibleLine(true);
    }
    counter.setAlignment(NSTextAlignment::Right);
    counter
}

/// Measures single-line width of `text` rendered in `counter`'s font (points).
fn measure_text(counter: &NSTextField, text: &str) -> f64 {
    if text.is_empty() {
        return 0.0;
    }
    let font = counter.font().unwrap_or_else(|| NSFont::systemFontOfSize(12.0));
    // SAFETY: NSFontAttributeName is an immutable AppKit constant accepting NSFont.
    let attributes = NSDictionary::from_slices(&[unsafe { NSFontAttributeName }], &[&*font as &AnyObject]);
    // SAFETY: Attributes contain the documented NSFont type.
    let attributed = unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(text),
            Some(&attributes),
        )
    };
    // SAFETY: AppKit's NSAttributedStringDrawing category implements `-size` returning NSSize.
    let size: NSSize = unsafe { msg_send![&*attributed, size] };
    size.width.ceil()
}

/// Requested `closed_size` for `geometry(...)`: capsule width without a notch, or ear width beside a physical notch.
fn collapsed_span(counter: &NSTextField, text: &str, has_mark: bool, notched: bool) -> f64 {
    let text_width = measure_text(counter, text);
    if notched {
        if text.is_empty() && !has_mark {
            return MIN_NOTCH_EAR;
        }
        let mark_width = if has_mark { MARK + if text.is_empty() { 0.0 } else { NOTCH_MARK_GAP } } else { 0.0 };
        (COLLAPSED_PAD + text_width + mark_width + 10.0).max(MIN_NOTCH_EAR)
    } else if text.is_empty() && !has_mark {
        IDLE_CAPSULE
    } else {
        let mark_width = if has_mark { MARK_GAP + MARK } else { 0.0 };
        (COLLAPSED_PAD + bars::BUBBLE + BUBBLE_GAP + text_width + mark_width + COLLAPSED_PAD)
            .clamp(IDLE_CAPSULE, MAX_TOAST_CAPSULE)
    }
}

/// Lays out the collapsed island's message-bubble icon, text label and status dot/glyph inside a `width` × `height`
/// surface. Shared by both the main island and secondary-display mirrors.
#[allow(clippy::too_many_arguments)]
fn layout_collapsed(
    bars: &bars::Bars,
    counter: &NSTextField,
    mark: &mut Icon,
    signal: Signal,
    words: &str,
    width: f64,
    height: f64,
    notched: bool,
    reduce_motion: bool,
) {
    let idle = !notched && words.is_empty() && !signal.has_mark();
    let bubble_x = if idle { (width - bars::BUBBLE) / 2.0 } else { COLLAPSED_PAD };
    bars.layout(bubble_x, height, false);
    if notched {
        counter.setAlignment(NSTextAlignment::Right);
        let text_width = measure_text(counter, words);
        let field_width = (text_width + 6.0).min((width / 2.0 - COLLAPSED_PAD).max(0.0));
        counter.setFrame(line_frame(counter, width - COLLAPSED_PAD - field_width + 2.0, height / 2.0, field_width));
        if signal.has_mark() {
            let right = width - COLLAPSED_PAD - text_width - if words.is_empty() { 0.0 } else { NOTCH_MARK_GAP };
            mark.set_frame(rect(right - MARK, (height - MARK) / 2.0, MARK, MARK));
        }
    } else {
        counter.setAlignment(NSTextAlignment::Left);
        let mark_room = if signal.has_mark() { MARK_GAP + MARK } else { 0.0 };
        let text_x = COLLAPSED_PAD + bars::BUBBLE + BUBBLE_GAP;
        let text_width = (width - text_x - mark_room - COLLAPSED_PAD).max(0.0);
        // NSTextField insets its text by 2 pt on each side.
        counter.setFrame(line_frame(counter, text_x - 2.0, height / 2.0, text_width + 4.0));
        if signal.has_mark() {
            mark.set_frame(rect(width - COLLAPSED_PAD - MARK, (height - MARK) / 2.0, MARK, MARK));
        }
    }
    mark.show_signal(signal.has_mark().then_some(signal), reduce_motion);
}

/// A single line centered on `center_y`, using its native text height rather than a taller, top-aligned label frame.
fn line_frame(text: &NSTextField, x: f64, center_y: f64, width: f64) -> NSRect {
    let height = text.cell().map_or(14.0, |cell| cell.cellSize().height.ceil());
    rect(x, center_y - height / 2.0, width, height)
}

fn label(mtm: MainThreadMarker, parent: &NSView, size: f64, tint: u32) -> Retained<NSTextField> {
    let text = NSTextField::wrappingLabelWithString(&NSString::new(), mtm);
    text.setTextColor(Some(&color(tint)));
    text.setFont(Some(&NSFont::systemFontOfSize(size)));
    parent.addSubview(&text);
    text
}

/// A button that is only its words, in grey: "展开全文".
fn quiet_button(
    mtm: MainThreadMarker,
    parent: &NSView,
    target: &Buttons,
    title: &str,
    tag: isize,
) -> Retained<NSButton> {
    // SAFETY: Buttons implements the clicked: selector with the NSButton sender signature.
    let button = unsafe {
        NSButton::buttonWithTitle_target_action(&NSString::from_str(title), Some(target), Some(sel!(clicked:)), mtm)
    };
    button.setTag(tag);
    button.setBordered(false);
    button.setControlSize(NSControlSize::Small);
    button_title(&button, title, 0x999999);
    parent.addSubview(&button);
    button
}

fn button(mtm: MainThreadMarker, parent: &NSView, target: &Buttons, title: &str, tag: isize) -> Retained<NSButton> {
    // SAFETY: Buttons implements the clicked: selector with the NSButton sender signature.
    let button = unsafe {
        NSButton::buttonWithTitle_target_action(&NSString::from_str(title), Some(target), Some(sel!(clicked:)), mtm)
    };
    button.setTag(tag);
    button.setFont(Some(&NSFont::systemFontOfSize(13.0)));
    button.setControlSize(NSControlSize::Small);
    if tag != 0 {
        button.setBordered(false);
        button.setWantsLayer(true);
        // SAFETY: NSButton owns an NSButtonCell when present; PushInCellMask preserves native press feedback.
        unsafe {
            let cell: Option<Retained<AnyObject>> = msg_send![&*button, cell];
            if let Some(cell) = cell {
                let _: () = msg_send![&*cell, setHighlightsBy: 2usize];
            }
        }
        paint_button(&button, tag == 1, true);
        button.setContentTintColor(Some(&color(if tag == 1 { 0x000000 } else { 0xe5e5e5 })));
        button_title(&button, title, if tag == 1 { 0x000000 } else { 0xe5e5e5 });
    }
    parent.addSubview(&button);
    button
}

/// Shapes the surface: hanging from a notch, its top corners curving out by `notch_top`; else a capsule, rounded all
/// round.
fn mask_surface(background: &NSBox, width: f64, height: f64, radius: f64, notch_top: Option<f64>) {
    use objc2_app_kit::NSBezierPath;
    let path = match notch_top {
        Some(_) => NSBezierPath::new(),
        None => {
            let radius = radius.min(width / 2.0).min(height / 2.0).max(0.0);
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(0.0, 0.0, width, height), radius, radius)
        }
    };
    if !path.respondsToSelector(sel!(CGPath)) {
        return;
    }
    background.setCornerRadius(0.0);
    if let Some(notch_top) = notch_top {
        let top = notch_top.min(width / 4.0).min(height / 4.0);
        let bottom = radius.min(width / 4.0).min(height / 2.0).max(0.0);
        let point = |x, y| NSPoint::new(x, y);
        let curve = |start: NSPoint, control: NSPoint, end: NSPoint| {
            let a = point(start.x + (control.x - start.x) * 2.0 / 3.0, start.y + (control.y - start.y) * 2.0 / 3.0);
            let b = point(end.x + (control.x - end.x) * 2.0 / 3.0, end.y + (control.y - end.y) * 2.0 / 3.0);
            path.curveToPoint_controlPoint1_controlPoint2(end, a, b);
        };
        path.moveToPoint(point(0.0, height));
        curve(point(0.0, height), point(top, height), point(top, height - top));
        path.lineToPoint(point(top, bottom));
        curve(point(top, bottom), point(top, 0.0), point(top + bottom, 0.0));
        path.lineToPoint(point(width - top - bottom, 0.0));
        curve(point(width - top - bottom, 0.0), point(width - top, 0.0), point(width - top, bottom));
        path.lineToPoint(point(width - top, height - top));
        curve(point(width - top, height - top), point(width - top, height), point(width, height));
        path.closePath();
    }
    // SAFETY: CAShapeLayer is supplied by the system layer-backed view. Its mask retains this typed CGPath.
    unsafe {
        let Some(class) = objc2::runtime::AnyClass::get(c"CAShapeLayer") else { return };
        let Some(layer): Option<Retained<AnyObject>> = msg_send![background, layer] else { return };
        let mask: Retained<AnyObject> = msg_send![class, new];
        let bounds: NSRect = msg_send![&*layer, bounds];
        let _: () = msg_send![&*mask,setFrame: bounds];
        let cg_path = path.CGPath();
        let _: () = msg_send![&*mask,setPath: &*cg_path];
        let _: () = msg_send![&*layer,setMask: &*mask];
    }
}

impl Island {
    pub fn new(mtm: MainThreadMarker, lang: Lang) -> Self {
        use objc2_app_kit::NSEventMask;
        let panel = overlay(mtm, rect(0.0, 0.0, 576.0, 400.0));
        let container: Retained<Shell> =
            unsafe { msg_send![Shell::alloc(mtm), initWithFrame: rect(0.0, 0.0, 576.0, 400.0)] };
        container.setWantsLayer(true);
        container.setClipsToBounds(true);
        panel.setContentView(Some(&container));
        // Movement over the panel arrives as events even while it isn't key, so a still pointer needs no frames.
        let owner: &AnyObject = &container;
        // SAFETY: The container owns this tracking area and inherits NSResponder's mouse-tracking handlers.
        let tracking = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                rect(0.0, 0.0, 0.0, 0.0),
                NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::MouseMoved
                    | NSTrackingAreaOptions::ActiveAlways
                    | NSTrackingAreaOptions::InVisibleRect,
                Some(owner),
                None,
            )
        };
        container.addTrackingArea(&tracking);
        let background = surface(mtm);
        container.addSubview(&background);
        let tip_view = tip::TipView::new(mtm, &container);
        let line = line::Line::new(mtm, &container);
        let content = background.contentView().expect("NSBox content");
        content.setClipsToBounds(true);
        let (sender, events) = channel();
        let target = Buttons::new(mtm, sender.clone());
        let header = button(mtm, &content, &target, "", 0);
        header.setBordered(false);
        header.setAccessibilityLabel(Some(&NSString::from_str(concat!("打开 ", crate::brand!(), " 消息列表"))));
        let heading = NSImageView::new(mtm);
        heading.setImage(
            NSImage::initWithData(
                NSImage::alloc(),
                &NSData::with_bytes(include_bytes!("../../../desktop/macos/art/peerly-island.png")),
            )
            .as_deref(),
        );
        heading.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        heading.setToolTip(Some(&NSString::from_str(crate::BRAND)));
        heading.setAccessibilityLabel(Some(&NSString::from_str(crate::BRAND)));
        content.addSubview(&heading);
        let outbox_heading = label(mtm, &content, 12.0, 0xe5e5e5);
        outbox_heading.setStringValue(&NSString::from_str("发件箱"));
        outbox_heading.setMaximumNumberOfLines(1);
        let back = quiet_button(mtm, &content, &target, "", 8);
        back.setImage(
            NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str("chevron.left"), None)
                .as_deref(),
        );
        back.setImagePosition(NSCellImagePosition::ImageOnly);
        back.setContentTintColor(Some(&color(0x999999)));
        back.setAccessibilityLabel(Some(&NSString::from_str("返回全部消息")));
        let counter = counter_label(mtm, &content);
        let mark = Icon::new(mtm, &content);
        let bars = bars::Bars::new(mtm, &content);
        let body = label(mtm, &content, 13.0, 0xd4d4d4);
        let rows = rows::Rows::new(mtm, &content, lang);
        let empty = NSImageView::new(mtm);
        empty.setImage(
            NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str("tray"), None).as_deref(),
        );
        empty.setContentTintColor(Some(&color(0x808080)));
        empty.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        empty.setAccessibilityLabel(Some(&NSString::from_str(concat!("暂时没有新的 ", crate::brand!(), " 消息"))));
        content.addSubview(&empty);
        let hit_rect = std::rc::Rc::new(Cell::new(rect(0.0, 0.0, 0.0, 0.0)));
        let opened_flag = std::rc::Rc::new(Cell::new(false));
        let near_area = std::rc::Rc::new(RefCell::new(Vec::new()));
        let woken = std::rc::Rc::new(Cell::new(false));
        let mut monitors = Vec::new();
        let mut sampled = false;
        let (global_sender, global_woken) = (sender.clone(), woken.clone());
        let global = block2::RcBlock::new(move |_event: std::ptr::NonNull<NSEvent>| {
            let _ = global_sender.send(Event::MouseDown(NSEvent::mouseLocation()));
            wake(mtm, &global_woken);
        });
        match NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
            NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown,
            &global,
        ) {
            Some(m) => monitors.push(m),
            None => sampled = true,
        }
        // Movement elsewhere costs only this check. Near the island, and once more on leaving it, the loop looks.
        let (moved_area, moved_woken) = (near_area.clone(), woken.clone());
        let was_near = Cell::new(false);
        let moved = block2::RcBlock::new(move |_event: std::ptr::NonNull<NSEvent>| {
            let Ok(areas) = moved_area.try_borrow() else { return };
            let is_near = near(&areas, NSEvent::mouseLocation());
            if was_near.replace(is_near) || is_near {
                wake(mtm, &moved_woken);
            }
        });
        match NSEvent::addGlobalMonitorForEventsMatchingMask_handler(NSEventMask::MouseMoved, &moved) {
            Some(m) => monitors.push(m),
            None => sampled = true,
        }
        // Esc closes the open island, once a click in it made it the key window: it never takes keys unasked.
        let (key_panel, key_sender, key_opened) = (panel.clone(), sender.clone(), opened_flag.clone());
        let keys = block2::RcBlock::new(move |event: std::ptr::NonNull<NSEvent>| -> *mut NSEvent {
            // SAFETY: AppKit supplies a valid NSEvent for the duration of this synchronous callback.
            if unsafe { event.as_ref() }.keyCode() == ESCAPE && key_opened.get() && key_panel.isKeyWindow() {
                let _ = key_sender.send(Event::Close);
                return std::ptr::null_mut();
            }
            event.as_ptr()
        });
        // SAFETY: The handler returns the original valid event pointer, or null only for an Esc it consumed.
        if let Some(m) = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &keys) } {
            monitors.push(m);
        }
        let (local_panel, local_hit, local_opened) = (panel.clone(), hit_rect.clone(), opened_flag.clone());
        let last_forwarded = Cell::new(None::<f64>);
        let local = block2::RcBlock::new(move |event: std::ptr::NonNull<NSEvent>| -> *mut NSEvent {
            let point = NSEvent::mouseLocation();
            let _ = sender.send(Event::MouseDown(point));
            // SAFETY: AppKit supplies a valid NSEvent for the duration of this synchronous callback.
            let event_window = unsafe { event.as_ref() }.windowNumber();
            let panel_window = local_panel.windowNumber();
            if forwards_margin_click(
                event_window,
                panel_window,
                local_opened.get(),
                contains(local_hit.get(), point),
                contains(local_panel.frame(), point),
            ) {
                let stamp = unsafe { event.as_ref() }.timestamp();
                if last_forwarded.get() == Some(stamp) {
                    return std::ptr::null_mut();
                }
                last_forwarded.set(Some(stamp));
                local_panel.setIgnoresMouseEvents(true);
                // SAFETY: Only our own transparent margin swallowed this user click. Repost its retained CGEvent
                // once after making the window click-through; globally observed clicks are never reposted.
                unsafe {
                    if let Some(cg) = event.as_ref().CGEvent() {
                        CGEventPost(0, &*cg as *const _ as *const c_void);
                        return std::ptr::null_mut();
                    }
                }
            }
            if panel_window > 0
                && event_window == panel_window
                && local_opened.get()
                && contains(local_hit.get(), point)
            {
                local_panel.makeKeyWindow();
            }
            event.as_ptr()
        });
        // SAFETY: The local handler returns the original valid event pointer, or null only after forwarding it.
        if let Some(m) = unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(
                NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown,
                &local,
            )
        } {
            monitors.push(m);
        }
        let mut island = Self {
            state: Presentation::default(),
            lang,
            panel,
            background,
            header,
            heading,
            outbox_heading,
            back,
            outbox_open: false,
            counter,
            counter_drawn: (String::new(), 0x999999),
            mark,
            bars,
            line,
            body,
            empty,
            rows,
            events,
            picks: channel(),
            chooser: None,
            _buttons: target,
            monitors,
            hit_rect,
            opened_flag,
            near_area,
            woken,
            sampled,
            tip: None,
            tip_view,
            busy: false,
            layout: None,
            screen: None,
            home: None,
            hosted: Vec::new(),
            menu_bars: screen::menu_bars(&screen::active()),
            last_menu_probe: Instant::now(),
            mirrors: Vec::new(),
            last_screen_probe: Instant::now(),
            motion: None,
            last_expanded: false,
            last_kept: false,
            last_risen: false,
            last_toasting: false,
            last_collapsed_words: String::new(),
            rows_height: 0.0,
            last_buttons: 0,
            next_snapshot: None,
        };
        island.apply_lang();
        island.render();
        island
    }

    pub fn set_lang(&mut self, lang: Lang) {
        if self.lang == lang {
            return;
        }
        self.lang = lang;
        self.apply_lang();
        self.rows.set_lang(lang);
        self.render();
    }

    fn apply_lang(&self) {
        let lang = self.lang;
        self.panel.setTitle(&NSString::from_str(
            lang.pick(concat!(crate::brand!(), " 消息"), concat!(crate::brand!(), " Messages")),
        ));
        self.header.setAccessibilityLabel(Some(&NSString::from_str(
            lang.pick(concat!("打开 ", crate::brand!(), " 消息列表"), concat!("Open ", crate::brand!(), " messages")),
        )));
        self.outbox_heading.setStringValue(&NSString::from_str(lang.pick("发件箱", "Outbox")));
        self.back.setAccessibilityLabel(Some(&NSString::from_str(lang.pick("返回全部消息", "Back to all messages"))));
        self.empty.setAccessibilityLabel(Some(&NSString::from_str(lang.pick(
            concat!("暂时没有新的 ", crate::brand!(), " 消息"),
            concat!("No new ", crate::brand!(), " messages"),
        ))));
    }

    pub fn update(&mut self, snapshot: Attention) {
        // Closing, it shows what it closed on to the end: a card dealt with meanwhile (one just marked viewed) doesn't
        // go from under it, nor does the panel shrink to the rows left, half-way through.
        if self.state.closing(Instant::now()) {
            self.next_snapshot = Some(snapshot);
            return;
        }
        self.next_snapshot = None;
        let flashed = self.state.update(snapshot);
        self.update_rows();
        self.rows.flash(&flashed, Instant::now());
        self.render();
    }

    fn update_rows(&mut self) {
        self.rows.update(list_items(&self.state.items, self.outbox_open));
    }

    fn set_outbox(&mut self, open: bool) {
        if self.outbox_open != open {
            self.outbox_open = open;
            self.update_rows();
            self.rows.scroll_to_top();
        }
    }

    /// The reports of reminders its person was shown to make now (`Request::AttentionReminded`), each a batch: the
    /// tray makes them in the background, apart from what the person does, and says how each went (`reported`).
    pub fn reports(&mut self) -> Vec<Vec<ReminderKey>> {
        self.state.reports(Instant::now())
    }

    /// How the report of `keys` went: the daemon `told`, or they are told again later.
    pub fn reported(&mut self, keys: Vec<ReminderKey>, told: bool) {
        self.state.reported(keys, told, Instant::now());
    }

    /// Takes what its person sees now as presented (`Presentation::presented`): the active horizontal toast on a
    /// visible screen, or the rows in view of the open list once drawn in full. Not while hidden (lid closed, no
    /// screen) or while the list is still fading in.
    fn present(&mut self) {
        if !self.is_available() {
            return;
        }
        let ids = if self.state.expanded {
            if self.state.content_alpha(Instant::now()) < 1.0 {
                return;
            }
            self.rows.visible()
        } else if let Some(id) = self.state.toast_id() {
            vec![id.to_string()]
        } else {
            return;
        };
        if !ids.is_empty() {
            self.state.presented(&ids);
        }
    }

    /// Does `action`, from the card's button (`anchor`) or a row's: the project menu for `Pick`, the one picked then
    /// done as `Start`, by the tray; anything else, by the tray now.
    fn act(&mut self, action: Interaction, anchor: Option<&NSView>) -> Option<Interaction> {
        match action {
            Interaction::Outbox => {
                self.set_outbox(true);
                self.state.open(OpenReason::Click, Instant::now());
                self.panel.makeKeyAndOrderFront(None);
                self.render();
                None
            }
            Interaction::Pick { message_id, projects } => {
                if let Some(anchor) = anchor {
                    let sender = self.picks.0.clone();
                    self.chooser =
                        Some(menu::pick(self.panel.mtm(), anchor, &message_id, &projects, sender, false, self.lang));
                }
                None
            }
            // Not a click: the island stays as it is.
            Interaction::Read { .. } => Some(action),
            action => self.start_action(action),
        }
    }

    /// Gives the keyboard back without hiding the island. A nonactivating panel can hold keys while another app stays
    /// frontmost; activating that app returns its focus without ordering this panel out and flashing the surface.
    fn release_key(&self) {
        if !self.panel.isKeyWindow() {
            return;
        }
        let application = NSApplication::sharedApplication(self.panel.mtm());
        let frontmost = objc2_app_kit::NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .filter(|app| app.processIdentifier() != std::process::id() as i32);
        match frontmost {
            Some(app) => {
                let _ = app.activateWithOptions(NSApplicationActivationOptions::empty());
            }
            None => application.deactivate(),
        }
    }

    /// Reuses the native project menu for a message link, preserving its explicit Codex choice.
    pub fn pick_message_project(&mut self, message_id: &str, projects: &[crate::proto::ProjectPick]) {
        self.state.open(OpenReason::Click, Instant::now());
        self.panel.makeKeyAndOrderFront(None);
        self.render();
        self.chooser = Some(menu::pick(
            self.panel.mtm(),
            &self.heading,
            message_id,
            projects,
            self.picks.0.clone(),
            true,
            self.lang,
        ));
    }

    /// A click on a Peerly banner about message `message_id` (`BannerClick::Message`): its card's one place to go, as a
    /// click on the collapsed island goes there (`card::go`), else the island open on its card, with its details.
    pub fn reveal(&mut self, message_id: &str) -> Revealed {
        if !self.is_available() {
            return Revealed::Missing;
        }
        let Some(item) = self.state.card_of(message_id).cloned() else { return Revealed::Missing };
        if self.busy {
            return Revealed::Card;
        }
        if outbox_items(&item).is_some() {
            let child = outbox_child_of(&item, message_id).map(|child| child.id.clone());
            self.act(Interaction::Outbox, None);
            if let Some(id) = child {
                self.rows.expand(&id);
                self.render();
            }
            return Revealed::Card;
        }
        self.set_outbox(false);
        if let Some(action) = go(&item) {
            return self.start_action(action).map_or(Revealed::Card, Revealed::Go);
        }
        self.state.open(OpenReason::Click, Instant::now());
        self.panel.makeKeyAndOrderFront(None);
        self.rows.expand(&item.id);
        self.render();
        Revealed::Card
    }

    /// A click on a Peerly banner about no message (`BannerClick::List`): the island's list open. False when the island
    /// can't show it.
    pub fn show_list(&mut self) -> bool {
        if !self.is_available() {
            return false;
        }
        self.set_outbox(false);
        self.state.open(OpenReason::Click, Instant::now());
        self.panel.makeKeyAndOrderFront(None);
        self.render();
        true
    }

    /// Says `text` under the island for a moment, as it says why an action failed.
    pub fn tell(&mut self, text: &str) {
        self.tip = Some(Tip::new(text.to_string(), Instant::now()));
        self.render();
    }

    pub fn is_available(&self) -> bool {
        self.layout.is_some() && self.panel.isVisible()
    }

    /// How long the run loop may wait for an event before `next_action` needs another look. Pointer movement near
    /// the island and clicks anywhere end the wait as events, so a still island sleeps.
    pub fn wait(&self) -> Duration {
        let now = Instant::now();
        let moving = self.sampled || self.motion.as_ref().is_some_and(Motion::is_animating);
        let wait = self.state.wait(now, moving);
        self.tip.as_ref().map_or(wait, |tip| wait.min(tip.wait(now)))
    }

    /// Whether `event` is the island's own wake-up, which only ends the run loop's wait.
    pub fn is_wake(event: &NSEvent) -> bool {
        event.r#type() == NSEventType::ApplicationDefined && event.subtype().0 == WAKE
    }

    pub fn disconnected(&mut self) {
        self.next_snapshot = None;
        self.state.disconnect(Instant::now());
        self.outbox_open = false;
        self.rows.update(&[]);
        self.busy = false;
        self.render();
    }

    /// How the action under way went: done, the island closes; not, it says why in a tip and stays as it is.
    pub fn result(&mut self, failure: Option<String>) {
        self.busy = false;
        self.rows.set_busy(false);
        let now = Instant::now();
        match failure {
            Some(why) => self.tip = Some(Tip::new(why, now)),
            None => self.state.close(now),
        }
        self.render();
    }

    fn start_action(&mut self, action: Interaction) -> Option<Interaction> {
        self.busy = true;
        self.rows.set_busy(true);
        self.tip = None;
        self.state.close(Instant::now());
        self.render();
        Some(action)
    }

    pub fn next_action(&mut self) -> Option<Interaction> {
        let now = Instant::now();
        self.woken.set(false);
        if self.outbox_open && !self.state.expanded && !self.state.keeps_content(now) {
            self.set_outbox(false);
        }
        // A display coming on or going off (a closed lid, a sleeping screen) shows promptly, before the next snapshot.
        let rearranged = screen::active() != self.hosted;
        let displaced = self.layout.is_some_and(|layout| self.panel.frame() != layout.panel)
            || self.mirrors.iter().any(mirror::Mirror::displaced);
        if rearranged
            || displaced
            || self.menu_bars_changed(now)
            || (self.layout.is_none()
                && now.saturating_duration_since(self.last_screen_probe) >= Duration::from_millis(250))
        {
            self.render();
        }
        if !self.state.closing(now)
            && let Some(snapshot) = self.next_snapshot.take()
        {
            self.update(snapshot);
        }
        let before = (
            self.state.expanded,
            self.state.reason,
            self.state.hover_since.is_some(),
            self.state.toasting(),
            self.state.more,
        );
        let flashed = self.state.tick(now);
        self.rows.flash(&flashed, now);
        self.rows.tick(now);
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::MouseDown(point) => {
                    self.follow(point, now);
                    if let Some(action) = self.click(point, now) {
                        return Some(action);
                    }
                }
                Event::Toggle if !self.state.expanded => {
                    self.state.open(OpenReason::Click, now);
                    self.panel.makeKeyAndOrderFront(None);
                }
                Event::Back => {
                    self.set_outbox(false);
                    self.state.open(OpenReason::Click, now);
                    self.render();
                }
                Event::Close => self.state.close(now),
                _ => {}
            }
        }
        if let Some(action) = self.rows.next_action().filter(|_| !self.busy) {
            let anchor = match &action {
                Interaction::Pick { message_id, .. } => self.rows.choice(message_id),
                _ => None,
            };
            let anchor: Option<&NSView> = anchor.as_ref().map(|button| -> &NSView { button });
            if let Some(action) = self.act(action, anchor) {
                return Some(action);
            }
        }
        if let Ok(action) = self.picks.1.try_recv() {
            self.chooser = None;
            if !self.busy {
                return self.start_action(action);
            }
        }
        let point = objc2_app_kit::NSEvent::mouseLocation();
        self.follow(point, now);
        let line = self.layout.is_some_and(|layout| layout.line);
        self.state.pointer(self.closed_hit(point), contains(self.hit_rect.get(), point), line, now);
        let ignores = !self.state.expanded || !contains(self.hit_rect.get(), point);
        // Each change is a round trip to the window server; the margin forwarding may also have changed it.
        if self.panel.ignoresMouseEvents() != ignores {
            self.panel.setIgnoresMouseEvents(ignores);
        }
        let window_point = self.state.expanded.then(|| self.panel.convertPointFromScreen(point));
        self.rows.pointer(window_point);
        let buttons = objc2_app_kit::NSEvent::pressedMouseButtons();
        let pressed = self.monitors.is_empty() && buttons != 0 && self.last_buttons == 0;
        self.last_buttons = buttons;
        if pressed && let Some(action) = self.click(point, now) {
            return Some(action);
        }
        let now_ms = crate::util::now_ms();
        let notched = self.layout.is_some_and(|layout| layout.notched);
        let collapsed_words = self.collapsed_words(now_ms, notched);
        let animating = self.motion.as_ref().is_some_and(Motion::is_animating);
        if before
            != (
                self.state.expanded,
                self.state.reason,
                self.state.hover_since.is_some(),
                self.state.toasting(),
                self.state.more,
            )
            || animating
            || self.state.fading(now)
            || self.last_kept != self.state.keeps_content(now)
            || self.last_risen != self.state.risen(now)
            || self.last_collapsed_words != collapsed_words
            || self.rows_height != self.rows.content_height()
        {
            self.render();
        }
        self.draw_signal();
        if self.tip.as_ref().is_some_and(|tip| tip.gone(now)) {
            self.tip = None;
        }
        self.draw_tip(now);
        // Rows scrolled into view (or an active horizontal toast) are presented too, with nothing redrawn.
        self.present();
        None
    }

    /// A click at `point` (`Presentation::click`): the island opens, closes or shows a card's details, or the click asks
    /// to go where the card the island is about goes, unless an action is under way.
    fn click(&mut self, point: NSPoint, now: Instant) -> Option<Interaction> {
        let was_closed = !self.state.expanded;
        // A click on the line is the tab's or title bar's under it, which takes it: the panel lets it through.
        let closed = self.closed_hit(point) && !self.layout.is_some_and(|layout| layout.lies());
        let tap = self.state.click(closed, contains(self.hit_rect.get(), point), now, crate::util::now_ms());
        if was_closed && self.state.expanded {
            self.panel.makeKeyAndOrderFront(None);
        }
        match tap? {
            Tap::Go(action) if !self.busy => self.act(action, None),
            Tap::Go(_) => None,
            Tap::Details(id) => {
                self.rows.expand(&id);
                None
            }
        }
    }

    /// The collapsed island's text at `now` (ms): the active horizontal toast's summary, else the signal's copy.
    fn collapsed_words(&self, now: i64, notched: bool) -> String {
        self.state
            .toast_text(notched, self.lang)
            .unwrap_or_else(|| self.state.signal(now).counter(now, notched, self.lang))
    }

    /// Draws the collapsed island's bubble, text and dot (or the open list's header count) and mirrors.
    fn draw_signal(&mut self) {
        let now = crate::util::now_ms();
        let signal = self.state.signal(now);
        // Closing, it still says what the open island says, fading with it (`render`).
        let open = self.state.keeps_content(Instant::now());
        let notched = self.layout.is_some_and(|layout| layout.notched);
        let collapsed_words = self.collapsed_words(now, notched);
        let words = if open && self.outbox_open {
            let (waiting, failed) =
                self.state.items.iter().map(outbox_counts).fold((0, 0), |(w, f), (a, b)| (w + a, f + b));
            if self.lang.is_en() {
                format!("{waiting} sending · {failed} failed")
            } else {
                format!("{waiting} 待发 · {failed} 失败")
            }
        } else if open {
            if self.lang.is_en() {
                format!("{} unread · {} pending", self.state.unviewed(), self.state.pending())
            } else {
                format!("{} 未查看 · {} 待处理", self.state.unviewed(), self.state.pending())
            }
        } else {
            collapsed_words.clone()
        };
        let tint = if open { 0x999999 } else { bars::collapsed_tint(signal, notched) };
        if self.counter_drawn != (words.clone(), tint) {
            self.counter.setStringValue(&NSString::from_str(&words));
            self.counter.setTextColor(Some(&color(tint)));
            self.counter_drawn = (words, tint);
        }
        let reduce_motion = objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        if open {
            self.mark.show_signal(None, reduce_motion);
        } else {
            let frame = self.background.frame();
            let height = frame.size.height - if notched { 32.0 } else { 0.0 };
            layout_collapsed(
                &self.bars,
                &self.counter,
                &mut self.mark,
                signal,
                &collapsed_words,
                frame.size.width,
                height,
                notched,
                reduce_motion,
            );
        }
        self.bars.show(signal, reduce_motion);
        // The other displays say what the collapsed island says, open or not.
        self.line.show(signal, now, reduce_motion);
        for mirror in &mut self.mirrors {
            mirror.show(signal, now, reduce_motion, self.lang);
        }
        if self.state.take_bounce() && !self.state.expanded {
            self.bars.bounce(reduce_motion);
            self.line.bounce(reduce_motion);
            for mirror in &self.mirrors {
                mirror.bounce(reduce_motion);
            }
        }
    }

    /// Draws the tip as it is `now`, if there is one: below the collapsed island, or along the bottom of the open one.
    fn draw_tip(&mut self, now: Instant) {
        let tip = self.tip.as_ref().map(|tip| (tip.text.as_str(), tip.alpha(now)));
        self.tip_view.draw(tip, self.background.frame(), self.state.expanded);
    }

    /// Brings the collapsed island to the display whose island `point` is at, there to take the hover or the click.
    /// Open, or still showing what it closed on, it stays.
    fn follow(&mut self, point: NSPoint, now: Instant) {
        if self.state.expanded || self.last_expanded || self.state.keeps_content(now) {
            return;
        }
        let Some(display) = self.mirrors.iter().find(|m| m.area().is_some_and(|area| contains(area, point))) else {
            return;
        };
        self.home = Some(display.display);
        self.render();
    }

    /// Looks again, every half second, which displays show a menu bar: a full-screen app's Space entered or left, or the
    /// menu bar its person hides shown or hidden again, turns the collapsed island there between a capsule and a line.
    /// Whether that changed. A lone notch needs no look: the island hangs from it whatever the menu bar does.
    fn menu_bars_changed(&mut self, now: Instant) -> bool {
        if now.saturating_duration_since(self.last_menu_probe) < Duration::from_millis(500)
            || (self.mirrors.is_empty() && self.layout.is_some_and(|layout| layout.notched))
        {
            return false;
        }
        self.last_menu_probe = now;
        let shown = screen::menu_bars(&self.hosted);
        shown != std::mem::replace(&mut self.menu_bars, shown.clone())
    }

    fn closed_hit(&self, point: NSPoint) -> bool {
        self.layout.is_some_and(|layout| contains(self.closed_area(layout), point))
    }

    fn closed_area(&self, layout: Geometry) -> NSRect {
        layout.closed
    }

    fn render(&mut self) {
        let now = Instant::now();
        let now_ms = crate::util::now_ms();
        self.last_screen_probe = now;
        let mtm = self.panel.mtm();
        self.hosted = screen::active();
        let screens = screen::screens(mtm, &self.hosted);
        let pointer = NSEvent::mouseLocation();
        let pointed = screens.iter().find(|(.., screen)| contains(screen.frame(), pointer)).map(|(id, ..)| *id);
        let displays: Vec<_> = screens.iter().map(|(id, builtin, _)| (*id, *builtin)).collect();
        // Collapsed when last drawn: it may move to the pointer's display as it opens or begins a horizontal toast.
        let collapsed = !self.last_expanded;
        let starting_toast = self.state.toasting() && !self.last_toasting;
        self.home = home_display(
            &displays,
            screen::primary(),
            self.home,
            pointed,
            collapsed && (self.state.expanded || starting_toast),
        );
        self.mirrors.retain(|mirror| displays.iter().any(|(id, _)| *id == mirror.display));
        let Some((id, _, screen)) = screens.iter().find(|(id, ..)| Some(*id) == self.home) else {
            self.panel.orderOut(None);
            self.layout = None;
            self.screen = None;
            self.motion = None;
            self.near_area.borrow_mut().clear();
            return;
        };
        let display = screen::display(screen, self.menu_bars.contains(id));
        let safe = display.safe_top;
        let signal = self.state.signal(now_ms);
        let collapsed_words = self.collapsed_words(now_ms, safe > 0.0);
        self.last_collapsed_words = collapsed_words.clone();
        let closed_size = collapsed_span(&self.counter, &collapsed_words, signal.has_mark(), safe > 0.0);
        self.rows_height = self.rows.content_height();
        let keep_content = self.state.keeps_content(now);
        let body_height = (self.rows_height + 84.0).max(108.0);
        let risen = self.state.risen(now);
        let closed = geometry(&display, if risen { Shape::Risen } else { Shape::Collapsed }, body_height, closed_size);
        let opened = geometry(&display, Shape::Open, body_height, closed_size);
        let layout = if self.state.expanded { opened } else { closed };
        let moved = self.screen != Some(screen.frame());
        if moved && collapsed {
            self.motion = None;
        }
        let immediate = (moved && !collapsed)
            || objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        self.screen = Some(screen.frame());
        self.layout = Some(layout);
        // The margin also covers the hover bump, so the pointer leaving the collapsed surface still wakes the loop.
        let margin = |area: NSRect| {
            rect(area.origin.x - 12.0, area.origin.y - 12.0, area.size.width + 24.0, area.size.height + 24.0)
        };
        let mut near_areas = vec![if self.state.expanded { layout.panel } else { margin(self.closed_area(layout)) }];
        for (id, _, other) in &screens {
            let index = match self.mirrors.iter().position(|mirror| mirror.display == *id) {
                Some(index) => index,
                None => {
                    self.mirrors.push(mirror::Mirror::new(mtm, *id));
                    self.mirrors.len() - 1
                }
            };
            if Some(*id) == self.home {
                self.mirrors[index].hide();
                continue;
            }
            let other_display = screen::display(other, self.menu_bars.contains(id));
            let other_notched = other_display.safe_top > 0.0;
            let other_words = signal.counter(now_ms, other_notched, self.lang);
            let other_span = collapsed_span(&self.counter, &other_words, signal.has_mark(), other_notched);
            let closed = geometry(&other_display, Shape::Collapsed, 108.0, other_span);
            self.mirrors[index].place(closed);
            near_areas.push(margin(closed.closed));
        }
        *self.near_area.borrow_mut() = near_areas;
        if self.panel.frame() != layout.panel {
            self.panel.setFrame_display(layout.panel, true);
        }
        let motion = self.motion.get_or_insert_with(|| {
            Motion::new([closed.frame.size.width, closed.frame.size.height, closed.radius], now)
        });
        // A line keeps still under a pointer that may only be passing on its way to a tab.
        let scale =
            if !self.state.expanded && self.state.hover_since.is_some() && !layout.lies() { 1.028 } else { 1.0 };
        let target = [layout.frame.size.width * scale, layout.frame.size.height * scale, layout.radius * scale];
        if immediate || motion.target() != target {
            let growing = self.state.expanded
                || scale > 1.0
                || target[0] > motion.target()[0] + 0.5
                || target[1] > motion.target()[1] + 0.5;
            motion.set_target(target, growing, immediate, now);
        }
        motion.step(now);
        let [width, height, radius] = motion.value();
        let x = (layout.panel.size.width - width) / 2.0;
        let y = layout.panel.size.height - layout.inset(height) - height;
        self.background.setFrame(rect(x, y, width, height + if layout.notched { 32.0 } else { 0.0 }));
        // Closing to a line, the surface shrinks to it with its content fading; the line takes its place once it has.
        let lying = layout.lies() && !keep_content;
        self.background.setHidden(lying);
        self.line.place(lying.then(|| rect(x, y, width, height)), radius);
        self.background.setCornerRadius(radius.max(0.0));
        self.draw_tip(now);
        let opened_width = layout.panel.size.width - 36.0;
        let fraction = if opened_width > closed.frame.size.width {
            (width - closed.frame.size.width) / (opened_width - closed.frame.size.width)
        } else {
            0.0
        };
        mask_surface(&self.background, width, height, radius, layout.notched.then(|| 22.0 * fraction.clamp(0.0, 1.0)));
        self.hit_rect.set(rect(layout.panel.origin.x + x, layout.panel.origin.y + y, width, height));
        self.opened_flag.set(self.state.expanded);
        let full_width = layout.panel.size.width - 36.0;
        let content_x = (width - full_width) / 2.0;
        // Closing, the content stays where it was, laid out for the open island, while the surface shrinks over it and
        // it fades: what sits on the bottom edge doesn't ride up over what hangs from the top, nor does a message
        // rewrap. `drop` lowers what is laid out from the bottom by what the surface lacks of its open height.
        let drop = if self.state.expanded { 0.0 } else { (opened.frame.size.height - height).max(0.0) };
        let laid_out = height + drop;
        let alpha = self.state.content_alpha(now);
        self.header.setFrame(rect(0.0, (height - 32.0).max(0.0), width, 32.0));
        self.header.setHidden(self.state.expanded);
        // The open island's heading fades out with its content; the collapsed bubble, text and dot
        // only show once the island is collapsed.
        let header_center = height - safe - 31.0;
        self.heading.setFrame(rect(content_x + 44.0, header_center - 9.0, 18.0, 18.0));
        self.heading.setHidden(!keep_content || self.outbox_open);
        self.heading.setAlphaValue(alpha);
        self.outbox_heading.setFrame(line_frame(
            &self.outbox_heading,
            content_x + 64.0,
            header_center,
            full_width - 260.0,
        ));
        self.outbox_heading.setHidden(!keep_content || !self.outbox_open);
        self.outbox_heading.setAlphaValue(alpha);
        self.back.setFrame(rect(content_x + 32.0, header_center - 14.0, 32.0, 28.0));
        self.back.setHidden(!keep_content || !self.outbox_open);
        self.back.setEnabled(!self.busy);
        self.back.setAlphaValue(alpha);
        if keep_content {
            self.counter.setAlignment(NSTextAlignment::Right);
            self.counter.setFrame(line_frame(&self.counter, content_x + full_width - 196.0, header_center, 152.0));
            self.counter.setAlphaValue(alpha);
            self.bars.layout(COLLAPSED_PAD, height, true);
        } else {
            self.counter.setAlphaValue(1.0);
        }
        self.draw_signal();
        let rows_frame =
            rect(content_x + 32.0, 22.0 - drop, (full_width - 64.0).max(1.0), (laid_out - safe - 84.0).max(1.0));
        self.rows.set_frame(rows_frame);
        self.rows.set_hidden(!keep_content);
        self.rows.set_alpha(alpha);
        self.empty.setFrame(rect(
            rows_frame.origin.x + (rows_frame.size.width - 24.0) / 2.0,
            rows_frame.origin.y + (rows_frame.size.height - 24.0) / 2.0,
            24.0,
            24.0,
        ));
        let list_empty = list_items(&self.state.items, self.outbox_open).is_empty();
        self.empty.setHidden(!keep_content || self.state.connecting || !list_empty || self.outbox_open);
        self.empty.setAlphaValue(alpha);
        self.body.setStringValue(&NSString::from_str(if list_empty && self.state.connecting {
            self.lang.pick(concat!("正在连接 ", crate::brand!(), "…"), concat!("Connecting to ", crate::brand!(), "…"))
        } else if list_empty && self.outbox_open {
            self.lang.pick("当前没有待发送或失败的消息", "No pending or failed outgoing messages")
        } else {
            ""
        }));
        self.body.setFrame(rect(content_x + 44.0, 36.0 - drop, (full_width - 88.0).max(1.0), 30.0));
        self.body.setHidden(!keep_content || !list_empty || (!self.state.connecting && !self.outbox_open));
        self.body.setAlphaValue(alpha);
        if self.last_expanded && !self.state.expanded {
            self.rows.closed();
        }
        self.last_expanded = self.state.expanded;
        self.last_kept = keep_content;
        self.last_risen = risen;
        self.last_toasting = self.state.toasting();
        if !self.state.expanded && !keep_content && !self.motion.as_ref().is_some_and(Motion::is_animating) {
            self.release_key();
        }
        self.panel.orderFrontRegardless();
        self.present();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::AttentionAction;

    #[test]
    fn outbox_is_one_root_row_and_its_own_secondary_list() {
        let incoming = crate::desktop::island::card::tests::item("incoming", false, false);
        let child = crate::desktop::island::card::tests::item("outbox:sent", false, false);
        let mut outbox = crate::desktop::island::card::tests::item("outbox", false, false);
        outbox.action = AttentionAction::Outbox { items: vec![child.clone()] };
        let root = vec![incoming.clone(), outbox];
        assert_eq!(list_items(&root, false), root);
        assert_eq!(list_items(&root, true), &[child]);
        assert!(
            list_items(&[incoming], true).is_empty(),
            "delivery does not replace the empty outbox with incoming mail"
        );
    }

    #[test]
    fn only_a_click_swallowed_by_this_panels_margin_can_be_forwarded() {
        assert!(forwards_margin_click(12, 12, true, false, true));
        assert!(!forwards_margin_click(99, 12, true, false, true), "menus and other windows keep their own clicks");
        assert!(!forwards_margin_click(12, 12, true, true, true));
        assert!(!forwards_margin_click(12, 12, false, false, true));
        assert!(!forwards_margin_click(12, 12, true, false, false));
        assert!(!forwards_margin_click(0, 0, true, false, true));
    }
}
