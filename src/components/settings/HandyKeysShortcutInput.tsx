import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { listen } from "@tauri-apps/api/event";
import { formatKeyCombination, getKeyName } from "../../lib/utils/keyboard";
import { useOsType } from "../../hooks/useOsType";
import type { CaptureProps } from "./ShortcutInput";

interface HandyKeysEvent {
  modifiers: string[];
  key: string | null;
  is_key_down: boolean;
  hotkey_string: string;
}

export const HandyKeysShortcutInput: React.FC<CaptureProps> = ({
  onFinish,
  onError,
}) => {
  const { t } = useTranslation();
  const osType = useOsType();
  const [currentKeys, setCurrentKeys] = useState("");
  useEffect(() => {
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

    const finish = () => {
      if (cleanup || finished || !candidate) return;
      if (!hasMainKey && candidate !== "fn" && !candidate.includes("+")) {
        // Let a lone Command/Shift/etc. go without ending capture.
        candidate = "";
        setCurrentKeys("");
        return;
      }
      finished = true;
      onFinish(candidate);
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
            finish();
          }
        },
      );

      if (cleanup || finished) {
        unlisten();
        return;
      }
      localUnlisten = unlisten;
    };

    void setupListener().catch(onError);

    const handleKeyDown = (e: KeyboardEvent) => {
      if (finished || e.repeat || e.key === "Escape") return;
      if (osType !== "macos" || !e.metaKey || e.getModifierState("Fn")) return;
      const key = getKeyName(e, osType);
      if ((key.length !== 1 && key !== "space") || key === "+") return;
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
      if (webKey && (e.code === webKey || e.key === "Meta")) finish();
    };
    const handleBlur = () => {
      // Spotlight can take focus before the release of Command + Space.
      // Only submit a complete chord that was observed while Uttr had focus.
      if (finished) return;
      finished = true;
      onFinish(osType === "macos" && hasChord() ? candidate : undefined);
    };

    window.addEventListener("keydown", handleKeyDown, true);
    window.addEventListener("keyup", handleKeyUp, true);
    window.addEventListener("blur", handleBlur);

    return () => {
      cleanup = true;
      window.removeEventListener("keydown", handleKeyDown, true);
      window.removeEventListener("keyup", handleKeyUp, true);
      window.removeEventListener("blur", handleBlur);
      if (localUnlisten) {
        localUnlisten();
      }
    };
  }, [onFinish, onError, osType]);

  return (
    <div className="rounded-md border border-logo-primary bg-logo-primary/30 px-2 py-1 text-sm font-semibold">
      {currentKeys
        ? formatKeyCombination(currentKeys, osType)
        : t("settings.general.shortcut.pressKeys")}
    </div>
  );
};
