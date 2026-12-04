//! The island's look, shared by the card and its rows: colors, button fills and titles.
use objc2::{AnyThread, msg_send, rc::Retained, runtime::AnyObject};
use objc2_app_kit::{NSButton, NSColor, NSFont, NSFontAttributeName, NSForegroundColorAttributeName};
use objc2_foundation::{NSAttributedString, NSDictionary, NSPoint, NSRect, NSSize, NSString};

pub(super) fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

pub(super) fn color(hex: u32) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(
        ((hex >> 16) & 255) as f64 / 255.0,
        ((hex >> 8) & 255) as f64 / 255.0,
        (hex & 255) as f64 / 255.0,
        1.0,
    )
}

pub(super) fn paint_button(button: &NSButton, primary: bool, enabled: bool) {
    let hovered = enabled && button_hovered(button);
    let fill = color(if !enabled {
        0x262626
    } else if hovered && primary {
        0xffffff
    } else if hovered {
        0x404040
    } else if primary {
        0xe6e6e6
    } else {
        0x262626
    });
    let cg_color = fill.CGColor();
    // SAFETY: wantsLayer supplies CALayer when present, whose setters retain the correctly typed CGColor.
    unsafe {
        let Some(layer): Option<Retained<AnyObject>> = msg_send![button, layer] else { return };
        let _: () = msg_send![&*layer, setBackgroundColor: &*cg_color];
        let _: () = msg_send![&*layer, setCornerRadius: 9.0f64];
        let _: () = msg_send![&*layer, setBorderWidth: 0.0f64];
    }
}

/// The visible part only: a button scrolled out of its row must not react to the pointer.
fn button_hovered(button: &NSButton) -> bool {
    if button.isHiddenOrHasHiddenAncestor() || button.alphaValue() <= 0.0 {
        return false;
    }
    let Some(window) = button.window() else { return false };
    let point = button.convertPoint_fromView(window.mouseLocationOutsideOfEventStream(), None);
    let visible = button.visibleRect();
    point.x >= visible.origin.x
        && point.x < visible.origin.x + visible.size.width
        && point.y >= visible.origin.y
        && point.y < visible.origin.y + visible.size.height
}

pub(super) fn button_title(button: &NSButton, title: &str, tint: u32) {
    let tint = color(tint);
    let font = NSFont::systemFontOfSize(13.0);
    // SAFETY: AppKit's immutable attribute keys have process lifetime and accept these NSColor/NSFont values.
    let attributes = NSDictionary::from_slices(
        &[unsafe { NSForegroundColorAttributeName }, unsafe { NSFontAttributeName }],
        &[&*tint as &AnyObject, &*font as &AnyObject],
    );
    // SAFETY: The attributes contain the documented native color and font types.
    let title = unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(title),
            Some(&attributes),
        )
    };
    button.setAttributedTitle(&title);
    button.setAttributedAlternateTitle(&title);
}
