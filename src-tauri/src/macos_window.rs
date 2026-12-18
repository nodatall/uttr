//! AppKit effects for Uttr's single main window. All calls run on the UI thread.
use block2::RcBlock;
use std::{cell::RefCell, rc::Rc};
use tauri_nspanel::objc2::{rc::Retained, MainThreadMarker, MainThreadOnly};
use tauri_nspanel::objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSEvent, NSScreen, NSWindow, NSWindowButton,
    NSWindowCollectionBehavior as Behavior, NSWorkspace,
};

use tauri_nspanel::{NSPoint, NSRect, NSSize};

const FADE_SECONDS: f64 = 0.12;

thread_local! {
    // Dropping the token invalidates the previous animation's completion, even
    // when another close starts before AppKit calls that completion.
    static PENDING_CLOSE: RefCell<Option<Rc<()>>> = const { RefCell::new(None) };
}

pub fn native(window: &tauri::WebviewWindow) -> Option<Retained<NSWindow>> {
    MainThreadMarker::new()?;
    let ptr = window.ns_window().ok()?;
    // Tauri lends us the NSWindow. Retain it through the animation.
    unsafe { Retained::retain(ptr.cast::<NSWindow>()) }
}

// AppKit points keep mixed-scale displays in one coordinate system. Include
// the top edge of the menu bar even when another display sits directly above it.
fn contains_click(frame: NSRect, point: NSPoint) -> bool {
    point.x >= frame.origin.x
        && point.x < frame.origin.x + frame.size.width
        && point.y > frame.origin.y
        && point.y <= frame.origin.y + frame.size.height
}

fn centered_origin(area: NSRect, size: NSSize) -> NSPoint {
    let dx = area.size.width - size.width;
    let dy = area.size.height - size.height;
    // Keep the title bar reachable even if the window exceeds the work area.
    NSPoint::new(
        area.origin.x + dx.max(0.0) / 2.0,
        area.origin.y + dy - dy.max(0.0) / 2.0,
    )
}

/// Return whether this tray action moved the window to a different display.
pub fn move_to_tray_display(window: &NSWindow) -> bool {
    let click = NSEvent::mouseLocation();
    // The menu bar is inside frame(), but outside visibleFrame().
    let Some(target) = NSScreen::screens(window.mtm())
        .iter()
        .find(|screen| contains_click(screen.frame(), click))
    else {
        return false;
    };
    if window
        .screen()
        .is_some_and(|screen| screen.frame() == target.frame())
    {
        return false;
    }
    window.setFrameOrigin(centered_origin(target.visibleFrame(), window.frame().size));
    true
}

fn active_space_behavior(mut behavior: Behavior) -> Behavior {
    // AppKit treats these as mutually exclusive with the two flags below.
    behavior.remove(
        Behavior::CanJoinAllSpaces | Behavior::FullScreenPrimary | Behavior::FullScreenNone,
    );
    behavior | Behavior::MoveToActiveSpace | Behavior::FullScreenAuxiliary
}

pub fn configure(window: &NSWindow) {
    window.setCollectionBehavior(active_space_behavior(window.collectionBehavior()));
    for kind in [
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ] {
        if let Some(button) = window.standardWindowButton(kind) {
            button.setHidden(true);
        }
    }
}

pub fn is_closing() -> bool {
    PENDING_CLOSE.with_borrow(Option::is_some)
}

fn reduce_motion() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

fn animate(window: &NSWindow, alpha: f64, completion: Option<&block2::DynBlock<dyn Fn()>>) {
    NSAnimationContext::beginGrouping();
    let context = NSAnimationContext::currentContext();
    context.setDuration(FADE_SECONDS);
    context.setCompletionHandler(completion);
    window.animator().setAlphaValue(alpha);
    NSAnimationContext::endGrouping();
}

fn should_fade_in(visible: bool, minimized: bool, reopening: bool, reduce_motion: bool) -> bool {
    (!visible || minimized || reopening) && !reduce_motion
}

pub fn prepare_show(window: Retained<NSWindow>) -> Option<impl FnOnce()> {
    let reopening = PENDING_CLOSE.take().is_some();
    if !should_fade_in(
        window.isVisible(),
        window.isMiniaturized(),
        reopening,
        reduce_motion(),
    ) {
        if reopening {
            window.setAlphaValue(1.0);
        }
        return None;
    }
    if !reopening {
        window.setAlphaValue(0.0);
    }
    Some(move || animate(&window, 1.0, None))
}

pub fn dismiss(window: Retained<NSWindow>, finish: impl Fn() + 'static) {
    if is_closing() {
        return;
    }
    if !window.isVisible() || window.isMiniaturized() || reduce_motion() {
        finish();
        return;
    }
    fade_out(window, finish);
}

fn fade_out(window: Retained<NSWindow>, finish: impl Fn() + 'static) {
    let token = Rc::new(());
    let pending = Rc::downgrade(&token);
    PENDING_CLOSE.set(Some(token));
    let native = window.clone();
    let completion = RcBlock::new(move || {
        if pending.upgrade().is_some() {
            PENDING_CLOSE.take();
            finish();
            // A later non-animated show must also be fully opaque.
            native.setAlphaValue(1.0);
        }
    });
    animate(&window, 0.0, Some(&completion));
}

#[test]
fn only_open_restore_and_reversal_fade_in_when_motion_is_allowed() {
    assert!(should_fade_in(false, false, false, false));
    assert!(should_fade_in(true, true, false, false));
    assert!(should_fade_in(true, false, true, false));
    assert!(!should_fade_in(true, false, false, false));
    assert!(!should_fade_in(false, false, false, true));
    assert!(!should_fade_in(true, true, false, true));
    assert!(!should_fade_in(true, false, true, true));
}

#[test]
fn main_window_moves_to_one_active_space_and_preserves_other_flags() {
    let original = Behavior::Managed | Behavior::CanJoinAllSpaces | Behavior::FullScreenPrimary;
    let expected = Behavior::Managed | Behavior::MoveToActiveSpace | Behavior::FullScreenAuxiliary;
    assert_eq!(active_space_behavior(original), expected);
    assert_eq!(active_space_behavior(expected), expected);
}

#[test]
fn tray_hit_includes_menu_bar_on_left_and_stacked_displays() {
    let left = NSRect::new(NSPoint::new(-1440., 0.), NSSize::new(1440., 900.));
    let above = NSRect::new(NSPoint::new(-1440., 900.), left.size);
    let top = NSPoint::new(-200., 900.);
    assert!(contains_click(left, top));
    assert!(!contains_click(above, top));
    assert!(contains_click(above, NSPoint::new(-200., 1788.)));
    assert!(!contains_click(left, NSPoint::new(0., 890.)));
}

#[test]
fn tray_centers_in_work_area_and_preserves_title_bar_on_small_displays() {
    let area = NSRect::new(NSPoint::new(-1440., 40.), NSSize::new(1440., 840.));
    assert_eq!(
        centered_origin(area, NSSize::new(920., 760.)),
        NSPoint::new(-1180., 80.)
    );
    assert_eq!(
        centered_origin(area, NSSize::new(1500., 900.)),
        NSPoint::new(-1440., -20.)
    );
}
