mod access;
mod actions;
mod app_context;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod apple_intelligence;
mod audio_feedback;
pub mod audio_toolkit;
mod byok_secrets;
mod clipboard;
mod commands;
mod diagnostics;
mod dictation_fallback;
pub mod full_system_audio_bridge;
mod groq_client;
mod helpers;
mod input;
mod llm_client;
#[cfg(target_os = "macos")]
mod macos_window;
mod managers;
mod meeting_displays;
mod meeting_feed;
mod meeting_title;
mod overlay;
mod scribe_live;
mod settings;
mod shortcut;
mod signal_handle;
mod summary_client;
mod transcription_coordinator;
mod tray;
mod tray_i18n;
mod utils;
use specta_typescript::{BigIntExportBehavior, Typescript};
use tauri_specta::{collect_commands, Builder};

use env_filter::Builder as EnvFilterBuilder;
use managers::audio::AudioRecordingManager;
use managers::full_system_audio::FullSystemAudioSessionManager;
use managers::history::HistoryManager;
use managers::model::ModelManager;
use managers::transcription::TranscriptionManager;
#[cfg(unix)]
use signal_hook::consts::SIGUSR2;
#[cfg(unix)]
use signal_hook::iterator::Signals;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
pub use transcription_coordinator::TranscriptionCoordinator;

use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Listener, Manager, RunEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_log::{Builder as LogBuilder, RotationStrategy, Target, TargetKind};

use crate::settings::get_settings;

// Global atomic to store the file log level filter
// We use u8 to store the log::LevelFilter as a number
pub static FILE_LOG_LEVEL: AtomicU8 = AtomicU8::new(log::LevelFilter::Debug as u8);

fn level_filter_from_u8(value: u8) -> log::LevelFilter {
    match value {
        0 => log::LevelFilter::Off,
        1 => log::LevelFilter::Error,
        2 => log::LevelFilter::Warn,
        3 => log::LevelFilter::Info,
        4 => log::LevelFilter::Debug,
        5 => log::LevelFilter::Trace,
        _ => log::LevelFilter::Trace,
    }
}

fn build_console_filter() -> env_filter::Filter {
    let mut builder = EnvFilterBuilder::new();

    match std::env::var("RUST_LOG") {
        Ok(spec) if !spec.trim().is_empty() => {
            if let Err(err) = builder.try_parse(&spec) {
                log::warn!(
                    "Ignoring invalid RUST_LOG value '{}': {}. Falling back to info-level console logging",
                    spec,
                    err
                );
                builder.filter_level(log::LevelFilter::Info);
            }
        }
        _ => {
            builder.filter_level(log::LevelFilter::Info);
        }
    }

    builder.build()
}

fn should_log_record(metadata: &log::Metadata<'_>) -> bool {
    // WebSocket wire logs include credentials and speech. Enigo logs typed text.
    !matches!(
        metadata.target().split("::").next(),
        Some("tungstenite" | "tokio_tungstenite" | "enigo")
    )
}

#[cfg(test)]
#[test]
fn dependency_logs_cannot_record_dictation_content() {
    for level in [log::Level::Debug, log::Level::Trace] {
        for (target, allowed) in [
            ("tungstenite::handshake::client", false),
            ("tokio_tungstenite", false),
            ("enigo::macos::macos_impl", false),
            ("handy_app_lib::actions", true),
        ] {
            let metadata = log::Metadata::builder().level(level).target(target).build();
            assert_eq!(should_log_record(&metadata), allowed, "{level} {target}");
        }
    }
}

fn should_write_file_log(metadata: &log::Metadata<'_>) -> bool {
    let file_level = FILE_LOG_LEVEL.load(Ordering::Relaxed);
    if metadata.level() > level_filter_from_u8(file_level) {
        return false;
    }

    // The updater logs the full release manifest at debug level. That can make
    // app startup feel sticky when update checks run with debug file logging.
    if metadata.target().starts_with("tauri_plugin_updater") && metadata.level() > log::Level::Info
    {
        return false;
    }

    true
}

fn show_tray_settings(app: &AppHandle) {
    log::debug!("Tray requested Settings");
    // Route before revealing the window. Ordinary focus changes keep the current page.
    if let Err(e) = app.emit_to("main", "show-settings", ()) {
        log::error!("Failed to request Settings from the tray: {}", e);
    }
    show_main_window(app);
}

#[derive(Clone, Copy, Debug)]
struct TrayWindowState {
    visible: bool,
    focused: bool,
    minimized: bool,
    closing: bool,
    on_current_desktop: bool,
}

impl TrayWindowState {
    fn should_dismiss(self) -> bool {
        self.visible && self.focused && !self.minimized && !self.closing && self.on_current_desktop
    }
}

fn toggle_tray_window(app: &AppHandle) {
    handle_tray_window(app, true);
}

fn handle_tray_window(app: &AppHandle, toggle: bool) {
    let Some(window) = app.get_webview_window("main") else {
        log::error!("Main window not found.");
        return;
    };
    #[cfg(target_os = "macos")]
    let (closing, on_current_desktop) = (
        macos_window::is_closing(),
        macos_window::native(&window).is_some_and(|native| {
            !macos_window::move_to_tray_display(&native) && native.isOnActiveSpace()
        }),
    );
    #[cfg(not(target_os = "macos"))]
    let (closing, on_current_desktop) = (false, true);
    // is_visible() includes windows covered by another app. A primary
    // click should bring a background window forward before it can close it.
    let state = TrayWindowState {
        visible: window.is_visible().unwrap_or(false),
        focused: window.is_focused().unwrap_or(false),
        minimized: window.is_minimized().unwrap_or(false),
        closing,
        on_current_desktop,
    };
    let dismiss = toggle && state.should_dismiss();
    log::debug!("Tray window: {state:?}, toggle={toggle}, dismiss={dismiss}");
    if dismiss {
        // Share CloseRequested with Escape and the native close button.
        if let Err(e) = window.close() {
            log::error!("Failed to close Uttr from the tray: {e}");
        }
    } else {
        show_tray_settings(app);
    }
}

fn dismiss_main_window(window: &tauri::Window) {
    let app = window.app_handle();
    let quit = !get_settings(app).show_tray_icon;
    let main = window.clone();
    let finish = move || {
        if quit {
            main.app_handle().exit(0);
            return;
        }
        if let Err(e) = main.hide() {
            log::error!("Failed to hide main window: {e}");
            return;
        }
        #[cfg(target_os = "macos")]
        if let Err(e) = main
            .app_handle()
            .set_activation_policy(tauri::ActivationPolicy::Accessory)
        {
            log::error!("Failed to set activation policy to Accessory: {e}");
        }
    };
    #[cfg(target_os = "macos")]
    if let Some(native) = app
        .get_webview_window("main")
        .as_ref()
        .and_then(macos_window::native)
    {
        return macos_window::dismiss(native, finish);
    }
    finish();
}

fn show_main_window(app: &AppHandle) {
    if let Err(error) = commands::show_main_window(app.clone()) {
        log::error!("Failed to open Uttr: {error}");
    }
}

fn initialize_core_logic(app_handle: &AppHandle) {
    // Input and the always-on microphone wait for confirmed onboarding.
    // Initialize the managers
    let recording_manager = Arc::new(
        AudioRecordingManager::new(app_handle).expect("Failed to initialize recording manager"),
    );
    let full_system_audio_manager = Arc::new(FullSystemAudioSessionManager::new(
        recording_manager.clone(),
    ));
    let model_manager =
        Arc::new(ModelManager::new(app_handle).expect("Failed to initialize model manager"));
    let transcription_manager = Arc::new(
        TranscriptionManager::new(app_handle, model_manager.clone())
            .expect("Failed to initialize transcription manager"),
    );
    let history_manager =
        Arc::new(HistoryManager::new(app_handle).expect("Failed to initialize history manager"));

    // Add managers to Tauri's managed state
    app_handle.manage(recording_manager.clone());
    app_handle.manage(full_system_audio_manager.clone());
    app_handle.manage(model_manager.clone());
    app_handle.manage(transcription_manager.clone());
    app_handle.manage(history_manager.clone());

    app_handle.listen("meeting-wave-active", |event| {
        overlay::set_meeting_wave_active(event.payload() == "true");
    });
    full_system_audio_bridge::set_live_level_callback({
        let app_handle = app_handle.clone();
        move |levels| {
            utils::emit_levels(
                &app_handle,
                audio_toolkit::audio::Waveform::Meeting,
                &levels,
            );
        }
    });

    #[cfg(unix)]
    if signal_handle::signal_toggle_enabled() {
        let signals = Signals::new(&[SIGUSR2]).unwrap();
        signal_handle::setup_signal_handler(app_handle.clone(), signals);
        log::info!(
            "SIGUSR2 transcription toggle enabled via {}",
            signal_handle::SIGUSR2_TRANSCRIPTION_ENV
        );
    } else {
        log::debug!(
            "SIGUSR2 transcription toggle disabled; set {}=1 to enable",
            signal_handle::SIGUSR2_TRANSCRIPTION_ENV
        );
    }

    // Apply macOS Accessory policy if starting hidden
    #[cfg(target_os = "macos")]
    {
        let settings = settings::get_settings(app_handle);
        if settings.start_hidden {
            let _ = app_handle.set_activation_policy(tauri::ActivationPolicy::Accessory);
        }
    }
    let tray = TrayIconBuilder::new()
        .icon(tray::initialize_tray_icon(app_handle))
        .show_menu_on_left_click(false)
        .icon_as_template(false)
        .on_tray_icon_event(tray::handle_click)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "settings" => handle_tray_window(app, false),
            "check_updates" => {
                let settings = settings::get_settings(app);
                if settings.update_checks_enabled {
                    show_main_window(app);
                    let _ = app.emit("check-for-updates", ());
                }
            }
            "copy_last_transcript" => {
                tray::copy_last_transcript(app);
            }
            "unload_model" => {
                let transcription_manager = app.state::<Arc<TranscriptionManager>>();
                if !transcription_manager.is_model_loaded() {
                    log::warn!("No model is currently loaded.");
                    return;
                }
                match transcription_manager.unload_model() {
                    Ok(()) => log::info!("Model unloaded via tray."),
                    Err(e) => log::error!("Failed to unload model via tray: {}", e),
                }
            }
            "cancel" => {
                use crate::utils::cancel_current_operation;

                // Use centralized cancellation that handles all operations
                cancel_current_operation(app);
            }
            "quit" => {
                app.exit(0);
            }
            _ => {}
        })
        .build(app_handle)
        .unwrap();
    #[cfg(target_os = "macos")]
    tray::connect_status_button(&tray);
    app_handle.manage(tray);

    // Initialize tray menu with idle state
    tray::refresh_tray(app_handle);

    // Apply show_tray_icon setting
    let settings = settings::get_settings(app_handle);
    if !settings.show_tray_icon {
        tray::set_tray_visibility(app_handle, false);
    }

    // Refresh tray menu when model state changes
    let app_handle_for_listener = app_handle.clone();
    app_handle.listen("model-state-changed", move |_| {
        tray::refresh_tray(&app_handle_for_listener);
    });

    // Get the autostart manager and configure based on user setting
    let autostart_manager = app_handle.autolaunch();
    let settings = settings::get_settings(&app_handle);

    if settings.autostart_enabled {
        // Enable autostart if user has opted in
        if let Err(error) = autostart_manager.enable() {
            log::warn!("Failed to apply enabled autostart setting: {}", error);
        }
    } else {
        // Disable autostart if user has opted out
        if let Err(error) = autostart_manager.disable() {
            log::warn!("Failed to apply disabled autostart setting: {}", error);
        }
    }

    // Create the recording overlay window (hidden by default)
    utils::create_recording_overlay(app_handle);
}

fn release_smoke_enabled() -> bool {
    std::env::var("UTTR_RELEASE_SMOKE")
        .map(|value| value == "1")
        .unwrap_or(false)
}

// Long fixture runs must be able to verify History without typing into
// whichever window is active at Stop. macOS forces the normal paste method.
struct HistoryOnlySmoke;

fn initialize_release_smoke_input(app_handle: &AppHandle) {
    if !release_smoke_enabled() {
        return;
    }

    if std::env::var("UTTR_RELEASE_SMOKE_HISTORY_ONLY").as_deref() == Ok("1") {
        app_handle.manage(HistoryOnlySmoke);
        log::info!("Release smoke history-only mode active");
    }

    log::info!("Release smoke initializing input from backend");

    if let Err(err) = commands::start_input(app_handle) {
        log::warn!("Release smoke failed to initialize input: {}", err);
    }
}

#[tauri::command]
#[specta::specta]
fn trigger_update_check(app: AppHandle) -> Result<(), String> {
    let settings = settings::get_settings(&app);
    if !settings.update_checks_enabled {
        return Ok(());
    }
    app.emit("check-for-updates", ())
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Parse console logging directives from RUST_LOG, falling back to info-level logging
    // when the variable is unset
    let console_filter = build_console_filter();

    let specta_builder = Builder::<tauri::Wry>::new().commands(collect_commands![
        shortcut::change_binding,
        shortcut::reset_binding,
        shortcut::change_ptt_setting,
        shortcut::change_audio_feedback_setting,
        shortcut::change_audio_feedback_volume_setting,
        shortcut::change_sound_theme_setting,
        shortcut::change_start_hidden_setting,
        shortcut::change_autostart_setting,
        shortcut::change_translate_to_english_setting,
        shortcut::change_selected_language_setting,
        shortcut::change_overlay_position_setting,
        shortcut::change_debug_mode_setting,
        shortcut::change_word_correction_threshold_setting,
        shortcut::change_paste_method_setting,
        shortcut::get_available_typing_tools,
        shortcut::change_typing_tool_setting,
        shortcut::change_clipboard_handling_setting,
        shortcut::change_auto_submit_setting,
        shortcut::change_auto_submit_key_setting,
        shortcut::change_post_process_enabled_setting,
        shortcut::change_post_process_base_url_setting,
        shortcut::change_post_process_api_key_setting,
        meeting_title::change_codex_enabled_setting,
        shortcut::change_post_process_model_setting,
        shortcut::set_post_process_provider,
        shortcut::fetch_post_process_models,
        shortcut::change_post_process_cleaning_prompt_preset,
        shortcut::update_custom_words,
        shortcut::update_custom_vocabulary_terms,
        shortcut::change_edit_mode_enabled_setting,
        shortcut::suspend_binding,
        shortcut::resume_binding,
        shortcut::change_post_process_timeout_setting,
        shortcut::change_post_process_system_prompt_setting,
        shortcut::change_mute_while_recording_setting,
        shortcut::change_append_trailing_space_setting,
        shortcut::change_app_language_setting,
        shortcut::change_update_checks_setting,
        shortcut::change_keyboard_implementation_setting,
        shortcut::get_keyboard_implementation,
        shortcut::change_show_tray_icon_setting,
        shortcut::handy_keys::start_handy_keys_recording,
        shortcut::handy_keys::stop_handy_keys_recording,
        trigger_update_check,
        commands::cancel_operation,
        commands::dismiss_overlay,
        commands::hide_ask_selection_panel,
        commands::start_ask_selection_panel_drag,
        commands::get_ask_selection_payload,
        commands::ask_selection_follow_up,
        commands::show_main_window,
        commands::get_app_dir_path,
        commands::log_frontend_startup,
        commands::get_app_language,
        commands::get_app_settings,
        commands::get_post_process_api_key_statuses,
        commands::get_default_settings,
        commands::complete_onboarding,
        commands::get_log_dir_path,
        commands::set_log_level,
        commands::open_recordings_folder,
        commands::open_log_dir,
        commands::open_app_data_dir,
        commands::change_byok_enabled_setting,
        commands::validate_byok_groq_key,
        commands::access::bootstrap_install_access,
        commands::access::refresh_install_entitlement,
        commands::access::create_trial_claim,
        commands::access::get_install_access_snapshot,
        commands::access::set_dev_install_access_override,
        commands::check_apple_intelligence_available,
        commands::initialize_input,
        commands::models::get_available_models,
        commands::models::get_model_info,
        commands::models::download_model,
        commands::models::delete_model,
        commands::models::cancel_download,
        commands::models::set_active_model,
        commands::models::get_current_model,
        commands::models::get_transcription_model_status,
        commands::models::is_model_loading,
        commands::models::has_any_models_available,
        commands::models::has_any_models_or_downloads,
        commands::audio::update_microphone_mode,
        commands::audio::get_microphone_mode,
        commands::audio::get_available_microphones,
        commands::audio::set_selected_microphone,
        commands::audio::get_selected_microphone,
        commands::audio::get_available_output_devices,
        commands::audio::set_selected_output_device,
        commands::audio::get_selected_output_device,
        commands::audio::play_test_sound,
        commands::audio::check_custom_sounds,
        commands::audio::get_meeting_displays,
        meeting_displays::set_meeting_display_outline,
        actions::get_meeting_feed_status,
        commands::audio::start_full_system_audio_session,
        commands::audio::stop_full_system_audio_session,
        commands::audio::set_clamshell_microphone,
        commands::audio::get_clamshell_microphone,
        commands::audio::is_recording,
        commands::transcription::set_model_unload_timeout,
        commands::transcription::get_model_load_status,
        commands::transcription::unload_model_manually,
        commands::transcription::clear_file_transcription_history,
        commands::transcription::transcribe_audio_file,
        commands::history::get_dictation_history,
        commands::history::get_meeting_history,
        commands::history::rename_meeting,
        commands::history::get_history_entry,
        commands::history::toggle_history_entry_saved,
        commands::history::get_audio_file_path,
        commands::history::get_meeting_playback,
        commands::history::delete_history_entry,
        commands::history::update_history_limit,
        commands::history::update_recording_retention_period,
        helpers::clamshell::is_laptop,
    ]);

    #[cfg(debug_assertions)] // <- Only export on non-release builds
    specta_builder
        .export(
            Typescript::default().bigint(BigIntExportBehavior::Number),
            "../src/bindings.ts",
        )
        .expect("Failed to export typescript bindings");

    let mut builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            LogBuilder::new()
                .level(log::LevelFilter::Trace)
                .filter(should_log_record)
                .max_file_size(500_000)
                .rotation_strategy(RotationStrategy::KeepOne)
                .clear_targets()
                .targets([
                    // Console output respects RUST_LOG environment variable
                    Target::new(TargetKind::Stdout).filter({
                        let console_filter = console_filter.clone();
                        move |metadata| console_filter.enabled(metadata)
                    }),
                    // File logs respect the user's settings (stored in FILE_LOG_LEVEL atomic)
                    Target::new(TargetKind::LogDir {
                        file_name: Some("uttr".into()),
                    })
                    .filter(should_write_file_log),
                ])
                .build(),
        );

    #[cfg(target_os = "macos")]
    {
        builder = builder.plugin(tauri_nspanel::init());
    }

    let app = builder
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main_window(app);
        }))
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_os::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_macos_permissions::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_store::Builder::default().build())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec![]),
        ))
        .setup(move |app| {
            let app_handle = app.handle().clone();
            let settings = get_settings(&app_handle);
            let tauri_log_level: tauri_plugin_log::LogLevel = settings.log_level.into();
            let file_log_level: log::Level = tauri_log_level.into();
            // Store the file log level in the atomic for the filter to use
            FILE_LOG_LEVEL.store(file_log_level.to_level_filter() as u8, Ordering::Relaxed);
            app.manage(TranscriptionCoordinator::new(app_handle.clone()));

            #[cfg(target_os = "macos")]
            if let Some(main) = app_handle.get_webview_window("main") {
                macos_window::listen_for_frames(&main);
                if let Some(native) = macos_window::native(&main) {
                    macos_window::configure(&native);
                }
            }
            initialize_core_logic(&app_handle);
            initialize_release_smoke_input(&app_handle);

            // Show main window only if not starting hidden
            if !settings.start_hidden {
                show_main_window(&app_handle);
            }

            Ok(())
        })
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::CloseRequested { api, .. } if window.label() == "main" => {
                api.prevent_close();
                dismiss_main_window(window);
            }
            tauri::WindowEvent::ThemeChanged(theme) => {
                log::info!("Theme changed to: {:?}", theme);
                tray::refresh_tray(window.app_handle());
            }
            _ => {}
        })
        .invoke_handler(specta_builder.invoke_handler())
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|app_handle, event| {
        if let RunEvent::Exit = event {
            if let Some(manager) = app_handle.try_state::<Arc<AudioRecordingManager>>() {
                manager.shutdown();
            }
        }
        if let RunEvent::Resumed = event {
            if app_handle
                .try_state::<crate::commands::ShortcutsInitialized>()
                .is_some()
            {
                if let Err(err) = shortcut::refresh_shortcuts(app_handle) {
                    log::warn!("Failed to refresh shortcuts on app resume: {}", err);
                }
            }
        }
    });
}

#[test]
fn tray_only_dismisses_a_foreground_window_on_the_active_desktop() {
    let foreground = TrayWindowState {
        visible: true,
        focused: true,
        minimized: false,
        closing: false,
        on_current_desktop: true,
    };
    // A background window stays ordered in even if another app covers it.
    let behind = TrayWindowState {
        focused: false,
        ..foreground
    };
    assert!(
        !behind.should_dismiss(),
        "first click must bring Uttr forward"
    );
    assert!(
        foreground.should_dismiss(),
        "second click must still close Uttr"
    );
    assert!(!TrayWindowState {
        visible: false,
        ..foreground
    }
    .should_dismiss());
    assert!(!TrayWindowState {
        minimized: true,
        ..foreground
    }
    .should_dismiss());
    assert!(!TrayWindowState {
        closing: true,
        ..foreground
    }
    .should_dismiss());
    assert!(!TrayWindowState {
        on_current_desktop: false,
        ..foreground
    }
    .should_dismiss());
}
