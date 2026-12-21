import "./onboarding-fonts.css";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  requestAccessibilityPermission,
  requestMicrophonePermission,
} from "tauri-plugin-macos-permissions-api";
import { DesktopTitleBar } from "@/components/DesktopTitleBar";
import { Button } from "@/components/ui/Button";
import { Check, Keyboard, Mic } from "lucide-react";
import ModelSetup from "./ModelSetup";
import type { InputRecovery } from "./useInputStartup";

const permissions = {
  microphone: {
    icon: Mic,
    request: requestMicrophonePermission,
    pane: "Microphone",
  },
  accessibility: {
    icon: Keyboard,
    request: requestAccessibilityPermission,
    pane: "Accessibility",
  },
};

type Permission = keyof typeof permissions;

function PermissionAction({ kind }: { kind: Permission }) {
  const { t } = useTranslation();
  const [requested, setRequested] = useState(false);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const locked = useRef(false);

  const grant = async () => {
    // The native call returns as soon as macOS receives the request. Only the
    // startup permission check can confirm a grant and retire this action.
    if (locked.current) return;
    locked.current = true;
    setBusy(true);
    setFailed(false);
    try {
      const { request, pane } = permissions[kind];
      if (requested) {
        await openUrl(
          "x-apple.systempreferences:com.apple.preference.security?Privacy_" +
            pane,
        );
      } else {
        await request();
        setRequested(true);
      }
      // Absorb double clicks while macOS brings the prompt or pane forward.
      await new Promise((resolve) => window.setTimeout(resolve, 1500));
    } catch {
      setFailed(true);
    } finally {
      locked.current = false;
      setBusy(false);
    }
  };

  return (
    <>
      <Button className="mt-3" size="sm" onClick={grant} disabled={busy}>
        {busy
          ? t("onboarding.permissions.waiting")
          : requested
            ? t("accessibility.openSettings")
            : t("onboarding.permissions.grant")}
      </Button>
      {requested && !busy && (
        <p role="status" className="mt-2 text-xs text-mid-gray">
          {t("onboarding.permissions.settingsHint")}
        </p>
      )}
      {failed && (
        <p role="alert" className="mt-2 text-sm">
          {t("onboarding.permissions.errors.requestFailed")}
        </p>
      )}
    </>
  );
}

const AccessibilityOnboarding: React.FC<{
  recovery: InputRecovery;
  retry: () => void;
}> = ({ recovery, retry }) => {
  const { t } = useTranslation();

  if (recovery.kind === "model") {
    return <ModelSetup onReady={retry} />;
  }

  return (
    <div className="desktop-window flex h-screen flex-col bg-background text-text">
      <DesktopTitleBar />
      <main className="flex flex-1 flex-col items-center overflow-y-auto p-6">
        {recovery.kind === "error" ? (
          <div className="my-auto flex flex-col items-center gap-4">
            <p role="alert">
              {t(`onboarding.permissions.errors.${recovery.reason}`)}
            </p>
            <Button onClick={retry}>{t("onboarding.permissions.retry")}</Button>
          </div>
        ) : (
          <div className="my-auto w-full max-w-md space-y-3">
            <div className="mb-6 text-center">
              <h1 className="text-xl font-medium tracking-tight">
                {t("onboarding.permissions.title")}
              </h1>
              <p className="mt-2 text-sm text-mid-gray">
                {t("onboarding.permissions.description")}
              </p>
            </div>
            {(["microphone", "accessibility"] as const).map((kind) => {
              const Icon = permissions[kind].icon;
              return (
                <section
                  key={kind}
                  className="flex items-start gap-4 rounded-2xl bg-(--surface) p-5"
                >
                  <Icon className="size-5 shrink-0 text-(--aqua)" />
                  <div>
                    <h2 className="font-medium">
                      {t(`onboarding.permissions.${kind}.title`)}
                    </h2>
                    <p className="mt-1 text-sm text-mid-gray">
                      {t(`onboarding.permissions.${kind}.description`)}
                    </p>
                    {recovery[kind] ? (
                      <div
                        role="status"
                        className="mt-3 flex items-center gap-1.5 text-xs text-(--aqua)"
                      >
                        <Check className="size-4" />
                        {t("onboarding.permissions.granted")}
                      </div>
                    ) : (
                      <PermissionAction kind={kind} />
                    )}
                  </div>
                </section>
              );
            })}
          </div>
        )}
      </main>
    </div>
  );
};

export default AccessibilityOnboarding;
