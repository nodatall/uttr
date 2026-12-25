//! Handy-keys based keyboard shortcut implementation
//!
//! This module provides an alternative to Tauri's global-shortcut plugin
//! using the handy-keys library for more control over keyboard events.
//!
//! ## Architecture
//!
//! The implementation uses a dedicated manager thread that owns the `HotkeyManager`:
//!
//! ```text
//! ┌─────────────────┐     commands      ┌──────────────────────┐
//! │   Main Thread   │ ───────────────▶ │   Manager Thread     │
//! │                 │   (via channel)   │                      │
//! │ - register()    │                   │ - owns HotkeyManager │
//! │ - unregister()  │                   │ - polls for events   │
//! └─────────────────┘                   │ - dispatches actions │
//!                                       └──────────────────────┘
//! ```
//!
//! This design ensures thread-safety since `HotkeyManager` is only accessed
//! from a single thread. Commands (register/unregister) are sent via an mpsc
//! channel and responses are synchronously awaited.
//!
//! ## Recording Mode
//!
//! For UI key capture, a separate `KeyboardListener` is created on-demand and
//! polled from a dedicated recording thread. Events are emitted to the frontend
//! via Tauri's event system.

use handy_keys::{Hotkey, HotkeyId, HotkeyManager, HotkeyState, KeyEvent, KeyboardListener};
use log::{debug, error, info, warn};
use serde::Serialize;
use specta::Type;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

use crate::audio_toolkit::DictationAnalysis;
use crate::managers::audio::AudioRecordingManager;
use crate::managers::transcription::is_accidental_fn_tap;
use crate::settings::{self, get_settings, ShortcutBinding};
use crate::transcription_coordinator::{is_transcribe_binding, transcribe_binding_push_to_talk};

use super::handler::{handle_shortcut_event, handle_shortcut_event_with_fn_press};
use crate::scribe_live::FnPress;

const MODIFIER_ONLY_CHORD_WINDOW: Duration = Duration::from_millis(500);
const MODIFIER_ONLY_PRESS_DEBOUNCE: Duration = Duration::from_millis(50);
const MODIFIER_ONLY_RELEASE_DEBOUNCE: Duration = Duration::from_millis(100);

/// Commands that can be sent to the hotkey manager thread
enum ManagerCommand {
    Register {
        binding_id: String,
        hotkey_string: String,
        response: Sender<Result<(), String>>,
    },
    Unregister {
        binding_id: String,
        response: Sender<Result<(), String>>,
    },
    Shutdown,
}

/// State for the handy-keys shortcut manager
pub struct HandyKeysState {
    /// Channel to send commands to the manager thread (wrapped in Mutex for Sync)
    command_sender: Mutex<Sender<ManagerCommand>>,
    /// Handle to the manager thread (wrapped in Mutex for Sync, allows proper join on drop)
    thread_handle: Mutex<Option<JoinHandle<()>>>,
    /// Recording listener for UI key capture (only active during recording)
    recording_listener: Mutex<Option<KeyboardListener>>,
    /// Flag indicating if we're in recording mode
    is_recording: AtomicBool,
    /// The binding ID being recorded (if any)
    recording_binding_id: Mutex<Option<String>>,
    /// Flag to stop recording loop
    recording_running: Arc<AtomicBool>,
}

/// Key event sent to frontend during recording mode
#[derive(Debug, Clone, Serialize, Type)]
pub struct FrontendKeyEvent {
    /// Currently pressed modifier keys
    pub modifiers: Vec<String>,
    /// The key that was pressed (if any)
    pub key: Option<String>,
    /// Whether this is a key down event
    pub is_key_down: bool,
    /// The full hotkey string (e.g., "option+space")
    pub hotkey_string: String,
}

#[derive(Clone)]
struct ActivePushToTalkGuard {
    hotkey: Hotkey,
    hotkey_string: String,
}

#[derive(Clone)]
struct PendingModifierOnlyRelease {
    hotkey_string: String,
    due_at: Instant,
    force: bool,
    observed_fn_hold: Option<Duration>,
    adaptive: Option<DictationAnalysis>,
}

impl PendingModifierOnlyRelease {
    fn due(
        &mut self,
        now: Instant,
        modifiers: handy_keys::Modifiers,
        host_ns: impl FnOnce() -> u64,
    ) -> bool {
        if now >= self.due_at {
            return true;
        }
        let elapsed = now.saturating_duration_since(self.due_at - MODIFIER_ONLY_RELEASE_DEBOUNCE);
        if elapsed < Duration::from_millis(40) {
            return false;
        }
        // One decision on the first poll after 40 ms. Never retry a noisy or
        // stale observation, and never shorten a late poll or a changed gesture.
        let Some(analysis) = self.adaptive.take() else {
            return false;
        };
        let early = elapsed < Duration::from_millis(60)
            && self.force
            && modifiers.is_empty()
            && self.observed_fn_hold.is_some()
            && !is_accidental_fn_tap(self.observed_fn_hold)
            && analysis.try_early_fn_release(host_ns());
        log::info!(
            "[latency] local Fn release early={} checked_ms={}",
            early,
            elapsed.as_millis()
        );
        early
    }
}

#[derive(Default)]
struct PlainFnGesture {
    down: bool,
    pressed_after: Option<Instant>,
}

fn starts_isolated_fn_press(event: &KeyEvent, fn_down: bool, modifier_binding_busy: bool) -> bool {
    event.key.is_none()
        && !fn_down
        && !modifier_binding_busy
        && event.is_key_down
        && event.changed_modifier == Some(handy_keys::Modifiers::FN)
        && event.modifiers == handy_keys::Modifiers::FN
}

fn releases_other_key_during_plain_fn(event: &KeyEvent) -> bool {
    !event.is_key_down && event.key.is_some() && event.modifiers == handy_keys::Modifiers::FN
}

impl PlainFnGesture {
    fn observe(
        &mut self,
        event: &KeyEvent,
        pending_release: Option<&mut PendingModifierOnlyRelease>,
        last_empty_poll: Instant,
        received_at: Instant,
    ) -> Option<Duration> {
        let mut pending_release = pending_release;
        if let Some(pending) = pending_release.as_deref_mut() {
            pending.adaptive = None;
        }
        if event.key.is_some() || event.changed_modifier != Some(handy_keys::Modifiers::FN) {
            // Chords and other key activity cannot supply an isolated Fn gesture.
            self.pressed_after = None;
            return None;
        }
        if event.is_key_down {
            // A second press during release debounce shares the first recording; its shorter
            // interval must never be used to judge all of that recording's audio.
            self.pressed_after = if let Some(pending) = pending_release {
                pending.observed_fn_hold = None;
                None
            } else {
                (!self.down && event.modifiers == handy_keys::Modifiers::FN)
                    .then_some(last_empty_poll)
            };
            self.down = true;
            return None;
        }
        self.down = false;
        self.pressed_after
            .take()
            .filter(|_| event.modifiers.is_empty())
            .and_then(|pressed| received_at.checked_duration_since(pressed))
    }
}

#[derive(Clone)]
struct PendingModifierOnlyPress {
    hotkey_string: String,
    due_at: Instant,
}

#[derive(Default)]
struct ModifierOnlyTracker {
    active: [bool; 5],
    last_pressed_at: [Option<Instant>; 5],
}

impl ModifierOnlyTracker {
    fn clear_stale_before_modifier_press(
        &mut self,
        event: &KeyEvent,
        now: Instant,
        allow_stale_recovery: bool,
    ) {
        if !allow_stale_recovery || !event.is_key_down {
            return;
        }

        let Some(changed_family) = self.modifier_family_index_for_event(event) else {
            return;
        };

        for family in 0..self.active.len() {
            if family == changed_family || !self.active[family] {
                continue;
            }
            if changed_family == 4 && family == 1 {
                continue;
            }

            let is_stale = self.last_pressed_at[family].is_some_and(|pressed_at| {
                now.duration_since(pressed_at) > MODIFIER_ONLY_CHORD_WINDOW
            });
            if is_stale {
                self.active[family] = false;
            }
        }
    }

    fn apply(&mut self, event: &KeyEvent, now: Instant) {
        let Some(family) = self.modifier_family_index_for_event(event) else {
            return;
        };

        self.active[family] = event.is_key_down;
        if event.is_key_down {
            self.last_pressed_at[family] = Some(now);
        }
    }

    fn modifiers(&self) -> handy_keys::Modifiers {
        let mut modifiers = handy_keys::Modifiers::empty();

        if self.active[0] {
            modifiers |= handy_keys::Modifiers::CTRL;
        }
        if self.active[1] {
            modifiers |= handy_keys::Modifiers::OPT;
        }
        if self.active[2] {
            modifiers |= handy_keys::Modifiers::SHIFT;
        }
        if self.active[3] {
            modifiers |= handy_keys::Modifiers::CMD;
        }
        if self.active[4] {
            modifiers |= handy_keys::Modifiers::FN;
        }

        modifiers
    }

    fn modifier_only_press_is_fresh(&self, hotkey: Hotkey, now: Instant) -> bool {
        let required_families = modifier_family_signature(hotkey.modifiers);
        let allows_held_option_prefix = required_families[1] && required_families[4];

        required_families
            .into_iter()
            .enumerate()
            .all(|(family, required)| {
                !required
                    || (allows_held_option_prefix && family == 1)
                    || self.last_pressed_at[family].is_some_and(|pressed_at| {
                        now.duration_since(pressed_at) <= MODIFIER_ONLY_CHORD_WINDOW
                    })
            })
    }

    fn modifier_family_index_for_event(&self, event: &KeyEvent) -> Option<usize> {
        if self.ctrl_right_event_represents_option_fn(event) {
            return Some(4);
        }

        modifier_family_index(event.changed_modifier)
    }

    fn changed_modifier_for_event(&self, event: &KeyEvent) -> Option<handy_keys::Modifiers> {
        if self.ctrl_right_event_represents_option_fn(event) {
            return Some(handy_keys::Modifiers::FN);
        }

        event.changed_modifier
    }

    fn ctrl_right_event_represents_option_fn(&self, event: &KeyEvent) -> bool {
        event.key.is_none()
            && event
                .changed_modifier
                .is_some_and(|modifier| modifier.contains(handy_keys::Modifiers::CTRL_RIGHT))
            && (self.active[1]
                || event.modifiers.intersects(
                    handy_keys::Modifiers::OPT
                        | handy_keys::Modifiers::OPT_LEFT
                        | handy_keys::Modifiers::OPT_RIGHT,
                ))
    }
}

impl HandyKeysState {
    /// Create a new HandyKeysState
    pub fn new(app: AppHandle) -> Result<Self, String> {
        let (cmd_tx, cmd_rx) = mpsc::channel::<ManagerCommand>();

        // Start the manager thread
        let app_clone = app.clone();
        let recording_running = Arc::new(AtomicBool::new(false));
        let capturing = Arc::clone(&recording_running);
        let thread_handle = thread::spawn(move || {
            Self::manager_thread(cmd_rx, app_clone, capturing);
        });

        Ok(Self {
            command_sender: Mutex::new(cmd_tx),
            thread_handle: Mutex::new(Some(thread_handle)),
            recording_listener: Mutex::new(None),
            is_recording: AtomicBool::new(false),
            recording_binding_id: Mutex::new(None),
            recording_running,
        })
    }

    /// The main manager thread - owns the HotkeyManager and processes commands
    fn manager_thread(
        cmd_rx: Receiver<ManagerCommand>,
        app: AppHandle,
        capturing: Arc<AtomicBool>,
    ) {
        info!("handy-keys manager thread started");

        // Create the HotkeyManager in this thread
        let manager = match HotkeyManager::new() {
            Ok(m) => m,
            Err(e) => {
                error!("Failed to create HotkeyManager: {}", e);
                return;
            }
        };

        // Raw listener covers modifier-only shortcuts and push-to-talk release recovery.
        let mut last_empty_raw_poll = Instant::now();
        let raw_listener = match KeyboardListener::new() {
            Ok(listener) => Some(listener),
            Err(e) => {
                error!("Failed to create handy-keys raw listener: {}", e);
                None
            }
        };
        #[cfg(target_os = "macos")]
        let timing_monitor = raw_listener
            .as_ref()
            .map(|_| crate::scribe_live::FnTimingMonitor::start());
        #[cfg(target_os = "macos")]
        let fn_timing = timing_monitor.as_ref().map(|monitor| monitor.timing());
        #[cfg(not(target_os = "macos"))]
        let fn_timing = None;

        // Maps binding IDs to HotkeyIds and hotkey strings
        let mut binding_to_hotkey: HashMap<String, HotkeyId> = HashMap::new();
        let mut hotkey_to_binding: HashMap<HotkeyId, (String, String)> = HashMap::new(); // (binding_id, hotkey_string)
        let mut modifier_only_bindings: HashMap<String, (Hotkey, String)> = HashMap::new();
        let mut pressed_modifier_only: HashSet<String> = HashSet::new();
        let mut modifier_only_tracker = ModifierOnlyTracker::default();
        let mut fn_gesture = PlainFnGesture::default();
        let mut fn_press: Option<FnPress> = None;
        #[cfg(target_os = "macos")]
        let mut fn_preview = None;
        let mut active_push_to_talk: HashMap<String, ActivePushToTalkGuard> = HashMap::new();
        let mut pending_modifier_only_presses: HashMap<String, PendingModifierOnlyPress> =
            HashMap::new();
        let mut pending_modifier_only_releases: HashMap<String, PendingModifierOnlyRelease> =
            HashMap::new();

        loop {
            // Check for hotkey events (non-blocking)
            while let Some(event) = manager.try_recv() {
                // The editor's independent listener receives these keys. Do not
                // trigger another action (especially Copy Last) during capture.
                if capturing.load(Ordering::Acquire) && event.state == HotkeyState::Pressed {
                    continue;
                }
                if let Some((binding_id, hotkey_string)) = hotkey_to_binding.get(&event.id) {
                    debug!(
                        "handy-keys event: binding={}, hotkey={}, state={:?}",
                        binding_id, hotkey_string, event.state
                    );
                    let is_pressed = event.state == HotkeyState::Pressed;
                    Self::update_push_to_talk_guard(
                        &app,
                        &mut active_push_to_talk,
                        binding_id,
                        hotkey_string,
                        is_pressed,
                    );
                    handle_shortcut_event(&app, binding_id, hotkey_string, is_pressed, None);
                }
            }

            if let Some(listener) = raw_listener.as_ref() {
                loop {
                    let poll_started = Instant::now();
                    let Some(event) = listener.try_recv() else {
                        last_empty_raw_poll = poll_started;
                        if let Some(press) = fn_press.as_ref() {
                            press.on_empty_poll();
                        }
                        break;
                    };
                    let received_at = Instant::now();
                    if capturing.load(Ordering::Acquire) && event.is_key_down {
                        continue;
                    }
                    let isolated_fn_down = starts_isolated_fn_press(
                        &event,
                        fn_gesture.down,
                        !pending_modifier_only_releases.is_empty()
                            || !pressed_modifier_only.is_empty(),
                    );
                    let unrelated_release = releases_other_key_during_plain_fn(&event);
                    // Capture the native counters before scheduling any overlay work.
                    if isolated_fn_down {
                        fn_press = FnPress::capture(fn_timing.clone(), received_at);
                    } else if !unrelated_release {
                        if let Some(press) = fn_press.take() {
                            if event.changed_modifier == Some(handy_keys::Modifiers::FN)
                                && !event.is_key_down
                                && event.modifiers.is_empty()
                            {
                                press.note_shortcut_release(received_at);
                            } else {
                                debug!(
                                    "Scribe Fn witness interrupted by another input edge (down={})",
                                    event.is_key_down
                                );
                            }
                        }
                    }
                    #[cfg(target_os = "macos")]
                    if isolated_fn_down {
                        fn_preview = modifier_only_bindings
                            .get("transcribe")
                            .filter(|(hotkey, _)| hotkey.modifiers == handy_keys::Modifiers::FN)
                            .map(|_| crate::overlay::FnOverlayPreview::show(&app));
                    } else if !unrelated_release {
                        // A release or chord dismisses a box still owned by the raw press.
                        drop(fn_preview.take());
                    }
                    // The previous empty poll supplies an upper bound for the
                    // separate, existing short-tap check on release.
                    let observed_fn_hold = fn_gesture.observe(
                        &event,
                        pending_modifier_only_releases.get_mut("transcribe"),
                        last_empty_raw_poll,
                        received_at,
                    );
                    let effective_changed_modifier =
                        modifier_only_tracker.changed_modifier_for_event(&event);
                    let modifier_only_modifiers = if event.key.is_none() {
                        let now = Instant::now();
                        modifier_only_tracker.clear_stale_before_modifier_press(
                            &event,
                            now,
                            pressed_modifier_only.is_empty(),
                        );
                        modifier_only_tracker.apply(&event, now);
                        modifier_only_tracker.modifiers()
                    } else {
                        modifier_only_tracker.modifiers()
                    };
                    if event.key.is_none() {
                        warn!(
                            "[ask-hotkey] raw_modifier changed={:?} effective_changed={:?} down={} tracked={:?} pressed={:?} pending_presses={:?} pending_releases={:?}",
                            event.changed_modifier,
                            effective_changed_modifier,
                            event.is_key_down,
                            modifier_only_modifiers,
                            pressed_modifier_only,
                            pending_modifier_only_presses.keys().collect::<Vec<_>>(),
                            pending_modifier_only_releases.keys().collect::<Vec<_>>()
                        );
                    }

                    Self::dispatch_modifier_only_events(
                        &app,
                        &modifier_only_bindings,
                        &mut pressed_modifier_only,
                        &modifier_only_tracker,
                        &mut active_push_to_talk,
                        &mut pending_modifier_only_presses,
                        &mut pending_modifier_only_releases,
                        modifier_only_modifiers,
                        effective_changed_modifier,
                        &event,
                        observed_fn_hold,
                        fn_press.as_ref(),
                    );
                    Self::process_pending_modifier_only_presses(
                        &app,
                        &modifier_only_bindings,
                        &mut pressed_modifier_only,
                        &mut active_push_to_talk,
                        &mut pending_modifier_only_presses,
                        &pending_modifier_only_releases,
                        fn_press.as_ref(),
                        modifier_only_tracker.modifiers(),
                        Instant::now(),
                    );
                    Self::process_pending_modifier_only_releases(
                        &app,
                        &modifier_only_bindings,
                        &mut pressed_modifier_only,
                        &mut active_push_to_talk,
                        &mut pending_modifier_only_releases,
                        modifier_only_tracker.modifiers(),
                        Instant::now(),
                    );
                    Self::dispatch_push_to_talk_release_guards(
                        &app,
                        &mut active_push_to_talk,
                        &pending_modifier_only_releases,
                        modifier_only_modifiers,
                        effective_changed_modifier,
                        &event,
                    );
                }
            }

            Self::process_pending_modifier_only_releases(
                &app,
                &modifier_only_bindings,
                &mut pressed_modifier_only,
                &mut active_push_to_talk,
                &mut pending_modifier_only_releases,
                modifier_only_tracker.modifiers(),
                Instant::now(),
            );
            Self::process_pending_modifier_only_presses(
                &app,
                &modifier_only_bindings,
                &mut pressed_modifier_only,
                &mut active_push_to_talk,
                &mut pending_modifier_only_presses,
                &pending_modifier_only_releases,
                fn_press.as_ref(),
                modifier_only_tracker.modifiers(),
                Instant::now(),
            );
            // Check for commands (non-blocking with timeout)
            match cmd_rx.recv_timeout(std::time::Duration::from_millis(10)) {
                Ok(cmd) => match cmd {
                    ManagerCommand::Register {
                        binding_id,
                        hotkey_string,
                        response,
                    } => {
                        #[cfg(target_os = "macos")]
                        if binding_id == "transcribe" {
                            drop(fn_preview.take());
                        }
                        let result = Self::do_register(
                            &manager,
                            raw_listener.is_some(),
                            &mut binding_to_hotkey,
                            &mut hotkey_to_binding,
                            &mut modifier_only_bindings,
                            &mut pressed_modifier_only,
                            &mut active_push_to_talk,
                            &mut pending_modifier_only_presses,
                            &binding_id,
                            &hotkey_string,
                        );
                        let _ = response.send(result);
                    }
                    ManagerCommand::Unregister {
                        binding_id,
                        response,
                    } => {
                        #[cfg(target_os = "macos")]
                        if binding_id == "transcribe" {
                            drop(fn_preview.take());
                        }
                        let result = Self::do_unregister(
                            &manager,
                            &mut binding_to_hotkey,
                            &mut hotkey_to_binding,
                            &mut modifier_only_bindings,
                            &mut pressed_modifier_only,
                            &mut active_push_to_talk,
                            &mut pending_modifier_only_presses,
                            &mut pending_modifier_only_releases,
                            &binding_id,
                        );
                        let _ = response.send(result);
                    }
                    ManagerCommand::Shutdown => {
                        info!("handy-keys manager thread shutting down");
                        break;
                    }
                },
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // No command, continue
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    info!("Command channel disconnected, shutting down");
                    break;
                }
            }
        }

        info!("handy-keys manager thread stopped");
    }

    /// Register a hotkey
    fn do_register(
        manager: &HotkeyManager,
        raw_listener_available: bool,
        binding_to_hotkey: &mut HashMap<String, HotkeyId>,
        hotkey_to_binding: &mut HashMap<HotkeyId, (String, String)>,
        modifier_only_bindings: &mut HashMap<String, (Hotkey, String)>,
        pressed_modifier_only: &mut HashSet<String>,
        active_push_to_talk: &mut HashMap<String, ActivePushToTalkGuard>,
        pending_modifier_only_presses: &mut HashMap<String, PendingModifierOnlyPress>,
        binding_id: &str,
        hotkey_string: &str,
    ) -> Result<(), String> {
        let normalized_hotkey_string = normalize_shortcut_for_registration(hotkey_string);
        let hotkey: Hotkey = normalized_hotkey_string
            .parse()
            .map_err(|e| format!("Failed to parse hotkey '{}': {}", hotkey_string, e))?;

        if modifier_only_bindings.remove(binding_id).is_some() {
            pressed_modifier_only.remove(binding_id);
            active_push_to_talk.remove(binding_id);
            pending_modifier_only_presses.remove(binding_id);
        }

        if let Some(existing_id) = binding_to_hotkey.remove(binding_id) {
            manager
                .unregister(existing_id)
                .map_err(|e| format!("Failed to replace existing hotkey: {}", e))?;
            hotkey_to_binding.remove(&existing_id);
            active_push_to_talk.remove(binding_id);
            pending_modifier_only_presses.remove(binding_id);
        }

        if hotkey.key.is_none() {
            if !raw_listener_available {
                return Err("Modifier shortcut listener is unavailable".into());
            }
            modifier_only_bindings.insert(
                binding_id.to_string(),
                (hotkey, normalized_hotkey_string.clone()),
            );
            pressed_modifier_only.remove(binding_id);
            active_push_to_talk.remove(binding_id);
            pending_modifier_only_presses.remove(binding_id);
            debug!(
                "Registered handy-keys modifier-only shortcut: {} -> {}",
                binding_id, normalized_hotkey_string
            );
            return Ok(());
        }

        let id = manager
            .register(hotkey)
            .map_err(|e| format!("Failed to register hotkey: {}", e))?;

        binding_to_hotkey.insert(binding_id.to_string(), id);
        hotkey_to_binding.insert(id, (binding_id.to_string(), normalized_hotkey_string));
        active_push_to_talk.remove(binding_id);
        pending_modifier_only_presses.remove(binding_id);

        debug!(
            "Registered handy-keys shortcut: {} -> {:?}",
            binding_id, hotkey
        );
        Ok(())
    }

    /// Unregister a hotkey
    fn do_unregister(
        manager: &HotkeyManager,
        binding_to_hotkey: &mut HashMap<String, HotkeyId>,
        hotkey_to_binding: &mut HashMap<HotkeyId, (String, String)>,
        modifier_only_bindings: &mut HashMap<String, (Hotkey, String)>,
        pressed_modifier_only: &mut HashSet<String>,
        active_push_to_talk: &mut HashMap<String, ActivePushToTalkGuard>,
        pending_modifier_only_presses: &mut HashMap<String, PendingModifierOnlyPress>,
        pending_modifier_only_releases: &mut HashMap<String, PendingModifierOnlyRelease>,
        binding_id: &str,
    ) -> Result<(), String> {
        if modifier_only_bindings.remove(binding_id).is_some() {
            pressed_modifier_only.remove(binding_id);
            active_push_to_talk.remove(binding_id);
            pending_modifier_only_presses.remove(binding_id);
            pending_modifier_only_releases.remove(binding_id);
            debug!(
                "Unregistered handy-keys modifier-only shortcut: {}",
                binding_id
            );
            return Ok(());
        }

        if let Some(id) = binding_to_hotkey.remove(binding_id) {
            manager
                .unregister(id)
                .map_err(|e| format!("Failed to unregister hotkey: {}", e))?;
            hotkey_to_binding.remove(&id);
            active_push_to_talk.remove(binding_id);
            pending_modifier_only_presses.remove(binding_id);
            pending_modifier_only_releases.remove(binding_id);
            debug!("Unregistered handy-keys shortcut: {}", binding_id);
        }
        Ok(())
    }

    fn dispatch_modifier_only_events(
        app: &AppHandle,
        modifier_only_bindings: &HashMap<String, (Hotkey, String)>,
        pressed_modifier_only: &mut HashSet<String>,
        modifier_only_tracker: &ModifierOnlyTracker,
        active_push_to_talk: &mut HashMap<String, ActivePushToTalkGuard>,
        pending_modifier_only_presses: &mut HashMap<String, PendingModifierOnlyPress>,
        pending_modifier_only_releases: &mut HashMap<String, PendingModifierOnlyRelease>,
        modifier_only_modifiers: handy_keys::Modifiers,
        effective_changed_modifier: Option<handy_keys::Modifiers>,
        event: &KeyEvent,
        observed_fn_hold: Option<Duration>,
        fn_press: Option<&FnPress>,
    ) {
        if event.key.is_some() {
            return;
        }

        for (binding_id, (hotkey, hotkey_string)) in modifier_only_bindings {
            match modifier_only_transition(
                *hotkey,
                event,
                modifier_only_modifiers,
                effective_changed_modifier,
                pressed_modifier_only.contains(binding_id),
            ) {
                Some(true) => {
                    if !modifier_only_tracker.modifier_only_press_is_fresh(*hotkey, Instant::now())
                    {
                        debug!(
                            "Suppressing handy-keys modifier-only press for '{}' because another modifier appears stale",
                            hotkey_string
                        );
                        continue;
                    }
                    if modifier_only_press_has_registered_superset(
                        binding_id,
                        hotkey.modifiers,
                        modifier_only_bindings,
                    ) {
                        pending_modifier_only_presses.insert(
                            binding_id.clone(),
                            PendingModifierOnlyPress {
                                hotkey_string: hotkey_string.clone(),
                                due_at: Instant::now() + MODIFIER_ONLY_PRESS_DEBOUNCE,
                            },
                        );
                        warn!(
                            "[ask-hotkey] pending_press binding={} hotkey={} debounce_ms={}",
                            binding_id,
                            hotkey_string,
                            MODIFIER_ONLY_PRESS_DEBOUNCE.as_millis()
                        );
                        debug!(
                            "Debouncing handy-keys modifier-only press: binding={}, hotkey={}",
                            binding_id, hotkey_string
                        );
                        continue;
                    }
                    cancel_shadowed_modifier_only_presses(
                        pending_modifier_only_presses,
                        hotkey.modifiers,
                    );
                    pressed_modifier_only.insert(binding_id.clone());
                    Self::update_push_to_talk_guard(
                        app,
                        active_push_to_talk,
                        binding_id,
                        hotkey_string,
                        true,
                    );
                    debug!(
                        "handy-keys modifier-only event: binding={}, hotkey={}, state=Pressed",
                        binding_id, hotkey_string
                    );
                    warn!(
                        "[ask-hotkey] dispatch_modifier_press binding={} hotkey={}",
                        binding_id, hotkey_string
                    );
                    handle_shortcut_event_with_fn_press(
                        app,
                        binding_id,
                        hotkey_string,
                        true,
                        None,
                        fn_press.cloned(),
                    );
                    cancel_shadowed_modifier_only_bindings(
                        app,
                        modifier_only_bindings,
                        pressed_modifier_only,
                        active_push_to_talk,
                        pending_modifier_only_releases,
                        hotkey.modifiers,
                    );
                }
                Some(false) => {
                    let observed_fn_hold = observed_fn_hold.filter(|_| {
                        binding_id == "transcribe"
                            && hotkey.modifiers == handy_keys::Modifiers::FN
                            && active_push_to_talk.contains_key(binding_id)
                    });
                    pending_modifier_only_releases.insert(
                        binding_id.clone(),
                        PendingModifierOnlyRelease {
                            hotkey_string: hotkey_string.clone(),
                            due_at: Instant::now() + MODIFIER_ONLY_RELEASE_DEBOUNCE,
                            force: modifier_only_release_changed_required_modifier(
                                *hotkey,
                                effective_changed_modifier,
                            ),
                            observed_fn_hold,
                            adaptive: observed_fn_hold
                                .filter(|_| !is_accidental_fn_tap(observed_fn_hold))
                                .and_then(|_| app.try_state::<Arc<AudioRecordingManager>>())
                                .and_then(|manager| manager.arm_local_fn_release()),
                        },
                    );
                    pending_modifier_only_presses.remove(binding_id);
                    // The audio debounce protects the last syllable. The pill
                    // can start fading on this physical release.
                    if binding_id == "transcribe"
                        && active_push_to_talk.contains_key(binding_id)
                        && app
                            .try_state::<Arc<AudioRecordingManager>>()
                            .and_then(|manager| manager.current_recording_started_at(binding_id))
                            .is_some()
                    {
                        crate::overlay::release_dictation_overlay(app);
                    }
                    warn!(
                        "[ask-hotkey] pending_release binding={} hotkey={} force={} debounce_ms={}",
                        binding_id,
                        hotkey_string,
                        modifier_only_release_changed_required_modifier(
                            *hotkey,
                            effective_changed_modifier,
                        ),
                        MODIFIER_ONLY_RELEASE_DEBOUNCE.as_millis()
                    );
                    debug!(
                        "Debouncing handy-keys modifier-only release: binding={}, hotkey={}",
                        binding_id, hotkey_string
                    );
                }
                None => {}
            }
        }
    }

    fn process_pending_modifier_only_releases(
        app: &AppHandle,
        modifier_only_bindings: &HashMap<String, (Hotkey, String)>,
        pressed_modifier_only: &mut HashSet<String>,
        active_push_to_talk: &mut HashMap<String, ActivePushToTalkGuard>,
        pending_modifier_only_releases: &mut HashMap<String, PendingModifierOnlyRelease>,
        modifier_only_modifiers: handy_keys::Modifiers,
        now: Instant,
    ) {
        let mut completed_releases = Vec::new();
        let mut cancelled_releases = Vec::new();

        for (binding_id, pending) in pending_modifier_only_releases.iter_mut() {
            let Some((hotkey, _)) = modifier_only_bindings.get(binding_id) else {
                cancelled_releases.push(binding_id.clone());
                continue;
            };

            if !pending.force
                && modifier_families_match_exact(hotkey.modifiers, modifier_only_modifiers)
            {
                cancelled_releases.push(binding_id.clone());
                continue;
            }

            if pending.due(
                now,
                modifier_only_modifiers,
                crate::meeting_feed::host_time_ns,
            ) {
                completed_releases.push((
                    binding_id.clone(),
                    pending.hotkey_string.clone(),
                    pending.observed_fn_hold,
                ));
            }
        }

        for binding_id in cancelled_releases {
            pending_modifier_only_releases.remove(&binding_id);
            warn!(
                "[ask-hotkey] cancel_pending_release binding={} active_modifiers={:?}",
                binding_id, modifier_only_modifiers
            );
            debug!(
                "Cancelled handy-keys modifier-only release debounce: binding={}",
                binding_id
            );
        }

        for (binding_id, hotkey_string, observed_fn_hold) in completed_releases {
            pending_modifier_only_releases.remove(&binding_id);
            pressed_modifier_only.remove(&binding_id);
            active_push_to_talk.remove(&binding_id);
            debug!(
                "handy-keys modifier-only event: binding={}, hotkey={}, state=Released",
                binding_id, hotkey_string
            );
            warn!(
                "[ask-hotkey] complete_pending_release binding={} hotkey={} active_modifiers={:?}",
                binding_id, hotkey_string, modifier_only_modifiers
            );
            handle_shortcut_event(app, &binding_id, &hotkey_string, false, observed_fn_hold);
        }
    }

    fn process_pending_modifier_only_presses(
        app: &AppHandle,
        modifier_only_bindings: &HashMap<String, (Hotkey, String)>,
        pressed_modifier_only: &mut HashSet<String>,
        active_push_to_talk: &mut HashMap<String, ActivePushToTalkGuard>,
        pending_modifier_only_presses: &mut HashMap<String, PendingModifierOnlyPress>,
        pending_modifier_only_releases: &HashMap<String, PendingModifierOnlyRelease>,
        fn_press: Option<&FnPress>,
        modifier_only_modifiers: handy_keys::Modifiers,
        now: Instant,
    ) {
        let mut completed_presses = Vec::new();
        let mut cancelled_presses = Vec::new();

        for (binding_id, pending) in pending_modifier_only_presses.iter() {
            let Some((hotkey, _)) = modifier_only_bindings.get(binding_id) else {
                cancelled_presses.push(binding_id.clone());
                continue;
            };

            if pressed_modifier_only.contains(binding_id) {
                cancelled_presses.push(binding_id.clone());
                continue;
            }

            if modifier_only_press_is_shadowed_by_active_or_releasing_superset(
                binding_id,
                hotkey.modifiers,
                modifier_only_bindings,
                pressed_modifier_only,
                pending_modifier_only_releases,
            ) {
                cancelled_presses.push(binding_id.clone());
                continue;
            }

            if !modifier_families_match_exact(hotkey.modifiers, modifier_only_modifiers) {
                cancelled_presses.push(binding_id.clone());
                continue;
            }

            if now >= pending.due_at {
                completed_presses.push((binding_id.clone(), pending.hotkey_string.clone()));
            }
        }

        for binding_id in cancelled_presses {
            pending_modifier_only_presses.remove(&binding_id);
            warn!(
                "[ask-hotkey] cancel_pending_press binding={} active_modifiers={:?}",
                binding_id, modifier_only_modifiers
            );
            debug!(
                "Cancelled handy-keys modifier-only press debounce: binding={}",
                binding_id
            );
        }

        for (binding_id, hotkey_string) in completed_presses {
            pending_modifier_only_presses.remove(&binding_id);
            pressed_modifier_only.insert(binding_id.clone());
            Self::update_push_to_talk_guard(
                app,
                active_push_to_talk,
                &binding_id,
                &hotkey_string,
                true,
            );
            debug!(
                "handy-keys modifier-only event: binding={}, hotkey={}, state=Pressed",
                binding_id, hotkey_string
            );
            warn!(
                "[ask-hotkey] complete_pending_press binding={} hotkey={} active_modifiers={:?}",
                binding_id, hotkey_string, modifier_only_modifiers
            );
            handle_shortcut_event_with_fn_press(
                app,
                &binding_id,
                &hotkey_string,
                true,
                None,
                fn_press.cloned(),
            );
        }
    }

    fn update_push_to_talk_guard(
        app: &AppHandle,
        active_push_to_talk: &mut HashMap<String, ActivePushToTalkGuard>,
        binding_id: &str,
        hotkey_string: &str,
        is_pressed: bool,
    ) {
        if !should_track_push_to_talk_guard(app, binding_id) {
            active_push_to_talk.remove(binding_id);
            return;
        }

        if !is_pressed {
            active_push_to_talk.remove(binding_id);
            return;
        }

        let Ok(hotkey) = hotkey_string.parse::<Hotkey>() else {
            warn!(
                "Failed to parse push-to-talk hotkey '{}' for release guard",
                hotkey_string
            );
            active_push_to_talk.remove(binding_id);
            return;
        };

        active_push_to_talk.insert(
            binding_id.to_string(),
            ActivePushToTalkGuard {
                hotkey,
                hotkey_string: hotkey_string.to_string(),
            },
        );
    }

    fn dispatch_push_to_talk_release_guards(
        app: &AppHandle,
        active_push_to_talk: &mut HashMap<String, ActivePushToTalkGuard>,
        pending_modifier_only_releases: &HashMap<String, PendingModifierOnlyRelease>,
        modifier_only_modifiers: handy_keys::Modifiers,
        effective_changed_modifier: Option<handy_keys::Modifiers>,
        event: &KeyEvent,
    ) {
        let mut released_bindings = Vec::new();

        for (binding_id, guard) in active_push_to_talk.iter() {
            if guard.hotkey.key.is_none() && pending_modifier_only_releases.contains_key(binding_id)
            {
                continue;
            }
            if push_to_talk_guard_should_release(
                guard.hotkey,
                modifier_only_modifiers,
                effective_changed_modifier,
                event,
            ) {
                released_bindings.push((binding_id.clone(), guard.hotkey_string.to_string()));
            }
        }

        for (binding_id, hotkey_string) in released_bindings {
            active_push_to_talk.remove(&binding_id);
            debug!(
                "handy-keys push-to-talk release guard fired: binding={}, hotkey={}",
                binding_id, hotkey_string
            );
            handle_shortcut_event(app, &binding_id, &hotkey_string, false, None);
        }
    }

    /// Register a shortcut binding
    pub fn register(&self, binding: &ShortcutBinding) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.command_sender
            .lock()
            .map_err(|_| "Failed to lock command_sender")?
            .send(ManagerCommand::Register {
                binding_id: binding.id.clone(),
                hotkey_string: binding.current_binding.clone(),
                response: tx,
            })
            .map_err(|_| "Failed to send register command")?;

        rx.recv()
            .map_err(|_| "Failed to receive register response")?
    }

    /// Unregister a shortcut binding
    pub fn unregister(&self, binding: &ShortcutBinding) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.command_sender
            .lock()
            .map_err(|_| "Failed to lock command_sender")?
            .send(ManagerCommand::Unregister {
                binding_id: binding.id.clone(),
                response: tx,
            })
            .map_err(|_| "Failed to send unregister command")?;

        rx.recv()
            .map_err(|_| "Failed to receive unregister response")?
    }

    /// Start recording mode for a specific binding
    pub fn start_recording(&self, app: &AppHandle, binding_id: String) -> Result<(), String> {
        if self.is_recording.load(Ordering::SeqCst) {
            return Err("Already recording".into());
        }

        // Create a new keyboard listener for recording
        let listener = KeyboardListener::new()
            .map_err(|e| format!("Failed to create keyboard listener: {}", e))?;

        {
            let mut recording = self
                .recording_listener
                .lock()
                .map_err(|_| "Failed to lock recording_listener")?;
            *recording = Some(listener);
        }
        {
            let mut binding = self
                .recording_binding_id
                .lock()
                .map_err(|_| "Failed to lock recording_binding_id")?;
            *binding = Some(binding_id);
        }

        self.is_recording.store(true, Ordering::SeqCst);
        self.recording_running.store(true, Ordering::SeqCst);

        // Start a thread to emit key events to the frontend
        let app_clone = app.clone();
        let recording_running = Arc::clone(&self.recording_running);
        thread::spawn(move || {
            Self::recording_loop(app_clone, recording_running);
        });

        debug!("Started handy-keys recording mode");
        Ok(())
    }

    /// Recording loop - emits key events to frontend during recording
    fn recording_loop(app: AppHandle, running: Arc<AtomicBool>) {
        while running.load(Ordering::SeqCst) {
            let event = {
                let state = match app.try_state::<HandyKeysState>() {
                    Some(s) => s,
                    None => break,
                };
                let listener = state.recording_listener.lock().ok();
                listener.as_ref().and_then(|l| l.as_ref()?.try_recv())
            };

            if let Some(key_event) = event {
                // Convert to frontend-friendly format
                let frontend_event = FrontendKeyEvent {
                    modifiers: modifiers_to_strings(key_event.modifiers),
                    key: key_event.key.map(|k| k.to_string().to_lowercase()),
                    is_key_down: key_event.is_key_down,
                    hotkey_string: key_event
                        .as_hotkey()
                        .map(|h| h.to_handy_string())
                        .unwrap_or_default(),
                };

                // Emit to frontend
                if let Err(e) = app.emit("handy-keys-event", &frontend_event) {
                    error!("Failed to emit key event: {}", e);
                }
            } else {
                thread::sleep(std::time::Duration::from_millis(10));
            }
        }

        debug!("Recording loop ended");
    }

    /// Stop recording mode
    pub fn stop_recording(&self) -> Result<(), String> {
        self.is_recording.store(false, Ordering::SeqCst);
        self.recording_running.store(false, Ordering::SeqCst);

        {
            let mut recording = self
                .recording_listener
                .lock()
                .map_err(|_| "Failed to lock recording_listener")?;
            *recording = None;
        }
        {
            let mut binding = self
                .recording_binding_id
                .lock()
                .map_err(|_| "Failed to lock recording_binding_id")?;
            *binding = None;
        }

        debug!("Stopped handy-keys recording mode");
        Ok(())
    }
}

impl Drop for HandyKeysState {
    fn drop(&mut self) {
        // Signal recording to stop
        self.recording_running.store(false, Ordering::SeqCst);
        self.is_recording.store(false, Ordering::SeqCst);

        // Send shutdown command
        if let Ok(sender) = self.command_sender.lock() {
            let _ = sender.send(ManagerCommand::Shutdown);
        }

        // Wait for the manager thread to finish
        if let Ok(mut handle) = self.thread_handle.lock() {
            if let Some(h) = handle.take() {
                let _ = h.join();
            }
        }
    }
}

/// Convert handy-keys Modifiers to a list of strings
fn modifiers_to_strings(modifiers: handy_keys::Modifiers) -> Vec<String> {
    let mut result = Vec::new();

    if modifiers.contains(handy_keys::Modifiers::CTRL) {
        result.push("ctrl".to_string());
    }
    if modifiers.contains(handy_keys::Modifiers::OPT) {
        #[cfg(target_os = "macos")]
        result.push("option".to_string());
        #[cfg(not(target_os = "macos"))]
        result.push("alt".to_string());
    }
    if modifiers.contains(handy_keys::Modifiers::SHIFT) {
        result.push("shift".to_string());
    }
    if modifiers.contains(handy_keys::Modifiers::CMD) {
        #[cfg(target_os = "macos")]
        result.push("command".to_string());
        #[cfg(not(target_os = "macos"))]
        result.push("super".to_string());
    }
    if modifiers.contains(handy_keys::Modifiers::FN) {
        result.push("fn".to_string());
    }

    result
}

pub fn normalize_shortcut_for_registration(raw: &str) -> String {
    raw.split('+')
        .map(|part| {
            part.trim()
                .to_ascii_lowercase()
                .replace("_left", "")
                .replace("_right", "")
        })
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("+")
}

fn modifier_family_signature(modifiers: handy_keys::Modifiers) -> [bool; 5] {
    [
        modifiers.intersects(
            handy_keys::Modifiers::CTRL
                | handy_keys::Modifiers::CTRL_LEFT
                | handy_keys::Modifiers::CTRL_RIGHT,
        ),
        modifiers.intersects(
            handy_keys::Modifiers::OPT
                | handy_keys::Modifiers::OPT_LEFT
                | handy_keys::Modifiers::OPT_RIGHT,
        ),
        modifiers.intersects(
            handy_keys::Modifiers::SHIFT
                | handy_keys::Modifiers::SHIFT_LEFT
                | handy_keys::Modifiers::SHIFT_RIGHT,
        ),
        modifiers.intersects(
            handy_keys::Modifiers::CMD
                | handy_keys::Modifiers::CMD_LEFT
                | handy_keys::Modifiers::CMD_RIGHT,
        ),
        modifiers.contains(handy_keys::Modifiers::FN),
    ]
}

fn modifier_family_count(modifiers: handy_keys::Modifiers) -> usize {
    modifier_family_signature(modifiers)
        .into_iter()
        .filter(|present| *present)
        .count()
}

fn modifier_family_index(modifiers: Option<handy_keys::Modifiers>) -> Option<usize> {
    let modifiers = modifiers?;

    if modifiers.intersects(
        handy_keys::Modifiers::CTRL
            | handy_keys::Modifiers::CTRL_LEFT
            | handy_keys::Modifiers::CTRL_RIGHT,
    ) {
        Some(0)
    } else if modifiers.intersects(
        handy_keys::Modifiers::OPT
            | handy_keys::Modifiers::OPT_LEFT
            | handy_keys::Modifiers::OPT_RIGHT,
    ) {
        Some(1)
    } else if modifiers.intersects(
        handy_keys::Modifiers::SHIFT
            | handy_keys::Modifiers::SHIFT_LEFT
            | handy_keys::Modifiers::SHIFT_RIGHT,
    ) {
        Some(2)
    } else if modifiers.intersects(
        handy_keys::Modifiers::CMD
            | handy_keys::Modifiers::CMD_LEFT
            | handy_keys::Modifiers::CMD_RIGHT,
    ) {
        Some(3)
    } else if modifiers.contains(handy_keys::Modifiers::FN) {
        Some(4)
    } else {
        None
    }
}

fn modifier_families_match_exact(
    expected: handy_keys::Modifiers,
    actual: handy_keys::Modifiers,
) -> bool {
    modifier_family_signature(expected) == modifier_family_signature(actual)
}

fn modifier_family_signature_is_strict_subset(
    subset: handy_keys::Modifiers,
    superset: handy_keys::Modifiers,
) -> bool {
    let subset = modifier_family_signature(subset);
    let superset = modifier_family_signature(superset);
    let mut has_extra = false;

    for index in 0..subset.len() {
        if subset[index] && !superset[index] {
            return false;
        }
        if !subset[index] && superset[index] {
            has_extra = true;
        }
    }

    has_extra
}

fn modifier_only_press_has_registered_superset(
    binding_id: &str,
    modifiers: handy_keys::Modifiers,
    modifier_only_bindings: &HashMap<String, (Hotkey, String)>,
) -> bool {
    modifier_only_bindings
        .iter()
        .any(|(other_id, (other_hotkey, _))| {
            other_id != binding_id
                && modifier_family_signature_is_strict_subset(modifiers, other_hotkey.modifiers)
        })
}

fn modifier_only_press_is_shadowed_by_active_or_releasing_superset(
    binding_id: &str,
    modifiers: handy_keys::Modifiers,
    modifier_only_bindings: &HashMap<String, (Hotkey, String)>,
    pressed_modifier_only: &HashSet<String>,
    pending_modifier_only_releases: &HashMap<String, PendingModifierOnlyRelease>,
) -> bool {
    modifier_only_bindings
        .iter()
        .any(|(other_id, (other_hotkey, _))| {
            other_id != binding_id
                && modifier_family_signature_is_strict_subset(modifiers, other_hotkey.modifiers)
                && (pressed_modifier_only.contains(other_id)
                    || pending_modifier_only_releases.contains_key(other_id))
        })
}

fn cancel_shadowed_modifier_only_presses(
    pending_modifier_only_presses: &mut HashMap<String, PendingModifierOnlyPress>,
    active_modifiers: handy_keys::Modifiers,
) {
    let shadowed: Vec<String> = pending_modifier_only_presses
        .iter()
        .filter_map(|(binding_id, pending)| {
            let Ok(hotkey) = pending.hotkey_string.parse::<Hotkey>() else {
                return Some(binding_id.clone());
            };
            modifier_family_signature_is_strict_subset(hotkey.modifiers, active_modifiers)
                .then(|| binding_id.clone())
        })
        .collect();

    for binding_id in shadowed {
        pending_modifier_only_presses.remove(&binding_id);
        debug!(
            "Cancelled shadowed handy-keys modifier-only press debounce: binding={}",
            binding_id
        );
    }
}

fn cancel_shadowed_modifier_only_bindings(
    app: &AppHandle,
    modifier_only_bindings: &HashMap<String, (Hotkey, String)>,
    pressed_modifier_only: &mut HashSet<String>,
    active_push_to_talk: &mut HashMap<String, ActivePushToTalkGuard>,
    pending_modifier_only_releases: &mut HashMap<String, PendingModifierOnlyRelease>,
    active_modifiers: handy_keys::Modifiers,
) {
    let shadowed: Vec<String> = pressed_modifier_only
        .iter()
        .filter_map(|binding_id| {
            let (hotkey, _) = modifier_only_bindings.get(binding_id)?;
            modifier_family_signature_is_strict_subset(hotkey.modifiers, active_modifiers)
                .then(|| binding_id.clone())
        })
        .collect();

    for binding_id in shadowed {
        pressed_modifier_only.remove(&binding_id);
        active_push_to_talk.remove(&binding_id);
        pending_modifier_only_releases.remove(&binding_id);
        debug!(
            "Cancelled shadowed handy-keys modifier-only press: binding={}",
            binding_id
        );
        if let Some((_, hotkey_string)) = modifier_only_bindings.get(&binding_id) {
            warn!(
                "[ask-hotkey] release_shadowed_binding binding={} hotkey={} active_modifiers={:?}",
                binding_id, hotkey_string, active_modifiers
            );
            handle_shortcut_event(app, &binding_id, hotkey_string, false, None);
        }
    }
}

/// Validate a shortcut string for the HandyKeys implementation.
/// HandyKeys is more permissive: allows modifier-only combos and the fn key.
pub fn validate_shortcut(raw: &str) -> Result<(), String> {
    if raw.trim().is_empty() {
        return Err("Shortcut cannot be empty".into());
    }

    let normalized = normalize_shortcut_for_registration(raw);
    let hotkey = normalized
        .parse::<Hotkey>()
        .map_err(|e| format!("Invalid shortcut for HandyKeys: {}", e))?;

    if hotkey.key.is_none()
        && modifier_family_count(hotkey.modifiers) == 1
        && !hotkey.modifiers.contains(handy_keys::Modifiers::FN)
    {
        return Err("Modifier-only shortcuts must include Fn or at least two modifiers".into());
    }

    Ok(())
}

/// Initialize handy-keys shortcuts
pub fn init_shortcuts(app: &AppHandle) -> Result<(), String> {
    let state = HandyKeysState::new(app.clone())?;

    let default_bindings = settings::get_default_settings().bindings;
    let mut user_settings = settings::load_or_create_app_settings(app);
    let mut repaired_bindings = false;

    // Register all bindings except cancel (which is dynamic)
    for (id, default_binding) in default_bindings {
        if id == "cancel" {
            continue;
        }
        let mut binding = user_settings
            .bindings
            .get(&id)
            .cloned()
            .unwrap_or(default_binding.clone());

        if let Err(e) = validate_shortcut(&binding.current_binding) {
            warn!(
                "Shortcut '{}' ('{}') is invalid for handy-keys: {}. Resetting to default.",
                id, binding.current_binding, e
            );
            binding = default_binding.clone();
            user_settings.bindings.insert(id.clone(), binding.clone());
            repaired_bindings = true;
        }

        let normalized_binding = normalize_shortcut_for_registration(&binding.current_binding);
        if normalized_binding != binding.current_binding {
            binding.current_binding = normalized_binding;
            user_settings.bindings.insert(id.clone(), binding.clone());
            repaired_bindings = true;
        }

        if let Err(e) = state.register(&binding) {
            if id == "transcribe" {
                return Err(e);
            }
            error!(
                "Failed to register handy-keys shortcut {} during init: {}",
                id, e
            );
        }
    }

    if repaired_bindings {
        settings::write_settings(app, user_settings);
    }

    app.manage(state);
    info!("handy-keys shortcuts initialized");
    Ok(())
}

fn should_track_push_to_talk_guard(app: &AppHandle, binding_id: &str) -> bool {
    if !is_transcribe_binding(binding_id) {
        return false;
    }

    let settings = get_settings(app);
    transcribe_binding_push_to_talk(binding_id, settings.push_to_talk)
}

fn modifier_only_transition(
    hotkey: Hotkey,
    event: &KeyEvent,
    active_modifiers: handy_keys::Modifiers,
    effective_changed_modifier: Option<handy_keys::Modifiers>,
    was_active: bool,
) -> Option<bool> {
    if hotkey.key.is_some() || event.key.is_some() {
        return None;
    }

    let is_active = modifier_families_match_exact(hotkey.modifiers, active_modifiers);
    if !was_active && event.is_key_down && is_active {
        Some(true)
    } else if was_active
        && !event.is_key_down
        && !is_active
        && modifier_only_release_changed_required_modifier(hotkey, effective_changed_modifier)
    {
        Some(false)
    } else {
        None
    }
}

fn modifier_only_release_changed_required_modifier(
    hotkey: Hotkey,
    effective_changed_modifier: Option<handy_keys::Modifiers>,
) -> bool {
    if hotkey.key.is_some() {
        return false;
    }

    let Some(changed_modifier) = effective_changed_modifier else {
        return false;
    };

    let required = modifier_family_signature(hotkey.modifiers);
    modifier_family_index(Some(changed_modifier)).is_some_and(|index| required[index])
}

fn push_to_talk_guard_should_release(
    hotkey: Hotkey,
    modifier_only_modifiers: handy_keys::Modifiers,
    effective_changed_modifier: Option<handy_keys::Modifiers>,
    event: &KeyEvent,
) -> bool {
    if hotkey.key.is_none() {
        return !modifier_families_match_exact(hotkey.modifiers, modifier_only_modifiers);
    }

    if !hotkey.modifiers.matches(event.modifiers) {
        return true;
    }

    if hotkey.key == event.key && !event.is_key_down {
        return true;
    }

    let Some(changed_modifier) = effective_changed_modifier else {
        return false;
    };
    let required = modifier_family_signature(hotkey.modifiers);
    !event.is_key_down
        && modifier_family_index(Some(changed_modifier)).is_some_and(|index| required[index])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_fn_edge(is_key_down: bool) -> KeyEvent {
        KeyEvent {
            modifiers: if is_key_down {
                handy_keys::Modifiers::FN
            } else {
                handy_keys::Modifiers::empty()
            },
            key: None,
            is_key_down,
            changed_modifier: Some(handy_keys::Modifiers::FN),
        }
    }

    #[test]
    fn releasing_an_earlier_key_is_not_a_new_fn_chord() {
        let release = KeyEvent {
            modifiers: handy_keys::Modifiers::FN,
            key: Some(handy_keys::Key::A),
            changed_modifier: None,
            is_key_down: false,
        };
        assert!(releases_other_key_during_plain_fn(&release));
        assert!(!releases_other_key_during_plain_fn(&KeyEvent {
            is_key_down: true,
            ..release
        }));
        assert!(!releases_other_key_during_plain_fn(&KeyEvent {
            modifiers: handy_keys::Modifiers::FN | handy_keys::Modifiers::OPT_LEFT,
            ..release
        }));
        assert!(!releases_other_key_during_plain_fn(&raw_fn_edge(false)));
    }

    // test_disposition: permanent. Enigo emits a Unicode key-down without a key-up.
    // It and other raw activity interrupt only the gesture in which they arrive.
    #[test]
    fn previous_direct_paste_and_latched_events_do_not_block_a_new_fn_press() {
        use handy_keys::Key;
        for key in [Key::A, Key::CapsLock, Key::MouseLeft, Key::MouseRight] {
            let other_key = KeyEvent {
                key: Some(key),
                changed_modifier: None,
                ..raw_fn_edge(true)
            };
            assert!(!starts_isolated_fn_press(&other_key, false, false));
            assert!(
                starts_isolated_fn_press(&raw_fn_edge(true), false, false),
                "new Fn after {key}"
            );
            assert!(
                !starts_isolated_fn_press(&other_key, true, false),
                "intervening {key}"
            );
            assert!(!starts_isolated_fn_press(&raw_fn_edge(true), true, true));
        }
    }

    fn pending_fn_release(hold: Option<Duration>, up: Instant) -> PendingModifierOnlyRelease {
        PendingModifierOnlyRelease {
            hotkey_string: "fn".into(),
            due_at: up + MODIFIER_ONLY_RELEASE_DEBOUNCE,
            force: true,
            observed_fn_hold: hold,
            adaptive: None,
        }
    }

    fn observed_release(up: Instant, level: f32) -> PendingModifierOnlyRelease {
        let mut pending = pending_fn_release(Some(Duration::from_millis(300)), up);
        let analysis = DictationAnalysis::test_local_fn();
        assert!(analysis.arm_fn_tail(1_000_000_000));
        analysis.observe_fn_tail(&crate::audio_toolkit::audio::MonoPacket {
            capture_ns: 1_010_000_000,
            sample_rate: 16_000,
            samples: vec![level; 480],
        });
        pending.adaptive = Some(analysis);
        pending
    }

    #[test]
    fn adaptive_fn_only_shortens_isolated_quiet_local_holds() {
        use handy_keys::Modifiers;
        let up = Instant::now();
        let at = |ms| up + Duration::from_millis(ms);
        let now = || 1_040_000_000;
        let mut quiet = observed_release(up, 0.0);
        let handle = quiet.adaptive.clone().unwrap();
        assert!(!quiet.due(at(39), Modifiers::empty(), now));
        assert!(quiet.due(at(40), Modifiers::empty(), now));
        assert!(handle.released_early());

        let mut tap = observed_release(up, 0.0);
        tap.observed_fn_hold = Some(Duration::from_millis(199));
        let mut chord = observed_release(up, 0.0);
        assert!(!chord.due(at(40), Modifiers::FN, now));
        let cancelled = observed_release(up, 0.0);
        cancelled.adaptive.as_ref().unwrap().invalidate();
        let mut repress = observed_release(up, 0.0);
        PlainFnGesture::default().observe(&raw_fn_edge(true), Some(&mut repress), up, at(25));
        for mut pending in [
            tap,
            chord,
            cancelled,
            repress,
            observed_release(up, 0.02),
            pending_fn_release(Some(Duration::from_millis(300)), up),
        ] {
            assert!(!pending.due(at(40), Modifiers::empty(), now));
            assert!(!pending.due(at(99), Modifiers::empty(), now));
            assert!(pending.due(at(100), Modifiers::empty(), now));
        }
    }

    #[test]
    fn fn_hold_uses_raw_edges_before_release_debounce() {
        let mut gesture = PlainFnGesture::default();
        let poll = Instant::now();
        let ms = Duration::from_millis;
        let down = poll + ms(8);
        let up = poll + ms(106);
        assert_eq!(gesture.observe(&raw_fn_edge(true), None, poll, down), None);
        let hold = gesture.observe(&raw_fn_edge(false), None, up - ms(10), up);
        assert_eq!(hold, Some(ms(106)));
        let mut pending = pending_fn_release(hold, up);
        // Further non-Fn events while release debounce runs cannot start a new estimate.
        let other = KeyEvent {
            changed_modifier: None,
            ..raw_fn_edge(false)
        };
        assert_eq!(
            gesture.observe(&other, Some(&mut pending), up, up + ms(5)),
            None
        );
        assert_eq!(
            gesture.observe(&raw_fn_edge(false), Some(&mut pending), up, up + ms(50)),
            None
        );
        assert_eq!(pending.observed_fn_hold, hold);
    }

    #[test]
    fn delayed_raw_poll_and_repress_cannot_shorten_a_long_hold() {
        let mut gesture = PlainFnGesture::default();
        let poll = Instant::now();
        let ms = Duration::from_millis;
        let resume = poll + ms(1800);
        gesture.observe(&raw_fn_edge(true), None, poll, resume);
        assert_eq!(
            gesture.observe(&raw_fn_edge(false), None, poll, resume),
            Some(ms(1800))
        );
        let mut pending = pending_fn_release(Some(ms(1800)), resume);
        gesture.observe(
            &raw_fn_edge(true),
            Some(&mut pending),
            resume,
            resume + ms(15),
        );
        assert_eq!(pending.observed_fn_hold, None);
        assert_eq!(
            gesture.observe(
                &raw_fn_edge(false),
                Some(&mut pending),
                resume + ms(35),
                resume + ms(40)
            ),
            None
        );
        gesture.observe(&raw_fn_edge(true), None, resume + ms(200), resume + ms(205));
        assert_eq!(
            gesture.observe(
                &raw_fn_edge(false),
                None,
                resume + ms(300),
                resume + ms(305)
            ),
            Some(ms(105))
        );
    }

    #[test]
    fn fn_hold_requires_an_uninterrupted_matching_pair() {
        let mut gesture = PlainFnGesture::default();
        let t = Instant::now();
        let chord = KeyEvent {
            modifiers: handy_keys::Modifiers::FN | handy_keys::Modifiers::OPT,
            changed_modifier: Some(handy_keys::Modifiers::OPT),
            ..raw_fn_edge(true)
        };
        gesture.observe(&raw_fn_edge(true), None, t, t);
        gesture.observe(&chord, None, t, t);
        assert_eq!(gesture.observe(&raw_fn_edge(false), None, t, t), None);
        gesture.observe(&raw_fn_edge(true), None, t, t);
        gesture.observe(&raw_fn_edge(true), None, t, t);
        assert_eq!(gesture.observe(&raw_fn_edge(false), None, t, t), None);
    }

    struct ModifierOnlyScenario {
        bindings: Vec<(String, Hotkey, String)>,
        tracker: ModifierOnlyTracker,
        pressed: HashSet<String>,
        active_push_to_talk: HashMap<String, ActivePushToTalkGuard>,
        pending_presses: HashMap<String, PendingModifierOnlyPress>,
        pending_releases: HashMap<String, PendingModifierOnlyRelease>,
        now: Instant,
        events: Vec<(String, bool)>,
    }

    impl ModifierOnlyScenario {
        fn new(binding_order: &[&str]) -> Self {
            let mut bindings = Vec::new();
            for binding_id in binding_order {
                match *binding_id {
                    "transcribe" => bindings.push((
                        "transcribe".to_string(),
                        "fn".parse().unwrap(),
                        "fn".to_string(),
                    )),
                    "edit_mode" => bindings.push((
                        "edit_mode".to_string(),
                        "option+fn".parse().unwrap(),
                        "option+fn".to_string(),
                    )),
                    _ => panic!("unknown binding id: {}", binding_id),
                }
            }

            Self {
                bindings,
                tracker: ModifierOnlyTracker::default(),
                pressed: HashSet::new(),
                active_push_to_talk: HashMap::new(),
                pending_presses: HashMap::new(),
                pending_releases: HashMap::new(),
                now: Instant::now(),
                events: Vec::new(),
            }
        }

        fn binding_map(&self) -> HashMap<String, (Hotkey, String)> {
            self.bindings
                .iter()
                .map(|(binding_id, hotkey, hotkey_string)| {
                    (binding_id.clone(), (*hotkey, hotkey_string.clone()))
                })
                .collect()
        }

        fn send_modifier(&mut self, changed_modifier: handy_keys::Modifiers, is_key_down: bool) {
            let event = KeyEvent {
                modifiers: self.tracker.modifiers(),
                key: None,
                is_key_down,
                changed_modifier: Some(changed_modifier),
            };
            let effective_changed_modifier = self.tracker.changed_modifier_for_event(&event);
            self.tracker.clear_stale_before_modifier_press(
                &event,
                self.now,
                self.pressed.is_empty(),
            );
            self.tracker.apply(&event, self.now);
            let active_modifiers = self.tracker.modifiers();
            let modifier_only_bindings = self.binding_map();

            for (binding_id, hotkey, hotkey_string) in self.bindings.clone() {
                match modifier_only_transition(
                    hotkey,
                    &event,
                    active_modifiers,
                    effective_changed_modifier,
                    self.pressed.contains(&binding_id),
                ) {
                    Some(true) => {
                        if !self.tracker.modifier_only_press_is_fresh(hotkey, self.now) {
                            continue;
                        }

                        if modifier_only_press_has_registered_superset(
                            &binding_id,
                            hotkey.modifiers,
                            &modifier_only_bindings,
                        ) {
                            self.pending_presses.insert(
                                binding_id,
                                PendingModifierOnlyPress {
                                    hotkey_string,
                                    due_at: self.now + MODIFIER_ONLY_PRESS_DEBOUNCE,
                                },
                            );
                            continue;
                        }

                        self.cancel_shadowed_presses(hotkey.modifiers);
                        self.pressed.insert(binding_id.clone());
                        self.events.push((binding_id, true));
                        self.cancel_shadowed_bindings(hotkey.modifiers);
                    }
                    Some(false) => {
                        self.pending_releases.insert(
                            binding_id.clone(),
                            PendingModifierOnlyRelease {
                                hotkey_string,
                                due_at: self.now + MODIFIER_ONLY_RELEASE_DEBOUNCE,
                                force: modifier_only_release_changed_required_modifier(
                                    hotkey,
                                    effective_changed_modifier,
                                ),
                                observed_fn_hold: None,
                                adaptive: None,
                            },
                        );
                        self.pending_presses.remove(&binding_id);
                    }
                    None => {}
                }
            }

            self.process_pending_presses();
            self.process_pending_releases();
        }

        fn advance(&mut self, duration: Duration) {
            self.now += duration;
            self.process_pending_releases();
            self.process_pending_presses();
        }

        fn cancel_shadowed_presses(&mut self, active_modifiers: handy_keys::Modifiers) {
            let shadowed: Vec<String> = self
                .pending_presses
                .iter()
                .filter_map(|(binding_id, pending)| {
                    let hotkey = pending.hotkey_string.parse::<Hotkey>().ok()?;
                    modifier_family_signature_is_strict_subset(hotkey.modifiers, active_modifiers)
                        .then(|| binding_id.clone())
                })
                .collect();

            for binding_id in shadowed {
                self.pending_presses.remove(&binding_id);
            }
        }

        fn cancel_shadowed_bindings(&mut self, active_modifiers: handy_keys::Modifiers) {
            let modifier_only_bindings = self.binding_map();
            let shadowed: Vec<String> = self
                .pressed
                .iter()
                .filter_map(|binding_id| {
                    let (hotkey, _) = modifier_only_bindings.get(binding_id)?;
                    modifier_family_signature_is_strict_subset(hotkey.modifiers, active_modifiers)
                        .then(|| binding_id.clone())
                })
                .collect();

            for binding_id in shadowed {
                self.pressed.remove(&binding_id);
                self.active_push_to_talk.remove(&binding_id);
                self.pending_releases.remove(&binding_id);
                self.events.push((binding_id, false));
            }
        }

        fn process_pending_presses(&mut self) {
            let modifier_only_bindings = self.binding_map();
            let active_modifiers = self.tracker.modifiers();
            let mut completed_presses = Vec::new();
            let mut cancelled_presses = Vec::new();

            for (binding_id, pending) in self.pending_presses.iter() {
                let Some((hotkey, _)) = modifier_only_bindings.get(binding_id) else {
                    cancelled_presses.push(binding_id.clone());
                    continue;
                };

                if self.pressed.contains(binding_id)
                    || modifier_only_press_is_shadowed_by_active_or_releasing_superset(
                        binding_id,
                        hotkey.modifiers,
                        &modifier_only_bindings,
                        &self.pressed,
                        &self.pending_releases,
                    )
                    || !modifier_families_match_exact(hotkey.modifiers, active_modifiers)
                {
                    cancelled_presses.push(binding_id.clone());
                    continue;
                }

                if self.now >= pending.due_at {
                    completed_presses.push((binding_id.clone(), pending.hotkey_string.clone()));
                }
            }

            for binding_id in cancelled_presses {
                self.pending_presses.remove(&binding_id);
            }

            for (binding_id, _) in completed_presses {
                self.pending_presses.remove(&binding_id);
                self.pressed.insert(binding_id.clone());
                self.events.push((binding_id, true));
            }
        }

        fn process_pending_releases(&mut self) {
            let modifier_only_bindings = self.binding_map();
            let active_modifiers = self.tracker.modifiers();
            let mut completed_releases = Vec::new();
            let mut cancelled_releases = Vec::new();

            for (binding_id, pending) in self.pending_releases.iter() {
                let Some((hotkey, _)) = modifier_only_bindings.get(binding_id) else {
                    cancelled_releases.push(binding_id.clone());
                    continue;
                };

                if !pending.force
                    && modifier_families_match_exact(hotkey.modifiers, active_modifiers)
                {
                    cancelled_releases.push(binding_id.clone());
                    continue;
                }

                if self.now >= pending.due_at {
                    completed_releases.push(binding_id.clone());
                }
            }

            for binding_id in cancelled_releases {
                self.pending_releases.remove(&binding_id);
            }

            for binding_id in completed_releases {
                self.pending_releases.remove(&binding_id);
                self.pressed.remove(&binding_id);
                self.events.push((binding_id, false));
            }
        }

        fn assert_no_plain_transcribe_press(&self) {
            assert!(
                !self
                    .events
                    .iter()
                    .any(|(binding_id, is_pressed)| binding_id == "transcribe" && *is_pressed),
                "plain fn transcribe dispatched unexpectedly: {:?}",
                self.events
            );
        }
    }

    #[test]
    fn shadowed_modifier_only_press_is_cancelled_by_more_specific_chord() {
        let mut pending = HashMap::new();
        pending.insert(
            "transcribe".to_string(),
            PendingModifierOnlyPress {
                hotkey_string: "fn".to_string(),
                due_at: Instant::now(),
            },
        );

        cancel_shadowed_modifier_only_presses(
            &mut pending,
            handy_keys::Modifiers::OPT | handy_keys::Modifiers::FN,
        );

        assert!(pending.is_empty());
    }

    #[test]
    fn ask_selection_chord_never_dispatches_plain_fn_across_press_and_release_orders() {
        let binding_orders = [["transcribe", "edit_mode"], ["edit_mode", "transcribe"]];
        let press_orders = [
            [handy_keys::Modifiers::OPT, handy_keys::Modifiers::FN],
            [handy_keys::Modifiers::FN, handy_keys::Modifiers::OPT],
        ];
        let release_orders = [
            [handy_keys::Modifiers::OPT, handy_keys::Modifiers::FN],
            [handy_keys::Modifiers::FN, handy_keys::Modifiers::OPT],
        ];

        for binding_order in binding_orders {
            for press_order in press_orders {
                for release_order in release_orders {
                    let mut scenario = ModifierOnlyScenario::new(&binding_order);
                    scenario.send_modifier(press_order[0], true);
                    scenario.advance(Duration::from_millis(20));
                    scenario.send_modifier(press_order[1], true);
                    scenario.advance(Duration::from_millis(120));
                    scenario.send_modifier(release_order[0], false);
                    scenario.advance(Duration::from_millis(20));
                    scenario.send_modifier(release_order[1], false);
                    scenario.advance(Duration::from_millis(600));

                    scenario.assert_no_plain_transcribe_press();
                    assert!(
                        scenario
                            .events
                            .iter()
                            .any(|(binding_id, is_pressed)| binding_id == "edit_mode"
                                && *is_pressed),
                        "edit_mode did not dispatch for binding_order={:?}, press_order={:?}, release_order={:?}; events={:?}",
                        binding_order,
                        press_order,
                        release_order,
                        scenario.events
                    );
                }
            }
        }
    }

    #[test]
    fn repeated_ask_selection_chords_do_not_fall_back_to_plain_fn() {
        let mut scenario = ModifierOnlyScenario::new(&["transcribe", "edit_mode"]);

        for _ in 0..25 {
            scenario.send_modifier(handy_keys::Modifiers::OPT, true);
            scenario.advance(Duration::from_millis(15));
            scenario.send_modifier(handy_keys::Modifiers::FN, true);
            scenario.advance(Duration::from_millis(90));
            scenario.send_modifier(handy_keys::Modifiers::OPT, false);
            scenario.advance(Duration::from_millis(15));
            scenario.send_modifier(handy_keys::Modifiers::FN, false);
            scenario.advance(Duration::from_millis(250));
        }

        scenario.assert_no_plain_transcribe_press();
        assert_eq!(
            scenario
                .events
                .iter()
                .filter(|(binding_id, is_pressed)| binding_id == "edit_mode" && *is_pressed)
                .count(),
            25
        );
    }

    #[test]
    fn late_superset_chord_replaces_already_started_plain_fn() {
        let mut scenario = ModifierOnlyScenario::new(&["transcribe", "edit_mode"]);

        scenario.send_modifier(handy_keys::Modifiers::FN, true);
        scenario.advance(MODIFIER_ONLY_PRESS_DEBOUNCE + Duration::from_millis(25));
        assert!(
            scenario
                .events
                .iter()
                .any(|(binding_id, is_pressed)| binding_id == "transcribe" && *is_pressed),
            "plain fn should start quickly for responsive transcription feedback"
        );

        scenario.send_modifier(handy_keys::Modifiers::OPT, true);
        scenario.advance(Duration::from_millis(120));
        scenario.send_modifier(handy_keys::Modifiers::OPT, false);
        scenario.advance(Duration::from_millis(20));
        scenario.send_modifier(handy_keys::Modifiers::FN, false);
        scenario.advance(Duration::from_millis(600));

        assert!(
            scenario
                .events
                .iter()
                .any(|(binding_id, is_pressed)| binding_id == "transcribe" && !*is_pressed),
            "late ask-selection chord should cancel the already-started plain fn path: {:?}",
            scenario.events
        );
        assert!(
            scenario
                .events
                .iter()
                .any(|(binding_id, is_pressed)| binding_id == "edit_mode" && *is_pressed),
            "late ask-selection chord should start edit_mode: {:?}",
            scenario.events
        );
        let edit_mode_press = scenario
            .events
            .iter()
            .position(|(binding_id, is_pressed)| binding_id == "edit_mode" && *is_pressed)
            .expect("edit_mode press should be present");
        let transcribe_release = scenario
            .events
            .iter()
            .position(|(binding_id, is_pressed)| binding_id == "transcribe" && !*is_pressed)
            .expect("transcribe release should be present");
        assert!(
            edit_mode_press < transcribe_release,
            "edit_mode must claim the recording before transcribe release stops it: {:?}",
            scenario.events
        );
    }

    #[test]
    fn option_then_right_control_reported_fn_dispatches_ask_selection() {
        let mut scenario = ModifierOnlyScenario::new(&["transcribe", "edit_mode"]);

        scenario.send_modifier(handy_keys::Modifiers::OPT_LEFT, true);
        scenario.advance(Duration::from_millis(20));
        scenario.send_modifier(handy_keys::Modifiers::CTRL_RIGHT, true);
        scenario.advance(Duration::from_millis(120));
        scenario.send_modifier(handy_keys::Modifiers::CTRL_RIGHT, false);
        scenario.advance(Duration::from_millis(20));
        scenario.send_modifier(handy_keys::Modifiers::OPT_LEFT, false);
        scenario.advance(Duration::from_millis(600));

        scenario.assert_no_plain_transcribe_press();
        assert!(
            scenario
                .events
                .iter()
                .any(|(binding_id, is_pressed)| binding_id == "edit_mode" && *is_pressed),
            "option+right-control reported Fn should dispatch edit_mode; events={:?}",
            scenario.events
        );
    }

    #[test]
    fn ask_selection_after_normal_fn_transcription_does_not_paste() {
        let mut scenario = ModifierOnlyScenario::new(&["transcribe", "edit_mode"]);

        scenario.send_modifier(handy_keys::Modifiers::FN, true);
        scenario.advance(MODIFIER_ONLY_PRESS_DEBOUNCE + Duration::from_millis(1));
        scenario.send_modifier(handy_keys::Modifiers::FN, false);
        scenario.advance(MODIFIER_ONLY_RELEASE_DEBOUNCE + Duration::from_millis(1));

        assert!(
            scenario
                .events
                .iter()
                .any(|(binding_id, is_pressed)| binding_id == "transcribe" && *is_pressed),
            "normal fn transcribe did not dispatch before ask-selection sequence"
        );

        scenario.events.clear();
        scenario.send_modifier(handy_keys::Modifiers::OPT, true);
        scenario.advance(Duration::from_millis(20));
        scenario.send_modifier(handy_keys::Modifiers::FN, true);
        scenario.advance(Duration::from_millis(120));
        scenario.send_modifier(handy_keys::Modifiers::OPT, false);
        scenario.advance(Duration::from_millis(20));
        scenario.send_modifier(handy_keys::Modifiers::FN, false);
        scenario.advance(Duration::from_millis(600));

        scenario.assert_no_plain_transcribe_press();
        assert!(
            scenario
                .events
                .iter()
                .any(|(binding_id, is_pressed)| binding_id == "edit_mode" && *is_pressed),
            "edit_mode did not dispatch after normal fn transcription; events={:?}",
            scenario.events
        );
    }

    #[test]
    fn modifier_only_tracker_recovers_unfresh_command_before_fn_press() {
        let mut tracker = ModifierOnlyTracker::default();
        let now = Instant::now();
        tracker.active[3] = true;
        tracker.last_pressed_at[3] =
            Some(now - MODIFIER_ONLY_CHORD_WINDOW - Duration::from_millis(1));

        let event = KeyEvent {
            modifiers: handy_keys::Modifiers::CMD_LEFT | handy_keys::Modifiers::FN,
            key: None,
            is_key_down: true,
            changed_modifier: Some(handy_keys::Modifiers::FN),
        };

        tracker.clear_stale_before_modifier_press(&event, now, true);
        tracker.apply(&event, now);

        assert_eq!(tracker.modifiers(), handy_keys::Modifiers::FN);
    }

    #[test]
    fn modifier_only_tracker_rejects_stale_multi_modifier_chord_press() {
        let mut tracker = ModifierOnlyTracker::default();
        let now = Instant::now();
        tracker.active[3] = true;
        tracker.last_pressed_at[3] =
            Some(now - MODIFIER_ONLY_CHORD_WINDOW - Duration::from_millis(1));

        let event = KeyEvent {
            modifiers: handy_keys::Modifiers::CMD_LEFT | handy_keys::Modifiers::FN,
            key: None,
            is_key_down: true,
            changed_modifier: Some(handy_keys::Modifiers::FN),
        };

        tracker.clear_stale_before_modifier_press(&event, now, true);
        tracker.apply(&event, now);

        let hotkey: Hotkey = "command+fn".parse().unwrap();
        assert!(!tracker.modifier_only_press_is_fresh(hotkey, now));
    }

    #[test]
    fn command_with_punctuation_or_a_digit_is_a_complete_shortcut() {
        for raw in ["command_left+/", "command_right+'", "command+0"] {
            validate_shortcut(raw).unwrap();
            let normalized = normalize_shortcut_for_registration(raw);
            let hotkey = normalized.parse::<Hotkey>().unwrap();
            assert!(hotkey.key.is_some());
            assert!(hotkey.modifiers.contains(handy_keys::Modifiers::CMD));
            super::super::tauri_impl::validate_shortcut(&normalized).unwrap();
            normalized
                .parse::<tauri_plugin_global_shortcut::Shortcut>()
                .unwrap();
        }
    }

    #[test]
    fn validate_shortcut_rejects_single_non_fn_modifier() {
        assert!(validate_shortcut("ctrl").is_err());
    }

    #[test]
    fn push_to_talk_guard_releases_on_main_key_up() {
        let hotkey: Hotkey = "ctrl+space".parse().unwrap();
        let event = KeyEvent {
            modifiers: handy_keys::Modifiers::CTRL,
            key: hotkey.key,
            is_key_down: false,
            changed_modifier: None,
        };

        assert!(push_to_talk_guard_should_release(
            hotkey,
            handy_keys::Modifiers::empty(),
            event.changed_modifier,
            &event
        ));
    }

    #[test]
    fn push_to_talk_guard_releases_when_required_modifier_is_lost() {
        let hotkey: Hotkey = "ctrl+space".parse().unwrap();
        let event = KeyEvent {
            modifiers: handy_keys::Modifiers::empty(),
            key: None,
            is_key_down: false,
            changed_modifier: Some(handy_keys::Modifiers::CTRL),
        };

        assert!(push_to_talk_guard_should_release(
            hotkey,
            handy_keys::Modifiers::empty(),
            event.changed_modifier,
            &event
        ));
    }

    #[test]
    fn push_to_talk_guard_ignores_unrelated_key_activity_while_combo_is_held() {
        let hotkey: Hotkey = "ctrl+space".parse().unwrap();
        let event = KeyEvent {
            modifiers: handy_keys::Modifiers::CTRL,
            key: "a".parse().ok(),
            is_key_down: true,
            changed_modifier: None,
        };

        assert!(!push_to_talk_guard_should_release(
            hotkey,
            handy_keys::Modifiers::empty(),
            event.changed_modifier,
            &event
        ));
    }
}

/// Register the cancel shortcut (called when recording starts)
pub fn register_cancel_shortcut(app: &AppHandle) {
    // Disabled on Linux due to instability
    #[cfg(target_os = "linux")]
    {
        let _ = app;
        return;
    }

    #[cfg(not(target_os = "linux"))]
    {
        let app_clone = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Some(cancel_binding) = get_settings(&app_clone).bindings.get("cancel").cloned() {
                if let Some(state) = app_clone.try_state::<HandyKeysState>() {
                    if let Err(e) = state.register(&cancel_binding) {
                        error!("Failed to register cancel shortcut: {}", e);
                    }
                }
            }
        });
    }
}

/// Unregister the cancel shortcut (called when recording stops)
pub fn unregister_cancel_shortcut(app: &AppHandle) {
    #[cfg(target_os = "linux")]
    {
        let _ = app;
        return;
    }

    #[cfg(not(target_os = "linux"))]
    {
        let app_clone = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Some(cancel_binding) = get_settings(&app_clone).bindings.get("cancel").cloned() {
                if let Some(state) = app_clone.try_state::<HandyKeysState>() {
                    let _ = state.unregister(&cancel_binding);
                }
            }
        });
    }
}

/// Register a shortcut
pub fn register_shortcut(app: &AppHandle, binding: ShortcutBinding) -> Result<(), String> {
    let state = app
        .try_state::<HandyKeysState>()
        .ok_or("HandyKeysState not initialized")?;
    state.register(&binding)
}

/// Unregister a shortcut
pub fn unregister_shortcut(app: &AppHandle, binding: ShortcutBinding) -> Result<(), String> {
    let state = app
        .try_state::<HandyKeysState>()
        .ok_or("HandyKeysState not initialized")?;
    state.unregister(&binding)
}

/// Start key recording mode
#[tauri::command]
#[specta::specta]
pub fn start_handy_keys_recording(app: AppHandle, binding_id: String) -> Result<(), String> {
    let settings = get_settings(&app);
    if settings.keyboard_implementation != settings::KeyboardImplementation::HandyKeys {
        return Err("handy-keys is not the active keyboard implementation".into());
    }

    let state = app
        .try_state::<HandyKeysState>()
        .ok_or("HandyKeysState not initialized")?;
    state.start_recording(&app, binding_id)
}

/// Stop key recording mode
#[tauri::command]
#[specta::specta]
pub fn stop_handy_keys_recording(app: AppHandle) -> Result<(), String> {
    let settings = get_settings(&app);
    if settings.keyboard_implementation != settings::KeyboardImplementation::HandyKeys {
        return Err("handy-keys is not the active keyboard implementation".into());
    }

    let state = app
        .try_state::<HandyKeysState>()
        .ok_or("HandyKeysState not initialized")?;
    state.stop_recording()
}
