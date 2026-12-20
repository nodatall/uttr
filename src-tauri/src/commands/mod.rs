pub mod access;
pub mod audio;
pub mod history;
pub mod models;
pub mod transcription;

use crate::settings::{get_settings, write_settings, AppSettings, ByokValidationState, LogLevel};
use std::collections::HashMap;
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

#[tauri::command]
#[specta::specta]
pub fn cancel_operation(_app: AppHandle) {
    transcription::request_file_transcription_cancel();
}

#[tauri::command]
#[specta::specta]
pub fn dismiss_overlay(app: AppHandle) -> Result<(), String> {
    crate::utils::hide_recording_overlay(&app);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn hide_ask_selection_panel(app: AppHandle) -> Result<(), String> {
    crate::actions::clear_ask_selection_session();
    crate::utils::hide_ask_selection_panel(&app);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn start_ask_selection_panel_drag(app: AppHandle) -> Result<(), String> {
    let Some(panel_window) = app.get_webview_window("ask_selection_panel") else {
        return Err("Ask Selection panel window not found.".to_string());
    };

    panel_window
        .start_dragging()
        .map_err(|e| format!("Failed to start Ask Selection panel drag: {}", e))
}

#[tauri::command]
#[specta::specta]
pub fn get_ask_selection_payload() -> Option<crate::utils::AskSelectionPayload> {
    crate::utils::current_ask_selection_payload()
}

#[tauri::command]
#[specta::specta]
pub async fn ask_selection_follow_up(
    app: AppHandle,
    session_id: u64,
    message: String,
) -> Result<crate::utils::AskSelectionPayload, String> {
    crate::actions::answer_ask_selection_follow_up(app, session_id, message).await
}

#[tauri::command]
#[specta::specta]
pub fn show_main_window(app: AppHandle) -> Result<(), String> {
    let Some(main_window) = app.get_webview_window("main") else {
        return Err("Main window not found.".to_string());
    };

    #[cfg(target_os = "macos")]
    let present =
        crate::macos_window::native(&main_window).and_then(crate::macos_window::prepare_show);
    #[cfg(target_os = "macos")]
    if let Err(error) = app.set_activation_policy(tauri::ActivationPolicy::Regular) {
        log::error!("Failed to activate app: {error}");
    }
    let result = main_window
        .show()
        .and_then(|_| main_window.unminimize())
        .and_then(|_| main_window.set_focus());
    #[cfg(target_os = "macos")]
    if let Some(present) = present {
        present(&main_window);
    }
    result.map_err(|error| error.to_string())
}

#[tauri::command]
#[specta::specta]
pub fn get_app_dir_path(app: AppHandle) -> Result<String, String> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to get app data directory: {}", e))?;

    Ok(app_data_dir.to_string_lossy().to_string())
}

#[tauri::command]
#[specta::specta]
pub fn log_frontend_startup(message: String) {
    log::info!("[startup] frontend {}", message);
}

#[tauri::command]
#[specta::specta]
pub fn get_app_language(app: AppHandle) -> String {
    get_settings(&app).app_language
}

#[tauri::command]
#[specta::specta]
pub fn get_app_settings(app: AppHandle) -> Result<AppSettings, String> {
    let mut settings = get_settings(&app);
    match crate::byok_secrets::migrate_plaintext_api_keys(&app, &mut settings) {
        Ok(true) => write_settings(&app, settings.clone()),
        Ok(false) => {}
        Err(error) => log::warn!("Failed to migrate plaintext API keys: {}", error),
    }
    crate::byok_secrets::spawn_legacy_groq_api_key_migration(app.clone(), settings.clone());
    crate::byok_secrets::redact_api_keys_for_renderer(&app, &mut settings);
    Ok(settings)
}

#[tauri::command]
#[specta::specta]
pub fn get_post_process_api_key_statuses(app: AppHandle) -> Result<HashMap<String, bool>, String> {
    let settings = get_settings(&app);
    let provider_ids = settings
        .post_process_providers
        .iter()
        .map(|provider| provider.id.as_str())
        .chain([
            crate::byok_secrets::ELEVENLABS_SECRET_KEY,
            crate::byok_secrets::SONIOX_SECRET_KEY,
            crate::meeting_title::PROVIDER,
        ]);
    Ok(provider_ids
        .map(|provider_id| {
            let has_key = crate::byok_secrets::load_provider_api_key(&app, &settings, provider_id)
                .map(|value| value.is_some())
                .unwrap_or(false);
            (provider_id.to_string(), has_key)
        })
        .collect())
}

#[tauri::command]
#[specta::specta]
pub fn get_default_settings() -> Result<AppSettings, String> {
    Ok(crate::settings::get_default_settings())
}

#[tauri::command]
#[specta::specta]
pub fn complete_onboarding(app: AppHandle) -> Result<(), String> {
    use crate::managers::model::{ModelManager, COHERE_MODEL_ID};
    let cohere_ready = app
        .state::<std::sync::Arc<ModelManager>>()
        .get_model_info(COHERE_MODEL_ID)
        .is_some_and(|model| model.is_recommended && model.is_downloaded);
    crate::settings::update_settings(&app, |settings| {
        crate::settings::finish_onboarding(settings, cohere_ready);
    })
}

#[tauri::command]
#[specta::specta]
pub fn change_byok_enabled_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mut settings = get_settings(&app);
    if enabled {
        let has_secret = crate::byok_secrets::load_groq_api_key(&app, &settings)
            .map_err(|error| format!("Failed to load Groq BYOK key: {}", error))?
            .map(|key| !key.trim().is_empty())
            .unwrap_or(false);
        if !has_secret {
            return Err("Save a Groq BYOK key before enabling BYOK.".to_string());
        }
        if !matches!(settings.byok_validation_state, ByokValidationState::Valid) {
            return Err("Validate the Groq BYOK key before enabling BYOK.".to_string());
        }
    }
    settings.byok_enabled = enabled;
    write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn validate_byok_groq_key(
    app: AppHandle,
) -> Result<crate::access::InstallAccessSnapshot, String> {
    let mut settings = get_settings(&app);
    let key = crate::byok_secrets::load_groq_api_key(&app, &settings)
        .map_err(|error| format!("Failed to load Groq BYOK key: {}", error))?
        .ok_or_else(|| "Groq BYOK key is missing.".to_string())?;

    let provider = settings
        .post_process_provider("groq")
        .cloned()
        .ok_or_else(|| "Groq provider is not configured.".to_string())?;

    match crate::llm_client::fetch_models(&provider, key).await {
        Ok(_) => {
            settings.byok_validation_state = ByokValidationState::Valid;
            settings.byok_enabled = true;
            write_settings(&app, settings);
            access::get_install_access_snapshot(app)
        }
        Err(error) => {
            settings.byok_validation_state = ByokValidationState::Invalid;
            settings.byok_enabled = false;
            write_settings(&app, settings);
            Err(format!("Groq BYOK validation failed: {}", error))
        }
    }
}

#[tauri::command]
#[specta::specta]
pub fn get_log_dir_path(app: AppHandle) -> Result<String, String> {
    let log_dir = app
        .path()
        .app_log_dir()
        .map_err(|e| format!("Failed to get log directory: {}", e))?;

    Ok(log_dir.to_string_lossy().to_string())
}

#[specta::specta]
#[tauri::command]
pub fn set_log_level(app: AppHandle, level: LogLevel) -> Result<(), String> {
    let tauri_log_level: tauri_plugin_log::LogLevel = level.into();
    let log_level: log::Level = tauri_log_level.into();
    // Update the file log level atomic so the filter picks up the new level
    crate::FILE_LOG_LEVEL.store(
        log_level.to_level_filter() as u8,
        std::sync::atomic::Ordering::Relaxed,
    );

    let mut settings = get_settings(&app);
    settings.log_level = level;
    write_settings(&app, settings);

    Ok(())
}

#[specta::specta]
#[tauri::command]
pub fn open_recordings_folder(app: AppHandle) -> Result<(), String> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to get app data directory: {}", e))?;

    let recordings_dir = app_data_dir.join("recordings");

    let path = recordings_dir.to_string_lossy().as_ref().to_string();
    app.opener()
        .open_path(path, None::<String>)
        .map_err(|e| format!("Failed to open recordings folder: {}", e))?;

    Ok(())
}

#[specta::specta]
#[tauri::command]
pub fn open_log_dir(app: AppHandle) -> Result<(), String> {
    let log_dir = app
        .path()
        .app_log_dir()
        .map_err(|e| format!("Failed to get log directory: {}", e))?;

    let path = log_dir.to_string_lossy().as_ref().to_string();
    app.opener()
        .open_path(path, None::<String>)
        .map_err(|e| format!("Failed to open log directory: {}", e))?;

    Ok(())
}

#[specta::specta]
#[tauri::command]
pub fn open_app_data_dir(app: AppHandle) -> Result<(), String> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to get app data directory: {}", e))?;

    let path = app_data_dir.to_string_lossy().as_ref().to_string();
    app.opener()
        .open_path(path, None::<String>)
        .map_err(|e| format!("Failed to open app data directory: {}", e))?;

    Ok(())
}

/// Check if Apple Intelligence is available on this device.
/// Called by the frontend when the user selects Apple Intelligence provider.
#[specta::specta]
#[tauri::command]
pub fn check_apple_intelligence_available() -> bool {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        crate::apple_intelligence::check_apple_intelligence_availability()
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        false
    }
}

fn initialize_enigo(app: &AppHandle) -> Result<(), String> {
    use crate::input::EnigoState;

    // Check if already initialized
    if app.try_state::<EnigoState>().is_some() {
        log::debug!("Enigo already initialized");
        return Ok(());
    }

    // Try to initialize
    match EnigoState::new() {
        Ok(enigo_state) => {
            app.manage(enigo_state);
            log::info!("Enigo initialized successfully after permission grant");
            Ok(())
        }
        Err(e) => {
            if cfg!(target_os = "macos") {
                log::warn!(
                    "Failed to initialize Enigo: {} (accessibility permissions may not be granted)",
                    e
                );
            } else {
                log::warn!("Failed to initialize Enigo: {}", e);
            }
            Err(format!("Failed to initialize input system: {}", e))
        }
    }
}

/// Marker state to track if shortcuts have been initialized.
pub struct ShortcutsInitialized;

#[specta::specta]
#[tauri::command]
pub async fn initialize_input(app: AppHandle) -> Result<(), String> {
    let started = std::time::Instant::now();
    if !get_settings(&app).onboarding_completed {
        return Err("Onboarding is incomplete".into());
    }
    // Check again at registration. Either grant can change while onboarding saves.
    #[cfg(target_os = "macos")]
    if !tauri_plugin_macos_permissions::check_accessibility_permission().await
        || !tauri_plugin_macos_permissions::check_microphone_permission().await
    {
        return Err("Input permissions are missing".into());
    }
    // The OS checks are synchronous inside the plugin's async functions.
    // Reject a late result before it can enable a hidden, timed-out launch.
    if started.elapsed() > std::time::Duration::from_millis(1500) {
        return Err("Input permission check timed out".into());
    }
    start_input(&app)
}

// The isolated release smoke also starts input here, before its webview loads.
pub(super) fn start_input(app: &AppHandle) -> Result<(), String> {
    static STARTING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = STARTING.lock().map_err(|_| "Input initialization failed")?;
    if app.try_state::<ShortcutsInitialized>().is_some() {
        return Ok(());
    }
    initialize_enigo(app)?;
    crate::shortcut::init_shortcuts(app)?;
    app.manage(ShortcutsInitialized);
    // The monitor checks immediately and opens a warm stream only in always-on mode.
    app.state::<std::sync::Arc<crate::managers::audio::AudioRecordingManager>>()
        .start_recovery_monitor();
    log::info!("Shortcuts initialized successfully");
    Ok(())
}
