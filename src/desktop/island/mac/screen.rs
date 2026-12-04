//! The displays that show an island, as CoreGraphics tells it: every one that is on, a closed lid's or a sleeping
//! screen's not, and of a mirrored set only the one AppKit draws; and which of them show a menu bar now.
use super::super::geometry::Display;
use objc2::{MainThreadMarker, msg_send, rc::Retained, runtime::AnyObject, sel};
use objc2_app_kit::NSScreen;
use objc2_foundation::{NSArray, NSDictionary, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use std::ffi::c_void;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGMainDisplayID() -> u32;
    fn CGGetOnlineDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayIsBuiltin(display: u32) -> u32;
    fn CGDisplayIsActive(display: u32) -> u32;
    fn CGDisplayMirrorsDisplay(display: u32) -> u32;
    fn CGDisplayBounds(display: u32) -> NSRect;
    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> *mut c_void;
    fn CGWindowLevelForKey(key: i32) -> i32;
    fn CGRectMakeWithDictionaryRepresentation(dictionary: *const c_void, rect: *mut NSRect) -> bool;
}

/// `kCGWindowListOptionOnScreenOnly`.
const ON_SCREEN_ONLY: u32 = 1;
/// `kCGMainMenuWindowLevelKey`: the menu bar's level.
const MAIN_MENU_LEVEL: i32 = 8;

/// The displays that are on, in CoreGraphics' order. A change here is a display to add, move or take away.
pub(super) fn active() -> Vec<u32> {
    // SAFETY: These read-only CoreGraphics APIs use the integer and pointer types declared in the macOS SDK.
    unsafe {
        let mut count = 0;
        if CGGetOnlineDisplayList(0, std::ptr::null_mut(), &mut count) != 0 {
            return Vec::new();
        }
        let mut ids = vec![0; count as usize];
        if CGGetOnlineDisplayList(count, ids.as_mut_ptr(), &mut count) != 0 {
            return Vec::new();
        }
        ids.truncate((count as usize).min(ids.len()));
        ids.retain(|&id| CGDisplayIsActive(id) != 0 && CGDisplayMirrorsDisplay(id) == 0);
        ids
    }
}

pub(super) fn primary() -> u32 {
    // SAFETY: CGMainDisplayID only reads the display configuration.
    unsafe { CGMainDisplayID() }
}

/// The screens of `displays`, each with its display and whether it is built in.
pub(super) fn screens(mtm: MainThreadMarker, displays: &[u32]) -> Vec<(u32, bool, Retained<NSScreen>)> {
    let screens = NSScreen::screens(mtm);
    displays
        .iter()
        .filter_map(|&id| {
            let screen = (0..screens.count()).map(|i| screens.objectAtIndex(i)).find(|s| display_id(s) == Some(id))?;
            // SAFETY: CGDisplayIsBuiltin reads the state of any display ID, known or not.
            Some((id, unsafe { CGDisplayIsBuiltin(id) } != 0, screen))
        })
        .collect()
}

/// The display `screen` shows, as CoreGraphics numbers it.
pub(super) fn display_id(screen: &NSScreen) -> Option<u32> {
    let number = screen.deviceDescription().objectForKey(&NSString::from_str("NSScreenNumber"))?;
    // SAFETY: AppKit documents NSScreenNumber as an NSNumber containing the CGDirectDisplayID.
    Some(unsafe { msg_send![&*number, unsignedIntValue] })
}

/// `screen` as the island sees it (`Display`), a menu bar along its top or not (`menu_bars`).
pub(super) fn display(screen: &NSScreen, menu_bar: bool) -> Display {
    let (safe_top, left, right) = if screen.respondsToSelector(sel!(safeAreaInsets))
        && screen.respondsToSelector(sel!(auxiliaryTopLeftArea))
        && screen.respondsToSelector(sel!(auxiliaryTopRightArea))
    {
        (screen.safeAreaInsets().top, screen.auxiliaryTopLeftArea(), screen.auxiliaryTopRightArea())
    } else {
        let empty = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
        (0.0, empty, empty)
    };
    Display { frame: screen.frame(), visible: screen.visibleFrame(), safe_top, left, right, menu_bar }
}

/// Which of `displays` show a menu bar along their top now. A full-screen app's Space hides it, and so may its person,
/// yet AppKit keeps its room out of the screen's visible frame all the same: what says is the window server's menu bar
/// itself, a window at the main menu's level along a display's top. Without the window list, every one does, as the
/// island always took it.
pub(super) fn menu_bars(displays: &[u32]) -> Vec<u32> {
    // SAFETY: CGWindowListCopyWindowInfo returns a CFArray we own, or null; CGWindowLevelForKey reads a constant.
    let (windows, level) =
        unsafe { (CGWindowListCopyWindowInfo(ON_SCREEN_ONLY, 0), CGWindowLevelForKey(MAIN_MENU_LEVEL)) };
    // SAFETY: A CFArray of CFDictionaries is toll-free bridged to an NSArray of NSDictionaries; the copy is ours.
    let Some(windows) = (unsafe { Retained::<NSArray<NSDictionary<NSString, AnyObject>>>::from_raw(windows.cast()) })
    else {
        return displays.to_vec();
    };
    let (layer, bounds) = (NSString::from_str("kCGWindowLayer"), NSString::from_str("kCGWindowBounds"));
    let menus: Vec<NSRect> = (0..windows.count())
        .map(|i| windows.objectAtIndex(i))
        .filter(|window| {
            // SAFETY: CoreGraphics documents kCGWindowLayer as a CFNumber.
            window.objectForKey(&layer).is_some_and(|n| {
                let n: i32 = unsafe { msg_send![&*n, intValue] };
                n == level
            })
        })
        .filter_map(|window| {
            let bounds = window.objectForKey(&bounds)?;
            let mut rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
            // SAFETY: kCGWindowBounds is a CGRect's dictionary representation; `rect` is a CGRect to fill.
            unsafe { CGRectMakeWithDictionaryRepresentation(Retained::as_ptr(&bounds).cast(), &mut rect) }
                .then_some(rect)
        })
        .collect();
    // SAFETY: CGDisplayBounds reads any display ID, known or not, in the window list's global coordinates.
    displays
        .iter()
        .copied()
        .filter(|&id| menus.iter().any(|&menu| along_top(menu, unsafe { CGDisplayBounds(id) })))
        .collect()
}

/// Whether `menu`, a window in global display coordinates (y down from the main display's top), lies along the top
/// of `display`: the menu bar is that display's.
fn along_top(menu: NSRect, display: NSRect) -> bool {
    let middle = menu.origin.x + menu.size.width / 2.0;
    menu.size.height > 0.0
        && (menu.origin.y - display.origin.y).abs() <= 1.0
        && middle >= display.origin.x
        && middle <= display.origin.x + display.size.width
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
    }

    #[test]
    fn a_menu_bar_is_the_display_whose_top_it_lies_along() {
        let (built_in, external) = (rect(0.0, 0.0, 1728.0, 1117.0), rect(37.0, -1080.0, 1920.0, 1080.0));
        let menu = rect(0.0, 0.0, 1728.0, 33.0);
        assert!(along_top(menu, built_in));
        assert!(!along_top(menu, external), "a full-screen app's display above shows none");
        assert!(along_top(rect(37.0, -1080.0, 1920.0, 30.0), external));
        assert!(!along_top(rect(37.0, -1110.0, 1920.0, 30.0), external), "one slid up out of sight is hidden");
        assert!(!along_top(rect(37.0, -1080.0, 1920.0, 0.0), external));
    }
}
