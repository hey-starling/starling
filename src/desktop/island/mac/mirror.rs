//! The collapsed island on each other display: its surface, message-bubble icon, text and indicator, or its line,
//! drawn with the same layout as the island itself. It takes no input. A pointer at it brings the island itself to its
//! display (`Island::follow`), which then opens there.
use super::super::geometry::Geometry;
use super::super::presentation::Signal;
use super::bars::{self, Bars};
use super::icon::Icon;
use super::line::{BOUNCE_ROOM, Line};
use super::style::{color, rect};
use super::{Panel, counter_label, layout_collapsed, mask_surface, overlay, surface};
use objc2::{MainThreadMarker, rc::Retained};
use objc2_app_kit::{NSBox, NSTextField};
use objc2_foundation::{NSRect, NSString};

pub(super) struct Mirror {
    pub(super) display: u32,
    panel: Retained<Panel>,
    background: Retained<NSBox>,
    counter: Retained<NSTextField>,
    mark: Icon,
    bars: Bars,
    line: Line,
    /// The collapsed island it shows, as last placed.
    placed: Option<Geometry>,
    /// The counter's words and color as last drawn.
    drawn: (String, u32),
}

impl Mirror {
    pub(super) fn new(mtm: MainThreadMarker, display: u32) -> Self {
        let panel = overlay(mtm, rect(0.0, 0.0, 1.0, 1.0));
        panel.setIgnoresMouseEvents(true);
        let background = surface(mtm);
        let root = panel.contentView().expect("panel content");
        root.addSubview(&background);
        let line = Line::new(mtm, &root);
        let content = background.contentView().expect("NSBox content");
        let counter = counter_label(mtm, &content);
        let mark = Icon::new(mtm, &content);
        let bars = Bars::new(mtm, &content);
        Self { display, panel, background, counter, mark, bars, line, placed: None, drawn: (String::new(), 0x999999) }
    }

    /// Shows the collapsed island `closed`, its display's.
    pub(super) fn place(&mut self, closed: Geometry) {
        // Its window, not what it last placed: macOS moves it too, rearranging displays as they wake.
        let window = window(&closed);
        if self.panel.frame() != window {
            self.panel.setFrame_display(window, true);
        }
        if self.placed != Some(closed) {
            let (width, height) = (closed.frame.size.width, closed.frame.size.height);
            let surface = rect(0.0, window.size.height - height, width, height);
            self.background.setFrame(surface);
            self.background.setHidden(closed.lies());
            mask_surface(&self.background, width, height, closed.radius, closed.notched.then_some(0.0));
            self.line.place(closed.lies().then_some(surface), closed.radius);
            self.placed = Some(closed);
        }
        if !self.panel.isVisible() {
            self.panel.orderFrontRegardless();
        }
    }

    /// Takes it away while the island itself is on its display.
    pub(super) fn hide(&self) {
        if self.panel.isVisible() {
            self.panel.orderOut(None);
        }
    }

    /// Shown somewhere else than it was placed, as the island itself can be (`Island::next_action`).
    pub(super) fn displaced(&self) -> bool {
        self.placed.is_some_and(|closed| self.panel.isVisible() && self.panel.frame() != window(&closed))
    }

    /// Where a pointer brings the island here: none while hidden.
    pub(super) fn area(&self) -> Option<NSRect> {
        self.placed.filter(|_| self.panel.isVisible()).map(|closed| closed.closed)
    }

    /// Says what the collapsed island says at `now` (ms): `signal` in its bubble, text and dot; or in its line.
    pub(super) fn show(&mut self, signal: Signal, now: i64, reduce_motion: bool, lang: crate::i18n::Lang) {
        let Some(placed) = self.placed else { return };
        let words = signal.counter(now, placed.notched, lang);
        let tint = bars::collapsed_tint(signal, placed.notched);
        if self.drawn.0 != words || self.drawn.1 != tint {
            self.counter.setStringValue(&NSString::from_str(&words));
            self.counter.setTextColor(Some(&color(tint)));
            self.drawn = (words.clone(), tint);
        }
        layout_collapsed(
            &self.bars,
            &self.counter,
            &mut self.mark,
            signal,
            &words,
            placed.frame.size.width,
            placed.frame.size.height,
            placed.notched,
            reduce_motion,
        );
        self.bars.show(signal, reduce_motion);
        self.line.show(signal, now, reduce_motion);
    }

    pub(super) fn bounce(&self, reduce_motion: bool) {
        self.bars.bounce(reduce_motion);
        self.line.bounce(reduce_motion);
    }
}

/// The window of a mirror showing `closed`: its surface, and below a line the room it swells into as it bounces.
fn window(closed: &Geometry) -> NSRect {
    let room = if closed.lies() { BOUNCE_ROOM } else { 0.0 };
    let frame = closed.frame;
    rect(frame.origin.x, frame.origin.y - room, frame.size.width, frame.size.height + room)
}

impl Drop for Mirror {
    fn drop(&mut self) {
        self.panel.orderOut(None);
    }
}
