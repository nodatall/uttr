import React, { useEffect, useState, useRef } from "react";
import { useTranslation } from "react-i18next";
import {
  getKeyName,
  formatKeyCombination,
  normalizeKey,
} from "../../lib/utils/keyboard";
import { ResetButton } from "../ui/ResetButton";
import { SettingContainer } from "../ui/SettingContainer";
import { useSettings } from "../../hooks/useSettings";
import { useOsType } from "../../hooks/useOsType";
import { commands } from "@/bindings";
import { toast } from "sonner";

interface GlobalShortcutInputProps {
  descriptionMode?: "inline" | "tooltip";
  grouped?: boolean;
  shortcutId: string;
  disabled?: boolean;
  variant?: "setting" | "inline";
  label?: string;
}

const EMPTY_BINDINGS: NonNullable<
  ReturnType<typeof useSettings>["settings"]
>["bindings"] = {};

const useGlobalShortcutInputController = ({
  shortcutId,
}: Pick<GlobalShortcutInputProps, "shortcutId">) => {
  const { t } = useTranslation();
  const { getSetting, updateBinding, resetBinding, isUpdating, isLoading } =
    useSettings();
  const keyPressedRef = useRef<string[]>([]);
  const [recordedKeys, setRecordedKeys] = useState<string[]>([]);
  const [editingShortcutId, setEditingShortcutId] = useState<string | null>(
    null,
  );
  const originalBindingRef = useRef("");
  const shortcutRefs = useRef<Map<string, HTMLDivElement | null> | null>(null);
  if (shortcutRefs.current === null) {
    shortcutRefs.current = new Map();
  }
  const osType = useOsType();

  const bindings = getSetting("bindings") || EMPTY_BINDINGS;

  useEffect(() => {
    // Only add event listeners when we're in editing mode
    if (editingShortcutId === null) return;

    let cleanup = false;

    // Keyboard event listeners
    const handleKeyDown = async (e: KeyboardEvent) => {
      if (cleanup) return;
      if (e.repeat) return; // ignore auto-repeat
      if (e.key === "Escape") {
        e.preventDefault();
        // Cancel recording and restore original binding
        if (editingShortcutId && originalBindingRef.current) {
          try {
            await updateBinding(editingShortcutId, originalBindingRef.current);
          } catch (error) {
            console.error("Failed to restore original binding:", error);
            toast.error(t("settings.general.shortcut.errors.restore"));
          }
        } else if (editingShortcutId) {
          await commands.resumeBinding(editingShortcutId).catch(console.error);
        }
        setEditingShortcutId(null);
        keyPressedRef.current = [];
        setRecordedKeys([]);
        originalBindingRef.current = "";
        return;
      }
      e.preventDefault();

      // Get the key with OS-specific naming and normalize it
      const rawKey = getKeyName(e, osType);
      const key = normalizeKey(rawKey);

      if (!keyPressedRef.current.includes(key)) {
        keyPressedRef.current = [...keyPressedRef.current, key];
        // Also add to recorded keys if not already there
        if (!recordedKeys.includes(key)) {
          setRecordedKeys((prev) => [...prev, key]);
        }
      }
    };

    const handleKeyUp = async (e: KeyboardEvent) => {
      if (cleanup) return;
      e.preventDefault();

      // Get the key with OS-specific naming and normalize it
      const rawKey = getKeyName(e, osType);
      const key = normalizeKey(rawKey);

      // Ignore late releases after Command has already completed the shortcut.
      if (!keyPressedRef.current.includes(key)) return;
      keyPressedRef.current = keyPressedRef.current.filter((k) => k !== key);

      // WebKit can omit the main keyup while Command is down.
      if (osType === "macos" && key === "command" && !e.metaKey) {
        keyPressedRef.current = [];
        if (recordedKeys.length === 1 && recordedKeys[0] === "command") {
          setRecordedKeys([]);
          return;
        }
      }

      // If no keys are pressed anymore, commit the shortcut
      const updatedKeyPressed = keyPressedRef.current;
      if (updatedKeyPressed.length === 0 && recordedKeys.length > 0) {
        // Create the shortcut string from all recorded keys
        // Sort keys so modifiers come first, then the main key
        const modifiers = [
          "ctrl",
          "control",
          "shift",
          "alt",
          "option",
          "meta",
          "command",
          "cmd",
          "super",
          "win",
          "windows",
        ];
        const sortedKeys = recordedKeys.slice().sort((a, b) => {
          const aIsModifier = modifiers.includes(a.toLowerCase());
          const bIsModifier = modifiers.includes(b.toLowerCase());
          if (aIsModifier && !bIsModifier) return -1;
          if (!aIsModifier && bIsModifier) return 1;
          return 0;
        });
        const newShortcut = sortedKeys.join("+");

        if (editingShortcutId && bindings[editingShortcutId]) {
          try {
            await updateBinding(editingShortcutId, newShortcut);
          } catch (error) {
            console.error("Failed to change binding:", error);
            toast.error(
              t("settings.general.shortcut.errors.set", {
                error: String(error),
              }),
            );

            // Reset to original binding on error
            if (originalBindingRef.current) {
              try {
                await updateBinding(
                  editingShortcutId,
                  originalBindingRef.current,
                );
              } catch (resetError) {
                console.error("Failed to reset binding:", resetError);
                toast.error(t("settings.general.shortcut.errors.reset"));
              }
            }
          }

          // Exit editing mode and reset states
          setEditingShortcutId(null);
          keyPressedRef.current = [];
          setRecordedKeys([]);
          originalBindingRef.current = "";
        }
      }
    };

    // Add click outside handler
    const handleClickOutside = async (e: MouseEvent) => {
      if (cleanup) return;
      const activeElement = shortcutRefs.current?.get(editingShortcutId);
      if (activeElement && !activeElement.contains(e.target as Node)) {
        // Cancel shortcut recording and restore original binding
        if (editingShortcutId && originalBindingRef.current) {
          try {
            await updateBinding(editingShortcutId, originalBindingRef.current);
          } catch (error) {
            console.error("Failed to restore original binding:", error);
            toast.error(t("settings.general.shortcut.errors.restore"));
          }
        } else if (editingShortcutId) {
          commands.resumeBinding(editingShortcutId).catch(console.error);
        }
        setEditingShortcutId(null);
        keyPressedRef.current = [];
        setRecordedKeys([]);
        originalBindingRef.current = "";
      }
    };

    window.addEventListener("keydown", handleKeyDown, true);
    window.addEventListener("keyup", handleKeyUp);
    window.addEventListener("click", handleClickOutside, true);

    return () => {
      cleanup = true;
      window.removeEventListener("keydown", handleKeyDown, true);
      window.removeEventListener("keyup", handleKeyUp);
      window.removeEventListener("click", handleClickOutside, true);
    };
  }, [recordedKeys, editingShortcutId, bindings, updateBinding, osType, t]);

  // Start recording a new shortcut
  const startRecording = async (id: string) => {
    if (editingShortcutId === id) return; // Already editing this shortcut

    // Suspend current binding to avoid firing while recording
    await commands.suspendBinding(id).catch(console.error);

    // Store the original binding to restore if canceled
    originalBindingRef.current = bindings[id]?.current_binding || "";
    setEditingShortcutId(id);
    keyPressedRef.current = [];
    setRecordedKeys([]);
  };

  // Format the current shortcut keys being recorded
  const formatCurrentKeys = (): string => {
    if (recordedKeys.length === 0)
      return t("settings.general.shortcut.pressKeys");

    // Use the same formatting as the display to ensure consistency
    return formatKeyCombination(recordedKeys.join("+"), osType);
  };

  // Store references to shortcut elements
  const setShortcutRef = (id: string, ref: HTMLDivElement | null) => {
    shortcutRefs.current?.set(id, ref);
  };

  return {
    t,
    bindings,
    isLoading,
    isUpdating,
    resetBinding,
    editingShortcutId,
    recordedKeys,
    osType,
    startRecording,
    formatCurrentKeys,
    setShortcutRef,
  };
};

export const GlobalShortcutInput: React.FC<GlobalShortcutInputProps> = ({
  descriptionMode = "tooltip",
  grouped = false,
  shortcutId,
  disabled = false,
  variant = "setting",
  label,
}) => {
  const {
    t,
    bindings,
    isLoading,
    isUpdating,
    resetBinding,
    editingShortcutId,
    recordedKeys,
    osType,
    startRecording,
    formatCurrentKeys,
    setShortcutRef,
  } = useGlobalShortcutInputController({ shortcutId });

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
      {editingShortcutId === shortcutId ? (
        <div
          ref={(ref) => setShortcutRef(shortcutId, ref)}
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
              void startRecording(shortcutId);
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
