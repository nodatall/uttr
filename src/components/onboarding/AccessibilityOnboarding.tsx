import "./onboarding-fonts.css";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import {
  requestAccessibilityPermission,
  requestMicrophonePermission,
} from "tauri-plugin-macos-permissions-api";
import WindowDragRegion from "@/components/ui/WindowDragRegion";
import { Button } from "@/components/ui/Button";
import { Check, Keyboard, Mic } from "lucide-react";
import ModelSetup from "./ModelSetup";
import type { InputRecovery } from "./useInputStartup";

const AccessibilityOnboarding: React.FC<{
  recovery: InputRecovery;
  retry: () => void;
}> = ({ recovery, retry }) => {
  const { t } = useTranslation();
  const [requestFailed, setRequestFailed] = useState(false);

  if (recovery.kind === "model") {
    return <ModelSetup onReady={retry} />;
  }

  if (recovery.kind === "error") {
    return (
      <div className="relative h-screen w-screen flex flex-col">
        <WindowDragRegion />
        <div className="flex-1 flex flex-col items-center justify-center gap-4">
          <p role="alert">
            {t(`onboarding.permissions.errors.${recovery.reason}`)}
          </p>
          <Button onClick={retry}>{t("onboarding.permissions.retry")}</Button>
        </div>
      </div>
    );
  }

  const request = async (grant: () => Promise<unknown>) => {
    setRequestFailed(false);
    try {
      await grant();
    } catch {
      setRequestFailed(true);
    }
  };

  // Show permissions request screen
  return (
    <div className="relative h-screen w-screen flex flex-col">
      <WindowDragRegion />
      <div className="flex-1 flex flex-col p-6 gap-6 items-center justify-center">
        <div className="flex flex-col items-center gap-2">
          {/* eslint-disable-next-line i18next/no-literal-string */}
          <p className="text-[11px] tracking-[0.3em] uppercase text-logo-primary/70">
            Uttr
          </p>
        </div>

        <div className="max-w-md w-full flex flex-col items-center gap-4">
          <div className="text-center mb-2">
            <h2 className="text-xl font-semibold text-text mb-2">
              {t("onboarding.permissions.title")}
            </h2>
            <p className="text-text/70">
              {t("onboarding.permissions.description")}
            </p>
          </div>

          {/* Microphone Permission Card */}
          <div className="w-full p-4 rounded-lg bg-white/5 border border-mid-gray/20">
            <div className="flex items-center gap-4">
              <div className="p-3 rounded-full bg-logo-primary/20 shrink-0">
                <Mic className="w-6 h-6 text-logo-primary" />
              </div>
              <div className="flex-1 min-w-0">
                <h3 className="font-medium text-text">
                  {t("onboarding.permissions.microphone.title")}
                </h3>
                <p className="text-sm text-text/60 mb-3">
                  {t("onboarding.permissions.microphone.description")}
                </p>
                {recovery.microphone ? (
                  <div className="flex items-center gap-2 text-emerald-400 text-sm">
                    <Check className="w-4 h-4" />
                    {t("onboarding.permissions.granted")}
                  </div>
                ) : (
                  <button
                    type="button"
                    onClick={() => request(requestMicrophonePermission)}
                    className="px-4 py-2 rounded-lg bg-logo-primary hover:bg-logo-primary/90 text-white text-sm font-medium transition-colors cursor-pointer"
                  >
                    {t("onboarding.permissions.grant")}
                  </button>
                )}
              </div>
            </div>
          </div>

          {/* Accessibility Permission Card */}
          <div className="w-full p-4 rounded-lg bg-white/5 border border-mid-gray/20">
            <div className="flex items-center gap-4">
              <div className="p-3 rounded-full bg-logo-primary/20 shrink-0">
                <Keyboard className="w-6 h-6 text-logo-primary" />
              </div>
              <div className="flex-1 min-w-0">
                <h3 className="font-medium text-text">
                  {t("onboarding.permissions.accessibility.title")}
                </h3>
                <p className="text-sm text-text/60 mb-3">
                  {t("onboarding.permissions.accessibility.description")}
                </p>
                {recovery.accessibility ? (
                  <div className="flex items-center gap-2 text-emerald-400 text-sm">
                    <Check className="w-4 h-4" />
                    {t("onboarding.permissions.granted")}
                  </div>
                ) : (
                  <button
                    type="button"
                    onClick={() => request(requestAccessibilityPermission)}
                    className="px-4 py-2 rounded-lg bg-logo-primary hover:bg-logo-primary/90 text-white text-sm font-medium transition-colors cursor-pointer"
                  >
                    {t("onboarding.permissions.grant")}
                  </button>
                )}
              </div>
            </div>
          </div>
          {requestFailed && (
            <p role="alert">
              {t("onboarding.permissions.errors.requestFailed")}
            </p>
          )}
        </div>
      </div>
    </div>
  );
};

export default AccessibilityOnboarding;
