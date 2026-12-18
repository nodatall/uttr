import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { exit } from "@tauri-apps/plugin-process";
import { Check, Copy, Power } from "lucide-react";
import { toast } from "sonner";
import { commands } from "@/bindings";
import { useOsType } from "@/hooks/useOsType";
import { formatKeyCombination } from "@/lib/utils/keyboard";
import { useSettingsStore } from "@/stores/settingsStore";
import trayIcon from "../../src-tauri/resources/tray_idle.png";

export function DesktopTitleBar() {
  const { t } = useTranslation();
  const os = useOsType();
  const binding = useSettingsStore(
    ({ settings }) => settings?.bindings.copy_last_transcript?.current_binding,
  );
  const shortcut = formatKeyCombination(binding ?? "", os);
  const copyLabel = t("desktop.copyLatest");
  const [copyState, setCopyState] = useState<"idle" | "copying" | "copied">(
    "idle",
  );
  const copied = copyState === "copied";

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopyState("idle"), 2000);
    return () => window.clearTimeout(timer);
  }, [copied]);

  const copyLatest = async () => {
    setCopyState("copying");
    try {
      const result = await commands.copyLatestTranscript();
      if (result.status === "error") throw result.error;
      setCopyState(result.data ? "copied" : "idle");
      if (!result.data) toast.error(t("desktop.copyUnavailable"));
    } catch {
      setCopyState("idle");
      toast.error(t("desktop.copyFailed"));
    }
  };

  return (
    <header
      data-tauri-drag-region
      dir="ltr"
      className={`desktop-titlebar flex h-[54px] shrink-0 items-center gap-[9px] border-b border-(--rule) pr-[17px] text-mid-gray ${os === "macos" ? "pl-[95px]" : "pl-5"}`}
    >
      <span className="pointer-events-none flex shrink-0 items-center gap-[7px] text-[16px] font-[550] tracking-[-0.03em] text-text max-[580px]:hidden">
        <img src={trayIcon} width={20} height={20} alt="" />
        {/* eslint-disable-next-line i18next/no-literal-string */}
        <span>Uttr</span>
      </span>
      <button
        type="button"
        className="group ml-auto min-w-0 hover:bg-(--control) hover:text-text"
        aria-label={copyLabel}
        title={shortcut ? `${copyLabel} (${shortcut})` : copyLabel}
        disabled={copyState === "copying"}
        onClick={copyLatest}
      >
        {copied ? (
          <Check size={15} className="text-(--aqua)" />
        ) : (
          <Copy size={15} className="group-hover:text-(--aqua)" />
        )}
        <span className="truncate max-[400px]:hidden" dir="auto">
          {copyLabel}
        </span>
        {shortcut && (
          <span className="ml-0.5 flex gap-1 overflow-hidden max-[580px]:hidden">
            {shortcut.split(" + ").map((key, index) => (
              <kbd key={index}>
                {os === "macos" && /^(command|cmd)$/i.test(key) ? "⌘" : key}
              </kbd>
            ))}
          </span>
        )}
      </button>
      <span role="status" className="sr-only">
        {copied && t("desktop.copied")}
      </span>
      <span className="pointer-events-none h-4 w-px shrink-0 bg-(--rule)" />
      <button
        type="button"
        className="shrink-0 hover:bg-[#ff948e0f] hover:text-[#ff948e]"
        onClick={() =>
          exit(0).catch(() => toast.error(t("desktop.quitFailed")))
        }
      >
        <Power size={15} />
        {t("tray.quit")}
      </button>
    </header>
  );
}
