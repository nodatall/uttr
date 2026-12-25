//! Keyboard shortcut management module
//!
//! This module provides a unified interface for keyboard shortcuts with
//! multiple backend implementations:
//!
//! - `tauri`: Uses Tauri's built-in global-shortcut plugin
//! - `handy_keys`: Uses the handy-keys library for more control
//!
//! The active implementation is determined by the `keyboard_implementation`
//! setting and can be changed at runtime.

mod handler;
pub mod handy_keys;
mod tauri_impl;

use log::{error, info, warn};
use serde::Serialize;
use specta::Type;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_autostart::ManagerExt;

use crate::managers::audio::AudioRecordingManager;
use crate::managers::full_system_audio::FullSystemAudioSessionManager;
use crate::managers::model::{GROQ_MODEL_WHISPER_LARGE_V3, OPENAI_MODEL_GPT_4O_TRANSCRIBE};
use crate::managers::transcription::TranscriptionManager;
use crate::settings::{
    self, get_settings, normalize_custom_vocabulary_terms, AutoSubmitKey, ByokValidationState,
    ClipboardHandling, KeyboardImplementation, OverlayPosition, PasteMethod, ShortcutBinding,
    SoundTheme, TypingTool, APPLE_INTELLIGENCE_DEFAULT_MODEL_ID, APPLE_INTELLIGENCE_PROVIDER_ID,
};
use crate::transcription_coordinator::transcription_session_is_active;
use crate::tray;

// Note: Commands are accessed via shortcut::handy_keys:: in lib.rs

// Older releases could save Tauri as a fallback even when it rejected the
// dictation binding. Keep valid choices, including a Tauri shortcut that is
// temporarily unavailable, and only return a backend that actually registered.
fn register_startup_backend(
    saved: KeyboardImplementation,
    primary: &str,
    mut register: impl FnMut(KeyboardImplementation) -> Result<(), String>,
) -> Result<KeyboardImplementation, String> {
    use KeyboardImplementation::{HandyKeys, Tauri};

    let supports_tauri = tauri_impl::validate_shortcut(primary).is_ok();
    let preferred =
        if saved == Tauri && !supports_tauri && handy_keys::validate_shortcut(primary).is_ok() {
            HandyKeys
        } else {
            saved
        };
    match register(preferred) {
        Ok(()) => Ok(preferred),
        Err(error) if preferred == HandyKeys && supports_tauri => {
            warn!("Failed to initialize handy-keys, trying Tauri: {error}");
            register(Tauri)?;
            Ok(Tauri)
        }
        Err(error) => Err(error),
    }
}

pub fn init_shortcuts(app: &AppHandle) -> Result<(), String> {
    let settings = settings::get_settings(app);
    let saved = settings.keyboard_implementation;
    let active = register_startup_backend(
        saved,
        &settings.bindings["transcribe"].current_binding,
        |implementation| match implementation {
            KeyboardImplementation::Tauri => tauri_impl::init_shortcuts(app),
            KeyboardImplementation::HandyKeys => handy_keys::init_shortcuts(app),
        },
    )?;
    if active != saved {
        if let Err(error) = save_backend(app, active, &[]) {
            // A retry must not encounter leftover registrations or a second listener.
            match active {
                KeyboardImplementation::Tauri => unregister_all_shortcuts(app, active),
                KeyboardImplementation::HandyKeys => drop_handy_keys(app),
            }
            return Err(error);
        }
    }
    Ok(())
}

fn save_backend(
    app: &AppHandle,
    implementation: KeyboardImplementation,
    reset_bindings: &[String],
) -> Result<(), String> {
    settings::update_settings(app, |settings| {
        settings.keyboard_implementation = implementation
    })?;
    let _ = app.emit(
        "settings-changed",
        serde_json::json!({
            "setting": "keyboard_implementation",
            "value": implementation,
            "reset_bindings": reset_bindings
        }),
    );
    Ok(())
}

/// Refresh shortcut registrations for the active implementation.
/// This is used as a repair path when the OS or a backend drops registrations.
pub fn refresh_shortcuts(app: &AppHandle) -> Result<(), String> {
    if shortcut_refresh_blocked_by_active_session(app) {
        warn!("Skipping shortcut refresh while a transcription recording/session is active");
        return Ok(());
    }

    let implementation = get_settings(app).keyboard_implementation;

    match implementation {
        KeyboardImplementation::Tauri => {
            unregister_all_shortcuts(app, implementation);
            register_all_shortcuts_for_implementation(app, implementation)?;
            Ok(())
        }
        KeyboardImplementation::HandyKeys => {
            if shortcut_refresh_blocked_by_active_session(app) {
                warn!(
                    "Skipping handy-keys restart because a transcription session became active during refresh"
                );
                return Ok(());
            }
            drop_handy_keys(app);
            init_shortcuts(app)
        }
    }
}

pub fn shortcut_refresh_blocked_by_active_session(app: &AppHandle) -> bool {
    let audio_recording_active = app
        .try_state::<Arc<AudioRecordingManager>>()
        .is_some_and(|manager| manager.is_recording());
    let full_system_active = app
        .try_state::<Arc<FullSystemAudioSessionManager>>()
        .is_some_and(|manager| manager.is_active());

    transcription_session_is_active(audio_recording_active, full_system_active)
}

/// Register the cancel shortcut (called when recording starts)
pub fn register_cancel_shortcut(app: &AppHandle) {
    let settings = get_settings(app);
    match settings.keyboard_implementation {
        KeyboardImplementation::Tauri => tauri_impl::register_cancel_shortcut(app),
        KeyboardImplementation::HandyKeys => handy_keys::register_cancel_shortcut(app),
    }
}

/// Unregister the cancel shortcut (called when recording stops)
pub fn unregister_cancel_shortcut(app: &AppHandle) {
    let settings = get_settings(app);
    match settings.keyboard_implementation {
        KeyboardImplementation::Tauri => tauri_impl::unregister_cancel_shortcut(app),
        KeyboardImplementation::HandyKeys => handy_keys::unregister_cancel_shortcut(app),
    }
}

/// Register a shortcut using the appropriate implementation
pub fn register_shortcut(app: &AppHandle, binding: ShortcutBinding) -> Result<(), String> {
    let settings = get_settings(app);
    match settings.keyboard_implementation {
        KeyboardImplementation::Tauri => tauri_impl::register_shortcut(app, binding),
        KeyboardImplementation::HandyKeys => handy_keys::register_shortcut(app, binding),
    }
}

/// Unregister a shortcut using the appropriate implementation
pub fn unregister_shortcut(app: &AppHandle, binding: ShortcutBinding) -> Result<(), String> {
    let settings = get_settings(app);
    match settings.keyboard_implementation {
        KeyboardImplementation::Tauri => tauri_impl::unregister_shortcut(app, binding),
        KeyboardImplementation::HandyKeys => handy_keys::unregister_shortcut(app, binding),
    }
}

// ============================================================================
// Binding Management Commands
// ============================================================================

#[derive(Debug, Serialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BindingResponse {
    Saved {
        binding: ShortcutBinding,
        macos_conflict: bool,
    },
    Conflict {
        owner: String,
    },
    Unsupported,
    Unavailable,
    RestoreFailed,
}

// Compare the shortcuts as the active backend interprets them. Include inactive
// actions and Cancel, since their shortcuts can become live without another edit.
fn same_shortcut(a: &str, b: &str, backend: KeyboardImplementation) -> bool {
    if backend == KeyboardImplementation::Tauri {
        use tauri_plugin_global_shortcut::Shortcut;
        if let (Ok(a), Ok(b)) = (a.parse::<Shortcut>(), b.parse::<Shortcut>()) {
            return a == b;
        }
    }
    let parse = |raw: &str| {
        handy_keys::normalize_shortcut_for_registration(raw).parse::<::handy_keys::Hotkey>()
    };
    matches!((parse(a), parse(b)), (Ok(a), Ok(b)) if a == b)
}

fn checked_binding(
    settings: &settings::AppSettings,
    id: &str,
    raw: &str,
) -> Result<ShortcutBinding, BindingResponse> {
    let backend = settings.keyboard_implementation;
    let binding = match backend {
        KeyboardImplementation::HandyKeys => handy_keys::normalize_shortcut_for_registration(raw),
        KeyboardImplementation::Tauri => raw.to_owned(),
    };
    let Some(previous) = settings.bindings.get(id) else {
        return Err(BindingResponse::Unsupported);
    };
    if let Some((owner, _)) = settings.bindings.iter().find(|(other, saved)| {
        other.as_str() != id && same_shortcut(&binding, &saved.current_binding, backend)
    }) {
        return Err(BindingResponse::Conflict {
            owner: owner.clone(),
        });
    }
    if let Err(error) = validate_shortcut_for_implementation(&binding, backend) {
        warn!("Unsupported shortcut for {id}: {error}");
        return Err(BindingResponse::Unsupported);
    }
    Ok(ShortcutBinding {
        current_binding: binding,
        ..previous.clone()
    })
}

#[cfg(target_os = "macos")]
fn macos_conflict(binding: &str) -> bool {
    use std::ffi::{c_char, CString};
    extern "C" {
        fn uttr_system_shortcut_in_use(shortcut: *const c_char) -> bool;
    }
    let Ok(hotkey) = binding.parse::<::handy_keys::Hotkey>() else {
        return false;
    };
    if hotkey.key.is_none() {
        return false;
    }
    let Ok(shortcut) = CString::new(hotkey.to_handy_string()) else {
        return false;
    };
    // The Swift bridge reads the string synchronously and retains no pointer.
    unsafe { uttr_system_shortcut_in_use(shortcut.as_ptr()) }
}

#[cfg(not(target_os = "macos"))]
fn macos_conflict(_: &str) -> bool {
    false
}

fn register_or_restore(
    updated: &ShortcutBinding,
    previous: &ShortcutBinding,
    mut register: impl FnMut(&ShortcutBinding) -> Result<(), String>,
) -> Result<(), BindingResponse> {
    if let Err(error) = register(updated) {
        warn!("Could not register {}: {error}", updated.id);
        if let Err(error) = register(previous) {
            error!("Failed to restore {}: {error}", previous.id);
            return Err(BindingResponse::RestoreFailed);
        }
        return Err(BindingResponse::Unavailable);
    }
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_binding(
    app: AppHandle,
    id: String,
    binding: String,
) -> Result<BindingResponse, String> {
    let settings = get_settings(&app);
    let updated = match checked_binding(&settings, &id, &binding) {
        Ok(binding) => binding,
        Err(response) => return Ok(response),
    };
    let previous = &settings.bindings[&id];
    // Cancel is only registered during a recording. Never activate it globally.
    let replace = id != "cancel" && previous.current_binding != updated.current_binding;
    if replace {
        if let Err(error) = unregister_shortcut(&app, previous.clone()) {
            warn!("Could not unregister {id}: {error}");
        }
        if let Err(response) = register_or_restore(&updated, previous, |binding| {
            register_shortcut(&app, binding.clone())
        }) {
            return Ok(response);
        }
    }

    if let Err(error) = settings::update_settings(&app, |latest| {
        latest.bindings.insert(id.clone(), updated.clone());
    }) {
        if replace {
            let _ = unregister_shortcut(&app, updated.clone());
            if let Err(error) = register_shortcut(&app, previous.clone()) {
                error!("Failed to restore {id}: {error}");
                return Ok(BindingResponse::RestoreFailed);
            }
        }
        return Err(error);
    }
    tray::refresh_tray(&app);
    Ok(BindingResponse::Saved {
        macos_conflict: macos_conflict(&updated.current_binding),
        binding: updated,
    })
}

#[tauri::command]
#[specta::specta]
pub fn reset_binding(app: AppHandle, id: String) -> Result<BindingResponse, String> {
    let binding = settings::get_bindings(&app)
        .remove(&id)
        .ok_or("Unknown shortcut")?;
    change_binding(app, id, binding.default_binding)
}

// Keep registrations intact during capture so a rejected shortcut never
// displaces the current one, even when another app is competing for it.
#[tauri::command]
#[specta::specta]
pub fn suspend_binding(id: String) -> Result<(), String> {
    tauri_impl::set_capture(id, true)
}

#[tauri::command]
#[specta::specta]
pub fn resume_binding(id: String) -> Result<(), String> {
    tauri_impl::set_capture(id, false)
}

// ============================================================================
// Keyboard Implementation Switching
// ============================================================================

/// Result of changing keyboard implementation
#[derive(Serialize, Type)]
pub struct ImplementationChangeResult {
    pub success: bool,
    /// List of binding IDs that were reset to defaults due to incompatibility
    pub reset_bindings: Vec<String>,
}

/// Change the keyboard implementation with runtime switching.
/// This will unregister all shortcuts from the old implementation,
/// validate shortcuts for the new implementation (resetting invalid ones to defaults),
/// and register them with the new implementation.
#[tauri::command]
#[specta::specta]
pub fn change_keyboard_implementation_setting(
    app: AppHandle,
    implementation: String,
) -> Result<ImplementationChangeResult, String> {
    let current_settings = settings::get_settings(&app);
    let current_impl = current_settings.keyboard_implementation;
    let new_impl = parse_keyboard_implementation(&implementation);

    // If same implementation, nothing to do
    if current_impl == new_impl {
        return Ok(ImplementationChangeResult {
            success: true,
            reset_bindings: vec![],
        });
    }

    // Reject incompatible dictation shortcuts before touching a working listener.
    validate_shortcut_for_implementation(
        &current_settings.bindings["transcribe"].current_binding,
        new_impl,
    )?;
    unregister_all_shortcuts(&app, current_impl);

    let registration = if new_impl == KeyboardImplementation::HandyKeys
        && app.try_state::<handy_keys::HandyKeysState>().is_none()
    {
        handy_keys::init_shortcuts(&app).map(|()| Vec::new())
    } else {
        register_all_shortcuts_for_implementation(&app, new_impl)
    };
    let reset_bindings = match registration {
        Ok(reset_bindings) => {
            if let Err(error) = save_backend(&app, new_impl, &reset_bindings) {
                unregister_all_shortcuts(&app, new_impl);
                register_all_shortcuts_for_implementation(&app, current_impl)?;
                return Err(error);
            }
            reset_bindings
        }
        Err(error) => {
            register_all_shortcuts_for_implementation(&app, current_impl)?;
            return Err(error);
        }
    };

    info!("Keyboard implementation switched to {:?}", new_impl);

    Ok(ImplementationChangeResult {
        success: true,
        reset_bindings,
    })
}

/// Get the current keyboard implementation
#[tauri::command]
#[specta::specta]
pub fn get_keyboard_implementation(app: AppHandle) -> String {
    let settings = settings::get_settings(&app);
    match settings.keyboard_implementation {
        KeyboardImplementation::Tauri => "tauri".to_string(),
        KeyboardImplementation::HandyKeys => "handy_keys".to_string(),
    }
}

// ============================================================================
// Validation Helpers
// ============================================================================

/// Validate a shortcut for a specific implementation
fn validate_shortcut_for_implementation(
    raw: &str,
    implementation: KeyboardImplementation,
) -> Result<(), String> {
    match implementation {
        KeyboardImplementation::Tauri => tauri_impl::validate_shortcut(raw),
        KeyboardImplementation::HandyKeys => handy_keys::validate_shortcut(raw),
    }
}

/// Parse a keyboard implementation string into the enum
fn parse_keyboard_implementation(s: &str) -> KeyboardImplementation {
    match s {
        "tauri" => KeyboardImplementation::Tauri,
        "handy_keys" => KeyboardImplementation::HandyKeys,
        other => {
            warn!(
                "Invalid keyboard implementation '{}', defaulting to tauri",
                other
            );
            KeyboardImplementation::Tauri
        }
    }
}

/// Unregister all shortcuts for the current implementation
fn unregister_all_shortcuts(app: &AppHandle, implementation: KeyboardImplementation) {
    let bindings = settings::get_bindings(app);

    for (id, binding) in bindings {
        // Skip cancel shortcut as it's dynamically registered
        if id == "cancel" {
            continue;
        }

        let result = match implementation {
            KeyboardImplementation::Tauri => tauri_impl::unregister_shortcut(app, binding),
            KeyboardImplementation::HandyKeys => handy_keys::unregister_shortcut(app, binding),
        };

        if let Err(e) = result {
            warn!(
                "Failed to unregister shortcut '{}' during switch: {}",
                id, e
            );
        }
    }
}

/// Register all shortcuts for a specific implementation, validating and resetting invalid ones
fn register_all_shortcuts_for_implementation(
    app: &AppHandle,
    implementation: KeyboardImplementation,
) -> Result<Vec<String>, String> {
    let mut reset_bindings = Vec::new();
    // Fail before registering any secondary shortcuts so rollback is safe.
    let mut default_bindings = settings::get_default_settings()
        .bindings
        .into_iter()
        .collect::<Vec<_>>();
    default_bindings.sort_by_key(|(id, _)| id != "transcribe");
    let mut current_settings = settings::get_settings(app);

    for (id, default_binding) in &default_bindings {
        // Skip cancel shortcut as it's dynamically registered
        if id == "cancel" {
            continue;
        }

        let mut binding = current_settings
            .bindings
            .get(id)
            .cloned()
            .unwrap_or_else(|| default_binding.clone());

        // Validate the shortcut for the target implementation
        if let Err(e) =
            validate_shortcut_for_implementation(&binding.current_binding, implementation)
        {
            info!(
                "Shortcut '{}' ({}) is invalid for {:?}: {}. Resetting to default.",
                id, binding.current_binding, implementation, e
            );

            // Reset to default
            binding.current_binding = default_binding.current_binding.clone();
            current_settings
                .bindings
                .insert(id.clone(), binding.clone());
            reset_bindings.push(id.clone());
        }

        // Register with the appropriate implementation
        let result = match implementation {
            KeyboardImplementation::Tauri => tauri_impl::register_shortcut(app, binding),
            KeyboardImplementation::HandyKeys => handy_keys::register_shortcut(app, binding),
        };

        if let Err(e) = result {
            // A failed switch must roll back. During refresh or restoration
            // keep registering the other shortcuts even if dictation is busy.
            if id == "transcribe" && implementation != current_settings.keyboard_implementation {
                return Err(e);
            }
            error!(
                "Failed to register shortcut '{}' for {:?}: {}",
                id, implementation, e
            );
        }
    }

    // Save settings if any bindings were reset
    if !reset_bindings.is_empty() {
        settings::write_settings(app, current_settings);
    }

    Ok(reset_bindings)
}

#[allow(deprecated)]
fn drop_handy_keys(app: &AppHandle) {
    drop(app.unmanage::<handy_keys::HandyKeysState>());
}

// ============================================================================
// General Settings Commands
// ============================================================================

#[tauri::command]
#[specta::specta]
pub fn change_ptt_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.push_to_talk = enabled;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_audio_feedback_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.audio_feedback = enabled;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_audio_feedback_volume_setting(app: AppHandle, volume: f32) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.audio_feedback_volume = volume;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_sound_theme_setting(app: AppHandle, theme: String) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    let parsed = match theme.as_str() {
        "marimba" => SoundTheme::Marimba,
        "pop" => SoundTheme::Pop,
        "custom" => SoundTheme::Custom,
        other => {
            warn!("Invalid sound theme '{}', defaulting to marimba", other);
            SoundTheme::Marimba
        }
    };
    settings.sound_theme = parsed;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_translate_to_english_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.translate_to_english = enabled;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_selected_language_setting(app: AppHandle, language: String) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    if settings.selected_language != language {
        app.state::<Arc<TranscriptionManager>>().reset_groq_health();
    }
    settings.selected_language = language;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_overlay_position_setting(app: AppHandle, position: String) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    let parsed = match position.as_str() {
        "none" => OverlayPosition::None,
        "top" => OverlayPosition::Top,
        "bottom" => OverlayPosition::Bottom,
        other => {
            warn!("Invalid overlay position '{}', defaulting to bottom", other);
            OverlayPosition::Bottom
        }
    };
    settings.overlay_position = parsed;
    settings::write_settings(&app, settings);

    // Update overlay position without recreating window
    crate::utils::update_overlay_position(&app);

    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_debug_mode_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.debug_mode = enabled;
    settings::write_settings(&app, settings);

    // Emit event to notify frontend of debug mode change
    let _ = app.emit(
        "settings-changed",
        serde_json::json!({
            "setting": "debug_mode",
            "value": enabled
        }),
    );

    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_start_hidden_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.start_hidden = enabled;
    settings::write_settings(&app, settings);

    // Notify frontend
    let _ = app.emit(
        "settings-changed",
        serde_json::json!({
            "setting": "start_hidden",
            "value": enabled
        }),
    );

    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_autostart_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    // Apply the autostart setting immediately
    let autostart_manager = app.autolaunch();
    if enabled {
        autostart_manager
            .enable()
            .map_err(|error| format!("Failed to enable autostart: {}", error))?;
    } else {
        autostart_manager
            .disable()
            .map_err(|error| format!("Failed to disable autostart: {}", error))?;
    }

    let mut settings = settings::get_settings(&app);
    settings.autostart_enabled = enabled;
    settings::write_settings(&app, settings);

    // Notify frontend
    let _ = app.emit(
        "settings-changed",
        serde_json::json!({
            "setting": "autostart_enabled",
            "value": enabled
        }),
    );

    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_update_checks_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.update_checks_enabled = enabled;
    settings::write_settings(&app, settings);
    tray::refresh_tray(&app);

    let _ = app.emit(
        "settings-changed",
        serde_json::json!({
            "setting": "update_checks_enabled",
            "value": enabled
        }),
    );

    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn update_custom_words(app: AppHandle, words: Vec<String>) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.custom_words = words;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn update_custom_vocabulary_terms(
    app: AppHandle,
    terms: Vec<String>,
) -> Result<Vec<String>, String> {
    let normalized = normalize_custom_vocabulary_terms(&terms);
    let mut settings = settings::get_settings(&app);
    settings.custom_vocabulary_terms = normalized.clone();
    settings::write_settings(&app, settings);
    Ok(normalized)
}

#[tauri::command]
#[specta::specta]
pub fn change_edit_mode_enabled_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.edit_mode_enabled = enabled;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_word_correction_threshold_setting(
    app: AppHandle,
    threshold: f64,
) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.word_correction_threshold = threshold;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_paste_method_setting(app: AppHandle, method: String) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);

    #[cfg(target_os = "macos")]
    {
        if method != "direct" {
            warn!(
                "Ignoring paste method '{}' on macOS; paste method is fixed to direct",
                method
            );
        }
        settings.paste_method = PasteMethod::Direct;
        settings::write_settings(&app, settings);
        return Ok(());
    }

    #[cfg(not(target_os = "macos"))]
    {
        let parsed = match method.as_str() {
            "ctrl_v" => PasteMethod::CtrlV,
            "direct" => PasteMethod::Direct,
            "none" => PasteMethod::None,
            "shift_insert" => PasteMethod::ShiftInsert,
            "ctrl_shift_v" => PasteMethod::CtrlShiftV,
            other => {
                warn!("Invalid paste method '{}', defaulting to ctrl_v", other);
                PasteMethod::CtrlV
            }
        };
        settings.paste_method = parsed;
        settings::write_settings(&app, settings);
        Ok(())
    }
}

#[tauri::command]
#[specta::specta]
pub fn get_available_typing_tools() -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        crate::clipboard::get_available_typing_tools()
    }
    #[cfg(not(target_os = "linux"))]
    {
        vec!["auto".to_string()]
    }
}

#[tauri::command]
#[specta::specta]
pub fn change_typing_tool_setting(app: AppHandle, tool: String) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    let parsed = match tool.as_str() {
        "auto" => TypingTool::Auto,
        "wtype" => TypingTool::Wtype,
        "kwtype" => TypingTool::Kwtype,
        "dotool" => TypingTool::Dotool,
        "ydotool" => TypingTool::Ydotool,
        "xdotool" => TypingTool::Xdotool,
        other => {
            warn!("Invalid typing tool '{}', defaulting to auto", other);
            TypingTool::Auto
        }
    };
    settings.typing_tool = parsed;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_clipboard_handling_setting(app: AppHandle, handling: String) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    let parsed = match handling.as_str() {
        "dont_modify" => ClipboardHandling::DontModify,
        "copy_to_clipboard" => ClipboardHandling::CopyToClipboard,
        other => {
            warn!(
                "Invalid clipboard handling '{}', defaulting to dont_modify",
                other
            );
            ClipboardHandling::DontModify
        }
    };
    settings.clipboard_handling = parsed;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_auto_submit_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.auto_submit = enabled;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_auto_submit_key_setting(app: AppHandle, key: String) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    let parsed = match key.as_str() {
        "enter" => AutoSubmitKey::Enter,
        "ctrl_enter" => AutoSubmitKey::CtrlEnter,
        "cmd_enter" => AutoSubmitKey::CmdEnter,
        other => {
            warn!("Invalid auto submit key '{}', defaulting to enter", other);
            AutoSubmitKey::Enter
        }
    };
    settings.auto_submit_key = parsed;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_post_process_enabled_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.post_process_enabled = enabled;
    settings::write_settings(&app, settings);

    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_post_process_base_url_setting(
    app: AppHandle,
    provider_id: String,
    base_url: String,
) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    let label = settings
        .post_process_provider(&provider_id)
        .map(|provider| provider.label.clone())
        .ok_or_else(|| format!("Provider '{}' not found", provider_id))?;

    let provider = settings
        .post_process_provider_mut(&provider_id)
        .expect("Provider looked up above must exist");

    if provider.id != "custom" {
        return Err(format!(
            "Provider '{}' does not allow editing the base URL",
            label
        ));
    }

    provider.base_url = base_url;
    settings::write_settings(&app, settings);
    Ok(())
}

/// Generic helper to validate provider exists
fn validate_provider_exists(
    settings: &settings::AppSettings,
    provider_id: &str,
) -> Result<(), String> {
    if !settings
        .post_process_providers
        .iter()
        .any(|provider| provider.id == provider_id)
    {
        return Err(format!("Provider '{}' not found", provider_id));
    }
    Ok(())
}

fn first_api_key_transcription_model(provider_id: &str) -> Option<&'static str> {
    match provider_id {
        "groq" => Some(GROQ_MODEL_WHISPER_LARGE_V3),
        "openai" => Some(OPENAI_MODEL_GPT_4O_TRANSCRIBE),
        _ => None,
    }
}

fn maybe_select_first_api_key_transcription_model(
    settings: &mut settings::AppSettings,
    provider_id: &str,
    api_key: &str,
    already_had_api_key: bool,
) -> bool {
    if api_key.trim().is_empty() || already_had_api_key || settings.live_dictation_enabled() {
        return false;
    }

    let Some(model_id) = first_api_key_transcription_model(provider_id) else {
        return false;
    };

    settings.selected_model = model_id.to_string();
    true
}

#[tauri::command]
#[specta::specta]
pub fn change_post_process_api_key_setting(
    app: AppHandle,
    provider_id: String,
    api_key: String,
) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    if !matches!(
        provider_id.as_str(),
        crate::byok_secrets::ELEVENLABS_SECRET_KEY
            | crate::byok_secrets::SONIOX_SECRET_KEY
            | crate::meeting_title::PROVIDER
    ) {
        validate_provider_exists(&settings, &provider_id)?;
    }
    let trimmed_api_key = api_key.trim();
    let already_had_api_key = crate::byok_secrets::has_any_post_process_api_key(&app, &settings);
    let selected_model_changed = maybe_select_first_api_key_transcription_model(
        &mut settings,
        &provider_id,
        trimmed_api_key,
        already_had_api_key,
    );

    if trimmed_api_key.is_empty() {
        crate::byok_secrets::clear_provider_api_key(&app, &provider_id)?;
    } else {
        crate::byok_secrets::save_provider_api_key(&app, &provider_id, trimmed_api_key)?;
    }

    if provider_id == crate::meeting_title::PROVIDER {
        crate::meeting_title::clear_if_selected(&mut settings, crate::meeting_title::MODEL);
    }
    if provider_id == "groq" {
        app.state::<Arc<TranscriptionManager>>().reset_groq_health();
        settings.byok_validation_state = ByokValidationState::Unknown;
        settings.byok_enabled = false;
    }
    settings
        .post_process_api_keys
        .insert(provider_id, String::new());
    settings::write_settings(&app, settings);
    if selected_model_changed {
        let _ = app.emit("model-state-changed", ());
    }
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_post_process_model_setting(
    app: AppHandle,
    provider_id: String,
    model: String,
) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    if provider_id == crate::meeting_title::TITLE_SETTING {
        if model.is_empty() {
            settings.post_process_models.remove(&provider_id);
            settings::write_settings(&app, settings);
            return Ok(());
        }
        match model.as_str() {
            crate::meeting_title::CODEX_MODEL if settings.codex_enabled => {}
            crate::meeting_title::MODEL => {
                if crate::byok_secrets::load_provider_api_key(
                    &app,
                    &settings,
                    crate::meeting_title::PROVIDER,
                )?
                .is_none()
                {
                    return Err("Save a Surplus key before enabling meeting titles.".into());
                }
            }
            _ => return Err("This recording summary model is unavailable.".into()),
        }
    } else {
        validate_provider_exists(&settings, &provider_id)?;
    }
    settings.post_process_models.insert(provider_id, model);
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn set_post_process_provider(app: AppHandle, provider_id: String) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    validate_provider_exists(&settings, &provider_id)?;
    settings.post_process_provider_id = provider_id;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_post_process_cleaning_prompt_preset(
    app: AppHandle,
    preset: settings::CleaningPromptPreset,
) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.post_process_cleaning_prompt_preset = preset;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn fetch_post_process_models(
    app: AppHandle,
    provider_id: String,
) -> Result<Vec<String>, String> {
    let settings = settings::get_settings(&app);

    // Find the provider
    let provider = settings
        .post_process_providers
        .iter()
        .find(|p| p.id == provider_id)
        .ok_or_else(|| format!("Provider '{}' not found", provider_id))?;

    if provider.id == APPLE_INTELLIGENCE_PROVIDER_ID {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            return Ok(vec![APPLE_INTELLIGENCE_DEFAULT_MODEL_ID.to_string()]);
        }

        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            return Err("Apple Intelligence is only available on Apple silicon Macs running macOS 15 or later.".to_string());
        }
    }

    // Get API key
    let api_key = crate::byok_secrets::load_provider_api_key(&app, &settings, &provider_id)
        .map_err(|error| format!("Failed to load API key: {}", error))?
        .unwrap_or_default();

    // Skip fetching if no API key for providers that typically need one
    if api_key.trim().is_empty() && provider.id != "custom" {
        return Err(format!(
            "API key is required for {}. Please add an API key to list available models.",
            provider.label
        ));
    }

    crate::llm_client::fetch_models(provider, api_key).await
}

#[tauri::command]
#[specta::specta]
pub fn change_post_process_timeout_setting(
    app: AppHandle,
    timeout_secs: u64,
) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.post_process_timeout_secs = timeout_secs;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_post_process_system_prompt_setting(
    app: AppHandle,
    system_prompt: String,
) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.post_process_system_prompt = system_prompt;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_mute_while_recording_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.mute_while_recording = enabled;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_append_trailing_space_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.append_trailing_space = enabled;
    settings::write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_app_language_setting(app: AppHandle, language: String) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.app_language = language.clone();
    settings::write_settings(&app, settings);

    // Refresh the tray menu with the new language
    tray::refresh_tray(&app);

    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_show_tray_icon_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mut settings = settings::get_settings(&app);
    settings.show_tray_icon = enabled;
    settings::write_settings(&app, settings);

    // Apply change immediately
    tray::set_tray_visibility(&app, enabled);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managers::model::DEFAULT_LOCAL_MODEL_ID;

    #[test]
    fn shortcut_conflict_uses_physical_keys_and_includes_inactive_actions() {
        let mut settings = settings::get_default_settings();
        settings.keyboard_implementation = KeyboardImplementation::HandyKeys;
        settings
            .bindings
            .get_mut("copy_last_transcript")
            .unwrap()
            .current_binding = "command+fn".into();
        for candidate in ["command+fn", "fn+command_right", "Cmd_Left + Function"] {
            assert!(matches!(
                checked_binding(&settings, "transcribe", candidate),
                Err(BindingResponse::Conflict { owner }) if owner == "copy_last_transcript"
            ));
        }
        assert!(checked_binding(&settings, "copy_last_transcript", "fn+cmd").is_ok());
        assert!(checked_binding(&settings, "transcribe", "fn").is_ok());
        assert!(checked_binding(&settings, "transcribe", "command+/").is_ok());
        assert!(matches!(
            checked_binding(&settings, "transcribe", "escape"),
            Err(BindingResponse::Conflict { owner }) if owner == "cancel"
        ));
        assert!(matches!(
            checked_binding(&settings, "cancel", "fn+cmd"),
            Err(BindingResponse::Conflict { owner }) if owner == "copy_last_transcript"
        ));
    }

    #[test]
    fn shortcut_conflict_prevents_reset_onto_another_binding_on_both_backends() {
        let mut settings = settings::get_default_settings();
        let prior = settings.bindings.get_mut("transcribe").unwrap();
        prior.current_binding = "ctrl+/".into();
        prior.default_binding = "ctrl+shift+9".into();
        settings
            .bindings
            .get_mut("edit_mode")
            .unwrap()
            .current_binding = "shift+control+9".into();
        for backend in [
            KeyboardImplementation::Tauri,
            KeyboardImplementation::HandyKeys,
        ] {
            settings.keyboard_implementation = backend;
            assert!(matches!(
                checked_binding(&settings, "transcribe", &settings.bindings["transcribe"].default_binding),
                Err(BindingResponse::Conflict { owner }) if owner == "edit_mode"
            ));
            assert_eq!(settings.bindings["transcribe"].current_binding, "ctrl+/");
            assert!(checked_binding(&settings, "transcribe", "ctrl+shift+0").is_ok());
        }
    }

    #[test]
    fn shortcut_conflict_only_rejects_an_external_shortcut_if_registration_fails() {
        let mut settings = settings::get_default_settings();
        settings.keyboard_implementation = KeyboardImplementation::Tauri;
        settings
            .bindings
            .get_mut("transcribe")
            .unwrap()
            .current_binding = "ctrl+9".into();
        let previous = &settings.bindings["transcribe"];
        let candidate = checked_binding(&settings, "transcribe", "alt+space").unwrap();
        assert!(matches!(
            checked_binding(&settings, "transcribe", "ctrl+invalid-key"),
            Err(BindingResponse::Unsupported)
        ));
        let mut attempts = vec![];
        let saved = register_or_restore(&candidate, previous, |binding| {
            attempts.push(binding.current_binding.clone());
            Ok(())
        });
        assert!(saved.is_ok());
        assert_eq!(attempts, ["alt+space"]);

        attempts.clear();
        let unavailable = register_or_restore(&candidate, previous, |binding| {
            attempts.push(binding.current_binding.clone());
            if binding.current_binding == "alt+space" {
                Err("in use".into())
            } else {
                Ok(())
            }
        });
        assert!(matches!(unavailable, Err(BindingResponse::Unavailable)));
        assert_eq!(attempts, ["alt+space", "ctrl+9"]);
        assert!(matches!(
            register_or_restore(&candidate, previous, |_| Err("unavailable".into())),
            Err(BindingResponse::RestoreFailed)
        ));
    }

    #[test]
    fn saved_tauri_fn_recovers_only_after_handy_keys_registration_succeeds() {
        use KeyboardImplementation::{HandyKeys, Tauri};
        let mut settings = settings::get_default_settings();
        settings.keyboard_implementation = Tauri;
        settings
            .bindings
            .get_mut("transcribe")
            .unwrap()
            .current_binding = "fn".into();
        let mut attempts = Vec::new();
        for available in [false, true] {
            let registered = register_startup_backend(
                settings.keyboard_implementation,
                &settings.bindings["transcribe"].current_binding,
                |backend| {
                    attempts.push(backend);
                    if available {
                        Ok(())
                    } else {
                        Err("listener unavailable".into())
                    }
                },
            );
            assert_eq!(registered.is_ok(), available);
            if let Ok(backend) = registered {
                settings.keyboard_implementation = backend;
            }
            assert_eq!(
                settings.keyboard_implementation,
                if available { HandyKeys } else { Tauri }
            );
            assert_eq!(settings.bindings["transcribe"].current_binding, "fn");
        }
        assert_eq!(attempts, [HandyKeys, HandyKeys]);
    }

    #[test]
    fn backend_recovery_preserves_valid_choices_and_rejects_incompatible_fallbacks() {
        use KeyboardImplementation::{HandyKeys, Tauri};
        for (saved, binding, accepted, expected) in [
            (Tauri, "ctrl+space", Some(Tauri), vec![Tauri]),
            (Tauri, "ctrl+space", None, vec![Tauri]),
            (HandyKeys, "fn", None, vec![HandyKeys]),
            (HandyKeys, "shift+fn", Some(HandyKeys), vec![HandyKeys]),
            (HandyKeys, "ctrl+space", Some(Tauri), vec![HandyKeys, Tauri]),
            (HandyKeys, "ctrl+space", None, vec![HandyKeys, Tauri]),
        ] {
            let mut attempts = Vec::new();
            let result = register_startup_backend(saved, binding, |backend| {
                attempts.push(backend);
                if Some(backend) == accepted {
                    Ok(())
                } else {
                    Err("registration failed".into())
                }
            });
            assert_eq!(attempts, expected);
            assert_eq!(result.ok(), accepted);
        }
    }

    #[test]
    fn first_groq_api_key_selects_groq_transcription_model() {
        let mut settings = settings::get_default_settings();
        settings.selected_model = DEFAULT_LOCAL_MODEL_ID.to_string();

        assert!(maybe_select_first_api_key_transcription_model(
            &mut settings,
            "groq",
            "gsk_test",
            false
        ));
        assert_eq!(settings.selected_model, GROQ_MODEL_WHISPER_LARGE_V3);
    }

    #[test]
    fn first_openai_api_key_selects_openai_transcription_model() {
        let mut settings = settings::get_default_settings();
        settings.selected_model = DEFAULT_LOCAL_MODEL_ID.to_string();

        assert!(maybe_select_first_api_key_transcription_model(
            &mut settings,
            "openai",
            "sk-test",
            false
        ));
        assert_eq!(settings.selected_model, OPENAI_MODEL_GPT_4O_TRANSCRIBE);
    }

    #[test]
    fn saving_keys_preserves_explicit_live_and_compatible_model_choices() {
        for (live, provider) in [
            (false, "soniox"),
            (true, "soniox"),
            (false, "elevenlabs"),
            (true, "elevenlabs"),
            (true, "groq"),
            (true, "openai"),
        ] {
            let mut settings = settings::get_default_settings();
            settings.selected_model = DEFAULT_LOCAL_MODEL_ID.to_string();
            settings.scribe_live_dictation = live;
            assert!(!maybe_select_first_api_key_transcription_model(
                &mut settings,
                provider,
                "test",
                false
            ));
            assert_eq!(settings.selected_model, DEFAULT_LOCAL_MODEL_ID);
            assert_eq!(settings.scribe_live_dictation, live);
        }
    }

    #[test]
    fn empty_or_unrelated_api_key_does_not_change_transcription_model() {
        let mut settings = settings::get_default_settings();
        settings.selected_model = DEFAULT_LOCAL_MODEL_ID.to_string();

        assert!(!maybe_select_first_api_key_transcription_model(
            &mut settings,
            "groq",
            "  ",
            false
        ));
        assert_eq!(settings.selected_model, DEFAULT_LOCAL_MODEL_ID);

        assert!(!maybe_select_first_api_key_transcription_model(
            &mut settings,
            "anthropic",
            "sk-ant-test",
            false
        ));
        assert_eq!(settings.selected_model, DEFAULT_LOCAL_MODEL_ID);
    }
}
