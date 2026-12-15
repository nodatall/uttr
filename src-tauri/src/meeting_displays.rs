use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Deserialize, Serialize, Type)]
pub struct MeetingDisplay {
    pub id: u32,
    pub name: String,
    pub thumbnail: Option<String>,
}

#[cfg(target_os = "macos")]
mod native {
    use super::MeetingDisplay;
    use std::ffi::{c_char, c_void, CStr};
    use tokio::sync::oneshot;

    extern "C" {
        fn uttr_meeting_displays(
            context: *mut c_void,
            reply: unsafe extern "C" fn(*mut c_void, *const c_char),
        );
        pub(super) fn uttr_meeting_display_outline(id: u32, close: i32);
        pub(super) fn uttr_meeting_display_is_active(id: u32) -> i32;
    }

    type Reply = oneshot::Sender<Vec<MeetingDisplay>>;

    unsafe extern "C" fn receive(context: *mut c_void, json: *const c_char) {
        // Swift replies exactly once, including cancellation. Consume the borrowed JSON here.
        let sender = Box::from_raw(context.cast::<Reply>());
        let _ = sender
            .send(serde_json::from_slice(CStr::from_ptr(json).to_bytes()).unwrap_or_default());
    }

    pub async fn displays() -> Vec<MeetingDisplay> {
        let (sender, receiver) = oneshot::channel();
        unsafe { uttr_meeting_displays(Box::into_raw(Box::new(sender)).cast(), receive) };
        receiver.await.unwrap_or_default()
    }
}

pub fn meeting_screen_supported() -> bool {
    cfg!(target_os = "macos")
        && matches!(
            tauri_plugin_os::version(),
            tauri_plugin_os::Version::Semantic(15.., _, _)
        )
        && crate::full_system_audio_bridge::is_supported()
}

pub async fn displays() -> Vec<MeetingDisplay> {
    #[cfg(target_os = "macos")]
    return native::displays().await;
    #[cfg(not(target_os = "macos"))]
    Vec::new()
}

#[tauri::command]
#[specta::specta]
pub fn set_meeting_display_outline(display_id: Option<u32>, close: bool) {
    #[cfg(target_os = "macos")]
    unsafe {
        native::uttr_meeting_display_outline(display_id.unwrap_or(0), close.into());
    }
}

pub fn prepare_capture(display_id: Option<u32>) -> Result<(), String> {
    // Shortcut starts must also dismiss any outline before capture begins.
    set_meeting_display_outline(None, true);
    if let Some(id) = display_id {
        #[cfg(target_os = "macos")]
        if unsafe { native::uttr_meeting_display_is_active(id) } == 1 {
            return Ok(());
        }
        return Err(
            "The selected monitor is unavailable. Choose another monitor or start with audio only."
                .into(),
        );
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::native;

    #[test]
    fn rejects_zero_and_unknown_display_ids() {
        for id in [0, u32::MAX] {
            assert_eq!(unsafe { native::uttr_meeting_display_is_active(id) }, 0);
        }
    }
}
