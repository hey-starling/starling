//! The collapsed island lying as a line (`Geometry::line`): the island signal's color and beat, no words, and for a
//! message about to be dropped, as long as its time left. Core Animation runs its beat out of process, as the bars'.
//! It takes no input.
use super::super::card::EXPIRING_MS;
use super::super::presentation::Signal;
use super::bars::{self, Beat};
use super::style::{color, rect};
use objc2::{
    MainThreadMarker, MainThreadOnly, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool},
};
use objc2_app_kit::{NSColor, NSView};
use objc2_foundation::{NSNumber, NSPoint, NSRect, NSString};

/// How far below itself a line reaches as it bounces (`Line::bounce`): its window leaves it that room.
pub(super) const BOUNCE_ROOM: f64 = 6.0;
/// How faint a breathing line gets: the bars' 40% reads as still on a line this thin.
const BREATH: f64 = 0.12;
/// The shortest share of its length a line keeps as its message's time runs out.
const SHORTEST: f64 = 0.06;

pub(super) struct Line {
    host: Retained<NSView>,
    /// The line itself, hanging from the host's top, centered.
    fill: Retained<AnyObject>,
    /// A highlight running along the line, for a signal that waves or sweeps.
    glint: Retained<AnyObject>,
    /// The host's width, height and corner radius as last placed.
    size: (f64, f64, f64),
    /// How much of the host's width the line takes (`show`).
    share: f64,
    /// The look last drawn, whether Reduce Motion was on, and the width its glint runs along: one that stays keeps
    /// its animation running.
    drawn: Option<((u32, f32, Beat), bool, f64)>,
}

impl Line {
    pub(super) fn new(mtm: MainThreadMarker, parent: &NSView) -> Self {
        let host = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, 1.0, 1.0));
        let root = bars::layer();
        let fill = bars::layer();
        let glint = bars::layer();
        let shine = NSColor::colorWithWhite_alpha(1.0, 0.75).CGColor();
        // SAFETY: Setting the layer before wantsLayer makes the view layer-hosting, so the tree below it is ours. The
        // anchor and positions are CGPoints, which NSPoint is; the corner mask is a CACornerMask, an NSUInteger.
        unsafe {
            let _: () = msg_send![&*host, setLayer: &*root];
            let _: () = msg_send![&*fill, setAnchorPoint: NSPoint::new(0.5, 1.0)];
            // Its bottom corners: the top lies along the screen's edge.
            let _: () = msg_send![&*fill, setMaskedCorners: 3usize];
            let _: () = msg_send![&*fill, setMasksToBounds: Bool::YES];
            let _: () = msg_send![&*glint, setBackgroundColor: &*shine];
            let _: () = msg_send![&*glint, setHidden: Bool::YES];
            let _: () = msg_send![&*fill, addSublayer: &*glint];
            let _: () = msg_send![&*root, addSublayer: &*fill];
        }
        host.setWantsLayer(true);
        host.setHidden(true);
        parent.addSubview(&host);
        Self { host, fill, glint, size: (0.0, 0.0, 0.0), share: 1.0, drawn: None }
    }

    /// Lays the line out in `frame` of its parent, its corners rounded by `radius`; none hides it.
    pub(super) fn place(&mut self, frame: Option<NSRect>, radius: f64) {
        let Some(frame) = frame else {
            self.host.setHidden(true);
            return;
        };
        self.host.setHidden(false);
        if self.host.frame() != frame {
            self.host.setFrame(frame);
        }
        let size = (frame.size.width, frame.size.height, radius);
        if self.size != size {
            self.size = size;
            self.lay_out();
        }
    }

    fn lay_out(&self) {
        let (width, height, radius) = self.size;
        bars::quietly(|| {
            // SAFETY: CALayer's bounds, position and corner radius take a CGRect, a CGPoint and a CGFloat.
            unsafe {
                let _: () = msg_send![&*self.fill, setBounds: rect(0.0, 0.0, width * self.share, height)];
                let _: () = msg_send![&*self.fill, setPosition: NSPoint::new(width / 2.0, height)];
                let _: () = msg_send![&*self.fill, setCornerRadius: radius.min(height / 2.0).max(0.0)];
                let _: () = msg_send![&*self.glint, setBounds: rect(0.0, 0.0, width * 0.3, height)];
                let _: () = msg_send![&*self.glint, setPosition: NSPoint::new(-width * 0.15, height / 2.0)];
            }
        });
    }

    /// Shows `signal` at `now` (ms): its color, unless `reduce_motion` its beat, and for a message about to be dropped,
    /// a line as long as its time left. Nothing for an idle island.
    pub(super) fn show(&mut self, signal: Signal, now: i64, reduce_motion: bool) {
        let share = match signal {
            Signal::Expiring { until } => ((until - now) as f64 / EXPIRING_MS as f64).clamp(SHORTEST, 1.0),
            _ => 1.0,
        };
        if self.share != share {
            self.share = share;
            self.lay_out();
        }
        let look = bars::look(signal);
        let width = self.size.0;
        if self.drawn == Some((look, reduce_motion, width)) {
            return;
        }
        self.drawn = Some((look, reduce_motion, width));
        let (tint, opacity, beat) = look;
        let fill = color(tint).CGColor();
        let key = NSString::from_str("beat");
        bars::quietly(|| {
            // SAFETY: These setters take a CGColorRef, a float, a BOOL and a key; the layer retains the color.
            unsafe {
                let _: () = msg_send![&*self.fill, setBackgroundColor: &*fill];
                let _: () = msg_send![&*self.fill, setOpacity: opacity];
                let _: () = msg_send![&*self.fill, setHidden: Bool::new(signal == Signal::Idle)];
                let _: () = msg_send![&*self.fill, removeAnimationForKey: &*key];
                let _: () = msg_send![&*self.glint, removeAnimationForKey: &*key];
                let _: () = msg_send![&*self.glint, setHidden: Bool::YES];
            }
        });
        if reduce_motion {
            return;
        }
        let (layer, animation) = match beat {
            Beat::Still => return,
            Beat::Breathe(period) => {
                let breathe = bars::basic("opacity", &NSNumber::new_f64(1.0), &NSNumber::new_f64(BREATH), period / 2.0);
                // SAFETY: autoreverses is a BOOL property of CAMediaTiming.
                unsafe {
                    let _: () = msg_send![&*breathe, setAutoreverses: Bool::YES];
                }
                (&self.fill, breathe)
            }
            // A glint runs along the line: once every six seconds, as the bars' wave; over and over, as they sweep.
            Beat::Wave => {
                let path = [-0.15 * width, 1.15 * width, 1.15 * width];
                (&self.glint, bars::keyframes("position.x", &path, &[0.0, 0.2, 1.0], 6.0))
            }
            Beat::Sweep => {
                (&self.glint, bars::keyframes("position.x", &[-0.15 * width, 1.15 * width], &[0.0, 1.0], 1.2))
            }
        };
        // SAFETY: repeatCount is a float of CAMediaTiming; the layer copies the animation it adds.
        unsafe {
            let _: () = msg_send![&*animation, setRepeatCount: f32::INFINITY];
            let _: () = msg_send![&**layer, setHidden: Bool::NO];
            let _: () = msg_send![&**layer, addAnimation: &*animation, forKey: &*key];
        }
    }

    /// Bounces the line once, for a reminder that has to wait: twice it swells down from the edge, brightening a moment.
    /// With Reduce Motion it only brightens.
    pub(super) fn bounce(&self, reduce_motion: bool) {
        let Some(((tint, ..), ..)) = self.drawn else { return };
        let bright = color(bars::brighter(tint)).CGColor();
        let rest = color(tint).CGColor();
        // SAFETY: A CGColorRef is a Core Foundation object, which Objective-C takes as an id.
        let (from, to) =
            unsafe { (&*((&*bright) as *const _ as *const AnyObject), &*((&*rest) as *const _ as *const AnyObject)) };
        let brighten = bars::basic("backgroundColor", from, to, 0.9);
        // SAFETY: The layer copies the animations it adds.
        unsafe {
            let _: () = msg_send![&*self.fill, addAnimation: &*brighten, forKey: &*NSString::from_str("brighten")];
        }
        if reduce_motion {
            return;
        }
        let swollen = 1.0 + BOUNCE_ROOM / self.size.1.max(1.0);
        let swell =
            bars::keyframes("transform.scale.y", &[1.0, swollen, 1.0, swollen, 1.0], &[0.0, 0.25, 0.5, 0.75, 1.0], 0.7);
        // SAFETY: The layer copies the animations it adds.
        unsafe {
            let _: () = msg_send![&*self.fill, addAnimation: &*swell, forKey: &*NSString::from_str("bounce")];
        }
    }
}
