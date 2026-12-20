import type React from "react";
import {
  Cpu,
  FileAudio,
  History,
  CircleDot,
  KeyRound,
  Settings,
} from "lucide-react";
import { shouldShowModelControls } from "@/lib/utils/premiumFeatures";

interface IconProps {
  width?: number | string;
  height?: number | string;
  size?: number | string;
  className?: string;
  [key: string]: any;
}

export interface SectionConfig {
  labelKey: string;
  defaultLabel?: string;
  icon: React.ComponentType<IconProps>;
  enabled: (settings: any) => boolean;
}

export const SECTIONS_CONFIG = {
  home: {
    labelKey: "sidebar.home",
    defaultLabel: "Record",
    icon: CircleDot,
    enabled: () => true,
  },
  settings: {
    labelKey: "sidebar.settings",
    defaultLabel: "Settings",
    icon: Settings,
    enabled: () => true,
  },
  models: {
    labelKey: "sidebar.models",
    defaultLabel: "Models",
    icon: Cpu,
    enabled: (settings) =>
      settings?.hasCohere ||
      settings?.settings?.codex_enabled ||
      shouldShowModelControls(settings?.installAccess ?? null) ||
      Boolean(
        settings?.settings?.byok_enabled ||
          settings?.settings?.debug_mode ||
          settings?.settings?.scribe_live_dictation ||
          settings?.settings?.soniox_live_dictation,
      ),
  },
  apiKeys: {
    labelKey: "sidebar.apiKeys",
    defaultLabel: "API Keys",
    icon: KeyRound,
    enabled: (settings) =>
      shouldShowModelControls(settings?.installAccess ?? null) ||
      Boolean(
        settings?.settings?.byok_enabled ||
          settings?.settings?.debug_mode ||
          settings?.settings?.scribe_live_dictation ||
          settings?.settings?.soniox_live_dictation,
      ),
  },
  files: {
    labelKey: "sidebar.files",
    defaultLabel: "Files",
    icon: FileAudio,
    enabled: () => true,
  },
  history: {
    labelKey: "sidebar.history",
    defaultLabel: "History",
    icon: History,
    enabled: () => true,
  },
} as const satisfies Record<string, SectionConfig>;

export type SidebarSection = keyof typeof SECTIONS_CONFIG;
