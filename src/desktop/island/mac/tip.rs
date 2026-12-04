//! The tip (`super::super::tip`) as drawn: a few words in a dark pill, the island's own, under the collapsed island or
//! along the bottom of the open one. It never takes a click from what is under it.
use super::label;
use super::style::{color, rect};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::AnyObject};
use objc2_app_kit::{NSTextAlignment, NSTextField, NSView};
use objc2_foundation::{NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};

/// How wide its words may run before they wrap, and how far in from the pill's edge they sit.
const WIDEST: f64 = 340.0;
const INSET: (f64, f64) = (14.0, 7.0);
/// How far from the island's bottom edge it sits: below the collapsed island, above the open one's.
const GAP: f64 = 8.0;

define_class!(
    // SAFETY: The pill only changes hit testing: a click goes to what is under it.
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[name = "ReasonIslandTip"]
    struct Pill;

    unsafe impl NSObjectProtocol for Pill {}

    impl Pill {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> Option<&NSView> { None }
    }
);

pub(super) struct TipView {
    pill: Retained<Pill>,
    text: Retained<NSTextField>,
    /// The words as last measured, and the pill's size for them.
    measured: Option<(String, NSSize)>,
}

impl TipView {
    pub(super) fn new(mtm: MainThreadMarker, parent: &NSView) -> Self {
        // SAFETY: Pill only changes hit testing and otherwise retains NSView initialization behavior.
        let pill: Retained<Pill> = unsafe { msg_send![Pill::alloc(mtm), initWithFrame: rect(0.0, 0.0, 1.0, 1.0)] };
        pill.setWantsLayer(true);
        let (fill, border) = (color(0x1c1c1e).CGColor(), color(0x3a3a3c).CGColor());
        // SAFETY: wantsLayer supplies CALayer when present, whose setters retain the correctly typed CGColors.
        unsafe {
            let layer: Option<Retained<AnyObject>> = msg_send![&*pill, layer];
            if let Some(layer) = layer {
                let _: () = msg_send![&*layer, setBackgroundColor: &*fill];
                let _: () = msg_send![&*layer, setBorderColor: &*border];
                let _: () = msg_send![&*layer, setBorderWidth: 1.0f64];
            }
        }
        pill.setHidden(true);
        parent.addSubview(&pill);
        let text = label(mtm, &pill, 12.0, 0xe5e5e5);
        text.setMaximumNumberOfLines(3);
        if let Some(cell) = text.cell() {
            cell.setTruncatesLastVisibleLine(true);
        }
        text.setAlignment(NSTextAlignment::Center);
        Self { pill, text, measured: None }
    }

    /// Draws `tip`, its words and how visible they are, centered on the island's `surface` (its frame in the panel):
    /// below it while it is collapsed, else along its bottom. Nothing to draw hides it.
    pub(super) fn draw(&mut self, tip: Option<(&str, f64)>, surface: NSRect, open: bool) {
        let Some((words, alpha)) = tip.filter(|(_, alpha)| *alpha > 0.0) else {
            if !self.pill.isHidden() {
                self.pill.setHidden(true);
            }
            return;
        };
        let size = self.measure(words);
        let x = surface.origin.x + (surface.size.width - size.width) / 2.0;
        let y = if open { surface.origin.y + GAP } else { surface.origin.y - GAP - size.height };
        let frame = rect(x.round(), y.round(), size.width, size.height);
        if self.pill.frame() != frame {
            self.pill.setFrame(frame);
        }
        self.pill.setAlphaValue(alpha);
        self.pill.setHidden(false);
    }

    /// The pill's size for `words`, at most `WIDEST` wide and three lines tall: measured once per text.
    fn measure(&mut self, words: &str) -> NSSize {
        if let Some((seen, size)) = &self.measured
            && seen == words
        {
            return *size;
        }
        self.text.setStringValue(&NSString::from_str(words));
        let fits = self
            .text
            .cell()
            .map_or(NSSize::new(WIDEST, 16.0), |cell| cell.cellSizeForBounds(rect(0.0, 0.0, WIDEST, 10_000.0)));
        let (width, height) = (fits.width.ceil().min(WIDEST), fits.height.ceil());
        self.text.setFrame(rect(INSET.0, INSET.1, width, height));
        let size = NSSize::new(width + 2.0 * INSET.0, height + 2.0 * INSET.1);
        // SAFETY: wantsLayer supplies CALayer when present; its corner radius is a plain CGFloat.
        unsafe {
            let layer: Option<Retained<AnyObject>> = msg_send![&*self.pill, layer];
            if let Some(layer) = layer {
                let _: () = msg_send![&*layer, setCornerRadius: (size.height / 2.0).min(14.0)];
            }
        }
        self.measured = Some((words.to_string(), size));
        size
    }
}
