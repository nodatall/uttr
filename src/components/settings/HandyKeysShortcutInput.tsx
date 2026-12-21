import React, { useEffect, useState, useRef, useCallback } from "react";
import { useTranslation } from "react-i18next";
import { listen } from "@tauri-apps/api/event";
import { formatKeyCombination, getKeyName } from "../../lib/utils/keyboard";
import { ResetButton } from "../ui/ResetButton";
import { SettingContainer } from "../ui/SettingContainer";
import { useSettings } from "../../hooks/useSettings";
import { useOsType } from "../../hooks/useOsType";
import { commands } from "@/bindings";
import { toast } from "sonner";

interface HandyKeysShortcutInputProps {
  descriptionMode?: "inline" | "tooltip";
  grouped?: boolean;
  shortcutId: string;
  disabled?: boolean;
  variant?: "setting" | "inline";
  label?: string;
}

interface HandyKeysEvent {
  modifiers: string[];
  key: string | null;
  is_key_down: boolean;
  hotkey_string: string;
}

export const HandyKeysShortcutInput: React.FC<HandyKeysShortcutInputProps> = ({
  descriptionMode = "tooltip",
  grouped = false,
  shortcutId,
  disabled = false,
  variant = "setting",
  label,
}) => {
  const { t } = useTranslation();
  const { getSetting, updateBinding, resetBinding, isUpdating, isLoading } =
    useSettings();
  const [isRecording, setIsRecording] = useState(false);
  const [currentKeys, setCurrentKeys] = useState<string>("");
  const shortcutRef = useRef<HTMLDivElement | null>(null);
  const unlistenRef = useRef<(() => void) | null>(null);
  const osType = useOsType();

  const bindings = getSetting("bindings") || {};

  const stopRecordingSession = useCallback(async () => {
    if (unlistenRef.current) {
      unlistenRef.current();
      unlistenRef.current = null;
    }

    await commands.stopHandyKeysRecording().catch(console.error);
  }, []);

  // Handle cancellation
  const cancelRecording = useCallback(async () => {
    if (!isRecording) return;

    await stopRecordingSession();

    try {
      await commands.resumeBinding(shortcutId);
    } catch (error) {
      console.error("Failed to restore original binding:", error);
      toast.error(t("settings.general.shortcut.errors.restore"));
    }

    setIsRecording(false);
    setCurrentKeys("");
  }, [isRecording, shortcutId, stopRecordingSession, t]);

  // Set up event listener for handy-keys events
  useEffect(() => {
    if (!isRecording) return;

    let cleanup = false;
    let localUnlisten: (() => void) | null = null;

    // A native modifier event can arrive after the webview has already seen
    // the whole chord. Keep the main key until the first release from either.
    let candidate = "";
    let hasMainKey = false;
    let webKey = "";
    let finished = false;

    const hasChord = () => hasMainKey && candidate.includes("+");
    const remember = (shortcut: string, withKey: boolean) => {
      // Neither half of a partial event may overwrite a complete shortcut.
      if ((hasMainKey && !withKey) || (hasChord() && !shortcut.includes("+")))
        return;
      candidate = shortcut;
      hasMainKey = withKey;
      setCurrentKeys(shortcut);
    };

    const finish = async () => {
      if (cleanup || finished || !candidate) return;
      if (!hasMainKey && candidate !== "fn" && !candidate.includes("+")) {
        // Let a lone Command/Shift/etc. go without ending capture.
        candidate = "";
        setCurrentKeys("");
        return;
      }
      finished = true;
      await stopRecordingSession();
      setIsRecording(false);
      setCurrentKeys("");

      try {
        await updateBinding(shortcutId, candidate);
      } catch (error) {
        console.error("Failed to change binding:", error);
        toast.error(
          t("settings.general.shortcut.errors.set", { error: String(error) }),
        );
        try {
          await commands.resumeBinding(shortcutId);
        } catch (resetError) {
          console.error("Failed to reset binding:", resetError);
          toast.error(t("settings.general.shortcut.errors.reset"));
        }
      }
    };

    const setupListener = async () => {
      const unlisten = await listen<HandyKeysEvent>(
        "handy-keys-event",
        ({ payload }) => {
          if (cleanup || finished) return;
          const { hotkey_string, is_key_down, key } = payload;
          if (is_key_down) {
            if (hotkey_string) remember(hotkey_string, key !== null);
          } else {
            if (!hasChord() && key && hotkey_string.includes("+")) {
              remember(hotkey_string, true);
            }
            void finish();
          }
        },
      );

      if (cleanup || finished) {
        unlisten();
        return;
      }
      localUnlisten = unlisten;
      unlistenRef.current = unlisten;
    };

    void setupListener();

    const handleKeyDown = (e: KeyboardEvent) => {
      if (finished || e.repeat) return;
      if (e.key === "Escape") {
        e.preventDefault();
        finished = true;
        void cancelRecording();
        return;
      }
      if (osType !== "macos" || !e.metaKey || e.getModifierState("Fn")) return;
      const key = getKeyName(e, osType);
      if (key.length !== 1 || key === "+") return;
      e.preventDefault();
      webKey = e.code;
      if (!hasChord() && !candidate.split("+").includes("fn")) {
        remember(
          [
            e.ctrlKey && "ctrl",
            e.altKey && "option",
            e.shiftKey && "shift",
            "command",
            key,
          ]
            .filter(Boolean)
            .join("+"),
          true,
        );
      }
    };
    const handleKeyUp = (e: KeyboardEvent) => {
      // WebKit may deliver only Command's release for a Command shortcut.
      if (webKey && (e.code === webKey || e.key === "Meta")) void finish();
    };

    window.addEventListener("keydown", handleKeyDown, true);
    window.addEventListener("keyup", handleKeyUp, true);

    return () => {
      cleanup = true;
      window.removeEventListener("keydown", handleKeyDown, true);
      window.removeEventListener("keyup", handleKeyUp, true);
      if (localUnlisten) {
        localUnlisten();
      }
      // Stop backend recording on unmount to prevent orphaned recording loops
      commands.stopHandyKeysRecording().catch(console.error);
    };
  }, [
    isRecording,
    osType,
    shortcutId,
    updateBinding,
    cancelRecording,
    stopRecordingSession,
    t,
  ]);

  // Handle click outside
  useEffect(() => {
    if (!isRecording) return;

    const handleClickOutside = (e: MouseEvent) => {
      if (
        shortcutRef.current &&
        !shortcutRef.current.contains(e.target as Node)
      ) {
        cancelRecording();
      }
    };

    window.addEventListener("click", handleClickOutside, true);
    return () => window.removeEventListener("click", handleClickOutside, true);
  }, [isRecording, cancelRecording]);

  // Start recording a new shortcut
  const startRecording = async () => {
    if (isRecording) return;

    await commands.suspendBinding(shortcutId).catch(console.error);

    // Start backend recording
    try {
      const result = await commands.startHandyKeysRecording(shortcutId);
      if (result.status === "error") throw new Error(result.error);
      setIsRecording(true);
      setCurrentKeys("");
    } catch (error) {
      console.error("Failed to start recording:", error);
      await commands.resumeBinding(shortcutId).catch(console.error);
      toast.error(
        t("settings.general.shortcut.errors.set", { error: String(error) }),
      );
    }
  };

  // Format the current shortcut keys being recorded
  const formatCurrentKeys = (): string => {
    if (!currentKeys) return t("settings.general.shortcut.pressKeys");
    return formatKeyCombination(currentKeys, osType);
  };

  const renderContent = (content: React.ReactNode) => {
    if (variant === "inline") {
      return (
        <div
          className={`flex w-full flex-col gap-3 rounded-xl border border-transparent bg-(--surface) px-3 py-3 sm:flex-row sm:items-center sm:justify-between ${
            disabled ? "opacity-50" : ""
          }`}
        >
          <div className="min-w-0">
            <div className="text-sm font-medium text-text/88">
              {label ?? t("settings.general.shortcut.title")}
            </div>
          </div>
          <div className="flex shrink-0 items-center space-x-1">{content}</div>
        </div>
      );
    }

    return (
      <SettingContainer
        title={t("settings.general.shortcut.title")}
        description={t("settings.general.shortcut.description")}
        descriptionMode={descriptionMode}
        grouped={grouped}
      >
        {content}
      </SettingContainer>
    );
  };

  // If still loading, show loading state
  if (isLoading) {
    return renderContent(
      <div className="text-sm text-mid-gray">
        {t("settings.general.shortcut.loading")}
      </div>,
    );
  }

  // If no bindings are loaded, show empty state
  if (Object.keys(bindings).length === 0) {
    return renderContent(
      <div className="text-sm text-mid-gray">
        {t("settings.general.shortcut.none")}
      </div>,
    );
  }

  const binding = bindings[shortcutId];
  if (!binding) {
    return renderContent(
      <div className="text-sm text-mid-gray">
        {t("settings.general.shortcut.none")}
      </div>,
    );
  }

  // Get translated name and description for the binding
  const translatedName = t(
    `settings.general.shortcut.bindings.${shortcutId}.name`,
    binding.name,
  );
  const translatedDescription = t(
    `settings.general.shortcut.bindings.${shortcutId}.description`,
    binding.description,
  );

  const controls = (
    <div className="flex items-center space-x-1">
      {isRecording ? (
        <div
          ref={shortcutRef}
          className="rounded-md border border-logo-primary bg-logo-primary/30 px-2 py-1 text-sm font-semibold"
        >
          {formatCurrentKeys()}
        </div>
      ) : (
        <button
          type="button"
          className={`rounded-md border px-2 py-1 text-sm font-semibold ${
            disabled
              ? "cursor-not-allowed border-mid-gray/40 bg-mid-gray/5 text-text/40"
              : "cursor-pointer border-(--rule) bg-(--control) hover:border-logo-primary hover:bg-logo-primary/10"
          }`}
          disabled={disabled}
          onClick={() => {
            if (!disabled) {
              void startRecording();
            }
          }}
        >
          {formatKeyCombination(binding.current_binding, osType)}
        </button>
      )}
      <ResetButton
        onClick={() => resetBinding(shortcutId)}
        disabled={disabled || isUpdating(`binding_${shortcutId}`)}
      />
    </div>
  );

  if (variant === "inline") {
    return renderContent(controls);
  }

  return (
    <SettingContainer
      title={translatedName}
      description={translatedDescription}
      descriptionMode={descriptionMode}
      grouped={grouped}
      disabled={disabled}
      layout="horizontal"
    >
      {controls}
    </SettingContainer>
  );
};
