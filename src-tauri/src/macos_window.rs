//! AppKit effects for Uttr's single main window. All calls run on the UI thread.
use block2::RcBlock;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};
use tauri::{Emitter, Listener, WebviewWindow};
use tauri_nspanel::objc2::{rc::Retained, MainThreadMarker, MainThreadOnly};
use tauri_nspanel::objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSApplication, NSEvent, NSScreen, NSWindow,
    NSWindowButton, NSWindowCollectionBehavior as Behavior, NSWindowOcclusionState, NSWorkspace,
};

use tauri_nspanel::{NSPoint, NSRect, NSSize};

const FADE_SECONDS: f64 = 0.12;
// WebKit can stop delivering animation frames after a window spends time at
// exactly zero opacity. Keep the smallest nonzero 8-bit alpha until it paints.
const WAITING_ALPHA: f64 = 1.0 / 255.0;

thread_local! {
    // Dropping the token invalidates the previous animation's completion, even
    // when another close starts before AppKit calls that completion.
    static PENDING_CLOSE: RefCell<Option<Rc<()>>> = const { RefCell::new(None) };
    static REVEAL: RefCell<Reveal> = RefCell::default();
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

// The main webview survives a close. A late frame or timeout from its
// previous presentation must never reveal the next one.
#[derive(Default)]
struct Reveal {
    page_ready: bool,
    sequence: u64,
    pending: Option<(u64, Instant)>,
}

impl Reveal {
    fn fallback_after(&self) -> Duration {
        // On cold launch the dev server may still be compiling the first page.
        // This is only a safety limit. A frame always reveals immediately.
        if self.page_ready {
            Duration::from_millis(900)
        } else {
            Duration::from_secs(6)
        }
    }

    fn begin(&mut self) -> u64 {
        self.sequence += 1;
        self.pending = Some((self.sequence, Instant::now()));
        self.sequence
    }

    fn complete(&mut self, id: u64) -> bool {
        let Some((_, start)) = self.pending.take_if(|(current, _)| *current == id) else {
            return false;
        };
        log::debug!(
            "Main window reveal wait elapsed_ms={}",
            start.elapsed().as_millis()
        );
        true
    }
}

fn request_frame(main: &WebviewWindow) {
    if let Some((id, _)) = REVEAL.with_borrow(|state| state.pending) {
        let _ = main.emit_to("main", "main-window-present", id);
    }
}

fn reveal(window: &NSWindow) {
    if reduce_motion() || !window.isVisible() {
        window.setAlphaValue(1.0);
    } else {
        animate(window, 1.0, None);
    }
}

fn reveal_after_frame(main: &WebviewWindow, id: u64, timeout: bool) {
    let handle = main.clone();
    let _ = main.run_on_main_thread(move || {
        if !REVEAL.with_borrow_mut(|state| state.complete(id)) {
            return;
        }
        let Some(window) = native(&handle) else {
            return;
        };
        if timeout {
            log::warn!("Main window frame acknowledgement timed out");
        }
        reveal(&window);
    });
}

pub fn listen_for_frames(main: &WebviewWindow) {
    // On a cold launch the first request can precede React's listener.
    let handle = main.clone();
    main.listen("main-window-ready", move |_| {
        let window = handle.clone();
        let _ = handle.run_on_main_thread(move || {
            REVEAL.with_borrow_mut(|state| state.page_ready = true);
            request_frame(&window);
        });
    });
    let handle = main.clone();
    main.listen("main-window-painted", move |event| {
        if let Ok(id) = event.payload().parse() {
            reveal_after_frame(&handle, id, false);
        }
    });
}

fn needs_fresh_frame(visible: bool, minimized: bool, covered: bool, reopening: bool) -> bool {
    !reopening && (!visible || minimized || covered)
}

pub fn prepare_show(window: Retained<NSWindow>) -> Option<impl FnOnce(&WebviewWindow)> {
    let reopening = PENDING_CLOSE.take().is_some();
    let app = NSApplication::sharedApplication(window.mtm());
    // A window entirely covered by another app can still report isVisible.
    let needs_frame = needs_fresh_frame(
        window.isVisible() && !app.isHidden(),
        window.isMiniaturized(),
        !window
            .occlusionState()
            .contains(NSWindowOcclusionState::Visible),
        reopening,
    );
    if needs_frame {
        window.setAlphaValue(WAITING_ALPHA);
    }
    if app.isHidden() {
        app.unhideWithoutActivation();
    }
    if !needs_frame && !reopening {
        return None;
    }
    Some(move |main: &WebviewWindow| {
        if reopening {
            // Reversing a fade already has visible content.
            reveal(&window);
            return;
        }
        let (id, timeout) = REVEAL.with_borrow_mut(|state| (state.begin(), state.fallback_after()));
        request_frame(main);
        // A broken webview or lost IPC must not leave an invisible key window.
        let handle = main.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(timeout).await;
            reveal_after_frame(&handle, id, true);
        });
    })
}

pub fn dismiss(window: Retained<NSWindow>, finish: impl Fn() + 'static) {
    if is_closing() {
        return;
    }
    if REVEAL
        .with_borrow_mut(|state| state.pending.take())
        .is_some()
    {
        finish();
        window.setAlphaValue(1.0);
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
fn first_open_restore_and_covered_windows_wait_but_focus_and_reversal_do_not() {
    assert!(needs_fresh_frame(false, false, false, false));
    assert!(needs_fresh_frame(true, true, false, false));
    assert!(needs_fresh_frame(true, false, true, false));
    assert!(!needs_fresh_frame(true, false, false, false));
    assert!(!needs_fresh_frame(true, false, true, true));
}

#[test]
fn a_slow_first_page_gets_a_longer_fallback_than_a_warm_reopen() {
    let mut reveal = Reveal::default();
    let cold = reveal.fallback_after();
    assert!(cold > Duration::from_secs(2));
    reveal.page_ready = true;
    assert!(reveal.fallback_after() < Duration::from_secs(1));
}

#[test]
fn late_frames_and_timeouts_cannot_reveal_a_closed_or_newer_window() {
    let mut reveal = Reveal::default();
    let first = reveal.begin();
    reveal.pending.take();
    assert!(!reveal.complete(first));
    let second = reveal.begin();
    assert!(!reveal.complete(first));
    assert!(reveal.complete(second));
    assert!(!reveal.complete(second));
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
