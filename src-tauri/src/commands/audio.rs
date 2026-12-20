use crate::access::{
    get_install_access_snapshot, install_access_allows_premium_features,
    premium_feature_access_message, refresh_entitlement_state,
};
use crate::audio_feedback;
use crate::audio_toolkit::audio::{list_input_devices, list_output_devices};
use crate::full_system_audio_bridge::{self, FullSystemAudioPermissionState};
use crate::managers::audio::{AudioRecordingManager, MicrophoneMode};
use crate::settings::{get_settings, write_settings};
use crate::TranscriptionCoordinator;
use log::warn;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::sync::Arc;
use tauri::{AppHandle, Manager};

#[derive(Serialize, Type)]
pub struct CustomSounds {
    start: bool,
    stop: bool,
}

struct FullSystemAudioSupportStatus {
    supported: bool,
    reason: Option<String>,
}

fn custom_sound_exists(app: &AppHandle, sound_type: &str) -> bool {
    app.path()
        .resolve(
            format!("custom_{}.wav", sound_type),
            tauri::path::BaseDirectory::AppData,
        )
        .map_or(false, |path| path.exists())
}

fn full_system_audio_unsupported_reason() -> String {
    "Full-system audio recording is available on macOS 13 or later.".to_string()
}

fn support_status_from_version(
    version: &tauri_plugin_os::Version,
    is_macos_platform: bool,
) -> FullSystemAudioSupportStatus {
    if is_macos_platform {
        match version {
            tauri_plugin_os::Version::Semantic(major, _, _) if *major >= 13 => {
                FullSystemAudioSupportStatus {
                    supported: true,
                    reason: None,
                }
            }
            _ => FullSystemAudioSupportStatus {
                supported: false,
                reason: Some(format!(
                    "{} Detected macOS {}.",
                    full_system_audio_unsupported_reason(),
                    version
                )),
            },
        }
    } else {
        let _ = version;
        FullSystemAudioSupportStatus {
            supported: false,
            reason: Some(full_system_audio_unsupported_reason()),
        }
    }
}

fn support_status_from_environment(
    version: &tauri_plugin_os::Version,
    is_macos_platform: bool,
    bridge_supported: bool,
) -> FullSystemAudioSupportStatus {
    let version_support = support_status_from_version(version, is_macos_platform);

    if !version_support.supported {
        return version_support;
    }

    if bridge_supported {
        FullSystemAudioSupportStatus {
            supported: true,
            reason: None,
        }
    } else {
        FullSystemAudioSupportStatus {
            supported: false,
            reason: Some(
                "Full-system audio recording is unavailable in this build of Uttr.".to_string(),
            ),
        }
    }
}

// Only explicit recording or monitor-selection actions may request access.
pub(crate) fn ensure_recording_access() -> Result<(), String> {
    check_recording_access(
        support_status_from_environment(
            &tauri_plugin_os::version(),
            cfg!(target_os = "macos"),
            full_system_audio_bridge::is_supported(),
        ),
        full_system_audio_bridge::preflight_permission,
        full_system_audio_bridge::request_permission,
    )
}

fn check_recording_access(
    support: FullSystemAudioSupportStatus,
    preflight: impl FnOnce() -> FullSystemAudioPermissionState,
    request: impl FnOnce() -> FullSystemAudioPermissionState,
) -> Result<(), String> {
    use FullSystemAudioPermissionState::*;
    if !support.supported {
        return Err(support
            .reason
            .unwrap_or_else(full_system_audio_unsupported_reason));
    }
    let permission = match preflight() {
        NotDetermined => request(),
        state => state,
    };
    match permission {
        Granted => Ok(()),
        Denied | NotDetermined => {
            Err("Allow Screen Recording for Uttr in System Settings, then try again.".into())
        }
        Error => Err(
            "Uttr could not check Screen Recording access. Open System Settings and try again."
                .into(),
        ),
        Unsupported => Err(full_system_audio_unsupported_reason()),
    }
}

#[tauri::command]
#[specta::specta]
pub fn check_custom_sounds(app: AppHandle) -> CustomSounds {
    CustomSounds {
        start: custom_sound_exists(&app, "start"),
        stop: custom_sound_exists(&app, "stop"),
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Type)]
pub struct AudioDevice {
    pub index: String,
    pub name: String,
    pub is_default: bool,
}

#[tauri::command]
#[specta::specta]
pub fn update_microphone_mode(app: AppHandle, always_on: bool) -> Result<(), String> {
    // Update settings
    let mut settings = get_settings(&app);
    settings.always_on_microphone = always_on;
    write_settings(&app, settings);

    // Update the audio manager mode
    let rm = app.state::<Arc<AudioRecordingManager>>();
    let new_mode = if always_on {
        MicrophoneMode::AlwaysOn
    } else {
        MicrophoneMode::OnDemand
    };

    rm.update_mode(new_mode)
        .map_err(|e| format!("Failed to update microphone mode: {}", e))
}

#[tauri::command]
#[specta::specta]
pub fn get_microphone_mode(app: AppHandle) -> Result<bool, String> {
    let settings = get_settings(&app);
    Ok(settings.always_on_microphone)
}

#[tauri::command]
#[specta::specta]
pub fn get_available_microphones() -> Result<Vec<AudioDevice>, String> {
    let devices =
        list_input_devices().map_err(|e| format!("Failed to list audio devices: {}", e))?;

    let mut result = vec![AudioDevice {
        index: "default".to_string(),
        name: "Default".to_string(),
        is_default: true,
    }];

    result.extend(devices.into_iter().map(|d| AudioDevice {
        index: d.index,
        name: d.name,
        is_default: false, // The explicit default is handled separately
    }));

    Ok(result)
}

#[tauri::command]
#[specta::specta]
pub fn set_selected_microphone(app: AppHandle, device_name: String) -> Result<(), String> {
    let mut settings = get_settings(&app);
    settings.selected_microphone = if device_name == "default" {
        None
    } else {
        Some(device_name)
    };
    write_settings(&app, settings);

    // Update the audio manager to use the new device
    let rm = app.state::<Arc<AudioRecordingManager>>();
    rm.update_selected_device()
        .map_err(|e| format!("Failed to update selected device: {}", e))?;

    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn get_selected_microphone(app: AppHandle) -> Result<String, String> {
    let settings = get_settings(&app);
    Ok(settings
        .selected_microphone
        .unwrap_or_else(|| "default".to_string()))
}

#[tauri::command]
#[specta::specta]
pub fn get_available_output_devices() -> Result<Vec<AudioDevice>, String> {
    let devices =
        list_output_devices().map_err(|e| format!("Failed to list output devices: {}", e))?;

    let mut result = vec![AudioDevice {
        index: "default".to_string(),
        name: "Default".to_string(),
        is_default: true,
    }];

    result.extend(devices.into_iter().map(|d| AudioDevice {
        index: d.index,
        name: d.name,
        is_default: false, // The explicit default is handled separately
    }));

    Ok(result)
}

#[tauri::command]
#[specta::specta]
pub fn set_selected_output_device(app: AppHandle, device_name: String) -> Result<(), String> {
    let mut settings = get_settings(&app);
    settings.selected_output_device = if device_name == "default" {
        None
    } else {
        Some(device_name)
    };
    write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn get_selected_output_device(app: AppHandle) -> Result<String, String> {
    let settings = get_settings(&app);
    Ok(settings
        .selected_output_device
        .unwrap_or_else(|| "default".to_string()))
}

#[tauri::command]
#[specta::specta]
pub async fn play_test_sound(app: AppHandle, sound_type: String) {
    let sound = match sound_type.as_str() {
        "start" => audio_feedback::SoundType::Start,
        "stop" => audio_feedback::SoundType::Stop,
        _ => {
            warn!("Unknown sound type: {}", sound_type);
            return;
        }
    };
    audio_feedback::play_test_sound(&app, sound);
}

#[tauri::command]
#[specta::specta]
pub fn set_clamshell_microphone(app: AppHandle, device_name: String) -> Result<(), String> {
    let mut settings = get_settings(&app);
    settings.clamshell_microphone = if device_name == "default" {
        None
    } else {
        Some(device_name)
    };
    write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn get_clamshell_microphone(app: AppHandle) -> Result<String, String> {
    let settings = get_settings(&app);
    Ok(settings
        .clamshell_microphone
        .unwrap_or_else(|| "default".to_string()))
}

#[tauri::command]
#[specta::specta]
pub fn is_recording(app: AppHandle) -> bool {
    let audio_manager = app.state::<Arc<AudioRecordingManager>>();
    audio_manager.is_recording()
}

#[tauri::command]
#[specta::specta]
pub async fn get_meeting_displays(
    app: AppHandle,
) -> Result<Vec<crate::meeting_displays::MeetingDisplay>, String> {
    if !crate::meeting_displays::meeting_screen_supported() {
        return Err("Screen recording is available on macOS 15 or later.".into());
    }
    if !install_access_allows_premium_features(&get_install_access_snapshot(&app)) {
        return Err(premium_feature_access_message().to_string());
    }
    ensure_recording_access()?;
    let displays = crate::meeting_displays::displays().await;
    if displays.is_empty() {
        return Err("No monitors available. Try again or start with audio only.".into());
    }
    Ok(displays)
}

#[tauri::command]
#[specta::specta]
pub async fn start_full_system_audio_session(
    app: AppHandle,
    display_id: Option<u32>,
) -> Result<(), String> {
    let access = refresh_entitlement_state(&app)
        .await
        .unwrap_or_else(|_| get_install_access_snapshot(&app));
    if !install_access_allows_premium_features(&access) {
        return Err(premium_feature_access_message().to_string());
    }

    let coordinator = app
        .try_state::<TranscriptionCoordinator>()
        .ok_or_else(|| "Transcription coordinator is not initialized.".to_string())?;
    coordinator.request_meeting_start(display_id).await
}

trait MeetingStopRequest {
    fn request_meeting_stop(&self);
}

impl MeetingStopRequest for TranscriptionCoordinator {
    fn request_meeting_stop(&self) {
        TranscriptionCoordinator::request_meeting_stop(self);
    }
}

fn dispatch_meeting_stop(request: &impl MeetingStopRequest) {
    request.request_meeting_stop();
}

#[tauri::command]
#[specta::specta]
pub fn stop_full_system_audio_session(app: AppHandle) -> Result<(), String> {
    crate::utils::hide_recording_overlay(&app);

    let coordinator = app
        .try_state::<TranscriptionCoordinator>()
        .ok_or_else(|| "Transcription coordinator is not initialized.".to_string())?;
    dispatch_meeting_stop(&*coordinator);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri_plugin_os::Version;

    #[test]
    fn support_status_covers_supported_platform_combinations() {
        let cases = [
            (
                "supported",
                Version::Semantic(13, 0, 0),
                true,
                true,
                true,
                None,
            ),
            (
                "old macOS",
                Version::Semantic(12, 6, 1),
                true,
                true,
                false,
                Some("macOS 13 or later"),
            ),
            (
                "non-macOS",
                Version::Semantic(14, 0, 0),
                false,
                false,
                false,
                Some("macOS 13 or later"),
            ),
            (
                "bridge unavailable",
                Version::Semantic(13, 0, 0),
                true,
                false,
                false,
                Some("unavailable in this build"),
            ),
        ];

        for (name, version, is_macos, bridge_supported, expected_supported, reason) in cases {
            let support = support_status_from_environment(&version, is_macos, bridge_supported);
            assert_eq!(support.supported, expected_supported, "case: {name}");
            match reason {
                Some(fragment) => assert!(
                    support
                        .reason
                        .as_deref()
                        .unwrap_or_default()
                        .contains(fragment),
                    "case: {name}"
                ),
                None => assert!(support.reason.is_none(), "case: {name}"),
            }
        }
    }

    #[test]
    fn recording_access_prompts_only_when_needed_and_honors_the_response() {
        use FullSystemAudioPermissionState::*;
        let supported = || FullSystemAudioSupportStatus {
            supported: true,
            reason: None,
        };
        let no_prompt = || panic!("unexpected permission request");
        assert!(check_recording_access(supported(), || Granted, no_prompt).is_ok());
        assert!(check_recording_access(supported(), || NotDetermined, || Granted).is_ok());
        for denied in [NotDetermined, Denied, Error, Unsupported] {
            let err = check_recording_access(supported(), || NotDetermined, || denied).unwrap_err();
            assert!(!err.is_empty());
        }
        for state in [Denied, Error, Unsupported] {
            assert!(check_recording_access(supported(), || state, no_prompt).is_err());
        }
        let unsupported = support_status_from_environment(&Version::Semantic(12, 0, 0), true, true);
        assert!(check_recording_access(unsupported, no_prompt, no_prompt).is_err());
    }
}
