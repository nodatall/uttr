#[cfg(target_os = "macos")]
mod macos;

use crate::managers::history::{HistoryEntry, HistoryManager};
use crate::settings;
use crate::tray_i18n::get_tray_translations;
use log::{error, info, warn};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconEvent};
use tauri::{AppHandle, Manager, Theme};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TrayIconState {
    Idle,
    Recording,
    Transcribing,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AppTheme {
    Dark,
    Light,
    Colored, // Colored theme for Linux
}

/// Gets the current app theme, with Linux defaulting to Colored theme
pub fn get_current_theme(app: &AppHandle) -> AppTheme {
    if cfg!(target_os = "linux") {
        // On Linux, always use the colored theme
        AppTheme::Colored
    } else {
        // On other platforms, map system theme to our app theme
        if let Some(main_window) = app.get_webview_window("main") {
            match main_window.theme().unwrap_or(Theme::Dark) {
                Theme::Light => AppTheme::Light,
                Theme::Dark => AppTheme::Dark,
                _ => AppTheme::Dark, // Default fallback
            }
        } else {
            AppTheme::Dark
        }
    }
}

/// Gets the appropriate icon path for the given theme and state
pub fn get_icon_path(theme: AppTheme, state: TrayIconState) -> &'static str {
    match (theme, state) {
        // Dark theme uses light icons
        (AppTheme::Dark, TrayIconState::Idle) => "resources/tray_idle.png",
        (AppTheme::Dark, TrayIconState::Recording) => "resources/tray_recording.png",
        (AppTheme::Dark, TrayIconState::Transcribing) => "resources/tray_transcribing.png",
        // Light theme uses dark icons
        (AppTheme::Light, TrayIconState::Idle) => "resources/tray_idle_dark.png",
        (AppTheme::Light, TrayIconState::Recording) => "resources/tray_recording_dark.png",
        (AppTheme::Light, TrayIconState::Transcribing) => "resources/tray_transcribing_dark.png",
        // Colored theme uses colored status icons (for Linux)
        (AppTheme::Colored, TrayIconState::Idle) => "resources/tray_idle.png",
        (AppTheme::Colored, TrayIconState::Recording) => "resources/recording.png",
        (AppTheme::Colored, TrayIconState::Transcribing) => "resources/transcribing.png",
    }
}

#[derive(PartialEq)]
struct MenuKey {
    theme: AppTheme,
    locale: String,
    model: String,
    shortcut: Option<String>,
    updates: bool,
}

#[derive(Default)]
struct TrayCache {
    icons: HashMap<&'static str, Image<'static>>,
    current_icon: Option<&'static str>,
    key: Option<MenuKey>,
    menus: [Option<Menu<tauri::Wry>>; 2],
    current_menu: Option<usize>,
}

struct TrayState {
    requested: Mutex<TrayIconState>,
    cache: Mutex<TrayCache>,
}

fn menu_index(state: TrayIconState) -> usize {
    usize::from(state != TrayIconState::Idle)
}

impl TrayCache {
    fn update_key(&mut self, key: MenuKey) {
        if self.key.as_ref() != Some(&key) {
            self.menus = [None, None];
            self.current_menu = None;
            self.key = Some(key);
        }
    }

    fn icon(&mut self, app: &AppHandle, path: &'static str) -> Image<'static> {
        self.icons
            .entry(path)
            .or_insert_with(|| {
                Image::from_path(
                    app.path()
                        .resolve(path, tauri::path::BaseDirectory::Resource)
                        .expect("failed to resolve tray icon"),
                )
                .expect("failed to decode tray icon")
            })
            .clone()
    }
}

pub fn initialize_tray_icon(app: &AppHandle) -> Image<'static> {
    let state = TrayIconState::Idle;
    let path = get_icon_path(get_current_theme(app), state);
    let mut cache = TrayCache::default();
    let icon = cache.icon(app, path);
    cache.current_icon = Some(path);
    app.manage(TrayState {
        requested: Mutex::new(state),
        cache: Mutex::new(cache),
    });
    icon
}

pub fn handle_click(tray: &TrayIcon, event: TrayIconEvent) {
    if let TrayIconEvent::Click {
        button,
        button_state,
        ..
    } = event
    {
        match (button, button_state) {
            (MouseButton::Left, MouseButtonState::Up) => {
                crate::toggle_tray_window(tray.app_handle())
            }
            #[cfg(target_os = "macos")]
            (MouseButton::Right, MouseButtonState::Down) => show_menu(tray.app_handle()),
            _ => {}
        }
    }
}

#[cfg(target_os = "macos")]
pub fn connect_status_button(tray: &TrayIcon) {
    let app = tray.app_handle().clone();
    if let Err(e) = tray.with_inner_tray_icon(move |icon| {
        if let Some(item) = icon.ns_status_item() {
            // Showing a hidden tray recreates its status button mid-recording.
            let requested = *app.state::<TrayState>().requested.lock().unwrap();
            macos::set_pulse(&item, requested);
            macos::bind(&item, move |action| match action {
                macos::Action::Toggle => crate::toggle_tray_window(&app),
                macos::Action::Menu => show_menu(&app),
            });
        }
    }) {
        error!("Failed to connect the macOS tray button: {e}");
    }
}

#[cfg(target_os = "macos")]
fn show_menu(app: &AppHandle) {
    log::debug!("Tray secondary click requested the menu");
    let state = app.state::<TrayState>();
    // AppKit runs a nested event loop while tracking a menu. Release the cache first.
    let menu = {
        let cache = state.cache.lock().unwrap();
        cache.current_menu.and_then(|i| cache.menus[i].clone())
    };
    if let (Some(menu), Some(window)) = (menu, app.get_webview_window("main")) {
        if let Err(e) = window.popup_menu(&menu) {
            error!("Failed to open tray menu: {e}");
        }
    }
    // tray-icon highlights the button on right mouse down without clearing it on release.
    let _ = app.state::<TrayIcon>().with_inner_tray_icon(|icon| {
        if let (Some(item), Some(mtm)) = (
            icon.ns_status_item(),
            tauri_nspanel::objc2::MainThreadMarker::new(),
        ) {
            if let Some(button) = item.button(mtm) {
                button.highlight(false);
            }
        }
    });
}

pub fn change_tray_icon(app: &AppHandle, icon: TrayIconState) {
    *app.state::<TrayState>().requested.lock().unwrap() = icon;
    render_tray(app, false);
}

pub fn refresh_tray(app: &AppHandle) {
    render_tray(app, true);
}

fn render_tray(app: &AppHandle, refresh_settings: bool) {
    // Read the latest requested state on the UI thread. Settings and theme
    // refreshes must never replace an active Cancel menu with the idle menu.
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(tray) = handle.try_state::<TrayIcon>() else {
            return;
        };
        let state = handle.state::<TrayState>();
        let requested = *state.requested.lock().unwrap();
        // Keep all native calls (including menu destruction) outside locks.
        let mut cache = std::mem::take(&mut *state.cache.lock().unwrap());
        let theme = get_current_theme(&handle);
        let path = get_icon_path(theme, requested);
        if cache.current_icon != Some(path)
            && tray.set_icon(Some(cache.icon(&handle, path))).is_ok()
        {
            cache.current_icon = Some(path);
            #[cfg(target_os = "macos")]
            if let Err(e) = tray.with_inner_tray_icon(move |icon| {
                if let Some(item) = icon.ns_status_item() {
                    macos::set_pulse(&item, requested);
                }
            }) {
                warn!("Failed to update tray animation: {e}");
            }
        }

        if refresh_settings || cache.key.as_ref().is_none_or(|key| key.theme != theme) {
            let settings = settings::get_settings(&handle);
            cache.update_key(MenuKey {
                theme,
                model: settings.dictation_model_id().to_owned(),
                locale: settings.app_language,
                shortcut: settings
                    .bindings
                    .get("copy_last_transcript")
                    .map(|b| b.current_binding.clone()),
                updates: settings.update_checks_enabled,
            });
        }
        let index = menu_index(requested);
        if cache.current_menu != Some(index) {
            let menu = cache.menus[index]
                .get_or_insert_with(|| build_menu(&handle, requested, cache.key.as_ref().unwrap()));
            // A menu attached to NSStatusItem can consume both mouse buttons
            // before tray-icon sees the event. Only pop it up on right-click.
            if cfg!(target_os = "macos") || tray.set_menu(Some(menu.clone())).is_ok() {
                cache.current_menu = Some(index);
            }
        }
        let old = std::mem::replace(&mut *state.cache.lock().unwrap(), cache);
        drop(old);
    });
}

fn build_menu(app: &AppHandle, state: TrayIconState, key: &MenuKey) -> Menu<tauri::Wry> {
    let locale = &key.locale;
    let strings = get_tray_translations(Some(locale.to_string()));
    let settings_label = "Open Uttr";

    // Platform-specific accelerators
    #[cfg(target_os = "macos")]
    let (settings_accelerator, quit_accelerator) = (Some("Cmd+,"), Some("Cmd+Q"));
    #[cfg(not(target_os = "macos"))]
    let (settings_accelerator, quit_accelerator) = (Some("Ctrl+,"), Some("Ctrl+Q"));
    let copy_last_transcript_shortcut = key.shortcut.as_deref().map(tray_shortcut_display);

    // Create common menu items
    let version_label = if cfg!(debug_assertions) {
        format!("Uttr v{} (Dev)", env!("CARGO_PKG_VERSION"))
    } else {
        format!("Uttr v{}", env!("CARGO_PKG_VERSION"))
    };
    let version_i = MenuItem::with_id(app, "version", &version_label, false, None::<&str>)
        .expect("failed to create version item");
    let settings_i = MenuItem::with_id(app, "settings", settings_label, true, settings_accelerator)
        .expect("failed to create settings item");
    let check_updates_i = MenuItem::with_id(
        app,
        "check_updates",
        &strings.check_updates,
        key.updates,
        None::<&str>,
    )
    .expect("failed to create check updates item");
    let copy_last_transcript_label = copy_last_transcript_shortcut.as_ref().map_or_else(
        || strings.copy_last_transcript.clone(),
        |shortcut| {
            if shortcut.show_in_label {
                format!("{} ({})", strings.copy_last_transcript, shortcut.display)
            } else {
                strings.copy_last_transcript.clone()
            }
        },
    );
    let copy_last_transcript_i = MenuItem::with_id(
        app,
        "copy_last_transcript",
        &copy_last_transcript_label,
        true,
        copy_last_transcript_shortcut
            .as_ref()
            .and_then(|shortcut| shortcut.accelerator.as_deref()),
    )
    .expect("failed to create copy last transcript item");
    let quit_i = MenuItem::with_id(app, "quit", &strings.quit, true, quit_accelerator)
        .expect("failed to create quit item");
    let separator = || PredefinedMenuItem::separator(app).expect("failed to create separator");

    match state {
        TrayIconState::Recording | TrayIconState::Transcribing => {
            let cancel_i = MenuItem::with_id(app, "cancel", &strings.cancel, true, None::<&str>)
                .expect("failed to create cancel item");
            Menu::with_items(
                app,
                &[
                    &version_i,
                    &separator(),
                    &cancel_i,
                    &separator(),
                    &copy_last_transcript_i,
                    &separator(),
                    &settings_i,
                    &check_updates_i,
                    &separator(),
                    &quit_i,
                ],
            )
            .expect("failed to create menu")
        }
        TrayIconState::Idle => Menu::with_items(
            app,
            &[
                &version_i,
                &separator(),
                &copy_last_transcript_i,
                &settings_i,
                &check_updates_i,
                &separator(),
                &quit_i,
            ],
        )
        .expect("failed to create menu"),
    }
}

pub(crate) fn last_transcript_text(entry: &HistoryEntry) -> Option<&str> {
    let text = entry
        .post_processed_text
        .as_deref()
        .filter(|_| entry.recording_source != "full_system_audio")
        .unwrap_or(&entry.transcription_text);
    (!text.trim().is_empty()).then_some(text)
}

pub fn set_tray_visibility(app: &AppHandle, visible: bool) {
    let tray = app.state::<TrayIcon>();
    if let Err(e) = tray.set_visible(visible) {
        error!("Failed to set tray visibility: {}", e);
    } else {
        #[cfg(target_os = "macos")]
        if visible {
            connect_status_button(&tray);
        }
        info!("Tray visibility set to: {}", visible);
    }
}

pub fn copy_last_transcript(app: &AppHandle) {
    let history_manager = app.state::<Arc<HistoryManager>>();
    let entry = match history_manager.get_latest_entry() {
        Ok(Some(entry)) => entry,
        Ok(None) => {
            warn!("No transcription history entries available for tray copy.");
            return;
        }
        Err(err) => {
            error!("Failed to fetch last transcription entry: {}", err);
            return;
        }
    };
    // An audio-only recovery row must never trigger paste or auto-submit.
    let Some(text) = last_transcript_text(&entry) else {
        return;
    };
    let text_for_paste = text.to_owned();
    let app_handle = app.clone();

    if let Err(err) = app.run_on_main_thread(move || {
        if let Err(paste_err) = crate::utils::paste(text_for_paste.clone(), app_handle.clone()) {
            error!("Failed to paste last transcript: {}", paste_err);
            if let Err(copy_err) =
                crate::clipboard::copy_text_for_manual_paste(&text_for_paste, &app_handle)
            {
                error!(
                    "Failed to copy last transcript to clipboard after paste error: {}",
                    copy_err
                );
            }
        } else {
            info!("Pasted last transcript.");
        }
    }) {
        error!(
            "Failed to schedule last transcript paste on main thread: {:?}",
            err
        );
        if let Err(copy_err) = crate::clipboard::copy_text_for_manual_paste(text, app) {
            error!(
                "Failed to copy last transcript to clipboard after scheduling error: {}",
                copy_err
            );
        }
    }
}

struct TrayShortcutDisplay {
    display: String,
    accelerator: Option<String>,
    show_in_label: bool,
}

fn tray_shortcut_display(binding: &str) -> TrayShortcutDisplay {
    let parts: Vec<String> = binding
        .split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| match part.to_ascii_lowercase().as_str() {
            "command" | "cmd" => "Cmd".to_string(),
            "option" | "alt" => "Alt".to_string(),
            "ctrl" | "control" => "Ctrl".to_string(),
            "shift" => "Shift".to_string(),
            "super" | "win" | "windows" | "meta" => "Super".to_string(),
            "fn" => "Fn".to_string(),
            "escape" | "esc" => "Esc".to_string(),
            "space" => "Space".to_string(),
            other if other.len() == 1 => other.to_ascii_uppercase(),
            other => {
                let mut chars = other.chars();
                match chars.next() {
                    Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
                    None => String::new(),
                }
            }
        })
        .collect();

    let has_non_modifier = binding.split('+').map(str::trim).any(|part| {
        !matches!(
            part.to_ascii_lowercase().as_str(),
            "command"
                | "cmd"
                | "option"
                | "alt"
                | "ctrl"
                | "control"
                | "shift"
                | "super"
                | "win"
                | "windows"
                | "meta"
                | "fn"
        )
    });

    let display = if parts.is_empty() {
        binding.to_string()
    } else {
        parts.join("+")
    };

    TrayShortcutDisplay {
        display: display.clone(),
        accelerator: has_non_modifier.then_some(display),
        show_in_label: !has_non_modifier,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_menu_survives_stop_and_invalidates_when_configuration_changes() {
        let key = || MenuKey {
            theme: AppTheme::Dark,
            locale: "en".into(),
            model: "small".into(),
            shortcut: None,
            updates: true,
        };
        let mut cache = TrayCache::default();
        cache.update_key(key());
        cache.current_menu = Some(menu_index(TrayIconState::Recording));
        cache.update_key(key());
        assert_eq!(
            cache.current_menu,
            Some(menu_index(TrayIconState::Transcribing))
        );
        assert_ne!(cache.current_menu, Some(menu_index(TrayIconState::Idle)));
        for changed in [
            MenuKey {
                theme: AppTheme::Light,
                ..key()
            },
            MenuKey {
                locale: "fr".into(),
                ..key()
            },
            MenuKey {
                shortcut: Some("cmd+c".into()),
                ..key()
            },
            MenuKey {
                model: "large".into(),
                ..key()
            },
            MenuKey {
                updates: false,
                ..key()
            },
        ] {
            cache.update_key(key());
            cache.current_menu = Some(menu_index(TrayIconState::Recording));
            cache.update_key(changed);
            assert_eq!(cache.current_menu, None);
        }
    }

    #[test]
    fn empty_fallback_cannot_be_pasted_by_copy_last() {
        let mut entry = HistoryEntry {
            id: 1,
            file_name: "sample.wav".into(),
            timestamp: 0,
            saved: false,
            title: String::new(),
            transcription_text: String::new(),
            post_processed_text: None,
            post_process_prompt: None,
            recording_source: "dictation".into(),
            meeting: None,
            video_path: None,
        };
        assert_eq!(last_transcript_text(&entry), None);
        entry.transcription_text = "test".into();
        assert_eq!(last_transcript_text(&entry), Some("test"));
        entry.post_processed_text = Some("Test.".into());
        assert_eq!(last_transcript_text(&entry), Some("Test."));
        entry.recording_source = "full_system_audio".into();
        entry.post_processed_text = Some("Recording summary".into());
        assert_eq!(last_transcript_text(&entry), Some("test"));
    }

    #[test]
    fn maps_copy_last_transcript_binding_to_tray_accelerator() {
        let modifier_only = tray_shortcut_display("command+fn");
        assert_eq!(modifier_only.display, "Cmd+Fn");
        assert_eq!(modifier_only.accelerator, None);
        assert!(modifier_only.show_in_label);

        let normal = tray_shortcut_display("ctrl+alt+c");
        assert_eq!(normal.display, "Ctrl+Alt+C");
        assert_eq!(normal.accelerator, Some("Ctrl+Alt+C".to_string()));
        assert!(!normal.show_in_label);
    }
}
