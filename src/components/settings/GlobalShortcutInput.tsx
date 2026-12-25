import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { listen } from "@tauri-apps/api/event";
import {
  getKeyName,
  formatKeyCombination,
  normalizeKey,
} from "../../lib/utils/keyboard";
import { useOsType } from "../../hooks/useOsType";
import type { CaptureProps } from "./ShortcutInput";

const modifiers = new Set([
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
]);

export const GlobalShortcutInput: React.FC<CaptureProps> = ({
  shortcutId,
  onFinish,
  onError,
}) => {
  const { t } = useTranslation();
  const osType = useOsType();
  const [currentKeys, setCurrentKeys] = useState("");
  useEffect(() => {
    const pressed = new Set<string>();
    const recorded = new Set<string>();
    let finished = false;
    const finish = (value: string) => {
      if (finished) return;
      finished = true;
      onFinish(value);
    };
    // The OS may send an existing shortcut to the global handler only.
    const capture = listen<[string, string]>(
      "tauri-shortcut-captured",
      ({ payload: [id, value] }) => {
        if (id === shortcutId) finish(value);
      },
    );
    void capture.catch(onError);

    const handleKeyDown = (e: KeyboardEvent) => {
      if (finished || e.repeat || e.key === "Escape") return;
      e.preventDefault();
      const key = normalizeKey(getKeyName(e, osType));
      pressed.add(key);
      recorded.add(key);
      setCurrentKeys([...recorded].join("+"));
    };
    const handleKeyUp = (e: KeyboardEvent) => {
      if (finished) return;
      const key = normalizeKey(getKeyName(e, osType));
      if (!pressed.delete(key)) return;
      e.preventDefault();
      // WebKit can omit the main keyup while Command is down.
      if (osType === "macos" && key === "command" && !e.metaKey) {
        pressed.clear();
        if (recorded.size === 1) {
          recorded.clear();
          setCurrentKeys("");
          return;
        }
      }
      if (!pressed.size) {
        const keys = [...recorded].sort(
          (a, b) => Number(modifiers.has(b)) - Number(modifiers.has(a)),
        );
        finish(keys.join("+"));
      }
    };
    window.addEventListener("keydown", handleKeyDown, true);
    window.addEventListener("keyup", handleKeyUp);
    return () => {
      finished = true;
      window.removeEventListener("keydown", handleKeyDown, true);
      window.removeEventListener("keyup", handleKeyUp);
      void capture.then((unlisten) => unlisten()).catch(console.error);
    };
  }, [shortcutId, osType, onFinish, onError]);

  return (
    <div className="rounded-md border border-logo-primary bg-logo-primary/30 px-2 py-1 text-sm font-semibold">
      {currentKeys
        ? formatKeyCombination(currentKeys, osType)
        : t("settings.general.shortcut.pressKeys")}
    </div>
  );
};
