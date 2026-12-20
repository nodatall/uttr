import { ToggleSwitch } from "@/components/ui/ToggleSwitch";
import { useSettings } from "@/hooks/useSettings";

export const CodexToggle = () => {
  const { settings, updateSetting, isUpdating } = useSettings();
  return (
    <ToggleSwitch
      grouped
      label="Codex CLI"
      description=""
      checked={settings?.codex_enabled ?? false}
      disabled={
        !settings || isUpdating("post_process_model:surplus_meeting_titles")
      }
      isUpdating={isUpdating("codex_enabled")}
      onChange={(enabled) => void updateSetting("codex_enabled", enabled)}
    />
  );
};
