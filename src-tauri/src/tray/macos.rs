//! AppKit can send a click directly to the status button instead of the
//! tray-icon subview. Neither path should have a permanent NSStatusItem menu.
use super::TrayIconState;
use std::cell::OnceCell;
use tauri_nspanel::objc2::{
    define_class, msg_send, rc::Retained, runtime::NSObject, sel, DeclaredClass, MainThreadMarker,
    MainThreadOnly,
};
use tauri_nspanel::objc2_app_kit::{
    NSApplication, NSEventMask, NSEventType, NSStatusBarButton, NSStatusItem,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Action {
    Toggle,
    Menu,
}

pub(super) fn set_pulse(item: &NSStatusItem, state: TrayIconState) {
    extern "C" {
        fn uttr_set_tray_pulse(button: *const std::ffi::c_void, recording: bool);
    }

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let button = item.button(mtm).filter(|_| state != TrayIconState::Idle);
    let ptr = button
        .as_ref()
        .map_or(std::ptr::null(), |button| Retained::as_ptr(button).cast());
    // SAFETY: AppKit owns this button on the main thread. Swift only keeps
    // a weak reference after the call. A null button stops the animation.
    unsafe { uttr_set_tray_pulse(ptr, state == TrayIconState::Recording) }
}

fn action_for_event(event: Option<NSEventType>) -> Action {
    match event {
        Some(NSEventType::RightMouseDown | NSEventType::RightMouseUp) => Action::Menu,
        _ => Action::Toggle, // Includes keyboard and accessibility activation.
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "UttrStatusItemTarget"]
    #[ivars = Box<dyn Fn(Action)>]
    struct StatusItemTarget;

    impl StatusItemTarget {
        #[unsafe(method(activateUttr:))]
        fn activate(&self, _sender: &NSStatusBarButton) {
            let event = NSApplication::sharedApplication(self.mtm()).currentEvent();
            (self.ivars())(action_for_event(event.map(|e| e.r#type())));
        }
    }
);

pub(super) fn bind(item: &NSStatusItem, handler: impl Fn(Action) + 'static) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(button) = item.button(mtm) else {
        return;
    };
    // NSControl holds its target weakly. Uttr owns one status item, which
    // tray-icon recreates when the user toggles Show Tray Icon.
    thread_local! {
        static TARGET: OnceCell<Retained<StatusItemTarget>> = const { OnceCell::new() };
    }
    TARGET.with(|target| {
        let target = target.get_or_init(|| {
            let target = StatusItemTarget::alloc(mtm).set_ivars(Box::new(handler));
            unsafe { msg_send![super(target), init] }
        });
        item.setMenu(None);
        // SAFETY: the retained target implements activateUttr: for this button.
        unsafe {
            button.setTarget(Some(target));
            button.setAction(Some(sel!(activateUttr:)));
        }
        button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseDown);
        log::debug!(
            "Tray button configured, action={:?}, attached_menu={}",
            button.action(),
            item.menu(mtm).is_some()
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_secondary_activation_opens_the_menu() {
        assert_eq!(
            action_for_event(Some(NSEventType::LeftMouseUp)),
            Action::Toggle
        );
        assert_eq!(action_for_event(None), Action::Toggle);
        assert_eq!(
            action_for_event(Some(NSEventType::RightMouseDown)),
            Action::Menu
        );
    }
}
