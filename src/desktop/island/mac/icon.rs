//! The icon at the head of a row: what its card asks of its person (`Badge`), in the colors of the collapsed island's
//! bars and moving as they do. With Reduce Motion only the colors and shapes say it.
use super::super::card::{Badge, EXPIRING_MS};
use super::super::presentation::Signal;
use super::super::time::seconds_left;
use super::bars::{self, Beat, media_time, motion, quietly};
use super::style::{color, rect};
use block2::RcBlock;
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Bool},
};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSCompositingOperation, NSFontWeightSemibold, NSImage, NSImageSymbolConfiguration,
    NSLineCapStyle, NSRectFillUsingOperation, NSView,
};
use objc2_foundation::{NSObjectProtocol, NSPoint, NSRect, NSString};
use std::cell::Cell;

/// The icon's side in a row. Elsewhere it is drawn to the side it is given, its shapes in proportion.
pub(super) const SIZE: f64 = 20.0;

#[derive(Clone, Copy, PartialEq)]
enum Face {
    Badge(Badge, i64),
    Dot(u32),
}

define_class!(
    // SAFETY: The icon draws its badge or status dot and leaves pointer events to the view beneath it.
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Cell<Option<Face>>]
    #[name = "ReasonIslandRowIcon"]
    struct IconView;

    unsafe impl NSObjectProtocol for IconView {}

    impl IconView {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> Option<&NSView> { None }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let side = self.bounds().size.width;
            match self.ivars().get() {
                Some(Face::Badge(badge, left)) => draw(badge, left, side),
                Some(Face::Dot(tint)) => {
                    let inset = (side - 8.0).max(2.0) / 2.0;
                    color(tint).setFill();
                    NSBezierPath::bezierPathWithOvalInRect(rect(inset, inset, side - inset * 2.0, side - inset * 2.0))
                        .fill();
                }
                None => {}
            }
        }
    }
);

/// Its color and motion: the bars', when they say the same of the whole island.
fn look(badge: Badge) -> (u32, Beat) {
    let signal = match badge {
        Badge::Expiring { until } => Signal::Expiring { until },
        Badge::Decide | Badge::Approve | Badge::Assign => Signal::Pending(1),
        Badge::Failed => Signal::Failed(1),
        Badge::Unviewed => Signal::Unviewed(1),
        Badge::Sending => Signal::Sending(1),
        // Under way, as the bars are while they connect.
        Badge::Starting => Signal::Connecting,
    };
    let (tint, _, beat) = bars::look(signal);
    (tint, beat)
}

/// Draws `badge` in an icon's bounds, `side` points square; a countdown's ring with `left` seconds to go.
fn draw(badge: Badge, left: i64, side: f64) {
    let tint = color(look(badge).0);
    let scale = side / SIZE;
    match badge {
        Badge::Expiring { .. } => {
            let ring = NSBezierPath::bezierPathWithOvalInRect(rect(
                2.0 * scale,
                2.0 * scale,
                side - 4.0 * scale,
                side - 4.0 * scale,
            ));
            ring.setLineWidth(2.5 * scale);
            tint.colorWithAlphaComponent(0.25).setStroke();
            ring.stroke();
            // From the top, clockwise: as much of the circle as is left of the last `EXPIRING_MS`.
            let share = (left * 1000) as f64 / EXPIRING_MS as f64;
            let arc = NSBezierPath::bezierPath();
            arc.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle_clockwise(
                NSPoint::new(side / 2.0, side / 2.0),
                side / 2.0 - 2.0 * scale,
                90.0,
                90.0 - 360.0 * share.min(1.0),
                true,
            );
            arc.setLineWidth(2.5 * scale);
            arc.setLineCapStyle(NSLineCapStyle::Round);
            tint.setStroke();
            arc.stroke();
        }
        Badge::Unviewed => {
            tint.setFill();
            NSBezierPath::bezierPathWithOvalInRect(rect(6.0 * scale, 6.0 * scale, 8.0 * scale, 8.0 * scale)).fill();
        }
        // Its dots are layers of their own, lighting up in turn.
        Badge::Starting => {}
        Badge::Decide | Badge::Approve | Badge::Assign | Badge::Failed | Badge::Sending => {
            tint.colorWithAlphaComponent(0.18).setFill();
            NSBezierPath::bezierPathWithOvalInRect(rect(0.0, 0.0, side, side)).fill();
            if let Some(glyph) = glyph(badge, tint, 10.0 * scale) {
                let size = glyph.size();
                glyph.drawInRect(rect((side - size.width) / 2.0, (side - size.height) / 2.0, size.width, size.height));
            }
        }
    }
}

/// A system SF Symbol `name` rendered at `points` in `tint`.
pub(super) fn symbol(name: &str, tint: Retained<NSColor>, points: f64) -> Option<Retained<NSImage>> {
    let symbol = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None)?;
    // SAFETY: NSFontWeightSemibold is an immutable AppKit constant.
    let configuration =
        NSImageSymbolConfiguration::configurationWithPointSize_weight(points, unsafe { NSFontWeightSemibold });
    let symbol = symbol.imageWithSymbolConfiguration(&configuration)?;
    let size = symbol.size();
    // A symbol is a template, drawn black: painted over in `tint` wherever it is drawn.
    let paint = RcBlock::new(move |bounds: NSRect| {
        symbol.drawInRect(bounds);
        tint.set();
        NSRectFillUsingOperation(bounds, NSCompositingOperation::SourceAtop);
        Bool::YES
    });
    Some(NSImage::imageWithSize_flipped_drawingHandler(size, false, &paint))
}

/// The symbol on `badge`'s disc, `points` in size, in `tint`.
fn glyph(badge: Badge, tint: Retained<NSColor>, points: f64) -> Option<Retained<NSImage>> {
    let name = match badge {
        Badge::Decide => "questionmark",
        Badge::Approve => "checkmark.shield",
        Badge::Assign => "tray",
        Badge::Failed => "xmark",
        Badge::Sending => "arrow.up",
        _ => return None,
    };
    symbol(name, tint, points)
}

/// Whether the person asked macOS for less motion.
pub(super) fn reduce_motion() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

pub(super) struct Icon {
    view: Retained<IconView>,
    /// While its badge is `Starting`: three dots, lighting up in turn as the bars do while they connect.
    dots: Vec<Retained<AnyObject>>,
    /// The motion last started: its beat, whether it was a starting one's dots, and whether Reduce Motion was on. One
    /// that stays keeps running.
    moving: Option<(Beat, bool, bool)>,
}

impl Icon {
    pub(super) fn new(mtm: MainThreadMarker, parent: &NSView) -> Self {
        let view = IconView::alloc(mtm).set_ivars(Cell::new(None));
        // SAFETY: IconView adds drawing and hit testing to NSView's ordinary frame initializer.
        let view: Retained<IconView> = unsafe { msg_send![super(view), initWithFrame: rect(0.0, 0.0, SIZE, SIZE)] };
        view.setWantsLayer(true);
        parent.addSubview(&view);
        Self { view, dots: Vec::new(), moving: None }
    }

    pub(super) fn set_frame(&self, frame: NSRect) {
        self.view.setFrame(frame);
    }

    /// Shows `badge` at `now` (ms), and unless `reduce_motion`, its beat: a countdown's ring is drawn again as its
    /// seconds pass, any other badge once, and a motion already running is left running.
    pub(super) fn show(&mut self, badge: Option<Badge>, now: i64, reduce_motion: bool) {
        let face = badge.map(|badge| match badge {
            Badge::Expiring { until } => Face::Badge(badge, seconds_left(until, now)),
            _ => Face::Badge(badge, 0),
        });
        let starting = badge == Some(Badge::Starting);
        let beat = badge.map_or(Beat::Still, |badge| look(badge).1);
        self.apply(face, beat, starting, reduce_motion);
    }

    /// Shows the collapsed island's status dot or badge for `signal` (or hides it when `None`).
    pub(super) fn show_signal(&mut self, signal: Option<Signal>, reduce_motion: bool) {
        let (face, beat) = match signal {
            Some(Signal::Expiring { .. }) => (Some(Face::Dot(0xff5a3c)), Beat::Breathe(0.9)),
            Some(Signal::Pending(_)) => (Some(Face::Dot(0xff4d4f)), Beat::Breathe(2.2)),
            Some(Signal::Unviewed(_)) => (Some(Face::Dot(0x5ea8ff)), Beat::Still),
            Some(Signal::Failed(_)) => (Some(Face::Badge(Badge::Failed, 0)), Beat::Still),
            Some(Signal::Sending(_)) => (Some(Face::Badge(Badge::Sending, 0)), Beat::Still),
            _ => (None, Beat::Still),
        };
        self.apply(face, beat, false, reduce_motion);
    }

    fn apply(&mut self, face: Option<Face>, beat: Beat, starting: bool, reduce_motion: bool) {
        if self.view.ivars().get() != face {
            self.view.ivars().set(face);
            self.view.setNeedsDisplay(true);
        }
        if self.moving == Some((beat, starting, reduce_motion)) {
            return;
        }
        // SAFETY: wantsLayer normally supplies the view's CALayer; bail cleanly if AppKit returns nil.
        let Some(layer): Option<Retained<AnyObject>> = (unsafe { msg_send![&*self.view, layer] }) else {
            return;
        };
        self.moving = Some((beat, starting, reduce_motion));
        let key = NSString::from_str("beat");
        let begun = media_time();
        quietly(|| {
            // SAFETY: Removes the layer's animation for this key, if it has one, and the dots from their superlayer.
            unsafe {
                let _: () = msg_send![&*layer, removeAnimationForKey: &*key];
                for dot in self.dots.drain(..) {
                    let _: () = msg_send![&*dot, removeFromSuperlayer];
                }
            }
            if starting {
                let class = AnyClass::get(c"CALayer").expect("AppKit loads QuartzCore");
                let fill = color(look(Badge::Starting).0).CGColor();
                for index in 0..3 {
                    // SAFETY: +new returns an owned, initialized CALayer; its frame takes a CGRect, which NSRect is,
                    // and it retains the color; the superlayer retains the dot and copies the animation it adds.
                    unsafe {
                        let dot: Retained<AnyObject> = msg_send![class, new];
                        let _: () = msg_send![&*dot, setFrame: rect(2.0 + 6.0 * index as f64, 8.0, 4.0, 4.0)];
                        let _: () = msg_send![&*dot, setCornerRadius: 2.0f64];
                        let _: () = msg_send![&*dot, setBackgroundColor: &*fill];
                        let _: () = msg_send![&*layer, addSublayer: &*dot];
                        if let Some(animation) = motion(beat, index, begun).filter(|_| !reduce_motion) {
                            let _: () = msg_send![&*dot, addAnimation: &*animation, forKey: &*key];
                        }
                        self.dots.push(dot);
                    }
                }
            } else if matches!(beat, Beat::Breathe(_))
                && !reduce_motion
                && let Some(animation) = motion(beat, 0, begun)
            {
                // A wave needs a row of bars: only a breath moves a whole icon.
                // SAFETY: The layer copies the animation it adds.
                unsafe {
                    let _: () = msg_send![&*layer, addAnimation: &*animation, forKey: &*key];
                }
            }
        });
    }
}
