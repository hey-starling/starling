//! Which display the island itself sits on, and its shape on each display: plain rectangles, no AppKit.
use objc2_foundation::{NSPoint, NSRect, NSSize};

/// How far below the top of a screen without a notch its capsule floats, in the menu bar.
const CAPSULE_INSET: f64 = 6.0;
/// How tall the capsule is.
const CAPSULE: f64 = 32.0;
/// How thick the collapsed island is where it lies as a line (`Geometry::line`).
const LINE: f64 = 4.0;
/// How wide the collapsed island is where it lies as a line.
const LINE_WIDTH: f64 = 212.0;
/// Compact capsule width when idle (message bubble icon only).
pub(super) const IDLE_CAPSULE: f64 = 46.0;
/// Widest horizontal toast capsule on a screen without a notch.
pub(super) const MAX_TOAST_CAPSULE: f64 = 320.0;
/// Minimum width of each ear beside a physical notch.
pub(super) const MIN_NOTCH_EAR: f64 = 44.0;

/// Which of its shapes the island takes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Shape {
    Open,
    /// Collapsed: where it lies as a line (`Geometry::line`), the line.
    Collapsed,
    /// Collapsed, risen out of its line for the pointer resting on it (`Presentation::risen`). Elsewhere, as collapsed.
    Risen,
}

/// A display as the island sees it: its frame and the part of it windows may use; its notch, how far down it reaches
/// and the menu bar beside it on the left and right (nothing without one); and whether a menu bar shows along its top
/// now: not while a full-screen app has the display, nor while its person hides it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Display {
    pub(super) frame: NSRect,
    pub(super) visible: NSRect,
    pub(super) safe_top: f64,
    pub(super) left: NSRect,
    pub(super) right: NSRect,
    pub(super) menu_bar: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Geometry {
    pub(super) frame: NSRect,
    pub(super) panel: NSRect,
    /// Where the collapsed island takes a hover or a click: its surface, and above a capsule the inset up to the
    /// screen's edge, where a pointer thrown at the top stops.
    pub(super) closed: NSRect,
    pub(super) safe_top: f64,
    pub(super) radius: f64,
    pub(super) notched: bool,
    /// The display shows no menu bar for the collapsed island to sit in (`Display::menu_bar`), nor a notch for it to
    /// hang from: what is under the menu bar's place is a window's, its tabs or title bar. Collapsed, the island lies
    /// along the top edge there as a line, until the pointer resting on it raises it.
    pub(super) line: bool,
    shape: Shape,
}

impl Geometry {
    /// Whether this is the line itself (`line`): collapsed, not risen.
    pub(super) fn lies(&self) -> bool {
        self.line && self.shape == Shape::Collapsed
    }

    /// How far below the panel's top the surface hangs while `height` tall: where it lies as a line, the line at the
    /// screen's edge and the island risen out of it at the capsule's inset, in between while it rises or falls.
    pub(super) fn inset(&self, height: f64) -> f64 {
        if !self.line {
            return 0.0;
        }
        CAPSULE_INSET * ((height - LINE) / (CAPSULE - LINE)).clamp(0.0, 1.0)
    }
}

/// Lays out the island on `display`. `closed_size` is the requested capsule width on screens without a notch (clamped
/// to `[IDLE_CAPSULE, MAX_TOAST_CAPSULE]`), or the requested ear width on each side of a physical notch (at least
/// `MIN_NOTCH_EAR`).
pub(super) fn geometry(display: &Display, shape: Shape, body_height: f64, closed_size: f64) -> Geometry {
    let Display { frame: screen, visible, safe_top, left, right, menu_bar } = *display;
    let notched = safe_top > 0.0;
    let edge = screen.origin.y + screen.size.height;
    let line = !notched && !menu_bar;
    let lies = line && shape == Shape::Collapsed;
    let gap = (right.origin.x - left.origin.x - left.size.width).max(0.0);
    let center = if notched && left.size.width > 0.0 && right.size.width > 0.0 {
        (left.origin.x + left.size.width + right.origin.x) / 2.0
    } else {
        screen.origin.x + screen.size.width / 2.0
    };
    let opened_width = (if notched { 540.0f64 } else { 520.0 }).min(visible.size.width - 32.0).max(70.0);
    let closed_width = if notched {
        (gap + closed_size.max(MIN_NOTCH_EAR) * 2.0).max(158.0)
    } else if lies {
        LINE_WIDTH
    } else {
        closed_size.clamp(IDLE_CAPSULE, MAX_TOAST_CAPSULE)
    }
    .min(opened_width);
    let closed_height = if notched {
        safe_top
    } else if lies {
        LINE
    } else {
        CAPSULE
    };
    let opened_height = safe_top + body_height.max(108.0).min(visible.size.height - 54.0);
    // The panel hangs from a notch, from the top edge where a line lies there, else from the capsule's inset; the
    // island risen out of a line, and opened from it, float at that inset below the panel's top.
    let top = if notched || line { edge } else { edge - CAPSULE_INSET };
    let open_inset = if line { CAPSULE_INSET } else { 0.0 };
    let inset = if lies { 0.0 } else { open_inset };
    let expanded = shape == Shape::Open;
    let (width, height) = if expanded { (opened_width, opened_height) } else { (closed_width, closed_height) };
    let closed_bottom = top - inset - closed_height;
    Geometry {
        frame: NSRect::new(NSPoint::new(center - width / 2.0, top - inset - height), NSSize::new(width, height)),
        panel: NSRect::new(
            NSPoint::new(center - (opened_width + 36.0) / 2.0, top - open_inset - opened_height - 22.0),
            NSSize::new(opened_width + 36.0, opened_height + 22.0 + open_inset),
        ),
        closed: NSRect::new(
            NSPoint::new(center - closed_width / 2.0, closed_bottom),
            NSSize::new(closed_width, edge - closed_bottom),
        ),
        safe_top,
        radius: match (expanded, notched) {
            (true, true) => 22.0,
            (true, false) => 24.0,
            (false, _) if lies => LINE / 2.0,
            (false, _) => 16.0,
        },
        notched,
        line,
        shape,
    }
}

/// Which of the displays that each show an island (`displays`, each with whether it is built in) has the island
/// itself, the one that opens: the one it is on. One opening by itself moves to the display its person points at
/// (`pointer`), so a card pops up where they look. Its display gone, it goes to the pointer's, else the built-in
/// one, else the primary one.
pub(super) fn home_display(
    displays: &[(u32, bool)],
    primary: u32,
    current: Option<u32>,
    pointer: Option<u32>,
    opening: bool,
) -> Option<u32> {
    let shown = |id: &u32| displays.iter().any(|(display, _)| display == id);
    let (current, pointer) = (current.filter(shown), pointer.filter(shown));
    if opening && pointer.is_some() {
        return pointer;
    }
    current
        .or(pointer)
        .or_else(|| displays.iter().find(|(_, builtin)| *builtin).map(|(id, _)| *id))
        .or_else(|| Some(primary).filter(shown))
        .or_else(|| displays.first().map(|(id, _)| *id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
    }

    /// An external display, its menu bar shown or not.
    fn on(menu_bar: bool, shape: Shape) -> Geometry {
        let (frame, none) = (rect(0.0, 0.0, 1920.0, 1080.0), rect(0.0, 0.0, 0.0, 0.0));
        // A full-screen app's Space doesn't change the area AppKit leaves windows: only `menu_bar` says.
        let visible = rect(0.0, 0.0, 1920.0, 1050.0);
        geometry(&Display { frame, visible, safe_top: 0.0, left: none, right: none, menu_bar }, shape, 108.0, 160.0)
    }

    fn top(rect: NSRect) -> f64 {
        rect.origin.y + rect.size.height
    }

    #[test]
    fn without_a_menu_bar_the_collapsed_island_lies_as_a_line_along_the_top_edge() {
        let (line, capsule) = (on(false, Shape::Collapsed), on(true, Shape::Collapsed));
        assert_eq!(top(line.frame), 1080.0, "flush with the edge");
        assert!(line.line && line.lies());
        assert!(line.frame.origin.y > capsule.closed.origin.y, "above where the capsule reached down to the tabs");
        assert_eq!(line.closed, line.frame, "only the line itself takes the pointer");
        let risen = on(false, Shape::Risen);
        assert!(risen.line && !risen.lies());
        assert_eq!(
            (risen.frame, risen.closed, risen.radius),
            (capsule.frame, capsule.closed, capsule.radius),
            "risen, it is the capsule"
        );
        let open = on(false, Shape::Open);
        assert_eq!(open.frame, on(true, Shape::Open).frame, "it opens where it would under a menu bar");
        assert_eq!(top(open.panel), 1080.0, "its panel reaches the edge, for the line");
        assert!(
            top(open.frame) < top(line.frame) && top(open.closed) == top(line.frame),
            "the line is its place, above it"
        );
        assert_eq!((line.panel, risen.panel), (open.panel, open.panel));
    }

    #[test]
    fn under_a_menu_bar_or_a_notch_the_collapsed_island_keeps_its_shape() {
        let capsule = on(true, Shape::Collapsed);
        assert!(!capsule.line && !capsule.lies());
        let risen = on(true, Shape::Risen);
        assert_eq!((risen.frame, risen.closed), (capsule.frame, capsule.closed), "nothing to rise from");
        let frame = rect(0.0, 0.0, 1728.0, 1117.0);
        let (left, right) = (rect(0.0, 1085.0, 790.0, 32.0), rect(938.0, 1085.0, 790.0, 32.0));
        let built_in = |menu_bar| Display { frame, visible: frame, safe_top: 32.0, left, right, menu_bar };
        let notch = geometry(&built_in(false), Shape::Collapsed, 108.0, MIN_NOTCH_EAR);
        assert!(!notch.line, "it hangs from a notch");
        assert_eq!(
            notch.frame,
            geometry(&built_in(true), Shape::Collapsed, 108.0, MIN_NOTCH_EAR).frame,
            "the menu bar hidden or not"
        );
        let widened = geometry(&built_in(true), Shape::Collapsed, 108.0, 120.0);
        assert!(widened.frame.size.width > notch.frame.size.width, "a notch toast widens horizontally");
        assert_eq!(widened.frame.size.height, notch.frame.size.height, "height never drops below the notch");
    }

    #[test]
    fn collapsed_capsule_widens_for_toast_without_growing_vertically() {
        let (frame, none) = (rect(0.0, 0.0, 1920.0, 1080.0), rect(0.0, 0.0, 0.0, 0.0));
        let display = Display {
            frame,
            visible: rect(0.0, 0.0, 1920.0, 1050.0),
            safe_top: 0.0,
            left: none,
            right: none,
            menu_bar: true,
        };
        let idle = geometry(&display, Shape::Collapsed, 108.0, IDLE_CAPSULE);
        let settled = geometry(&display, Shape::Collapsed, 108.0, 144.0);
        let toast = geometry(&display, Shape::Collapsed, 108.0, 232.0);
        assert!(idle.frame.size.width < settled.frame.size.width && settled.frame.size.width < toast.frame.size.width);
        assert_eq!(idle.frame.size.height, CAPSULE);
        assert_eq!(settled.frame.size.height, CAPSULE);
        assert_eq!(toast.frame.size.height, CAPSULE);
    }

    #[test]
    fn a_rising_line_floats_down_from_the_edge_to_the_capsules_place_as_it_grows() {
        let (line, risen, open) = (on(false, Shape::Collapsed), on(false, Shape::Risen), on(false, Shape::Open));
        let place = |shape: Geometry| 1080.0 - top(shape.frame);
        assert_eq!(line.inset(line.frame.size.height), 0.0);
        let halfway = line.inset((line.frame.size.height + risen.frame.size.height) / 2.0);
        assert!(0.0 < halfway && halfway < place(risen));
        assert_eq!(line.inset(risen.frame.size.height), place(risen));
        assert_eq!(line.inset(open.frame.size.height), place(open), "opening from it");
        assert_eq!(on(true, Shape::Collapsed).inset(4.0), 0.0, "a capsule hangs as before");
    }

    #[test]
    fn the_island_stays_on_its_display_until_its_person_points_at_another() {
        let both = [(90, false), (12, true)];
        assert_eq!(home_display(&both, 90, None, None, false), Some(12), "first on the built-in display");
        assert_eq!(home_display(&both, 90, Some(12), Some(90), false), Some(12), "a pointer passing by moves nothing");
        assert_eq!(home_display(&both, 90, Some(12), Some(90), true), Some(90), "a card pops up where they look");
        assert_eq!(home_display(&both, 90, Some(90), None, true), Some(90));
        assert_eq!(
            home_display(&[(90, false)], 90, Some(12), None, false),
            Some(90),
            "a closed lid leaves the island on the external display"
        );
        assert_eq!(home_display(&[(90, false), (21, false)], 21, Some(12), Some(90), false), Some(90));
    }

    #[test]
    fn a_desktop_without_a_builtin_display_starts_on_the_primary_id_independent_of_list_order() {
        let displays = [(90, false), (21, false)];
        assert_eq!(home_display(&displays, 21, None, None, false), Some(21));
        assert_eq!(home_display(&[(21, false), (90, false)], 21, None, None, false), Some(21));
        assert_eq!(home_display(&displays, 55, None, None, false), Some(90), "an unknown primary: any display");
        assert_eq!(home_display(&[], 21, Some(21), Some(21), true), None, "no display on: no island");
    }
}
