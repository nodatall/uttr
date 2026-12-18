import { platform } from "@tauri-apps/plugin-os";
import type { FC } from "react";

interface WindowDragRegionProps {
  className?: string;
}

const WindowDragRegion: FC<WindowDragRegionProps> = ({ className }) => {
  return (
    <div
      data-tauri-drag-region
      aria-hidden="true"
      className={`shrink-0 cursor-move bg-background ${platform() === "macos" ? "h-[54px]" : "h-[14px]"} ${className ?? ""}`}
    />
  );
};

export default WindowDragRegion;
