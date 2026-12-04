//! The collapsed island's message-bubble icon and shared Core Animation signal palette/helpers.
//! Each `Signal` has a color and beat, which Core Animation runs out of process so an idle island sleeps.
use super::super::presentation::Signal;
use super::icon;
use super::style::{color, rect};
use objc2::{
    MainThreadMarker, MainThreadOnly, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Bool},
};
use objc2_app_kit::NSView;
use objc2_foundation::{NSArray, NSNumber, NSPoint, NSString};

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    fn CACurrentMediaTime() -> f64;
}

/// Side of the collapsed island's message-bubble icon (points).
pub(super) const BUBBLE: f64 = 16.0;
/// Room around the bubble inside its host view so its bounce scale never clips.
const HOST: f64 = 24.0;

/// How a signal moves.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Beat {
    Still,
    /// Fading to 40% and back, once every this many seconds.
    Breathe(f64),
    /// Each bar in turn rising a moment, every six seconds.
    Wave,
    /// Each bar in turn lighting up, as if loading.
    Sweep,
}

/// A signal's palette: used by row badges (`icon::look`) and the top-edge line (`line::Line`).
pub(super) fn look(signal: Signal) -> (u32, f32, Beat) {
    match signal {
        Signal::Connecting => (0x7a5cff, 0.5, Beat::Sweep),
        Signal::Expiring { .. } => (0xff5a3c, 1.0, Beat::Breathe(0.9)),
        Signal::Pending(_) => (0xf5a45d, 1.0, Beat::Breathe(2.4)),
        Signal::Failed(_) => (0xff5f57, 1.0, Beat::Still),
        Signal::Unviewed(_) => (0x5ea8ff, 1.0, Beat::Wave),
        Signal::Sending(_) => (0x9b94c9, 0.8, Beat::Still),
        Signal::Idle => (0xe5e5e5, 0.35, Beat::Still),
    }
}

/// The message-bubble icon's color, resting opacity and beat on the collapsed island.
fn bubble_look(signal: Signal) -> (u32, f32, Beat) {
    match signal {
        Signal::Connecting => (0xa78bfa, 0.75, Beat::Breathe(1.2)),
        Signal::Expiring { .. } | Signal::Failed(_) => (0xfca5a5, 1.0, Beat::Still),
        Signal::Pending(_) => (0xf3f4f6, 1.0, Beat::Still),
        Signal::Unviewed(_) => (0x93c5fd, 1.0, Beat::Still),
        Signal::Sending(_) => (0xc4b5fd, 0.9, Beat::Still),
        Signal::Idle => (0xe5e5e5, 0.42, Beat::Still),
    }
}

/// The color of a row's countdown / status highlight (`mac::rows`).
pub(super) fn counter_tint(signal: Signal) -> u32 {
    match signal {
        Signal::Connecting => 0x777777,
        Signal::Expiring { .. } => 0xff7a60,
        Signal::Pending(_) => 0xf5a45d,
        Signal::Failed(_) => 0xff7a72,
        Signal::Unviewed(_) => 0x8cc1ff,
        Signal::Sending(_) => 0xb4addc,
        Signal::Idle => 0x999999,
    }
}

/// Text tint on the collapsed island: readable white/soft tint in a floating capsule, signal accent beside a notch.
pub(super) fn collapsed_tint(signal: Signal, notched: bool) -> u32 {
    if !notched {
        return match signal {
            Signal::Connecting | Signal::Idle => 0x999999,
            Signal::Expiring { .. } => 0xffb3a3,
            Signal::Pending(_) => 0xf3f4f6,
            Signal::Failed(_) => 0xffd5d2,
            Signal::Unviewed(_) => 0xe5effc,
            Signal::Sending(_) => 0xdcd8f2,
        };
    }
    match signal {
        Signal::Pending(_) => 0xff6b6b,
        _ => counter_tint(signal),
    }
}

pub(super) struct Bars {
    /// A layer-hosting view whose centered child layer displays the message-bubble SF Symbol.
    host: Retained<NSView>,
    icon: Retained<AnyObject>,
    /// The look last drawn, and whether Reduce Motion was on.
    drawn: Option<((u32, f32, Beat), bool)>,
}

impl Bars {
    pub(super) fn new(mtm: MainThreadMarker, parent: &NSView) -> Self {
        let host = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, HOST, HOST));
        let root = layer();
        let icon = layer();
        // SAFETY: Setting the layer before wantsLayer makes the view layer-hosting, so the child layer is ours.
        unsafe {
            let _: () = msg_send![&*host, setLayer: &*root];
            let _: () = msg_send![&*icon, setContentsGravity: &*NSString::from_str("resizeAspect")];
            let _: () = msg_send![&*root, addSublayer: &*icon];
        }
        host.setWantsLayer(true);
        parent.addSubview(&host);
        Self { host, icon, drawn: None }
    }

    /// Places the bubble icon at `x` (left edge of the `BUBBLE`-pt glyph), vertically centered in `height`.
    pub(super) fn layout(&self, x: f64, height: f64, hidden: bool) {
        let pad = (HOST - BUBBLE) / 2.0;
        self.host.setFrame(rect(x - pad, (height - HOST) / 2.0, HOST, HOST));
        self.host.setHidden(hidden);
        quietly(|| {
            // SAFETY: CALayer's bounds and position take CGRect and CGPoint, which NSRect and NSPoint are.
            unsafe {
                let _: () = msg_send![&*self.icon, setBounds: rect(0.0, 0.0, BUBBLE, BUBBLE)];
                let _: () = msg_send![&*self.icon, setPosition: NSPoint::new(HOST / 2.0, HOST / 2.0)];
            }
        });
    }

    /// Shows `signal` on the message-bubble icon. A look already shown is left running.
    pub(super) fn show(&mut self, signal: Signal, reduce_motion: bool) {
        let look = bubble_look(signal);
        if self.drawn == Some((look, reduce_motion)) {
            return;
        }
        self.drawn = Some((look, reduce_motion));
        let (tint, opacity, beat) = look;
        let image = icon::symbol("bubble.left.fill", color(tint), 13.5)
            .or_else(|| icon::symbol("message.fill", color(tint), 13.5));
        let now = media_time();
        quietly(|| {
            // SAFETY: On macOS CALayer.contents accepts an NSImage directly and retains it.
            unsafe {
                if let Some(image) = image {
                    let _: () = msg_send![&*self.icon, setContents: &*image];
                }
                let _: () = msg_send![&*self.icon, setOpacity: opacity];
                let _: () = msg_send![&*self.icon, removeAnimationForKey: &*NSString::from_str("beat")];
                if !reduce_motion && let Some(animation) = motion(beat, 0, now) {
                    let _: () = msg_send![&*self.icon, addAnimation: &*animation, forKey: &*NSString::from_str("beat")];
                }
            }
        });
    }

    /// Pops the message-bubble icon once when a reminder arrives or waits. With Reduce Motion it briefly brightens.
    pub(super) fn bounce(&self, reduce_motion: bool) {
        let Some(((_, opacity, _), _)) = self.drawn else { return };
        if reduce_motion {
            let flash = basic("opacity", &NSNumber::new_f64(1.0), &NSNumber::new_f64(f64::from(opacity)), 0.7);
            // SAFETY: The layer copies the animation it adds.
            unsafe {
                let _: () = msg_send![&*self.icon, addAnimation: &*flash, forKey: &*NSString::from_str("bounce")];
            }
            return;
        }
        let pop = keyframes("transform.scale", &[1.0, 1.24, 0.92, 1.06, 1.0], &[0.0, 0.28, 0.58, 0.82, 1.0], 0.52);
        // SAFETY: The layer copies the animation it adds.
        unsafe {
            let _: () = msg_send![&*self.icon, addAnimation: &*pop, forKey: &*NSString::from_str("bounce")];
        }
    }
}

/// The animation `beat` runs on the `turn`th of a row of layers (a bar, a dot), from media time `now`, repeating: none
/// for one that keeps still.
pub(super) fn motion(beat: Beat, turn: usize, now: f64) -> Option<Retained<AnyObject>> {
    let turn = turn as f64;
    let animation = match beat {
        Beat::Still => return None,
        Beat::Breathe(period) => {
            let breathe = basic("opacity", &NSNumber::new_f64(1.0), &NSNumber::new_f64(0.4), period / 2.0);
            // SAFETY: autoreverses is a BOOL property of CAMediaTiming.
            unsafe {
                let _: () = msg_send![&*breathe, setAutoreverses: Bool::YES];
            }
            breathe
        }
        Beat::Wave => {
            let wave = keyframes("transform.scale.y", &[1.0, 1.5, 1.0, 1.0], &[0.0, 0.05, 0.12, 1.0], 6.0);
            begin(&wave, now + 0.1 * turn);
            wave
        }
        Beat::Sweep => {
            let sweep = keyframes("opacity", &[0.2, 0.85, 0.2], &[0.0, 0.3, 1.0], 1.2);
            begin(&sweep, now + 0.2 * turn);
            sweep
        }
    };
    // SAFETY: repeatCount is a float of CAMediaTiming.
    unsafe {
        let _: () = msg_send![&*animation, setRepeatCount: f32::INFINITY];
    }
    Some(animation)
}

/// A new, empty Core Animation layer.
pub(super) fn layer() -> Retained<AnyObject> {
    let class = AnyClass::get(c"CALayer").expect("AppKit loads QuartzCore");
    // SAFETY: +new returns an owned, initialized CALayer.
    unsafe { msg_send![class, new] }
}

/// `tint` a third of the way to white.
pub(super) fn brighter(tint: u32) -> u32 {
    [16, 8, 0].iter().fold(0, |bright, shift| {
        let channel = (tint >> shift) & 255;
        bright | ((channel + (255 - channel) / 3) << shift)
    })
}

pub(super) fn media_time() -> f64 {
    // SAFETY: CACurrentMediaTime only reads the host clock.
    unsafe { CACurrentMediaTime() }
}

/// Applies layer changes without Core Animation's implicit transitions, which would trail the surface's own motion.
pub(super) fn quietly(change: impl FnOnce()) {
    let Some(class) = AnyClass::get(c"CATransaction") else { return change() };
    // SAFETY: CATransaction's class methods group this thread's layer changes; begin and commit are paired.
    unsafe {
        let _: () = msg_send![class, begin];
        let _: () = msg_send![class, setDisableActions: Bool::YES];
    }
    change();
    // SAFETY: Commits the transaction begun above.
    unsafe {
        let _: () = msg_send![class, commit];
    }
}

pub(super) fn basic(key_path: &str, from: &AnyObject, to: &AnyObject, duration: f64) -> Retained<AnyObject> {
    let class = AnyClass::get(c"CABasicAnimation").expect("AppKit loads QuartzCore");
    // SAFETY: animationWithKeyPath: returns a CABasicAnimation, whose values are ids and duration a CFTimeInterval.
    unsafe {
        let animation: Retained<AnyObject> = msg_send![class, animationWithKeyPath: &*NSString::from_str(key_path)];
        let _: () = msg_send![&*animation, setFromValue: from];
        let _: () = msg_send![&*animation, setToValue: to];
        let _: () = msg_send![&*animation, setDuration: duration];
        ease(&animation);
        animation
    }
}

pub(super) fn keyframes(key_path: &str, values: &[f64], times: &[f64], duration: f64) -> Retained<AnyObject> {
    let class = AnyClass::get(c"CAKeyframeAnimation").expect("AppKit loads QuartzCore");
    let numbers =
        |list: &[f64]| NSArray::from_retained_slice(&list.iter().map(|v| NSNumber::new_f64(*v)).collect::<Vec<_>>());
    // SAFETY: animationWithKeyPath: returns a CAKeyframeAnimation; its values and key times are arrays of NSNumber.
    unsafe {
        let animation: Retained<AnyObject> = msg_send![class, animationWithKeyPath: &*NSString::from_str(key_path)];
        let _: () = msg_send![&*animation, setValues: &*numbers(values)];
        let _: () = msg_send![&*animation, setKeyTimes: &*numbers(times)];
        let _: () = msg_send![&*animation, setDuration: duration];
        ease(&animation);
        animation
    }
}

/// Starts `animation` at media time `at`, showing its first value until then.
fn begin(animation: &AnyObject, at: f64) {
    // SAFETY: beginTime is a CFTimeInterval and fillMode a string constant of CAMediaTiming.
    unsafe {
        let _: () = msg_send![animation, setBeginTime: at];
        let _: () = msg_send![animation, setFillMode: &*NSString::from_str("backwards")];
    }
}

fn ease(animation: &AnyObject) {
    // SAFETY: AppKit loads QuartzCore, and this selector accepts the native timing function object.
    unsafe {
        if let Some(class) = AnyClass::get(c"CAMediaTimingFunction") {
            let timing: Retained<AnyObject> = msg_send![class, functionWithName: &*NSString::from_str("easeInEaseOut")];
            let _: () = msg_send![animation, setTimingFunction: &*timing];
        }
    }
}
