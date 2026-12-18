import { create } from "zustand";
import { subscribeWithSelector } from "zustand/middleware";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { toast } from "sonner";
import type {
  AppSettings as Settings,
  AudioDevice,
  InstallAccessSnapshot,
} from "@/bindings";
import { commands } from "@/bindings";
import type { BrowserE2ETestState } from "@/types/browserE2E";

const getBrowserE2ETestState = () =>
  typeof window !== "undefined" ? window.__UTTR_E2E__ : undefined;

let installAccessChangedListener: Promise<UnlistenFn> | null = null;
let settingsChangedListener: Promise<UnlistenFn> | null = null;
let initializePromise: Promise<void> | null = null;
let settingsRequest = 0;
let refreshInstallAccessPromise: Promise<void> | null = null;
type PostProcessApiKeyStatuses = Record<string, boolean>;

type SettingsChangedPayload<K extends keyof Settings = keyof Settings> = {
  setting: K;
  value: Settings[K];
};

const normalizeTestSettings = (settings?: Partial<Settings> | null): Settings =>
  ({
    ...settings,
    always_on_microphone: settings?.always_on_microphone ?? false,
    record_full_system_audio: settings?.record_full_system_audio ?? false,
    selected_microphone: settings?.selected_microphone ?? "Default",
    clamshell_microphone: settings?.clamshell_microphone ?? "Default",
    selected_output_device: settings?.selected_output_device ?? "Default",
    bindings: settings?.bindings ?? {},
  }) as Settings;

interface SettingsStore {
  settings: Settings | null;
  defaultSettings: Settings | null;
  installAccess: InstallAccessSnapshot | null;
  isLoading: boolean;
  isUpdating: Record<string, boolean>;
  audioDevices: AudioDevice[];
  outputDevices: AudioDevice[];
  customSounds: { start: boolean; stop: boolean };
  postProcessModelOptions: Record<string, string[]>;
  postProcessApiKeyStatuses: PostProcessApiKeyStatuses;

  // Actions
  initialize: () => Promise<void>;
  loadInstallAccessSnapshot: () => Promise<void>;
  loadDefaultSettings: () => Promise<void>;
  updateSetting: <K extends keyof Settings>(
    key: K,
    value: Settings[K],
  ) => Promise<void>;
  resetSetting: (key: keyof Settings) => Promise<void>;
  refreshSettings: () => Promise<void>;
  refreshInstallAccess: () => Promise<void>;
  refreshAudioDevices: () => Promise<void>;
  refreshOutputDevices: () => Promise<void>;
  updateBinding: (id: string, binding: string) => Promise<void>;
  resetBinding: (id: string) => Promise<void>;
  getSetting: <K extends keyof Settings>(key: K) => Settings[K] | undefined;
  isUpdatingKey: (key: string) => boolean;
  playTestSound: (soundType: "start" | "stop") => Promise<void>;
  checkCustomSounds: () => Promise<void>;
  setPostProcessProvider: (providerId: string) => Promise<void>;
  updatePostProcessSetting: (
    settingType: "base_url" | "api_key" | "model",
    providerId: string,
    value: string,
  ) => Promise<void>;
  updatePostProcessBaseUrl: (
    providerId: string,
    baseUrl: string,
  ) => Promise<void>;
  updatePostProcessApiKey: (
    providerId: string,
    apiKey: string,
  ) => Promise<void>;
  updatePostProcessModel: (providerId: string, model: string) => Promise<void>;
  validateByokGroqKey: () => Promise<void>;
  fetchPostProcessModels: (providerId: string) => Promise<string[]>;
  setPostProcessModelOptions: (providerId: string, models: string[]) => void;

  // Internal state setters
  setUpdating: (key: string, updating: boolean) => void;
  setCustomSounds: (sounds: { start: boolean; stop: boolean }) => void;
}

// Note: Default settings are now fetched from Rust via commands.getDefaultSettings()
// This ensures platform-specific defaults (like overlay_position, shortcuts, paste_method) work correctly

const DEFAULT_AUDIO_DEVICE: AudioDevice = {
  index: "default",
  name: "Default",
  is_default: true,
};

const checkCommandResult = (result: unknown) => {
  if (
    result !== null &&
    typeof result === "object" &&
    "status" in result &&
    result.status === "error" &&
    "error" in result
  ) {
    throw new Error(String(result.error));
  }
};

const settingErrorMessage = (error: unknown) =>
  error instanceof Error ? error.message : String(error);

const settingUpdaters: {
  [K in keyof Settings]?: (value: Settings[K]) => Promise<unknown>;
} = {
  always_on_microphone: (value) =>
    commands.updateMicrophoneMode(value as boolean),
  audio_feedback: (value) =>
    commands.changeAudioFeedbackSetting(value as boolean),
  audio_feedback_volume: (value) =>
    commands.changeAudioFeedbackVolumeSetting(value as number),
  sound_theme: (value) => commands.changeSoundThemeSetting(value as string),
  start_hidden: (value) => commands.changeStartHiddenSetting(value as boolean),
  autostart_enabled: (value) =>
    commands.changeAutostartSetting(value as boolean),
  update_checks_enabled: (value) =>
    commands.changeUpdateChecksSetting(value as boolean),
  push_to_talk: (value) => commands.changePttSetting(value as boolean),
  selected_microphone: (value) =>
    commands.setSelectedMicrophone(
      (value as string) === "Default" || value === null
        ? "default"
        : (value as string),
    ),
  clamshell_microphone: (value) =>
    commands.setClamshellMicrophone(
      (value as string) === "Default" ? "default" : (value as string),
    ),
  selected_output_device: (value) =>
    commands.setSelectedOutputDevice(
      (value as string) === "Default" || value === null
        ? "default"
        : (value as string),
    ),
  recording_retention_period: (value) =>
    commands.updateRecordingRetentionPeriod(value as string),
  translate_to_english: (value) =>
    commands.changeTranslateToEnglishSetting(value as boolean),
  selected_language: (value) =>
    commands.changeSelectedLanguageSetting(value as string),
  overlay_position: (value) =>
    commands.changeOverlayPositionSetting(value as string),
  debug_mode: (value) => commands.changeDebugModeSetting(value as boolean),
  custom_words: (value) => commands.updateCustomWords(value as string[]),
  custom_vocabulary_terms: (value) =>
    commands.updateCustomVocabularyTerms(value as string[]),
  edit_mode_enabled: (value) =>
    commands.changeEditModeEnabledSetting(value as boolean),
  word_correction_threshold: (value) =>
    commands.changeWordCorrectionThresholdSetting(value as number),
  paste_method: (value) => commands.changePasteMethodSetting(value as string),
  typing_tool: (value) => commands.changeTypingToolSetting(value as string),
  clipboard_handling: (value) =>
    commands.changeClipboardHandlingSetting(value as string),
  auto_submit: (value) => commands.changeAutoSubmitSetting(value as boolean),
  auto_submit_key: (value) =>
    commands.changeAutoSubmitKeySetting(value as string),
  history_limit: (value) => commands.updateHistoryLimit(value as number),
  post_process_enabled: (value) =>
    commands.changePostProcessEnabledSetting(value as boolean),
  byok_enabled: (value) => commands.changeByokEnabledSetting(value as boolean),
  post_process_timeout_secs: (value) =>
    commands.changePostProcessTimeoutSetting(value as number),
  post_process_cleaning_prompt_preset: (value) =>
    commands.changePostProcessCleaningPromptPreset(value as any),
  post_process_system_prompt: (value) =>
    commands.changePostProcessSystemPromptSetting(value as string),
  mute_while_recording: (value) =>
    commands.changeMuteWhileRecordingSetting(value as boolean),
  append_trailing_space: (value) =>
    commands.changeAppendTrailingSpaceSetting(value as boolean),
  log_level: (value) => commands.setLogLevel(value as any),
  app_language: (value) => commands.changeAppLanguageSetting(value as string),
  show_tray_icon: (value) =>
    commands.changeShowTrayIconSetting(value as boolean),
};

export const useSettingsStore = create<SettingsStore>()(
  subscribeWithSelector((set, get) => ({
    settings: null,
    defaultSettings: null,
    installAccess: null,
    isLoading: true,
    isUpdating: {},
    audioDevices: [],
    outputDevices: [],
    customSounds: { start: false, stop: false },
    postProcessModelOptions: {},
    postProcessApiKeyStatuses: {},

    // Internal setters
    setUpdating: (key, updating) =>
      set((state) => ({
        isUpdating: { ...state.isUpdating, [key]: updating },
      })),
    setCustomSounds: (customSounds) => set({ customSounds }),

    // Getters
    getSetting: (key) => get().settings?.[key],
    isUpdatingKey: (key) => get().isUpdating[key] || false,

    // Load settings from store
    refreshSettings: async () => {
      const request = ++settingsRequest;
      try {
        const testState = getBrowserE2ETestState();
        if (testState?.settings) {
          set({
            settings: normalizeTestSettings(testState.settings),
            isLoading: false,
          });
          return;
        }

        const result = await commands.getAppSettings();
        if (request !== settingsRequest) return;
        if (result.status === "ok") {
          const settings = result.data;
          const normalizedSettings: Settings = {
            ...settings,
            always_on_microphone: settings.always_on_microphone ?? false,
            record_full_system_audio:
              settings.record_full_system_audio ?? false,
            selected_microphone: settings.selected_microphone ?? "Default",
            clamshell_microphone: settings.clamshell_microphone ?? "Default",
            selected_output_device:
              settings.selected_output_device ?? "Default",
          };
          const firstLoad = !get().settings;
          set({
            settings: normalizedSettings,
            isLoading: false,
          });
          const statuses = commands
            .getPostProcessApiKeyStatuses()
            .then((result) => {
              if (request !== settingsRequest) return;
              set({
                postProcessApiKeyStatuses:
                  result.status === "ok"
                    ? (result.data as PostProcessApiKeyStatuses)
                    : {},
              });
            });
          if (firstLoad) {
            // Keychain reads are independent of onboarding and input.
            void statuses.catch(() =>
              console.warn("Failed to load key statuses"),
            );
          } else {
            await statuses;
          }
        } else {
          console.error("Failed to load settings:", result.error);
          set({ isLoading: false });
        }
      } catch (error) {
        if (request !== settingsRequest) return;
        console.error("Failed to load settings:", error);
        set({ isLoading: false });
      }
    },

    loadInstallAccessSnapshot: async () => {
      try {
        const testState = getBrowserE2ETestState();
        if (testState?.installAccess) {
          set({ installAccess: testState.installAccess });
          return;
        }

        const result = await commands.getInstallAccessSnapshot();
        if (result.status === "ok") {
          set({ installAccess: result.data });
        } else {
          console.error(
            "Failed to load install access snapshot:",
            result.error,
          );
        }
      } catch (error) {
        console.error("Failed to load install access snapshot:", error);
      }
    },

    refreshInstallAccess: async () => {
      if (refreshInstallAccessPromise) {
        return refreshInstallAccessPromise;
      }

      refreshInstallAccessPromise = (async () => {
        try {
          const testState = getBrowserE2ETestState();
          if (testState?.installAccess) {
            set({ installAccess: testState.installAccess });
            return;
          }

          const result = await commands.refreshInstallEntitlement();
          if (result.status === "ok") {
            set({ installAccess: result.data });
            return;
          }

          console.error("Failed to refresh install entitlement:", result.error);
          await get().loadInstallAccessSnapshot();
        } catch (error) {
          console.error("Failed to refresh install entitlement:", error);
          await get().loadInstallAccessSnapshot();
        } finally {
          refreshInstallAccessPromise = null;
        }
      })();

      return refreshInstallAccessPromise;
    },

    // Load audio devices
    refreshAudioDevices: async () => {
      try {
        const testState = getBrowserE2ETestState();
        if (testState?.audioDevices) {
          const devicesWithDefault = [
            DEFAULT_AUDIO_DEVICE,
            ...testState.audioDevices.filter(
              (d) => d.name !== "Default" && d.name !== "default",
            ),
          ];
          set({ audioDevices: devicesWithDefault });
          return;
        }

        const result = await commands.getAvailableMicrophones();
        if (result.status === "ok") {
          const devicesWithDefault = [
            DEFAULT_AUDIO_DEVICE,
            ...result.data.filter(
              (d) => d.name !== "Default" && d.name !== "default",
            ),
          ];
          set({ audioDevices: devicesWithDefault });
        } else {
          set({ audioDevices: [DEFAULT_AUDIO_DEVICE] });
        }
      } catch (error) {
        console.error("Failed to load audio devices:", error);
        set({ audioDevices: [DEFAULT_AUDIO_DEVICE] });
      }
    },

    // Load output devices
    refreshOutputDevices: async () => {
      try {
        const testState = getBrowserE2ETestState();
        if (testState?.outputDevices) {
          const devicesWithDefault = [
            DEFAULT_AUDIO_DEVICE,
            ...testState.outputDevices.filter(
              (d) => d.name !== "Default" && d.name !== "default",
            ),
          ];
          set({ outputDevices: devicesWithDefault });
          return;
        }

        const result = await commands.getAvailableOutputDevices();
        if (result.status === "ok") {
          const devicesWithDefault = [
            DEFAULT_AUDIO_DEVICE,
            ...result.data.filter(
              (d) => d.name !== "Default" && d.name !== "default",
            ),
          ];
          set({ outputDevices: devicesWithDefault });
        } else {
          set({ outputDevices: [DEFAULT_AUDIO_DEVICE] });
        }
      } catch (error) {
        console.error("Failed to load output devices:", error);
        set({ outputDevices: [DEFAULT_AUDIO_DEVICE] });
      }
    },

    // Play a test sound
    playTestSound: async (soundType: "start" | "stop") => {
      try {
        await commands.playTestSound(soundType);
      } catch (error) {
        console.error(`Failed to play test sound (${soundType}):`, error);
      }
    },

    checkCustomSounds: async () => {
      try {
        const testState = getBrowserE2ETestState();
        if (testState?.customSounds) {
          get().setCustomSounds(testState.customSounds);
          return;
        }

        const sounds = await commands.checkCustomSounds();
        get().setCustomSounds(sounds);
      } catch (error) {
        console.error("Failed to check custom sounds:", error);
      }
    },

    // Update a specific setting
    updateSetting: async <K extends keyof Settings>(
      key: K,
      value: Settings[K],
    ) => {
      const { settings, setUpdating } = get();
      const updateKey = String(key);
      const originalValue = settings?.[key];

      setUpdating(updateKey, true);

      try {
        set((state) => ({
          settings: state.settings ? { ...state.settings, [key]: value } : null,
        }));

        const updater = settingUpdaters[key];
        if (updater) {
          checkCommandResult(await updater(value));
          if (key === "byok_enabled") {
            await get().refreshInstallAccess();
          }
        } else if (key !== "bindings" && key !== "selected_model") {
          console.warn(`No handler for setting: ${String(key)}`);
        }
      } catch (error) {
        console.error(`Failed to update setting ${String(key)}:`, error);
        if (settings) {
          set((state) => ({
            settings: state.settings
              ? { ...state.settings, [key]: originalValue }
              : null,
          }));
        }
        // Some native setters persist before applying their runtime change.
        // Re-read the saved value instead of assuming the command was atomic.
        await get().refreshSettings();
        toast.error(settingErrorMessage(error));
      } finally {
        setUpdating(updateKey, false);
      }
    },

    // Reset a setting to its default value
    resetSetting: async (key) => {
      const { defaultSettings } = get();
      if (defaultSettings) {
        const defaultValue = defaultSettings[key];
        if (defaultValue !== undefined) {
          await get().updateSetting(key, defaultValue as any);
        }
      }
    },

    // Update a specific binding
    updateBinding: async (id, binding) => {
      const { settings, setUpdating } = get();
      const updateKey = `binding_${id}`;
      const originalBinding = settings?.bindings?.[id]?.current_binding;

      setUpdating(updateKey, true);

      try {
        // Optimistic update
        set((state) => ({
          settings: state.settings
            ? {
                ...state.settings,
                bindings: {
                  ...state.settings.bindings,
                  [id]: {
                    ...state.settings.bindings[id]!,
                    current_binding: binding,
                  },
                },
              }
            : null,
        }));

        const result = await commands.changeBinding(id, binding);

        // Check if the command executed successfully
        if (result.status === "error") {
          throw new Error(result.error);
        }

        // Check if the binding change was successful
        if (!result.data.success) {
          throw new Error(result.data.error || "Failed to update binding");
        }

        if (result.data.binding && get().settings) {
          set((state) => ({
            settings: state.settings
              ? {
                  ...state.settings,
                  bindings: {
                    ...state.settings.bindings,
                    [id]: result.data.binding!,
                  },
                }
              : null,
          }));
        }
      } catch (error) {
        console.error(`Failed to update binding ${id}:`, error);

        // Rollback on error
        if (originalBinding && get().settings) {
          set((state) => ({
            settings: state.settings
              ? {
                  ...state.settings,
                  bindings: {
                    ...state.settings.bindings,
                    [id]: {
                      ...state.settings.bindings[id]!,
                      current_binding: originalBinding,
                    },
                  },
                }
              : null,
          }));
        }

        // Re-throw to let the caller know it failed
        throw error;
      } finally {
        setUpdating(updateKey, false);
      }
    },

    // Reset a specific binding
    resetBinding: async (id) => {
      const { setUpdating, refreshSettings } = get();
      const updateKey = `binding_${id}`;

      setUpdating(updateKey, true);

      try {
        checkCommandResult(await commands.resetBinding(id));
        await refreshSettings();
      } catch (error) {
        console.error(`Failed to reset binding ${id}:`, error);
        toast.error(settingErrorMessage(error));
      } finally {
        setUpdating(updateKey, false);
      }
    },

    setPostProcessProvider: async (providerId) => {
      const { settings, setUpdating, refreshSettings } = get();
      const updateKey = "post_process_provider_id";
      const previousId = settings?.post_process_provider_id ?? null;

      setUpdating(updateKey, true);

      if (settings) {
        set((state) => ({
          settings: state.settings
            ? { ...state.settings, post_process_provider_id: providerId }
            : null,
        }));
      }

      try {
        checkCommandResult(await commands.setPostProcessProvider(providerId));
        await refreshSettings();
      } catch (error) {
        console.error("Failed to set post-process provider:", error);
        if (previousId !== null) {
          set((state) => ({
            settings: state.settings
              ? { ...state.settings, post_process_provider_id: previousId }
              : null,
          }));
        }
        await refreshSettings();
        toast.error(settingErrorMessage(error));
      } finally {
        setUpdating(updateKey, false);
      }
    },

    // Generic updater for post-processing provider settings
    updatePostProcessSetting: async (
      settingType: "base_url" | "api_key" | "model",
      providerId: string,
      value: string,
    ) => {
      const { setUpdating, refreshSettings } = get();
      const updateKey = `post_process_${settingType}:${providerId}`;

      setUpdating(updateKey, true);

      try {
        if (settingType === "base_url") {
          checkCommandResult(
            await commands.changePostProcessBaseUrlSetting(providerId, value),
          );
        } else if (settingType === "api_key") {
          checkCommandResult(
            await commands.changePostProcessApiKeySetting(providerId, value),
          );
        } else if (settingType === "model") {
          checkCommandResult(
            await commands.changePostProcessModelSetting(providerId, value),
          );
        }
        await refreshSettings();
      } catch (error) {
        console.error(
          `Failed to update post-process ${settingType.replace("_", " ")}:`,
          error,
        );
        await refreshSettings();
        if (settingType === "api_key") {
          throw error;
        }
        toast.error(settingErrorMessage(error));
      } finally {
        setUpdating(updateKey, false);
      }
    },

    updatePostProcessBaseUrl: async (providerId, baseUrl) => {
      return get().updatePostProcessSetting("base_url", providerId, baseUrl);
    },

    updatePostProcessApiKey: async (providerId, apiKey) => {
      await get().updatePostProcessSetting("api_key", providerId, apiKey);
      // Clear cached models when API key changes - user should click refresh after
      set((state) => ({
        postProcessModelOptions: {
          ...state.postProcessModelOptions,
          [providerId]: [],
        },
      }));
      if (providerId === "groq" || providerId === "openai") {
        await get().refreshInstallAccess();
      } else if (providerId === "elevenlabs" || providerId === "soniox") {
        await get().loadInstallAccessSnapshot();
      }
    },

    validateByokGroqKey: async () => {
      const { setUpdating, refreshSettings, refreshInstallAccess } = get();
      const updateKey = "byok_validation:groq";

      setUpdating(updateKey, true);

      try {
        const result = await commands.validateByokGroqKey();
        if (result.status === "error") {
          throw new Error(result.error);
        }

        set({ installAccess: result.data });
        await refreshSettings();
      } catch (error) {
        await refreshSettings();
        await refreshInstallAccess();
        throw error;
      } finally {
        setUpdating(updateKey, false);
      }
    },

    updatePostProcessModel: async (providerId, model) => {
      return get().updatePostProcessSetting("model", providerId, model);
    },

    fetchPostProcessModels: async (providerId) => {
      const updateKey = `post_process_models_fetch:${providerId}`;
      const { setUpdating, setPostProcessModelOptions } = get();

      setUpdating(updateKey, true);

      try {
        // Call Tauri backend command instead of fetch
        const result = await commands.fetchPostProcessModels(providerId);
        if (result.status === "ok") {
          setPostProcessModelOptions(providerId, result.data);
          return result.data;
        } else {
          console.error("Failed to fetch models:", result.error);
          return [];
        }
      } catch (error) {
        console.error("Failed to fetch models:", error);
        // Don't cache empty array on error - let user retry
        return [];
      } finally {
        setUpdating(updateKey, false);
      }
    },

    setPostProcessModelOptions: (providerId, models) =>
      set((state) => ({
        postProcessModelOptions: {
          ...state.postProcessModelOptions,
          [providerId]: models,
        },
      })),

    // Load default settings from Rust
    loadDefaultSettings: async () => {
      try {
        const testState = getBrowserE2ETestState();
        if (testState?.defaultSettings) {
          const defaultSettings = normalizeTestSettings(
            testState.defaultSettings,
          );
          set({ defaultSettings });
          return;
        }

        const result = await commands.getDefaultSettings();
        if (result.status === "ok") {
          const defaultSettings: Settings = {
            ...result.data,
            record_full_system_audio:
              result.data.record_full_system_audio ?? false,
          };
          set({ defaultSettings });
        } else {
          console.error("Failed to load default settings:", result.error);
        }
      } catch (error) {
        console.error("Failed to load default settings:", error);
      }
    },

    // Initialize everything
    initialize: async () => {
      if (initializePromise) {
        return initializePromise;
      }

      initializePromise = (async () => {
        const {
          refreshSettings,
          loadDefaultSettings,
          loadInstallAccessSnapshot,
          refreshInstallAccess,
        } = get();

        if (!installAccessChangedListener && typeof window !== "undefined") {
          installAccessChangedListener = listen<InstallAccessSnapshot>(
            "install-access-changed",
            (event) => {
              set({ installAccess: event.payload });
            },
          );
        }

        if (!settingsChangedListener && typeof window !== "undefined") {
          settingsChangedListener = listen<SettingsChangedPayload>(
            "settings-changed",
            (event) => {
              const { setting, value } = event.payload;
              set((state) => ({
                settings: state.settings
                  ? { ...state.settings, [setting]: value }
                  : state.settings,
              }));
            },
          );
        }

        // Note: Audio devices are NOT refreshed here. The frontend (App.tsx)
        // is responsible for calling refreshAudioDevices/refreshOutputDevices
        // after onboarding completes. This avoids triggering permission dialogs
        // on macOS before the user is ready.
        await Promise.all([
          loadDefaultSettings(),
          refreshSettings(),
          loadInstallAccessSnapshot(),
        ]);

        void refreshInstallAccess();
      })().finally(() => {
        initializePromise = null;
      });

      return initializePromise;
    },
  })),
);
