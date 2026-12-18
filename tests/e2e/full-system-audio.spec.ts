import { expect, test, type Page, type TestInfo } from "@playwright/test";
import { indexTurns } from "../../src/components/workspace/activeTurns";
import type { MeetingPlayback, MeetingStatus } from "../../src/bindings";

type SessionWindowState = {
  stage: string;
  title: string;
  subtitle: string;
  progressLabel: string;
  progressValue: number;
  summaryText: string | null;
  rawTranscriptText: string | null;
  historyEntryId: number | null;
  finishingOperationId?: number;
};

type FullSystemAudioTestState = {
  useSettingsIpc?: boolean;
  delayKeyStatus?: boolean;
  permissions?: { microphone: boolean | "timeout"; accessibility: boolean };
  savedElevenLabsKey?: boolean;
  holdTurboSave?: boolean;
  cohereDownload?: "missing" | "ready";
  settings: {
    record_full_system_audio: boolean;
    always_on_microphone: boolean;
    selected_microphone: string;
    clamshell_microphone: string;
    selected_output_device: string;
    push_to_talk: boolean;
    onboarding_completed: boolean;
    keyboard_implementation: "tauri" | "handy_keys";
    post_process_enabled: boolean;
    byok_enabled: boolean;
    debug_mode: boolean;
    show_tray_icon: boolean;
    bindings: Record<
      string,
      {
        name: string;
        description: string;
        default_binding: string;
        current_binding: string;
      }
    >;
  };
  defaultSettings: {
    record_full_system_audio: boolean;
    always_on_microphone: boolean;
    selected_microphone: string;
    clamshell_microphone: string;
    selected_output_device: string;
    push_to_talk: boolean;
    onboarding_completed: boolean;
    keyboard_implementation: "tauri";
    post_process_enabled: boolean;
    byok_enabled: boolean;
    debug_mode: boolean;
    show_tray_icon: boolean;
    bindings: Record<
      string,
      {
        name: string;
        description: string;
        default_binding: string;
        current_binding: string;
      }
    >;
  };
  installAccess: {
    install_id: string;
    device_fingerprint_hash: string;
    trial_state: "linked";
    access_state: "subscribed";
    entitlement_state: "active";
    byok_enabled: boolean;
    byok_validation_state: "unvalidated";
    has_byok_secret: boolean;
    has_install_token: boolean;
    dev_access_override: string | null;
  };
  customSounds: { start: boolean; stop: boolean };
  invokedCommands: Array<{
    cmd: string;
    args: Record<string, unknown>;
  }>;
  startedFullSystemAudioSessions: number;
  stoppedFullSystemAudioSessions: number;
  historyDelayMs?: number;
  copyLatestResult?: boolean;
  historyEntries: Array<{
    id: number;
    file_name: string;
    timestamp: number;
    saved: boolean;
    title: string;
    transcription_text: string;
    post_processed_text: string | null;
    post_process_prompt: string | null;
    recording_source: string;
    has_video?: boolean;
    meeting?: MeetingStatus;
  }>;
  meetingFeed?: { folder: string | null; screen: string };
  meetingPlayback?: Record<number, MeetingPlayback>;
  meetingDisplays?: Array<{
    id: number;
    name: string;
    thumbnail: string | null;
  }>;
  startFullSystemAudioSessionEvent?: SessionWindowState;
  stopFullSystemAudioSessionEvent?: SessionWindowState;
  sessionWindowState?: SessionWindowState;
  commandFailures?: Record<
    string,
    { error: string; persistedAlwaysOn?: boolean; transport?: boolean }
  >;
  fullSystemAudio: {
    supportStatus: {
      supported: boolean;
      reason: string;
    };
    readinessStatus: {
      supported: boolean;
      ready: boolean;
      reason: string;
    };
  };
};

declare global {
  interface Window {
    __testState: FullSystemAudioTestState;
    __showSettings: () => void;
    __historyUpdated: (id: number) => void;
    __meetingReleased: (operationId: number) => void;
    __holdHistoryDetail?: boolean;
    __releaseHistoryDetail?: () => void;
  }
}

const bindings = {
  transcribe: {
    name: "Transcribe Shortcut",
    description: "The keyboard shortcut to record and transcribe your voice.",
    default_binding: "ctrl+space",
    current_binding: "ctrl+space",
  },
  transcribe_full_system_audio: {
    name: "Meeting Recording Shortcut",
    description:
      "A dedicated shortcut that starts and stops meeting recording.",
    default_binding: "ctrl+fn",
    current_binding: "ctrl+fn",
  },
  transcribe_with_post_process: {
    name: "Post-Processing Hotkey",
    description:
      "Optional: A dedicated hotkey that always applies AI post-processing to your transcription.",
    default_binding: "ctrl+shift+space",
    current_binding: "ctrl+shift+space",
  },
  edit_mode: {
    name: "Ask Selection Shortcut",
    description: "Ask a spoken question about selected text.",
    default_binding: "ctrl+shift+e",
    current_binding: "ctrl+shift+e",
  },
  copy_last_transcript: {
    name: "Copy Last Transcript Shortcut",
    description: "Copy the most recent transcript to the clipboard.",
    default_binding: "ctrl+shift+c",
    current_binding: "ctrl+shift+c",
  },
  cancel: {
    name: "Cancel Shortcut",
    description: "The keyboard shortcut to cancel the current recording.",
    default_binding: "escape",
    current_binding: "escape",
  },
};

const createTestState = (
  recordFullSystemAudio: boolean,
  supported: boolean,
): FullSystemAudioTestState => ({
  settings: {
    record_full_system_audio: recordFullSystemAudio,
    always_on_microphone: false,
    selected_microphone: "Default",
    clamshell_microphone: "Default",
    selected_output_device: "Default",
    push_to_talk: false,
    onboarding_completed: true,
    keyboard_implementation: "tauri",
    post_process_enabled: false,
    byok_enabled: false,
    debug_mode: false,
    show_tray_icon: true,
    bindings,
  },
  defaultSettings: {
    record_full_system_audio: false,
    always_on_microphone: false,
    selected_microphone: "Default",
    clamshell_microphone: "Default",
    selected_output_device: "Default",
    push_to_talk: false,
    onboarding_completed: true,
    keyboard_implementation: "tauri",
    post_process_enabled: false,
    byok_enabled: false,
    debug_mode: false,
    show_tray_icon: true,
    bindings,
  },
  installAccess: {
    install_id: "test-install-id",
    device_fingerprint_hash: "test-fingerprint",
    trial_state: "linked",
    access_state: "subscribed",
    entitlement_state: "active",
    byok_enabled: false,
    byok_validation_state: "unvalidated",
    has_byok_secret: false,
    has_install_token: false,
    dev_access_override: null,
  },
  customSounds: { start: true, stop: true },
  invokedCommands: [],
  startedFullSystemAudioSessions: 0,
  stoppedFullSystemAudioSessions: 0,
  historyEntries: [],
  fullSystemAudio: supported
    ? {
        supportStatus: {
          supported: true,
          reason: "Full-system audio recording is supported on this host.",
        },
        readinessStatus: {
          supported: true,
          ready: true,
          reason: "Screen Recording access is ready.",
        },
      }
    : {
        supportStatus: {
          supported: false,
          reason: "This feature is available only on macOS 13 or later.",
        },
        readinessStatus: {
          supported: false,
          ready: false,
          reason:
            "Screen Recording access is required before this can be enabled. Microphone access alone is not enough.",
        },
      },
});

function clipboardWrites(page: Page) {
  return page.evaluate(() =>
    window.__testState.invokedCommands
      .filter((c) => c.cmd === "plugin:clipboard-manager|write_text")
      .map((c) => c.args.text),
  );
}

function meetingAudioUrl() {
  const wav = Buffer.alloc(44 + 8000 * 10, 128);
  wav.write("RIFF");
  wav.writeUInt32LE(wav.length - 8, 4);
  wav.write("WAVEfmt ", 8);
  wav.writeUInt32LE(16, 16);
  wav.writeUInt16LE(1, 20);
  wav.writeUInt16LE(1, 22);
  wav.writeUInt32LE(8000, 24);
  wav.writeUInt32LE(8000, 28);
  wav.writeUInt16LE(1, 32);
  wav.writeUInt16LE(8, 34);
  wav.write("data", 36);
  wav.writeUInt32LE(wav.length - 44, 40);
  return "data:audio/wav;base64," + wav.toString("base64");
}

async function installBrowserMocks(
  page: Page,
  state: FullSystemAudioTestState,
) {
  await page.addInitScript((testState) => {
    const callbacks = new Map<number, (payload: unknown) => void>();
    const eventListeners = new Map<
      number,
      { event: string; handler: number }
    >();
    let nextCallbackId = 1;
    let nextEventId = 1;
    let turboSaveInProgress = false;
    const hasElevenLabsKey = () =>
      localStorage.getItem("mock-elevenlabs-saved") === null
        ? Boolean(testState.savedElevenLabsKey)
        : localStorage.getItem("mock-elevenlabs-saved") === "true";

    const dispatchTauriEvent = (event: string, payload: unknown) => {
      eventListeners.forEach((listener, id) => {
        if (listener.event !== event) {
          return;
        }

        callbacks.get(listener.handler)?.({
          event,
          id,
          payload,
        });
      });
    };

    window.__testState = testState;
    window.__showSettings = () => dispatchTauriEvent("show-settings", null);
    window.__historyUpdated = (id) => dispatchTauriEvent("history-updated", id);
    window.__meetingReleased = (id) =>
      dispatchTauriEvent("meeting-released", id);
    if (!testState.useSettingsIpc) {
      (
        window as unknown as { __UTTR_E2E__: FullSystemAudioTestState }
      ).__UTTR_E2E__ = testState;
    }
    (window as unknown as { isTauri: boolean }).isTauri = true;
    (
      window as unknown as {
        __TAURI_OS_PLUGIN_INTERNALS__: {
          platform: string;
          os_type: string;
          family: string;
          arch: string;
          eol: string;
          version: string;
          exe_extension: string;
        };
      }
    ).__TAURI_OS_PLUGIN_INTERNALS__ = {
      platform: "macos",
      os_type: "macos",
      family: "unix",
      arch: "aarch64",
      eol: "\n",
      version: testState.meetingDisplays ? "15.0" : "14.0",
      exe_extension: "",
    };
    (
      window as unknown as {
        __TAURI_EVENT_PLUGIN_INTERNALS__: {
          unregisterListener: () => void;
        };
      }
    ).__TAURI_EVENT_PLUGIN_INTERNALS__ = {
      unregisterListener: (_event: string, eventId: number) => {
        eventListeners.delete(eventId);
      },
    };
    (
      window as unknown as {
        __TAURI_INTERNALS__: {
          invoke: (
            cmd: string,
            args?: Record<string, unknown>,
          ) => Promise<unknown>;
          transformCallback: (
            callback: (payload: unknown) => void,
            once?: boolean,
          ) => number;
          unregisterCallback: (id: number) => void;
          runCallback: (id: number, payload: unknown) => void;
          callbacks: Map<number, (payload: unknown) => void>;
          convertFileSrc: (filePath: string) => string;
          metadata: {
            currentWindow: { label: string };
            currentWebview: { windowLabel: string; label: string };
          };
        };
      }
    ).__TAURI_INTERNALS__ = {
      async invoke(cmd: string, args: Record<string, unknown> = {}) {
        const e2eState = testState;
        e2eState.invokedCommands.push({ cmd, args });

        const failure = e2eState.commandFailures?.[cmd];
        if (failure) {
          if (failure.persistedAlwaysOn !== undefined) {
            e2eState.settings.always_on_microphone = failure.persistedAlwaysOn;
          }
          // Native command errors reject with strings, while IPC failures throw.
          throw failure.transport ? new Error(failure.error) : failure.error;
        }

        switch (cmd) {
          case "plugin:app|version":
            return "0.1.2-test";
          case "plugin:macos-permissions|check_accessibility_permission":
            return e2eState.permissions?.accessibility ?? true;
          case "plugin:macos-permissions|check_microphone_permission":
            if (e2eState.permissions?.microphone === "timeout") {
              await new Promise((resolve) =>
                window.addEventListener("resolve-mic", resolve, { once: true }),
              );
              return true;
            }
            return e2eState.permissions?.microphone ?? true;
          case "plugin:macos-permissions|request_accessibility_permission":
          case "plugin:macos-permissions|request_microphone_permission":
            return null;
          case "plugin:event|emit":
            return null;
          case "plugin:event|listen": {
            const eventId = nextEventId++;
            eventListeners.set(eventId, {
              event: String(args.event),
              handler: Number(args.handler),
            });
            return eventId;
          }
          case "plugin:event|unlisten":
            eventListeners.delete(Number(args.eventId));
            return null;
          case "plugin:clipboard-manager|write_text":
          case "plugin:window|close":
          case "plugin:process|exit":
            return null;
          case "copy_latest_transcript":
            return e2eState.copyLatestResult ?? false;
          case "get_current_model": {
            const saved =
              localStorage.getItem("mock-selected-model") ??
              (testState.settings.onboarding_completed
                ? "parakeet-tdt-0.6b-v3"
                : "");
            if (turboSaveInProgress) {
              // Deliver an engine-triggered read after the new preference has been committed.
              await new Promise((resolve) =>
                window.addEventListener("release-stale-model", resolve, {
                  once: true,
                }),
              );
            }
            return saved;
          }
          case "set_active_model":
            if (
              e2eState.holdTurboSave &&
              args.modelId === "groq-whisper-large-v3-turbo"
            ) {
              await new Promise((resolve) =>
                window.addEventListener("commit-model", resolve, {
                  once: true,
                }),
              );
              turboSaveInProgress = true;
            }
            if (
              args.modelId !== "elevenlabs-scribe-v3-live" &&
              args.modelId !== "soniox-stt-rt-v6"
            ) {
              dispatchTauriEvent("model-state-changed", {
                event_type: "loading_started",
                model_id: args.modelId,
              });
            }
            localStorage.setItem("mock-selected-model", String(args.modelId));
            turboSaveInProgress = false;
            dispatchTauriEvent("settings-changed", {
              setting: "scribe_live_dictation",
              value: args.modelId === "elevenlabs-scribe-v3-live",
            });
            dispatchTauriEvent("settings-changed", {
              setting: "soniox_live_dictation",
              value: args.modelId === "soniox-stt-rt-v6",
            });
            dispatchTauriEvent("model-state-changed", null);
            return null;
          case "get_post_process_api_key_statuses":
            if (testState.delayKeyStatus)
              await new Promise((resolve) =>
                window.addEventListener("resolve-keys", resolve, {
                  once: true,
                }),
              );
            return {
              elevenlabs: hasElevenLabsKey(),
              soniox: localStorage.getItem("mock-soniox-saved") === "true",
            };
          case "change_post_process_api_key_setting":
            if (
              args.providerId !== "elevenlabs" &&
              args.providerId !== "soniox"
            )
              return null;
            localStorage.setItem(
              "mock-" + args.providerId + "-saved",
              String(Boolean(args.apiKey)),
            );
            return null;
          case "has_any_models_available":
            return true;
          case "cancel_download":
            window.dispatchEvent(new Event("cancel-install"));
            return null;
          case "download_model": {
            if (
              !testState.cohereDownload ||
              args.modelId !== "cohere-transcribe-2.0"
            ) {
              throw new Error("Unexpected download");
            }
            const id = args.modelId;
            dispatchTauriEvent("model-download-progress", {
              model_id: id,
              downloaded: 42,
              total: 100,
              percentage: 42,
            });
            const completed = await new Promise<boolean>((resolve) => {
              window.addEventListener("finish-install", () => resolve(true), {
                once: true,
              });
              window.addEventListener("cancel-install", () => resolve(false), {
                once: true,
              });
            });
            if (!completed) {
              dispatchTauriEvent("model-download-cancelled", id);
              throw "Download cancelled";
            }
            dispatchTauriEvent("model-extraction-started", id);
            await new Promise((resolve) =>
              window.addEventListener("finish-extraction", resolve, {
                once: true,
              }),
            );
            testState.cohereDownload = "ready";
            dispatchTauriEvent("model-extraction-completed", id);
            dispatchTauriEvent("model-download-complete", id);
            return null;
          }
          case "get_available_models":
            return [
              {
                id: "parakeet-tdt-0.6b-v3",
                name: "Parakeet",
                description: "Test model",
                filename: "parakeet.bin",
                url: null,
                size_mb: 478,
                is_downloaded: testState.settings.onboarding_completed,
                is_downloading: false,
                partial_size: 0,
                is_directory: false,
                engine_type: "Parakeet" as const,
                accuracy_score: 1,
                speed_score: 1,
                supports_translation: false,
                is_recommended: !testState.cohereDownload,
                supported_languages: ["en"],
                is_custom: false,
              },
              {
                id: "cohere-transcribe-2.0",
                name: "Cohere Transcribe 2",
                description:
                  "Runs on your Mac with 8-bit MLX. Supports 14 languages.",
                filename: "cohere-transcribe-2.0-8bit",
                url: testState.cohereDownload
                  ? "https://example.org/model/"
                  : null,
                size_mb: 2582,
                is_downloaded: testState.cohereDownload !== "missing",
                is_downloading: false,
                partial_size: 0,
                is_directory: true,
                engine_type: "Cohere" as const,
                accuracy_score: 0.85,
                speed_score: 0.8,
                supports_translation: false,
                is_recommended: Boolean(testState.cohereDownload),
                supported_languages: ["en", "fr"],
                is_custom: false,
              },
              ...[
                [
                  "groq-whisper-large-v3",
                  "Groq Whisper Large V3",
                  "Higher quality.",
                ],
                [
                  "openai-gpt-4o-transcribe",
                  "OpenAI GPT-4o Transcribe",
                  "Accuracy-first dictation.",
                ],
                [
                  "groq-whisper-large-v3-turbo",
                  "Groq Whisper Large V3 Turbo",
                  "Extremely fast.",
                ],
                [
                  "soniox-stt-rt-v6",
                  "Soniox STT v6 Live",
                  "Realtime microphone dictation.",
                ],
                [
                  "elevenlabs-scribe-v3-live",
                  "ElevenLabs Scribe v3 Live",
                  "Realtime microphone dictation.",
                ],
              ].map(([id, name, description]) => ({
                id,
                name,
                description,
                is_downloaded: true,
                supported_languages: /^(elevenlabs|soniox)-/.test(id)
                  ? []
                  : ["en", "es"],
                accuracy_score: /^(elevenlabs|soniox)-/.test(id) ? 0 : 0.9,
                speed_score: 0.98,
                supports_translation: id.startsWith("groq"),
              })),
            ];
          case "get_transcription_model_status":
            return "parakeet-tdt-0.6b-v3";
          case "get_app_settings":
            return {
              ...e2eState.settings,
              soniox_live_dictation:
                localStorage.getItem("mock-selected-model") ===
                "soniox-stt-rt-v6",
              scribe_live_dictation:
                localStorage.getItem("mock-selected-model") ===
                "elevenlabs-scribe-v3-live",
            };
          case "get_default_settings":
            return e2eState.defaultSettings;
          case "refresh_install_entitlement":
          case "get_install_access_snapshot":
            return e2eState.useSettingsIpc
              ? {
                  ...e2eState.installAccess,
                  has_byok_secret:
                    hasElevenLabsKey() ||
                    localStorage.getItem("mock-soniox-saved") === "true",
                }
              : e2eState.installAccess;
          case "delete_history_entry":
            e2eState.historyEntries = e2eState.historyEntries.filter(
              (row) => row.id !== args.id,
            );
            dispatchTauriEvent("history-updated", args.id);
            return null;
          case "get_audio_file_path":
            return args.fileName;
          case "get_history_entry":
          case "get_dictation_history":
          case "get_meeting_history": {
            const status = (
              row: FullSystemAudioTestState["historyEntries"][number],
            ) =>
              row.recording_source === "full_system_audio"
                ? (row.meeting ?? {
                    audio: "ready",
                    transcript: row.transcription_text
                      ? "ready"
                      : "unavailable",
                    summary: row.post_processed_text ? "ready" : "unavailable",
                    video: row.has_video ? "ready" : "unavailable",
                  })
                : null;
            if (cmd === "get_history_entry") {
              const row = e2eState.historyEntries.find(
                (row) => row.id === args.id,
              );
              const detail = row
                ? structuredClone({ ...row, meeting: status(row) })
                : null;
              if (window.__holdHistoryDetail) {
                window.__holdHistoryDetail = false;
                await new Promise<void>((resolve) => {
                  window.__releaseHistoryDetail = resolve;
                });
              }
              return detail;
            }
            const cursor = args.cursor as {
              id: number;
              timestamp: number;
            } | null;
            const meetings = cmd === "get_meeting_history";
            const rows = e2eState.historyEntries
              .filter(
                (row) =>
                  (row.recording_source === "full_system_audio") === meetings &&
                  (!cursor ||
                    row.timestamp < cursor.timestamp ||
                    (row.timestamp === cursor.timestamp && row.id > cursor.id)),
              )
              .sort((a, b) => b.timestamp - a.timestamp || a.id - b.id);
            const entries = rows.slice(0, 20).map((row) => {
              const text = row.post_processed_text || row.transcription_text;
              return {
                id: row.id,
                file_name: row.file_name,
                timestamp: row.timestamp,
                saved: row.saved,
                display_text: meetings ? text.slice(0, 400) : text,
                meeting: status(row),
              };
            });
            const next =
              rows.length > 20
                ? { id: rows[19].id, timestamp: rows[19].timestamp }
                : null;
            if (e2eState.historyDelayMs) {
              await new Promise((resolve) =>
                setTimeout(resolve, e2eState.historyDelayMs),
              );
            }
            return meetings ? { entries, next } : entries;
          }
          case "get_meeting_playback":
            return structuredClone(
              e2eState.meetingPlayback?.[Number(args.id)] ?? null,
            );
          case "check_custom_sounds":
            return e2eState.customSounds;
          case "get_available_microphones":
          case "get_available_output_devices":
            return [];
          case "get_full_system_audio_support_status":
            return e2eState.fullSystemAudio.supportStatus;
          case "get_full_system_audio_readiness_status":
            return e2eState.fullSystemAudio.readinessStatus;
          case "set_record_full_system_audio_enabled":
            if (args.enabled) {
              e2eState.settings.record_full_system_audio = true;
            } else {
              e2eState.settings.record_full_system_audio = false;
            }

            return {
              requested_enabled: Boolean(args.enabled),
              stored_enabled: Boolean(args.enabled),
              support: e2eState.fullSystemAudio.supportStatus,
              readiness: e2eState.fullSystemAudio.readinessStatus,
            };
          case "get_meeting_feed_status":
            return e2eState.meetingFeed ?? null;
          case "get_meeting_displays":
            return e2eState.meetingDisplays;
          case "set_meeting_display_outline":
            return null;
          case "start_full_system_audio_session":
            e2eState.startedFullSystemAudioSessions += 1;
            if (e2eState.startFullSystemAudioSessionEvent) {
              e2eState.sessionWindowState =
                e2eState.startFullSystemAudioSessionEvent;
              dispatchTauriEvent(
                "session-window-state",
                e2eState.startFullSystemAudioSessionEvent,
              );
            }
            return null;
          case "stop_full_system_audio_session":
            e2eState.stoppedFullSystemAudioSessions += 1;
            if (e2eState.stopFullSystemAudioSessionEvent) {
              e2eState.sessionWindowState =
                e2eState.stopFullSystemAudioSessionEvent;
              dispatchTauriEvent(
                "session-window-state",
                e2eState.stopFullSystemAudioSessionEvent,
              );
            }
            return null;
          case "change_binding":
            return { success: true, error: null };
          case "reset_binding":
            return { success: true, error: null };
          case "start_handy_keys_recording":
          case "stop_handy_keys_recording":
          case "suspend_binding":
          case "resume_binding":
          case "initialize_input":
          case "complete_onboarding":
          case "show_main_window":
          case "log_frontend_startup":
          case "change_ptt_setting":
          case "change_audio_feedback_setting":
          case "change_audio_feedback_volume_setting":
          case "change_sound_theme_setting":
          case "change_start_hidden_setting":
          case "change_autostart_setting":
          case "change_translate_to_english_setting":
          case "change_selected_language_setting":
          case "change_overlay_position_setting":
          case "change_word_correction_threshold_setting":
          case "change_paste_method_setting":
          case "change_typing_tool_setting":
          case "change_clipboard_handling_setting":
          case "change_auto_submit_setting":
          case "change_auto_submit_key_setting":
          case "change_post_process_enabled_setting":
          case "change_post_process_base_url_setting":
          case "change_post_process_model_setting":
          case "set_post_process_provider":
          case "change_post_process_cleaning_prompt_preset":
          case "update_custom_words":
          case "change_post_process_timeout_setting":
          case "change_post_process_system_prompt_setting":
          case "change_mute_while_recording_setting":
          case "change_append_trailing_space_setting":
          case "change_app_language_setting":
          case "change_update_checks_setting":
          case "change_keyboard_implementation_setting":
          case "change_show_tray_icon_setting":
          case "update_microphone_mode":
          case "change_byok_enabled_setting":
          case "validate_byok_groq_key":
          case "set_selected_microphone":
          case "set_selected_output_device":
          case "set_clamshell_microphone":
          case "play_test_sound":
          case "get_available_typing_tools":
            return null;
          case "change_debug_mode_setting":
            e2eState.settings.debug_mode = Boolean(args.enabled);
            return null;
          default:
            throw new Error(
              `Unhandled Tauri command in full-system audio E2E mock: ${cmd}`,
            );
        }
      },
      transformCallback(callback: (payload: unknown) => void, once = false) {
        const id = nextCallbackId++;
        callbacks.set(id, (payload) => {
          if (once) {
            callbacks.delete(id);
          }
          callback(payload);
        });
        return id;
      },
      unregisterCallback(id: number) {
        callbacks.delete(id);
      },
      runCallback(id: number, payload: unknown) {
        callbacks.get(id)?.(payload);
      },
      callbacks,
      convertFileSrc(filePath: string) {
        return filePath;
      },
      metadata: {
        currentWindow: { label: "main" },
        currentWebview: { windowLabel: "main", label: "main" },
      },
    };
  }, state);
}

test("the tray show-settings event opens Settings at the top without hijacking focus changes", async ({
  page,
}, testInfo) => {
  await page.setViewportSize({ width: 920, height: 760 });
  await installBrowserMocks(page, createTestState(true, true));
  await page.goto("/");
  const settings = page.getByRole("button", { name: "Settings", exact: true });
  const files = page.getByRole("button", { name: "Files", exact: true });
  await files.click();
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(files).toHaveAttribute("aria-current", "page");

  await page.evaluate(() => window.__showSettings());
  await expect(settings).toHaveAttribute("aria-current", "page");
  const main = page.getByRole("main");
  await expect(main.getByText("Push To Talk", { exact: true })).toBeVisible();
  await main.evaluate((el) => (el.scrollTop = el.scrollHeight));
  expect(await main.evaluate((el) => el.scrollTop)).toBeGreaterThan(0);
  await page.evaluate(() => window.__showSettings());
  await expect(main).toHaveJSProperty("scrollTop", 0);
  await page.screenshot({ path: testInfo.outputPath("tray-settings.png") });
});

test("Escape dismisses the open dropdown before closing the main window", async ({
  page,
}) => {
  await installBrowserMocks(page, createTestState(true, true));
  await page.goto("/");
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const dropdown = page.locator(".dropdown-trigger").first();
  await dropdown.click();
  await expect(dropdown).toHaveAttribute("aria-expanded", "true");
  const windowActions = () =>
    page.evaluate(() =>
      window.__testState.invokedCommands.filter(({ cmd }) =>
        ["plugin:window|close", "plugin:process|exit"].includes(cmd),
      ),
    );
  await page.keyboard.press("Escape");
  await expect(dropdown).toHaveAttribute("aria-expanded", "false");
  await page.keyboard.press("Shift+Escape");
  expect(await windowActions()).toEqual([]);
  await page.keyboard.press("Escape");
  await expect
    .poll(windowActions)
    .toEqual([{ cmd: "plugin:window|close", args: { label: "main" } }]);
});

for (const keyboard of ["tauri", "handy_keys"] as const) {
  test(`Escape cancels ${keyboard} shortcut editing without closing Uttr`, async ({
    page,
  }) => {
    const state = createTestState(true, true);
    state.settings.keyboard_implementation = keyboard;
    await installBrowserMocks(page, state);
    await page.goto("/");
    await page.getByRole("button", { name: "Settings", exact: true }).click();
    const shortcut = page.getByRole("main").getByRole("button", {
      name: "Ctrl + Space",
      exact: true,
    });
    await shortcut.click();
    await expect(
      page.getByText("Press keys...", { exact: true }),
    ).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(shortcut).toBeVisible();
    expect(
      await page.evaluate(() =>
        window.__testState.invokedCommands.some(
          ({ cmd }) => cmd === "plugin:window|close",
        ),
      ),
    ).toBe(false);
  });
}

test("desktop title bar shows the configured shortcut, copies afresh and quits", async ({
  page,
}, testInfo) => {
  const state = createTestState(true, true);
  state.settings.bindings = {
    ...bindings,
    copy_last_transcript: {
      ...bindings.copy_last_transcript,
      current_binding: "command+fn",
    },
  };
  state.copyLatestResult = true;
  await page.setViewportSize({ width: 920, height: 760 });
  await installBrowserMocks(page, state);
  await page.goto("/");
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const header = page.getByRole("banner");
  const copy = header.getByRole("button", { name: "Copy latest transcript" });
  await expect(copy.locator("kbd")).toHaveText(["⌘", "fn"]);
  await expect(header).toHaveCSS("padding-left", "52px");
  await page.screenshot({
    animations: "disabled",
    path: testInfo.outputPath("desktop-titlebar.png"),
  });
  await page.setViewportSize({ width: 320, height: 760 });
  await expect(copy.locator("kbd").first()).toBeHidden();
  await expect(copy).toHaveAttribute("title", /Command \+ fn/);
  await page.setViewportSize({ width: 920, height: 760 });

  await copy.click();
  await expect(header.getByRole("status")).toHaveText("Copied");
  await page.evaluate(() => {
    window.__testState.copyLatestResult = false;
  });
  await copy.click();
  await expect(page.getByText("No transcript text to copy.")).toBeVisible();
  await expect(header.getByRole("status")).toBeEmpty();
  await page.evaluate(() => {
    window.__testState.commandFailures = {
      copy_latest_transcript: { error: "History unavailable" },
    };
  });
  await copy.click();
  await expect(
    page.getByText("Could not copy the latest transcript."),
  ).toBeVisible();
  await header.getByRole("button", { name: "Quit" }).click();

  const calls = await page.evaluate(() =>
    window.__testState.invokedCommands.filter(({ cmd }) =>
      /copy|paste|clipboard|exit/.test(cmd),
    ),
  );
  expect(calls).toEqual([
    { cmd: "copy_latest_transcript", args: {} },
    { cmd: "copy_latest_transcript", args: {} },
    { cmd: "copy_latest_transcript", args: {} },
    { cmd: "plugin:process|exit", args: { code: 0 } },
  ]);
});

test.describe("input startup", () => {
  const calls = (page: Page) =>
    page.evaluate(() => {
      const mock: FullSystemAudioTestState = window.__testState;
      return mock.invokedCommands.map(({ cmd, args }) =>
        cmd === "log_frontend_startup"
          ? String(args.message).split(" elapsed_ms=")[0]
          : cmd,
      );
    });
  const ready = async (page: Page) => {
    await expect(page.getByTestId("home-workspace")).toBeVisible();
    const invoked = await calls(page);
    expect(
      invoked.filter((cmd) => cmd === "post onboarding input init complete"),
    ).toHaveLength(1);
    return invoked;
  };

  test("first run installs Cohere before enabling input, with cancel and retry", async ({
    page,
  }, testInfo) => {
    const state = createTestState(false, true);
    state.useSettingsIpc = true;
    state.settings.onboarding_completed = false;
    state.cohereDownload = "missing";
    await installBrowserMocks(page, state);
    await page.goto("/");
    const download = page.getByRole("button", {
      name: /Download and use Cohere Transcribe 2/,
    });
    await expect(download).toContainText("GB");
    await expect(
      page.getByRole("button", { name: /Download and use Parakeet V3/ }),
    ).toContainText("478 MB");
    await page.screenshot({ path: testInfo.outputPath("cohere-setup.png") });
    await download.click();
    await expect(page.getByText("Downloading 42%")).toBeVisible();
    await page.getByRole("button", { name: "Cancel download" }).click();
    await expect(download).toBeVisible();
    await expect(page.getByRole("alert")).toHaveCount(0);
    expect(await calls(page)).not.toContain("initialize_input");
    await download.click();
    await expect(page.getByText("Downloading 42%")).toBeVisible();
    await page.evaluate(() =>
      window.dispatchEvent(new Event("finish-install")),
    );
    await expect(page.getByText(/Installing Cohere/)).toBeVisible();
    expect(await calls(page)).not.toContain("set_active_model");
    await page.evaluate(() =>
      window.dispatchEvent(new Event("finish-extraction")),
    );
    const invoked = await ready(page);
    expect(
      invoked.filter((cmd) =>
        [
          "set_active_model",
          "complete_onboarding",
          "initialize_input",
        ].includes(cmd),
      ),
    ).toEqual(["set_active_model", "complete_onboarding", "initialize_input"]);
    expect(
      await page.evaluate(() => localStorage.getItem("mock-selected-model")),
    ).toBe("cohere-transcribe-2.0");
    await page.reload();
    await expect(page.getByTestId("home-workspace")).toBeVisible();
    expect(await calls(page)).not.toContain("download_model");
  });

  test("failed setup keeps the cloud option explicit and the download retryable", async ({
    page,
  }) => {
    const state = createTestState(false, true);
    state.useSettingsIpc = true;
    state.settings.onboarding_completed = false;
    state.cohereDownload = "missing";
    state.commandFailures = {
      download_model: { error: "Could not verify the download." },
    };
    await installBrowserMocks(page, state);
    await page.goto("/");
    const download = page.getByRole("button", {
      name: /Download and use Cohere/,
    });
    await download.click();
    await expect(page.getByRole("alert")).toContainText("Could not verify");
    await expect(download).toBeEnabled();
    expect(await calls(page)).not.toContain("set_active_model");
    await page.getByRole("button", { name: /Use Groq in the cloud/ }).click();
    await ready(page);
    expect(
      await page.evaluate(() => localStorage.getItem("mock-selected-model")),
    ).toBe("groq-whisper-large-v3");
  });

  test("Models installs Cohere without an API key and preserves the previous choice", async ({
    page,
  }, testInfo) => {
    const state = createTestState(false, true);
    state.useSettingsIpc = true;
    state.cohereDownload = "missing";
    await installBrowserMocks(page, state);
    await page.setViewportSize({ width: 920, height: 760 });
    await page.goto("/");
    await ready(page);
    await page.getByRole("button", { name: "Models", exact: true }).click();
    await expect(
      page.getByRole("button", { name: "API Keys", exact: true }),
    ).toHaveCount(0);
    const cohere = page.getByRole("button", { name: /Cohere Transcribe 2/ });
    await expect(page.getByRole("heading", { level: 2 })).toHaveText([
      "Local Models",
      "Available to Download",
      "Cloud Models",
    ]);
    await expect(cohere).toContainText("Download");
    await expect(cohere).toContainText("2.5 GB");
    await expect(cohere).not.toContainText(
      /Recommended|Low latency|High accuracy/,
    );
    await expect(page.getByText("All Languages")).toHaveCount(0);
    await expect(page.getByText("Active", { exact: true })).toHaveCount(1);
    await page.screenshot({ path: testInfo.outputPath("cohere-download.png") });
    await cohere.click();
    await expect(page.getByText("Downloading 42%")).toBeVisible();
    await page.screenshot({ path: testInfo.outputPath("cohere-progress.png") });
    await page.evaluate(() =>
      window.dispatchEvent(new Event("finish-install")),
    );
    await expect(page.getByText(/Installing Cohere/)).toBeVisible();
    await page.evaluate(() =>
      window.dispatchEvent(new Event("finish-extraction")),
    );
    await expect(cohere).toContainText("Delete");
    await expect(
      page.getByRole("button", { name: /Parakeet V3/ }),
    ).toContainText("Active");
    expect(await calls(page)).not.toContain("set_active_model");
    await cohere.click();
    await expect(cohere).toContainText("Active");
    await expect(cohere).not.toContainText("Delete");
  });

  test("shares settings and registers once on a confirmed returning launch", async ({
    page,
  }) => {
    const state = createTestState(false, true);
    state.useSettingsIpc = true;
    state.delayKeyStatus = true;
    await installBrowserMocks(page, state);
    await page.goto("/");
    const invoked = await ready(page);
    await page.evaluate(() => window.dispatchEvent(new Event("resolve-keys")));
    expect(invoked.filter((cmd) => cmd === "get_app_settings")).toHaveLength(1);
    expect(invoked.filter((cmd) => cmd === "initialize_input")).toHaveLength(1);
    expect(invoked).not.toContain("show_main_window");
    expect(invoked).not.toContain("complete_onboarding");
  });

  test("shows hidden first-run recovery and waits for both current grants", async ({
    page,
  }, testInfo) => {
    const state = createTestState(false, true);
    state.settings.onboarding_completed = false;
    Object.assign(state.settings, { start_hidden: true });
    state.permissions = { accessibility: true, microphone: false };
    await installBrowserMocks(page, state);
    await page.goto("/");
    const grant = page.getByRole("button", { name: "Grant Permission" });
    await expect(grant).toHaveCount(1);
    await page.screenshot({
      path: testInfo.outputPath("missing-microphone.png"),
    });
    expect(await calls(page)).toContain("show_main_window");
    expect(await calls(page)).not.toContain("initialize_input");
    await grant.click();
    await page.evaluate(() => {
      window.__testState.permissions = {
        accessibility: false,
        microphone: true,
      };
    });
    await expect(
      page
        .getByText("Accessibility Access", { exact: true })
        .locator("..")
        .getByRole("button"),
    ).toBeVisible();
    expect(await calls(page)).not.toContain("complete_onboarding");
    await page.evaluate(() => {
      window.__testState.permissions!.accessibility = true;
    });
    const invoked = await ready(page);
    expect(
      invoked.filter((cmd) =>
        ["complete_onboarding", "initialize_input"].includes(cmd),
      ),
    ).toEqual(["complete_onboarding", "initialize_input"]);
  });

  for (const failure of [
    "timeout",
    "plugin:macos-permissions|check_microphone_permission",
    "complete_onboarding",
    "initialize_input",
    "get_app_settings",
  ]) {
    test("recovers after " + failure, async ({ page }, testInfo) => {
      const state = createTestState(false, true);
      state.useSettingsIpc = true;
      Object.assign(state.settings, {
        start_hidden: true,
        onboarding_completed: failure !== "complete_onboarding",
      });
      if (failure === "timeout")
        state.permissions = { accessibility: true, microphone: "timeout" };
      else
        state.commandFailures = { [failure]: { error: "synthetic failure" } };
      await installBrowserMocks(page, state);
      await page.goto("/");
      const retry = page.getByRole("button", { name: "Try again" });
      await expect(retry).toBeVisible();
      if (failure === "timeout") {
        await page.screenshot({ path: testInfo.outputPath("timeout.png") });
        await page.evaluate(() =>
          window.dispatchEvent(new Event("resolve-mic")),
        );
      }
      const before = await calls(page);
      expect(before).toContain("show_main_window");
      expect(before).not.toContain("post onboarding input init complete");
      if (failure !== "initialize_input")
        expect(before).not.toContain("initialize_input");
      await page.evaluate(() => {
        const mock: FullSystemAudioTestState = window.__testState;
        mock.commandFailures = {};
        mock.permissions = { accessibility: true, microphone: true };
      });
      await retry.click();
      const after = await ready(page);
      expect(after.filter((cmd) => cmd === "get_app_settings")).toHaveLength(
        failure === "get_app_settings" ? 2 : 1,
      );
      expect(after.filter((cmd) => cmd === "initialize_input")).toHaveLength(
        failure === "initialize_input" ? 2 : 1,
      );
    });
  }
});

test.describe("full-system audio settings", () => {
  for (const persistedAlwaysOn of [false, true]) {
    test(`shows failed microphone updates and reconciles persisted value ${persistedAlwaysOn}`, async ({
      page,
    }, testInfo) => {
      const state = createTestState(false, true);
      state.commandFailures = {
        update_microphone_mode: {
          error: "Microphone could not be opened.",
          persistedAlwaysOn,
        },
      };
      const pageErrors: string[] = [];
      page.on("pageerror", (error) => pageErrors.push(error.message));
      await installBrowserMocks(page, state);
      await page.goto("/");
      await page.getByRole("button", { name: /^Settings$/i }).click();
      const toggle = page.getByRole("checkbox", {
        name: /Always.*Microphone/i,
      });
      await toggle.locator("..").click();
      await expect(
        page.getByText("Microphone could not be opened."),
      ).toBeVisible();
      await expect(toggle).toBeEnabled();
      if (persistedAlwaysOn) {
        await expect(toggle).toBeChecked();
      } else {
        await expect(toggle).not.toBeChecked();
      }
      expect(pageErrors).toEqual([]);
      await page.screenshot({
        path: testInfo.outputPath("microphone-update-failed.png"),
      });
    });
  }

  for (const provider of ["groq", "openai", "elevenlabs", "soniox"] as const) {
    test(`keeps the ${provider} API key draft and shows failed saves`, async ({
      page,
    }, testInfo) => {
      const state = createTestState(false, true);
      state.settings.debug_mode = true;
      state.commandFailures = {
        change_post_process_api_key_setting: {
          error: "Unable to save the key.",
          transport: provider === "openai",
        },
      };
      const pageErrors: string[] = [];
      page.on("pageerror", (error) => pageErrors.push(error.message));
      await installBrowserMocks(page, state);
      await page.goto("/");
      await page.getByRole("button", { name: /^API Keys$/i }).click();
      const field = page.getByRole("region", {
        name: new RegExp(provider, "i"),
      });
      const draft = `test-${provider}-draft`;
      const input = field.getByLabel(/API key/i);
      await input.fill(draft);
      await field.getByRole("button", { name: "Save key" }).click();
      await expect(page.getByText("Unable to save the key.")).toBeVisible();
      await expect(input).toHaveValue(draft);
      await expect(input).toBeEnabled();
      expect(pageErrors).toEqual([]);
      await page.screenshot({
        path: testInfo.outputPath("api-key-save-failed.png"),
      });
    });
  }

  for (const [provider, modelName] of [
    ["ElevenLabs", "ElevenLabs Scribe v3 Live"],
    ["Soniox", "Soniox STT v6 Live"],
  ] as const) {
    test(
      "selects " +
        provider +
        " before setup, saves and clears its key, and switches back",
      async ({ page }, testInfo) => {
        const state = createTestState(false, true);
        state.settings.debug_mode = true;
        state.useSettingsIpc = true;
        await page.setViewportSize({ width: 920, height: 760 });
        await installBrowserMocks(page, state);
        await page.goto("/");
        const models = page.getByRole("button", {
          name: "Models",
          exact: true,
        });
        const keys = page.getByRole("button", {
          name: "API Keys",
          exact: true,
        });
        const live = page.getByRole("button", {
          name: new RegExp(modelName),
        });
        const groq = page.getByRole("button").filter({
          has: page.getByRole("heading", {
            name: "Groq Whisper Large V3",
            exact: true,
          }),
        });
        await models.click();
        await expect(
          groq.locator("xpath=following-sibling::*[1]").getByRole("heading"),
        ).toHaveText("Groq Whisper Large V3 Turbo");
        await expect(live).toContainText("Cloud");
        await live.click();
        await expect(live).toContainText("Active");
        await live.scrollIntoViewIfNeeded();
        await page.screenshot({
          path: testInfo.outputPath(provider + "-selected.png"),
        });

        await groq.click();
        await keys.click();
        const field = page.getByRole("region", { name: provider });
        const input = field.getByLabel(provider + " API key");
        const save = field.getByRole("button", { name: "Save key" });
        const clear = field.getByRole("button", { name: "Clear key" });
        await expect(input).toHaveAttribute(
          "placeholder",
          provider + " API key",
        );
        await expect(save).toBeDisabled();
        await input.fill("synthetic-browser-test");
        await save.click();
        await expect(input).toHaveValue("");
        await expect(input).toHaveAttribute("placeholder", /^•+$/);
        await expect(input).not.toBeEditable();
        await expect(clear).toBeEnabled();
        await expect(save).toHaveCount(0);
        await field.scrollIntoViewIfNeeded();
        await page.screenshot({
          path: testInfo.outputPath(provider + "-key-saved.png"),
        });
        await models.click();
        await expect(groq).toContainText("Active");

        await live.click();
        await keys.click();
        await clear.click();
        await expect(input).toHaveAttribute(
          "placeholder",
          provider + " API key",
        );
        await expect(input).toBeEditable();
        await expect(save).toBeDisabled();
        await expect(clear).toHaveCount(0);
        await page.screenshot({
          path: testInfo.outputPath(provider + "-key-cleared.png"),
        });
        await models.click();
        await expect(live).toContainText("Active");
        await page.reload();
        await models.click();
        await expect(live).toContainText("Active");
        await groq.click();
        await expect(groq).toContainText("Active");
        await expect(live).not.toContainText("Active");
      },
    );
  }

  test("switches to Groq Turbo without a loading flash or a stale active card", async ({
    page,
  }, testInfo) => {
    const state = createTestState(false, true);
    state.settings.debug_mode = true;
    state.useSettingsIpc = true;
    state.holdTurboSave = true;
    await installBrowserMocks(page, state);
    await page.addInitScript(() => {
      localStorage.setItem("mock-selected-model", "elevenlabs-scribe-v3-live");
    });
    await page.goto("/");
    await page.getByRole("button", { name: "Models", exact: true }).click();
    const turbo = page.getByRole("button", {
      name: /Groq Whisper Large V3 Turbo/,
    });
    const scribe = page.getByRole("button", {
      name: /ElevenLabs Scribe v3 Live/,
    });
    await expect(scribe).toContainText("Active");
    await turbo.click();
    await page.screenshot({ path: testInfo.outputPath("turbo-pending.png") });
    await expect(page.getByText("Switching...", { exact: true })).toHaveCount(
      0,
    );
    await expect(turbo).toContainText("Active");
    await page.evaluate(() => window.dispatchEvent(new Event("commit-model")));
    await expect
      .poll(() =>
        page.evaluate(() => localStorage.getItem("mock-selected-model")),
      )
      .toBe("groq-whisper-large-v3-turbo");
    await page.evaluate(async () => {
      window.dispatchEvent(new Event("release-stale-model"));
      await new Promise(requestAnimationFrame);
      await new Promise(requestAnimationFrame);
    });
    await expect(turbo).toContainText("Active");
    await expect(scribe).not.toContainText("Active");
    await page.screenshot({ path: testInfo.outputPath("turbo-selected.png") });
  });

  test("saves the last cloud model clicked while a previous switch is pending", async ({
    page,
  }) => {
    const state = createTestState(false, true);
    state.settings.debug_mode = true;
    state.useSettingsIpc = true;
    state.holdTurboSave = true;
    await installBrowserMocks(page, state);
    await page.goto("/");
    await page.getByRole("button", { name: "Models", exact: true }).click();
    const turbo = page.getByRole("button", {
      name: /Groq Whisper Large V3 Turbo/,
    });
    const scribe = page.getByRole("button", {
      name: /ElevenLabs Scribe v3 Live/,
    });
    await turbo.click();
    await scribe.click();
    await expect(scribe).toContainText("Active");
    await page.evaluate(() => window.dispatchEvent(new Event("commit-model")));
    await expect
      .poll(() =>
        page.evaluate(() => localStorage.getItem("mock-selected-model")),
      )
      .toBe("elevenlabs-scribe-v3-live");
    await page.reload();
    await page.getByRole("button", { name: "Models", exact: true }).click();
    await expect(scribe).toContainText("Active");
  });

  test("switches to installed Cohere Transcribe 2 locally and back to Parakeet", async ({
    page,
  }, testInfo) => {
    const state = createTestState(false, true);
    state.settings.debug_mode = true;
    state.useSettingsIpc = true;
    await page.setViewportSize({ width: 1300, height: 1130 });
    await installBrowserMocks(page, state);
    await page.goto("/");
    const models = page.getByRole("button", { name: "Models", exact: true });
    const cohere = page.getByRole("button", { name: /Cohere Transcribe 2/ });
    const parakeet = page.getByRole("button", { name: /Parakeet V3/ });
    await models.click();
    await expect(cohere).toContainText("Local");
    await expect(cohere).not.toContainText("Delete");
    await page.getByRole("button", { name: /Soniox STT v6 Live/ }).click();
    await cohere.click();
    await expect(cohere).toContainText("Active");
    await page.reload();
    await models.click();
    await expect(cohere).toContainText("Active");
    await cohere.scrollIntoViewIfNeeded();
    await page.screenshot({ path: testInfo.outputPath("cohere-local.png") });
    await parakeet.click();
    await expect(parakeet).toContainText("Active");
    await expect(cohere).not.toContainText("Active");
  });

  test("restores the saved model when selecting Groq Turbo fails", async ({
    page,
  }) => {
    const state = createTestState(false, true);
    state.settings.debug_mode = true;
    state.useSettingsIpc = true;
    state.commandFailures = {
      set_active_model: { error: "Could not save the selected model." },
    };
    await installBrowserMocks(page, state);
    await page.goto("/");
    await page.getByRole("button", { name: "Models", exact: true }).click();
    const local = page.getByRole("button", { name: /Parakeet V3/ });
    const turbo = page.getByRole("button", {
      name: /Groq Whisper Large V3 Turbo/,
    });
    await expect(local).toContainText("Active");
    await turbo.click();
    await expect(
      page.getByText("Could not save the selected model."),
    ).toBeVisible();
    await expect(local).toContainText("Active");
    await expect(turbo).not.toContainText("Active");
  });

  test("keeps model and key settings available after clearing the only key while Scribe is selected", async ({
    page,
  }) => {
    const state = createTestState(false, true);
    state.useSettingsIpc = true;
    state.savedElevenLabsKey = true;
    await installBrowserMocks(page, state);
    await page.goto("/");
    const models = page.getByRole("button", { name: "Models", exact: true });
    const apiKeys = page.getByRole("button", { name: "API Keys", exact: true });
    await models.click();
    const scribe = page.getByRole("button", {
      name: /ElevenLabs Scribe v3 Live/,
    });
    await scribe.click();
    await apiKeys.click();
    const field = page.getByRole("region", { name: "ElevenLabs" });
    await field.getByRole("button", { name: "Clear key" }).click();
    await expect(field.getByLabel("ElevenLabs API key")).toHaveAttribute(
      "placeholder",
      "ElevenLabs API key",
    );
    await models.click();
    await expect(scribe).toContainText("Active");
    await expect(apiKeys).toBeVisible();
  });

  test("confirms one monitor for one explicit meeting start only", async ({
    page,
  }, testInfo) => {
    const state = createTestState(false, true);
    const preview = (color: string) =>
      page.evaluate((background) => {
        const canvas = document.createElement("canvas");
        canvas.width = 440;
        canvas.height = 275;
        const ctx = canvas.getContext("2d")!;
        ctx.fillStyle = background;
        ctx.fillRect(0, 0, canvas.width, canvas.height);
        ctx.fillStyle = "#fff";
        ctx.fillRect(48, 36, 344, 203);
        ctx.fillStyle = background;
        for (const x of [68, 128, 188, 248, 308]) {
          const height = (x % 120) + 38;
          ctx.fillRect(x, 215 - height, 42, height);
        }
        return canvas.toDataURL("image/jpeg").split(",")[1];
      }, color);
    state.meetingDisplays = [
      { id: 81, name: "Studio Display", thumbnail: await preview("#3169a1") },
      { id: 42, name: "Side display", thumbnail: await preview("#377268") },
      { id: 17, name: "Built-in Retina", thumbnail: null },
    ];
    state.startFullSystemAudioSessionEvent = {
      stage: "active",
      title: "Live session",
      subtitle: "",
      progressLabel: "Recording",
      progressValue: 0,
      summaryText: null,
      rawTranscriptText: null,
      historyEntryId: null,
    };
    state.stopFullSystemAudioSessionEvent = {
      ...state.startFullSystemAudioSessionEvent,
      stage: "idle",
    };
    await installBrowserMocks(page, state);
    await page.goto("/");
    const toggle = page.getByRole("switch", { name: "Record screen" });
    const dialog = page.getByRole("dialog", { name: "Choose a monitor" });
    const confirm = dialog.getByRole("button", { name: "Select monitor" });
    const side = dialog.getByRole("radio", { name: "Side display" });
    const lastOutline = () =>
      page.evaluate(
        () =>
          (
            window as unknown as { __UTTR_E2E__: FullSystemAudioTestState }
          ).__UTTR_E2E__.invokedCommands
            .filter(({ cmd }) => cmd === "set_meeting_display_outline")
            .at(-1)?.args,
      );
    await expect(toggle).not.toBeChecked();
    await toggle.click();
    await expect(dialog.getByRole("radio")).toHaveCount(3);
    await expect(confirm).toBeDisabled();
    await expect(dialog.locator("img")).toHaveCount(2);
    await side.hover();
    await page.screenshot({ path: testInfo.outputPath("picker-hover.png") });
    await expect.poll(lastOutline).toEqual({ displayId: 42, close: false });
    await dialog.getByRole("heading").hover();
    await expect.poll(lastOutline).toEqual({ displayId: null, close: false });
    await side.focus();
    await expect.poll(lastOutline).toEqual({ displayId: 42, close: false });
    await page.keyboard.press("Escape");
    await expect.poll(lastOutline).toEqual({ displayId: null, close: true });
    await expect(toggle).not.toBeChecked();
    await toggle.click();
    await side.check();
    await confirm.click();
    await expect(toggle).toBeChecked();
    await page.screenshot({
      animations: "disabled",
      path: testInfo.outputPath("selected.png"),
    });
    await page.getByRole("button", { name: "Change…" }).click();
    await expect(side).toBeChecked();
    await dialog.getByRole("radio", { name: "Studio Display" }).check();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(page.getByText("Side display", { exact: true })).toBeVisible();
    const start = page.getByRole("button", { name: "Start", exact: true });
    await start.click();
    await page.getByRole("button", { name: "Stop", exact: true }).click();
    await expect(toggle).not.toBeChecked();
    await start.click();
    await expect(
      page.getByRole("button", { name: "Stop", exact: true }),
    ).toBeVisible();
    expect(
      await page.evaluate(() =>
        (
          window as unknown as { __UTTR_E2E__: FullSystemAudioTestState }
        ).__UTTR_E2E__.invokedCommands
          .filter(({ cmd }) => cmd === "start_full_system_audio_session")
          .map(({ args }) => args.displayId),
      ),
    ).toEqual([42, null]);
  });

  test("chooses the only monitor directly and clears it if disconnected", async ({
    page,
  }, testInfo) => {
    const state = createTestState(false, true);
    state.meetingDisplays = [
      { id: 47, name: "Studio Display", thumbnail: null },
    ];
    state.commandFailures = {
      start_full_system_audio_session: {
        error:
          "The selected monitor is unavailable. Choose another monitor or start with audio only.",
      },
    };
    await installBrowserMocks(page, state);
    await page.goto("/");
    const toggle = page.getByRole("switch", { name: "Record screen" });
    await toggle.click();
    await expect(toggle).toBeChecked();
    await expect(page.getByText("Studio Display")).toBeVisible();
    await page.screenshot({
      animations: "disabled",
      path: testInfo.outputPath("sole-monitor.png"),
    });
    await expect(page.getByRole("button", { name: "Change…" })).toHaveCount(0);
    await page.getByRole("button", { name: "Start", exact: true }).click();
    await expect(
      page.getByText(/Choose another monitor or start with audio only/),
    ).toBeVisible();
    await expect(toggle).not.toBeChecked();
    await expect(
      page.getByRole("button", { name: "Start", exact: true }),
    ).toBeEnabled();
  });

  test("keeps video off when macOS denies screen access", async ({ page }) => {
    const state = createTestState(false, true);
    state.meetingDisplays = [];
    const error =
      "Grant Screen Recording access in System Settings to enable full-system audio recording.";
    state.commandFailures = { get_meeting_displays: { error } };
    await installBrowserMocks(page, state);
    await page.goto("/");
    const toggle = page.getByRole("switch", { name: "Record screen" });
    await toggle.click();
    await expect(page.getByText(error)).toBeVisible();
    await expect(toggle).not.toBeChecked();
    await expect(page.getByRole("dialog")).toHaveCount(0);
  });

  test("starts a full-system session from Home without file or side cards", async ({
    page,
  }) => {
    await installBrowserMocks(page, createTestState(false, true));

    await page.goto("/");

    const workspace = page.getByTestId("home-workspace");

    await expect(
      workspace.getByRole("button", { name: /^Start$/i }),
    ).toBeVisible();
    await expect(
      workspace.getByRole("button", { name: /^Files$/i }),
    ).toHaveCount(0);
    await expect(
      workspace.getByRole("button", { name: /^History$/i }),
    ).toBeVisible();
    await expect(workspace.getByText("Past meetings")).toHaveCount(0);
    await expect(workspace.getByText("Capture")).toHaveCount(0);
    await expect(workspace.getByText("Recent surfaces")).toHaveCount(0);
    await expect(
      workspace.getByRole("switch", { name: "Record screen" }),
    ).toHaveCount(0);

    await workspace.getByRole("button", { name: /^Start$/i }).click();

    await expect
      .poll(async () =>
        page.evaluate(
          () =>
            (
              window as unknown as {
                __UTTR_E2E__: FullSystemAudioTestState;
              }
            ).__UTTR_E2E__.startedFullSystemAudioSessions,
        ),
      )
      .toBe(1);
  });

  test("returns from Starting when a session start falls back to idle", async ({
    page,
  }) => {
    const state = createTestState(false, true);
    state.startFullSystemAudioSessionEvent = {
      stage: "idle",
      title: "Open Uttr",
      subtitle: "",
      progressLabel: "",
      progressValue: 0,
      summaryText: null,
      rawTranscriptText: null,
      historyEntryId: null,
    };
    await installBrowserMocks(page, state);

    await page.goto("/");

    const workspace = page.getByTestId("home-workspace");
    await workspace.getByRole("button", { name: /^Start$/i }).click();

    await expect
      .poll(async () =>
        page.evaluate(
          () =>
            (
              window as unknown as {
                __UTTR_E2E__: FullSystemAudioTestState;
              }
            ).__UTTR_E2E__.startedFullSystemAudioSessions,
        ),
      )
      .toBe(1);
    await expect(
      workspace.getByRole("button", { name: /^Start$/i }),
    ).toBeVisible();
    await expect(
      workspace.getByRole("button", { name: /^Starting$/i }),
    ).toHaveCount(0);
  });

  test("stops a live full-system session from Home", async ({ page }) => {
    const state = createTestState(false, true);
    state.sessionWindowState = {
      stage: "active",
      title: "Live session",
      subtitle: "Capturing system audio and microphone audio.",
      progressLabel: "Recording",
      progressValue: 0,
      summaryText: null,
      rawTranscriptText: null,
      historyEntryId: null,
    };
    await installBrowserMocks(page, state);

    await page.goto("/");

    const workspace = page.getByTestId("home-workspace");
    await expect(
      workspace.getByRole("button", { name: /^Stop$/i }),
    ).toBeVisible();
    await expect(
      workspace.getByRole("button", { name: /^Start$/i }),
    ).toHaveCount(0);
    await expect(
      workspace.getByRole("button", { name: /^History$/i }),
    ).toBeDisabled();

    await workspace.getByRole("button", { name: /^Stop$/i }).click();

    await expect
      .poll(async () =>
        page.evaluate(
          () =>
            (
              window as unknown as {
                __UTTR_E2E__: FullSystemAudioTestState;
              }
            ).__UTTR_E2E__.stoppedFullSystemAudioSessions,
        ),
      )
      .toBe(1);
  });

  test("copies the active feed after re-entry and reports screen loss without stopping audio", async ({
    page,
  }, testInfo) => {
    const state = createTestState(false, true);
    state.sessionWindowState = {
      stage: "active",
      title: "Live session",
      subtitle: "",
      progressLabel: "Recording",
      progressValue: 0,
      summaryText: null,
      rawTranscriptText: null,
      historyEntryId: null,
    };
    state.stopFullSystemAudioSessionEvent = {
      ...state.sessionWindowState,
      stage: "complete",
    };
    const folder =
      "/Users/test/Library/Application Support/Uttr/recordings/meeting-123";
    state.meetingFeed = { folder, screen: "recording" };
    await installBrowserMocks(page, state);
    await page.goto("/");
    await expect(
      page.getByText("Recording screen", { exact: true }),
    ).toBeVisible();
    const meetingWave = () =>
      page.evaluate(() => {
        const commands = window.__testState.invokedCommands;
        const target = commands.find(
          ({ cmd, args }) =>
            cmd === "plugin:event|listen" && args.event === "mic-level",
        )?.args.target;
        const active = commands
          .filter(
            ({ cmd, args }) =>
              cmd === "plugin:event|emit" &&
              args.event === "meeting-wave-active",
          )
          .at(-1)?.args.payload;
        return { target, active };
      });
    const target = { kind: "AnyLabel", label: "main" };
    await expect.poll(meetingWave).toEqual({ target, active: true });
    await page.screenshot({ path: testInfo.outputPath("live-feed.png") });
    await page.getByRole("button", { name: /Settings/i }).click();
    await expect.poll(meetingWave).toEqual({ target, active: false });
    await page.getByRole("button", { name: /^Meetings$/i }).click();
    await expect.poll(meetingWave).toEqual({ target, active: true });
    const copy = page.getByRole("button", { name: "Copy feed folder" });
    await copy.click();
    await expect(page.getByText("Feed folder copied")).toBeVisible();
    const copied = await page.evaluate(() => {
      const mock = (
        window as unknown as { __UTTR_E2E__: FullSystemAudioTestState }
      ).__UTTR_E2E__;
      return mock.invokedCommands.find(
        ({ cmd }) => cmd === "plugin:clipboard-manager|write_text",
      )?.args.text;
    });
    expect(copied).toBe(folder);
    const updateFeed = (screen: string, path: string | null) =>
      page.evaluate(
        (feed) => {
          const mock = (
            window as unknown as { __UTTR_E2E__: FullSystemAudioTestState }
          ).__UTTR_E2E__;
          mock.meetingFeed = feed;
        },
        { screen, folder: path },
      );
    await updateFeed("video_failed", folder);
    await expect(
      page.getByText("Video failed · Screenshots and audio continue"),
    ).toBeVisible();
    await expect(copy).toBeEnabled();
    await page.screenshot({ path: testInfo.outputPath("video-failed.png") });
    await updateFeed("video_failed", null);
    await expect(
      page.getByText("Video failed · Audio continues"),
    ).toBeVisible();
    await expect(page.getByText("Feed unavailable")).toBeVisible();
    await expect(copy).toHaveCount(0);
    await updateFeed("disconnected", folder);
    await expect(
      page.getByText("Monitor disconnected · Audio continues"),
    ).toBeVisible();
    await expect(copy).toBeEnabled();
    await page.getByRole("button", { name: "Stop", exact: true }).click();
    await expect(copy).toHaveCount(0);
  });

  test("keeps the live meeting timer when switching tabs", async ({ page }) => {
    const state = createTestState(false, true);
    state.sessionWindowState = {
      stage: "active",
      title: "Live session",
      subtitle: "Capturing system audio and microphone audio.",
      progressLabel: "Recording",
      progressValue: 0,
      summaryText: null,
      rawTranscriptText: null,
      historyEntryId: null,
    };
    await installBrowserMocks(page, state);

    await page.goto("/");

    const workspace = page.getByTestId("home-workspace");
    await expect(workspace.getByText(/^0:0[1-9]$/).first()).toBeVisible({
      timeout: 10000,
    });

    await page.getByRole("button", { name: /Settings/i }).click();
    await page.getByRole("button", { name: /^Meetings$/i }).click();

    const returnedWorkspace = page.getByTestId("home-workspace");
    await expect(returnedWorkspace.getByText(/^0:00$/)).toHaveCount(0);
    await expect(
      returnedWorkspace.getByText(/^0:0[1-9]$/).first(),
    ).toBeVisible();
  });

  for (const failure of ["write", "refresh"] as const) {
    test(`starts each new meeting timer at zero after a failed History ${failure}`, async ({
      page,
    }, testInfo) => {
      await checkMeetingRelease(page, testInfo, failure);
    });
  }

  async function checkMeetingRelease(
    page: Page,
    testInfo: TestInfo,
    failure: "write" | "refresh",
  ) {
    const state = createTestState(false, true);
    state.sessionWindowState = {
      stage: "active",
      title: "Live session",
      subtitle: "Capturing system audio and microphone audio.",
      progressLabel: "Recording",
      progressValue: 0,
      summaryText: null,
      rawTranscriptText: null,
      historyEntryId: null,
    };
    state.stopFullSystemAudioSessionEvent = {
      stage: "complete",
      title: "Session saved",
      subtitle: "The transcript is ready under Meetings.",
      progressLabel: "Complete",
      progressValue: 1,
      summaryText: "First session summary.",
      rawTranscriptText: "First session transcript.",
      historyEntryId: 42,
      finishingOperationId: 9,
    };
    state.startFullSystemAudioSessionEvent = {
      stage: "active",
      title: "Live session",
      subtitle: "Capturing system audio and microphone audio.",
      progressLabel: "Recording",
      progressValue: 0,
      summaryText: null,
      rawTranscriptText: null,
      historyEntryId: null,
    };
    state.historyEntries = [
      {
        id: 42,
        file_name: "session.wav",
        timestamp: 1717200000,
        saved: false,
        title: "Session",
        transcription_text: "",
        post_processed_text: null,
        post_process_prompt: null,
        recording_source: "full_system_audio",
        meeting: {
          audio: "ready",
          transcript: "pending",
          summary: "pending",
          video: "pending",
        },
      },
    ];
    state.meetingPlayback = {
      42: { audio_path: meetingAudioUrl(), video_path: null, turns: [] },
    };
    await installBrowserMocks(page, state);

    await page.goto("/");

    const workspace = page.getByTestId("home-workspace");
    await expect(workspace.getByText(/^0:0[1-9]$/).first()).toBeVisible({
      timeout: 10000,
    });
    await workspace.getByRole("button", { name: /^Stop$/i }).click();
    await expect(
      workspace.getByRole("button", { name: "Play recording" }),
    ).toBeEnabled();
    await expect(
      workspace.getByRole("button", { name: /^Processing$/i }),
    ).toBeDisabled();
    await page.screenshot({
      path: testInfo.outputPath("speech-pending.png"),
    });
    await page.getByRole("button", { name: /Settings/i }).click();
    await page.getByRole("button", { name: /^Meetings$/i }).click();
    await expect(
      workspace.getByRole("button", { name: "Play recording" }),
    ).toBeEnabled();
    await workspace.getByRole("button", { name: "Play recording" }).click();
    const dialog = page.getByRole("dialog");
    const audio = dialog.locator("audio");
    await audio.evaluate(async (media: HTMLAudioElement) => {
      media.currentTime = 1;
      await media.play();
    });
    await page.evaluate((failure) => {
      const state = window.__testState;
      if (failure === "refresh") {
        state.commandFailures = {
          get_history_entry: {
            error: "synthetic refresh failure",
            transport: true,
          },
        };
      } else {
        state.historyEntries[0].meeting!.transcript = "failed";
        state.historyEntries[0].meeting!.summary = "interrupted";
      }
      window.__historyUpdated(42);
      window.__meetingReleased(8);
    }, failure);
    await expect(
      dialog.getByText(
        failure === "write"
          ? /Transcription failed. Summary interrupted. Audio saved./
          : /Could not refresh meeting details./,
      ),
    ).toBeVisible();
    await expect(
      workspace.getByRole("button", { name: /^Processing$/i }),
    ).toBeDisabled();
    await page.evaluate(() => window.__meetingReleased(9));
    await expect(
      workspace.getByRole("button", { name: /^Start$/i }),
    ).toBeEnabled();
    await expect(audio).toHaveJSProperty("paused", false);
    expect(
      await audio.evaluate((el: HTMLAudioElement) => el.currentTime),
    ).toBeGreaterThanOrEqual(1);
    await page.screenshot({
      path: testInfo.outputPath("playing.png"),
      animations: "disabled",
    });
    await dialog.getByRole("button", { name: "Close recording" }).click();
    await expect(
      workspace.getByRole("button", { name: "Play recording" }),
    ).toBeEnabled();
    await page.screenshot({
      path: testInfo.outputPath("released.png"),
      animations: "disabled",
    });

    await page.evaluate(() => {
      const root = document.querySelector('[data-testid="home-workspace"]');
      const startButton = Array.from(
        root?.querySelectorAll("button") ?? [],
      ).find((button) => button.textContent?.trim() === "Start");
      const observedLabels: string[] = [];
      const recordTimer = () => {
        const label = Array.from(root?.querySelectorAll("span") ?? [])
          .map((element) => element.textContent?.trim() ?? "")
          .find((text) => /^\d+:\d{2}$/.test(text));
        if (label && observedLabels.at(-1) !== label) {
          observedLabels.push(label);
        }
      };
      const observer = new MutationObserver(recordTimer);
      if (root) {
        observer.observe(root, {
          childList: true,
          characterData: true,
          subtree: true,
        });
      }
      startButton?.addEventListener(
        "click",
        () => {
          observedLabels.length = 0;
        },
        { capture: true, once: true },
      );
      (
        window as unknown as {
          __UTTR_TIMER_LABELS__: string[];
        }
      ).__UTTR_TIMER_LABELS__ = observedLabels;
    });

    await workspace.getByRole("button", { name: /^Start$/i }).click();
    await expect(workspace.getByText(/^0:00$/).first()).toBeVisible();
    await expect
      .poll(() =>
        page.evaluate(
          () =>
            (
              window as unknown as {
                __UTTR_TIMER_LABELS__: string[];
              }
            ).__UTTR_TIMER_LABELS__[0],
        ),
      )
      .toBe("0:00");
    await page.evaluate(() => {
      const row = window.__testState.historyEntries[0];
      row.meeting!.video = "ready";
      row.meeting!.summary = "ready";
      window.__meetingReleased(9);
      window.__historyUpdated(42);
    });
    await expect(
      workspace.getByRole("button", { name: /^Stop$/i }),
    ).toBeVisible();
    await page.screenshot({
      path: testInfo.outputPath("next-meeting.png"),
      animations: "disabled",
    });
  }

  test("shows saved session summary separately from the raw transcript", async ({
    page,
  }) => {
    const state = createTestState(false, true);
    state.sessionWindowState = {
      stage: "complete",
      title: "Session saved",
      subtitle: "The transcript is ready under Meetings.",
      progressLabel: "Complete",
      progressValue: 1,
      summaryText: "Bitcoin sentiment improved as recurring buying continued.",
      rawTranscriptText:
        "every single month. It makes it easier for people to at least hold Bitcoin or buy back into Bitcoin.",
      historyEntryId: 42,
    };
    await installBrowserMocks(page, state);

    await page.goto("/");

    const workspace = page.getByTestId("home-workspace");
    await expect(
      workspace.getByText(
        "Bitcoin sentiment improved as recurring buying continued.",
      ),
    ).toBeVisible();
    await expect(workspace.getByText("every single month.")).toHaveCount(0);
    await expect(workspace.getByText("Complete", { exact: true })).toHaveCount(
      0,
    );
    await expect(workspace.getByText("Summary", { exact: true })).toHaveCount(
      0,
    );
    await expect(workspace.locator("svg.lucide-circle-check")).toHaveCount(0);
    await expect(workspace).toHaveCSS("margin-top", "-16px");
    await expect(workspace.locator("section > div > div").first()).toHaveCSS(
      "justify-content",
      "flex-end",
    );

    await workspace.getByRole("button", { name: /Raw transcript/i }).click();

    const dialog = page.getByRole("dialog", { name: /Raw transcript/i });
    await expect(dialog).toBeVisible();
    await expect(dialog.getByText("every single month.")).toBeVisible();
    await expect(
      dialog.getByRole("button", { name: /Close raw transcript/i }),
    ).toHaveCSS("cursor", "pointer");

    const copyButton = dialog.getByRole("button", {
      name: /Copy raw transcript/i,
    });
    await expect(copyButton).toHaveCSS("cursor", "pointer");
    await expect(copyButton).toHaveAttribute("data-copy-state", "idle");
    await copyButton.hover();
    await copyButton.click();
    await expect(copyButton).toHaveAttribute("data-copy-state", "copied");
    await expect
      .poll(() =>
        page.evaluate(() => {
          const e2eState = (
            window as unknown as { __UTTR_E2E__: FullSystemAudioTestState }
          ).__UTTR_E2E__;
          return e2eState.invokedCommands.some(
            ({ cmd, args }) =>
              cmd === "plugin:clipboard-manager|write_text" &&
              args.text === e2eState.sessionWindowState?.rawTranscriptText,
          );
        }),
      )
      .toBe(true);
    await expect(copyButton).toHaveAttribute("data-copy-state", "idle", {
      timeout: 2_000,
    });

    await page.keyboard.press("Escape");
    expect(
      await page.evaluate(() =>
        window.__testState.invokedCommands.some(
          ({ cmd }) => cmd === "plugin:window|close",
        ),
      ),
    ).toBe(false);
    await expect(dialog).toBeHidden();
  });

  test("hides legacy action and timeline sections in saved meetings", async ({
    page,
  }) => {
    const state = createTestState(false, true);
    state.sessionWindowState = {
      stage: "complete",
      title: "Session saved",
      subtitle: "The transcript is ready under Meetings.",
      progressLabel: "Complete",
      progressValue: 1,
      summaryText:
        "## Current gist\nLegacy meeting gist.\n\n## Key points\n- Keep this point.\n\n## Action items\n- Task: Old task that should not show.\n\n## Timeline\n- 00:10 - Old timeline item that should not show.",
      rawTranscriptText: "raw transcript",
      historyEntryId: 43,
    };
    await installBrowserMocks(page, state);

    await page.goto("/");

    const workspace = page.getByTestId("home-workspace");
    await expect(workspace.getByText("Legacy meeting gist.")).toBeVisible();
    await expect(workspace.getByText("Keep this point.")).toBeVisible();
    await expect(
      workspace.getByText(/Old task that should not show/),
    ).toHaveCount(0);
    await expect(
      workspace.getByText(/Old timeline item that should not show/),
    ).toHaveCount(0);
  });

  test("shows a final transcription timeout before a structured saved summary", async ({
    page,
  }) => {
    const state = createTestState(false, true);
    state.sessionWindowState = {
      stage: "complete",
      title: "Session saved",
      subtitle: "The transcript is ready under Meetings.",
      progressLabel: "Complete",
      progressValue: 1,
      summaryText:
        "Audio was saved, but final transcription timed out. The transcript may be incomplete.\n\n## Current gist\nEarlier meeting gist.\n\n## Key points\n- Earlier captured point.",
      rawTranscriptText: "Me: earlier captured transcript",
      historyEntryId: 44,
    };
    await installBrowserMocks(page, state);

    await page.goto("/");

    const workspace = page.getByTestId("home-workspace");
    await expect(
      workspace.getByTestId("session-summary-preamble"),
    ).toContainText("final transcription timed out");
    await expect(workspace.getByText("Earlier meeting gist.")).toBeVisible();
    await expect(workspace.getByText("Earlier captured point.")).toBeVisible();
  });

  for (const video of [null, "/tests/e2e/fixtures/meeting.webm"]) {
    test(`opens a saved meeting from Meetings history with its summary and copies the raw transcript ${video ? "with video" : "without video"}`, async ({
      page,
    }, testInfo) => {
      const state = createTestState(false, true);
      const raw = "Review ".repeat(80) + "\n\nFinal decision.";
      const expected = video ? `${raw}\n\nVideo: ${video}` : raw;
      const label = video
        ? "Copy raw transcript and video path"
        : "Copy raw transcript";
      state.historyEntries = [
        {
          id: 7,
          file_name: "session.wav",
          timestamp: 1_717_200_000,
          saved: true,
          title: "Session",
          has_video: !!video,
          transcription_text: `  ${raw}\n`,
          post_processed_text:
            "Session summary: confidence improved as participants discussed recurring accumulation.",
          post_process_prompt:
            "Live session summary via OpenAI after 1 chunk(s)",
          recording_source: "full_system_audio",
        },
      ];
      state.meetingPlayback = {
        7: { video_path: video, audio_path: meetingAudioUrl(), turns: [] },
      };
      await installBrowserMocks(page, state);

      await page.goto("/");
      await page.getByRole("button", { name: /^History$/i }).click();
      const row = page.locator('[data-history-entry-id="7"]');
      await row.hover();
      await expect(row.getByTitle("Remove from saved")).toHaveCount(0);
      await expect(row.getByTitle("Delete entry")).toBeEnabled();
      const copy = row.getByTitle(label, { exact: true });
      await expect(copy).toBeEnabled();
      expect(
        await page.evaluate(() =>
          window.__testState.invokedCommands.some(
            (c) => c.cmd === "get_meeting_playback",
          ),
        ),
      ).toBe(false);
      await page.screenshot({
        animations: "disabled",
        path: testInfo.outputPath("meeting-actions.png"),
      });
      await copy.click();
      await expect.poll(() => clipboardWrites(page)).toEqual([expected]);
      await page
        .getByRole("button", { name: /Session summary: confidence improved/i })
        .click();

      const workspace = page.getByTestId("home-workspace");
      await expect(
        workspace.getByRole("paragraph").filter({
          hasText:
            "Session summary: confidence improved as participants discussed recurring accumulation.",
        }),
      ).toBeVisible();
      await expect(workspace.getByText(/Final decision/)).toHaveCount(0);

      await workspace.getByRole("button", { name: /Raw transcript/i }).click();
      const dialog = page.getByRole("dialog", { name: /Raw transcript/i });
      await expect(dialog.getByText(/Final decision/)).toBeVisible();
      await dialog.getByTitle(label, { exact: true }).click();
      await expect
        .poll(() => clipboardWrites(page))
        .toEqual([expected, expected]);
    });
  }

  test("seeks the saved meeting video from speech and opens a silent recording", async ({
    page,
  }, testInfo) => {
    const state = createTestState(false, true);
    state.meetingDisplays = [];
    const meeting = {
      id: 7,
      has_video: true,
      file_name: "meeting.wav",
      timestamp: 1_717_200_000,
      saved: false,
      title: "Session",
      transcription_text:
        "Me: Start here.\n\nThem: Move to the green slide.\n\nMe: Untimed closing note.",
      post_processed_text: "Slide review",
      post_process_prompt: null,
      recording_source: "full_system_audio",
    };
    state.historyEntries = [
      meeting,
      {
        ...meeting,
        id: 9,
        has_video: false,
        file_name: "audio.wav",
        post_processed_text: "Audio only",
      },
      {
        ...meeting,
        id: 8,
        file_name: "silent.wav",
        transcription_text: "",
        post_processed_text: null,
      },
    ];
    // Two 160x90 JPEGs each of blue, green and rose, piped in that order:
    // ffmpeg -f image2pipe -vcodec mjpeg -framerate 1 -i pipe:0 -c:v libvpx-vp9 -pix_fmt yuv420p -g 1 meeting.webm
    const video = "/tests/e2e/fixtures/meeting.webm";
    state.meetingPlayback = {
      7: {
        video_path: video,
        audio_path: "/meeting.wav",
        turns: [
          {
            source: "microphone",
            start_ms: 250,
            end_ms: 1800,
            approximate: false,
            text: "Start here.",
          },
          {
            source: "system_audio",
            start_ms: 2250,
            end_ms: 3900,
            approximate: true,
            text: "Move to the green slide.",
          },
        ],
      },
      8: { video_path: video + "?silent", audio_path: null, turns: [] },
    };
    await installBrowserMocks(page, state);
    await page.goto("/");
    const history = page.getByRole("button", { name: "History", exact: true });
    await history.click();
    const screen = page.getByRole("switch", { name: "Record screen" });
    const icon = page.getByRole("img", { name: "Video available" });
    await expect(icon).toHaveCount(2);
    await expect(
      page
        .locator('[data-history-entry-id="7"]')
        .getByRole("img", { name: "Video available" }),
    ).toBeVisible();
    await expect(
      page
        .locator('[data-history-entry-id="9"]')
        .getByRole("img", { name: "Video available" }),
    ).toHaveCount(0);
    await page.screenshot({
      animations: "disabled",
      path: testInfo.outputPath("meeting-history.png"),
    });
    await page.getByRole("button", { name: "Slide review" }).click();
    await expect(history).toHaveAttribute("aria-pressed", "true");
    await expect(screen).toHaveCount(0);
    await expect(
      page.getByRole("button", { name: "Start", exact: true }),
    ).toHaveCount(0);
    await page.screenshot({
      animations: "disabled",
      path: testInfo.outputPath("meeting-detail.png"),
    });
    await page
      .getByRole("button", { name: /Raw transcript and video/i })
      .click();
    const dialog = page.getByRole("dialog");
    await dialog
      .getByRole("button", { name: "Copy raw transcript and video path" })
      .click();
    const copied = `${meeting.transcription_text}\n\nVideo: ${video}`;
    await expect.poll(() => clipboardWrites(page)).toEqual([copied]);
    const player = dialog.locator("video");
    const frameColor = () =>
      player.evaluate((media: HTMLVideoElement) => {
        const context = document.createElement("canvas").getContext("2d")!;
        context.drawImage(media, 0, 0);
        const [red, green, blue] = context.getImageData(0, 0, 1, 1).data;
        return green > blue && green > red
          ? "green"
          : blue > red
            ? "blue"
            : "rose";
      });
    await expect(dialog.locator("audio")).toHaveCount(0);
    const later = dialog.getByRole("button", {
      name: /Them.*0:02.*Approximate.*green slide/,
    });
    await later.click();
    await expect(later).toHaveAttribute("aria-current", "time");
    await expect(player).toHaveJSProperty("paused", false);
    await expect.poll(frameColor).toBe("green");
    await page.screenshot({
      path: testInfo.outputPath("meeting-playback.png"),
    });
    const earlier = dialog.getByRole("button", {
      name: /Me.*0:00.*Start here/,
    });
    await earlier.press("Enter");
    await expect(earlier).toHaveAttribute("aria-current", "time");
    await expect.poll(frameColor).toBe("blue");
    // A dropped feed event must not hide text retained in the history row.
    await dialog.getByText("Full transcript", { exact: true }).click();
    await expect(dialog.getByText("Untimed closing note.")).toBeVisible();
    await page.keyboard.press("Escape");
    await page.getByRole("button", { name: "Back to history" }).click();
    await page
      .locator('[data-history-entry-id="8"]')
      .getByTitle("Copy raw transcript and video path")
      .click();
    await expect(page.getByText("Could not copy text.")).toBeVisible();
    expect(await clipboardWrites(page)).toEqual([copied]);
    await page.getByRole("button", { name: "Meeting recording" }).click();
    await page.getByRole("button", { name: "Watch recording" }).click();
    await expect(player).toHaveAttribute("src", video + "?silent");
    await expect(player).toHaveJSProperty("duration", 6);
    await player.evaluate((media: HTMLVideoElement) => media.play());
    await expect(player).toHaveJSProperty("paused", false);
    await expect(dialog.locator("[data-start-ms]")).toHaveCount(0);
    await expect(dialog.getByRole("button", { name: /Copy raw/i })).toHaveCount(
      0,
    );
    await page.screenshot({
      path: testInfo.outputPath("silent-recording.png"),
    });
    await page.keyboard.press("Escape");
    await page.getByRole("button", { name: "Record", exact: true }).click();
    await expect(screen).toBeVisible();
    await expect(page.getByText(/live session summarization/i)).toHaveCount(0);
    await page.screenshot({
      animations: "disabled",
      path: testInfo.outputPath("meeting-record.png"),
    });
    await expect(
      page.getByRole("button", { name: "Watch recording" }),
    ).toHaveCount(0);
  });

  test("keeps meetings on Meetings and dictations on Transcriptions", async ({
    page,
  }, testInfo) => {
    const state = createTestState(false, true);
    state.historyDelayMs = 120;
    state.historyEntries = [
      {
        id: 7,
        file_name: "session.wav",
        timestamp: 1_717_200_000,
        saved: false,
        title: "Session",
        transcription_text: "raw meeting transcript",
        post_processed_text:
          "## Current gist\nMeeting summary.\n\n## Key points\n- Meeting-only point.",
        post_process_prompt: "Live session summary via OpenAI after 1 chunk(s)",
        recording_source: "full_system_audio",
      },
      {
        id: 8,
        file_name: "dictation.wav",
        timestamp: 1_717_196_400,
        saved: false,
        title: "Dictation",
        transcription_text: "uncleaned dictation",
        post_processed_text: "normal dictation transcript",
        post_process_prompt: null,
        recording_source: "dictation",
      },
      {
        id: 9,
        file_name: meetingAudioUrl(),
        timestamp: 1_717_196_500,
        saved: false,
        title: "Dictation",
        transcription_text: "",
        post_processed_text: null,
        post_process_prompt: null,
        recording_source: "dictation",
      },
    ];
    await installBrowserMocks(page, state);

    await page.goto("/");

    const workspace = page.getByTestId("home-workspace");
    await expect(
      workspace.getByRole("button", { name: /^Start$/i }),
    ).toBeVisible();
    await expect(workspace.getByText("Past meetings")).toHaveCount(0);
    const frames = workspace.evaluate(
      (root) =>
        new Promise<string[]>((resolve) => {
          const intermediate = new Set<string>();
          const deadline = performance.now() + 3000;
          const sample = () => {
            const text = root.innerText;
            if (
              text.includes("Meeting summary") ||
              performance.now() > deadline
            ) {
              resolve([...intermediate]);
              return;
            }
            if (!text.includes("Ready to start")) intermediate.add(text);
            requestAnimationFrame(sample);
          };
          sample();
        }),
    );
    await workspace.getByRole("button", { name: /^History$/i }).click();
    await page.screenshot({ path: testInfo.outputPath("switch.png") });
    expect(await frames).toEqual([]);
    await expect(workspace.getByText("Past meetings")).toHaveCount(0);
    await expect(
      workspace.getByRole("button", { name: /^Start$/i }),
    ).toHaveCount(0);
    await expect(workspace.getByText(/Meeting summary/)).toBeVisible();
    await expect(
      workspace.getByText(/normal dictation transcript/),
    ).toHaveCount(0);

    await page.getByRole("button", { name: /^Transcriptions$/i }).click();
    await expect(
      page.getByRole("heading", { name: "Transcriptions" }),
    ).toBeVisible();
    await expect(page.getByText("normal dictation transcript")).toBeVisible();
    await expect(page.getByText(/Meeting summary/)).toHaveCount(0);
    await expect(page.getByText(/Showing latest/)).toHaveCount(0);
    await expect(page.getByTitle("Save transcription")).toHaveCount(0);
    const dictation = page.locator('[data-history-entry-id="8"]');
    await dictation.hover();
    await expect(dictation.getByTitle("Delete entry")).toBeEnabled();
    await page.screenshot({
      animations: "disabled",
      path: testInfo.outputPath("dictation-actions.png"),
    });
    await dictation
      .getByRole("button", { name: "Copy transcription to clipboard" })
      .click();
    await expect
      .poll(() => clipboardWrites(page))
      .toEqual(["normal dictation transcript"]);
    const failed = page.locator('[data-history-entry-id="9"]');
    await expect(failed).toContainText(
      "Transcription failed. Play the recording below.",
    );
    await expect(
      failed.getByTitle("Copy transcription to clipboard"),
    ).toBeDisabled();
    await expect(failed.getByTitle("Delete entry")).toBeEnabled();
    await failed.getByRole("button", { name: "Play" }).click();
    await expect(failed.getByRole("button", { name: "Pause" })).toBeVisible();
    await expect(failed.locator("audio")).not.toHaveJSProperty(
      "currentTime",
      0,
    );
    await page.screenshot({
      path: testInfo.outputPath("failed-dictation.png"),
    });
    await dictation.getByTitle("Delete entry").press("Enter");
    await expect(dictation).toHaveCount(0);
    await expect(failed.getByTitle("Delete entry")).toBeFocused();
  });

  test("active turns match a full scan for overlaps, gaps, boundaries and backward seeks", () => {
    const turns = [
      [0, 30000],
      [5000, 7000],
      [5000, 6000],
      [9000, 14000],
      [33000, 34000],
    ].map(([start_ms, end_ms]) => ({ start_ms, end_ms }));
    const activeAt = indexTurns(turns);
    for (const time of [
      0, 5000, 5500, 6000, 7000, 14000, 30000, 33000, 34000, 6500, 3000, 9000,
      0,
    ]) {
      const expected = turns.flatMap((turn, index) =>
        turn.start_ms <= time && time < turn.end_ms ? [index] : [],
      );
      expect(activeAt(time)).toEqual(new Set(expected));
    }
  });

  test("keeps playing saved audio when speech and video arrive, ignoring stale updates", async ({
    page,
  }, testInfo) => {
    const state = createTestState(false, true);
    state.historyEntries = [
      {
        id: 7,
        file_name: "session.wav",
        timestamp: 1717200000,
        saved: false,
        title: "Session",
        transcription_text: "",
        post_processed_text: null,
        post_process_prompt: null,
        recording_source: "full_system_audio",
        meeting: {
          audio: "ready",
          transcript: "pending",
          summary: "unavailable",
          video: "pending",
        },
      },
    ];
    state.meetingPlayback = {
      7: {
        audio_path: meetingAudioUrl(),
        video_path: null,
        turns: [],
      },
    };
    await installBrowserMocks(page, state);
    await page.goto("/");
    await page.getByRole("button", { name: "History", exact: true }).click();
    await expect(
      page.getByText(/Audio saved · Finishing transcript/),
    ).toBeVisible();
    await page.screenshot({ path: testInfo.outputPath("pending-history.png") });
    await page
      .getByRole("button", { name: "Meeting recording" })
      .press("Enter");
    await page.getByRole("button", { name: "Play recording" }).click();
    const dialog = page.getByRole("dialog");
    const audio = dialog.locator("audio");
    await audio.evaluate(async (media: HTMLAudioElement) => {
      media.currentTime = 1;
      await media.play();
      window.__historyUpdated(8);
      window.__holdHistoryDetail = true;
      window.__historyUpdated(7);
    });
    await page.waitForFunction(() => !!window.__releaseHistoryDetail);
    const detailCalls = await page.evaluate(() => {
      const mock = window.__testState;
      const row = mock.historyEntries[0];
      row.transcription_text = "Me: Welcome.\nThem: Hello.";
      row.meeting = {
        audio: "ready",
        transcript: "ready",
        summary: "interrupted",
        video: "ready",
      };
      const playback = mock.meetingPlayback![7];
      playback.video_path = "/tests/e2e/fixtures/meeting.webm";
      playback.turns = [
        {
          source: "microphone",
          start_ms: 0,
          end_ms: 9000,
          approximate: false,
          text: "Welcome.",
        },
        {
          source: "system_audio",
          start_ms: 2000,
          end_ms: 3000,
          approximate: false,
          text: "Hello.",
        },
      ];
      const calls = mock.invokedCommands.filter(
        (c) => c.cmd === "get_history_entry",
      ).length;
      window.__historyUpdated(7);
      return calls;
    });
    expect(detailCalls).toBe(2);
    await expect(
      dialog.getByText(/Summary interrupted. Audio saved./),
    ).toBeVisible();
    await page.evaluate(() => window.__releaseHistoryDetail?.());
    await expect(audio).toHaveJSProperty("paused", false);
    expect(
      await audio.evaluate((el: HTMLAudioElement) => el.currentTime),
    ).toBeGreaterThanOrEqual(1);
    await expect(dialog.locator("video")).toHaveCount(0);
    await expect(
      dialog.getByRole("button", { name: "Close raw transcript" }),
    ).toBeFocused();
    await page.evaluate(() => {
      window.__testState.commandFailures = {
        get_meeting_playback: { error: "Temporary IPC error", transport: true },
      };
      window.__testState.historyEntries[0].meeting!.summary = "failed";
      window.__historyUpdated(7);
    });
    await expect(
      dialog.getByText(/Summary failed. Audio saved./),
    ).toBeVisible();
    await expect(audio).toHaveJSProperty("paused", false);
    await audio.evaluate((el: HTMLAudioElement) => {
      window.__testState.commandFailures = {};
      el.pause();
    });
    for (const [position, active] of [
      [2.5, 2],
      [4, 1],
      [9.5, 0],
      [2, 2],
      [1, 1],
    ]) {
      await audio.evaluate((el: HTMLAudioElement, t) => {
        el.currentTime = t;
      }, position);
      await expect(dialog.locator('[aria-current="time"]')).toHaveCount(active);
    }
    await page.screenshot({
      path: testInfo.outputPath("refreshed-playback.png"),
    });
    await page.keyboard.press("Escape");
    await page
      .getByRole("button", { name: "Raw transcript and video" })
      .click();
    await expect(dialog.locator("video")).toHaveJSProperty("duration", 6);
    await page.evaluate(() => {
      window.__testState.historyEntries = [];
      window.__historyUpdated(7);
    });
    await expect(dialog).toHaveCount(0);
    await expect(page.getByText("No meetings yet.")).toBeVisible();
  });

  for (const [reason, change] of [
    ["summary without speech", { transcription_text: "  \n " }],
    ["replaced recording", { file_name: "replacement.wav" }],
    ["different source", { recording_source: "dictation" }],
  ] as const) {
    test(`rejects meeting copy for a ${reason}`, async ({ page }) => {
      const state = createTestState(false, true);
      state.historyEntries = [
        {
          id: 1,
          file_name: "meeting.wav",
          timestamp: 1717200000,
          saved: false,
          title: "Meeting",
          transcription_text: "Original",
          post_processed_text: "Summary",
          post_process_prompt: null,
          recording_source: "full_system_audio",
        },
      ];
      await installBrowserMocks(page, state);
      await page.goto("/");
      await page.getByRole("button", { name: "History", exact: true }).click();
      const copy = page.getByTitle("Copy raw transcript");
      await expect(copy).toBeEnabled();
      await page.evaluate((change) => {
        Object.assign(window.__testState.historyEntries[0], change);
      }, change);
      await copy.click();
      await expect(page.getByText("Could not copy text.")).toBeVisible();
      expect(await clipboardWrites(page)).toEqual([]);
    });
  }

  test("copies full text beyond the preview and rejects late details after deletion", async ({
    page,
  }) => {
    const state = createTestState(false, true);
    const text = "Review ".repeat(80) + "Complete.";
    state.historyEntries = [
      "full_system_audio",
      "full_system_audio",
      "dictation",
    ].map((recording_source, i) => ({
      id: i + 1,
      file_name: `session-${i}.wav`,
      timestamp: 1717200000,
      saved: i === 2,
      title: "Session",
      transcription_text: i === 1 ? "Other meeting" : text,
      post_processed_text: "",
      post_process_prompt: null,
      recording_source,
    }));
    await installBrowserMocks(page, state);
    await page.goto("/");
    await page.getByRole("button", { name: "History", exact: true }).click();
    const row = page.locator('[data-history-entry-id="1"]');
    await expect(row).toBeVisible();
    await expect(row).not.toContainText("Complete.");
    const copies = () => clipboardWrites(page);
    const copy = row.getByTitle("Copy raw transcript");
    await copy.press("Enter");
    await expect.poll(copies).toEqual([text]);
    await page.evaluate(() => {
      window.__holdHistoryDetail = true;
    });
    await copy.press("Enter");
    await page.waitForFunction(() => !!window.__releaseHistoryDetail);
    await row.getByTitle("Delete entry").press("Enter");
    await expect(row).toHaveCount(0);
    await expect(
      page.getByRole("button", { name: "Other meeting" }),
    ).toBeFocused();
    await page.evaluate(() => window.__releaseHistoryDetail?.());
    await page.getByRole("button", { name: "Transcriptions" }).click();
    await page
      .getByRole("button", { name: /Review .*Complete/ })
      .press("Enter");
    await expect.poll(copies).toEqual([text, text]);
  });

  test("does not cap Meetings history at the transcription preview limit", async ({
    page,
  }) => {
    const state = createTestState(false, true);
    state.historyEntries = Array.from({ length: 21 }, (_, index) => {
      const id = index + 1;
      return {
        id,
        file_name: `session-${id}.wav`,
        timestamp: 1_717_200_000 + id,
        saved: false,
        title: `Session ${id}`,
        transcription_text: `raw meeting transcript ${id}`,
        post_processed_text: `Meeting summary ${id}`,
        post_process_prompt: "Live session summary via OpenAI after 1 chunk(s)",
        recording_source: "full_system_audio",
      };
    });
    await installBrowserMocks(page, state);

    await page.goto("/");

    const workspace = page.getByTestId("home-workspace");
    await workspace.getByRole("button", { name: /^History$/i }).click();

    await expect(
      workspace.getByRole("button", { name: "Meeting summary 21" }),
    ).toBeVisible();
    const oldest = workspace.getByRole("button", {
      name: "Meeting summary 1",
      exact: true,
    });
    await workspace
      .getByRole("button", { name: "Older meetings" })
      .press("Enter");
    await expect(oldest).toBeVisible();
    await expect(oldest).toBeFocused();
    await oldest.press("Enter");
    const back = workspace.getByRole("button", { name: "Back to history" });
    await expect(back).toBeFocused();
    await back.press("Enter");
    await expect(oldest).toBeFocused();
    await workspace
      .getByRole("button", { name: "Newer meetings" })
      .press("Enter");
    await expect(
      workspace.getByRole("button", { name: "Meeting summary 21" }),
    ).toBeFocused();
    await expect(workspace.getByText(/Showing latest/)).toHaveCount(0);
  });

  test("shows the supported toggle and reveals the dedicated shortcut without changing transcribe", async ({
    page,
  }) => {
    await installBrowserMocks(page, createTestState(false, true));

    await page.goto("/");
    await page.getByRole("button", { name: /Settings/i }).click();

    const toggle = page.getByTestId("record-full-system-audio-toggle");
    await expect(toggle).toBeVisible();
    await expect(toggle).toBeEnabled();
    await expect(page.getByText("Enable Meetings")).toBeVisible();
    await expect(page.getByText("Transcribe Shortcut")).toBeVisible();
    await expect(page.getByText("Meeting Recording Shortcut")).toHaveCount(0);
    await expect(page.getByText("Full-System Recording Shortcut")).toHaveCount(
      0,
    );
    await expect(page.getByText("Ctrl + fn")).toHaveCount(0);

    await page
      .locator('label:has([data-testid="record-full-system-audio-toggle"])')
      .click();

    await expect(toggle).toBeChecked();
    await expect(page.getByText("Meeting Recording Shortcut")).toBeVisible();
    await expect(page.getByText("Ctrl + fn")).toBeVisible();
    await expect(page.getByText("Transcribe Shortcut")).toBeVisible();
  });

  test("unlocks BYOK controls after five version taps", async ({ page }) => {
    const state = createTestState(false, true);
    await installBrowserMocks(page, state);

    await page.goto("/");

    await expect(page.getByRole("button", { name: /^API Keys$/i })).toHaveCount(
      0,
    );

    const versionButton = page.getByRole("button", { name: "App version" });
    await expect(versionButton).toBeVisible();

    for (let tap = 0; tap < 5; tap += 1) {
      await versionButton.click();
    }

    await expect
      .poll(async () =>
        page.evaluate(() =>
          (
            window as unknown as {
              __UTTR_E2E__: FullSystemAudioTestState;
            }
          ).__UTTR_E2E__.invokedCommands.some(
            (command) =>
              command.cmd === "change_debug_mode_setting" &&
              command.args.enabled === true,
          ),
        ),
      )
      .toBe(true);

    await expect(
      page.getByRole("button", { name: /^API Keys$/i }),
    ).toBeVisible();
  });

  test("keeps the toggle disabled when support is unavailable and leaves transcribe visible", async ({
    page,
  }) => {
    await installBrowserMocks(page, createTestState(false, false));

    await page.goto("/");
    await page.getByRole("button", { name: /Settings/i }).click();

    const toggle = page.getByTestId("record-full-system-audio-toggle");
    await expect(toggle).toBeVisible();
    await expect(toggle).toBeDisabled();
    await expect(page.getByText("Enable Meetings")).toBeVisible();
    await expect(
      page.getByText("This feature is available only on macOS 13 or later."),
    ).toBeVisible();
    await expect(page.getByText("Transcribe Shortcut")).toBeVisible();
    await expect(page.getByText("Ctrl + fn")).toHaveCount(0);
  });
});
