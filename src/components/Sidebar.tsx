import React, { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { getVersion } from "@tauri-apps/api/app";
import { useModelStore } from "@/stores/modelStore";
import { useSettings } from "../hooks/useSettings";
import UpdateChecker from "./update-checker/UpdateChecker";
import { ManageSubscriptionButton } from "./settings/ManageSubscriptionButton";
import { UpgradeButton } from "./settings/UpgradeButton";
import {
  SECTIONS_CONFIG,
  type SectionConfig,
  type SidebarSection,
} from "./sidebarSections";

interface SidebarProps {
  activeSection: SidebarSection;
  onSectionChange: (section: SidebarSection) => void;
}

export const Sidebar: React.FC<SidebarProps> = ({
  activeSection,
  onSectionChange,
}) => {
  const { t } = useTranslation();
  const { settings, installAccess, updateSetting } = useSettings();
  const [version, setVersion] = useState("");
  const versionTapCountRef = useRef(0);
  const versionTapTimerRef = useRef<number | null>(null);
  const showAccountControls = installAccess !== null;
  const hasCohere = useModelStore((state) =>
    state.models.some((model) => model.engine_type === "Cohere"),
  );

  useEffect(() => {
    const fetchVersion = async () => {
      try {
        setVersion(await getVersion());
      } catch (error) {
        console.error("Failed to get app version:", error);
        setVersion("0.1.2");
      }
    };

    void fetchVersion();
  }, []);

  const handleVersionTap = () => {
    versionTapCountRef.current += 1;
    if (versionTapTimerRef.current === null) {
      versionTapTimerRef.current = window.setTimeout(() => {
        versionTapCountRef.current = 0;
        versionTapTimerRef.current = null;
      }, 1200);
    }

    if (versionTapCountRef.current >= 5) {
      if (versionTapTimerRef.current !== null) {
        window.clearTimeout(versionTapTimerRef.current);
        versionTapTimerRef.current = null;
      }
      versionTapCountRef.current = 0;
      if (settings?.debug_mode) {
        onSectionChange("apiKeys");
        return;
      }
      void updateSetting("debug_mode", true).finally(() => {
        onSectionChange("apiKeys");
      });
    }
  };

  const availableSections = Object.entries(SECTIONS_CONFIG).reduce<
    Array<{ id: SidebarSection } & SectionConfig>
  >((sections, [id, config]) => {
    if (config.enabled({ settings, installAccess, hasCohere })) {
      sections.push({ id: id as SidebarSection, ...config });
    }

    return sections;
  }, []);

  return (
    <aside className="desktop-sidebar">
      <nav className="flex min-h-0 flex-1 flex-col gap-1 overflow-x-hidden overflow-y-auto max-[760px]:flex-row max-[760px]:overflow-x-auto">
        {availableSections.map((section) => {
          const Icon = section.icon;
          const isActive = activeSection === section.id;
          const label = t(section.labelKey, {
            defaultValue: section.defaultLabel,
          });

          return (
            <button
              type="button"
              key={section.id}
              aria-current={isActive ? "page" : undefined}
              className="flex shrink-0 items-center gap-3 rounded-lg px-3 py-2 text-start transition-colors"
              onClick={() => onSectionChange(section.id)}
            >
              <Icon
                width={17}
                height={17}
                strokeWidth={isActive ? 1.9 : 1.7}
                className={isActive ? "text-logo-primary" : ""}
              />
              <span className="truncate" title={label}>
                {label}
              </span>
            </button>
          );
        })}
      </nav>
      <div className="sidebar-footer flex shrink-0 flex-col gap-[5px] text-xs text-mid-gray">
        {showAccountControls && <UpgradeButton />}
        {showAccountControls && <ManageSubscriptionButton />}
        <UpdateChecker className="min-w-0" />
        <button
          type="button"
          onClick={handleVersionTap}
          className="ms-[7px] w-fit rounded-md px-1 py-0.5 text-start text-[12px] tabular-nums text-[#898f94] transition hover:bg-white/[0.04] hover:text-text"
          aria-label={t("sidebar.version", { defaultValue: "App version" })}
        >
          {t("sidebar.versionPrefix", { defaultValue: "v" })}
          {version}
        </button>
      </div>
    </aside>
  );
};
