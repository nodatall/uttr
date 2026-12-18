import { useOsType } from "@/hooks/useOsType";
import trayIcon from "../../src-tauri/resources/tray_idle.png";

export function DesktopTitleBar() {
  const os = useOsType();

  return (
    <header
      data-tauri-drag-region
      dir="ltr"
      className={`flex h-[54px] shrink-0 items-center border-b border-(--rule) ${os === "macos" ? "pl-[52px]" : "pl-5"}`}
    >
      <span className="pointer-events-none flex items-center gap-[7px] text-[16px] font-[550] tracking-[-0.03em] text-text">
        <img src={trayIcon} width={20} height={20} alt="" />
        {/* eslint-disable-next-line i18next/no-literal-string */}
        <span>Uttr</span>
      </span>
    </header>
  );
}
