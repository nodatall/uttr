import { useEffect, useState } from "react";
import { platform } from "@tauri-apps/plugin-os";
import {
  checkAccessibilityPermission,
  checkMicrophonePermission,
} from "tauri-plugin-macos-permissions-api";
import { commands } from "@/bindings";
import { logFrontendStartup } from "@/lib/startupLog";
import { useModelStore } from "@/stores/modelStore";
import { useSettingsStore } from "@/stores/settingsStore";

export type InputRecovery =
  | { kind: "model" }
  | { kind: "permissions"; accessibility: boolean; microphone: boolean }
  | { kind: "error"; reason: "checkFailed" | "startupFailed" };

async function withTimeout<T>(operation: Promise<T>, ms: number): Promise<T> {
  let timer: number | undefined;
  try {
    return await Promise.race([
      operation,
      new Promise<never>((_, reject) => {
        timer = window.setTimeout(
          () => reject(new Error("Startup timeout")),
          ms,
        );
      }),
    ]);
  } finally {
    window.clearTimeout(timer);
  }
}

async function checkPermissions() {
  if (platform() !== "macos") return null;
  const [accessibility, microphone] = await withTimeout(
    Promise.all([checkAccessibilityPermission(), checkMicrophonePermission()]),
    1500,
  );
  if (typeof accessibility !== "boolean" || typeof microphone !== "boolean") {
    throw new Error("Unknown permission state");
  }
  return accessibility && microphone
    ? null
    : { kind: "permissions" as const, accessibility, microphone };
}

export function useInputStartup() {
  const loading = useSettingsStore((state) => state.isLoading);
  const [step, setStep] = useState<InputRecovery | "done" | null>(null);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    let disposed = false;
    let poll: number | undefined;
    let shown = false;

    const recover = (recovery: InputRecovery) => {
      if (disposed) return;
      setStep(recovery);
      if (!shown) {
        shown = true;
        void commands
          .showMainWindow()
          .then((result) => {
            if (result.status === "error") throw new Error();
          })
          .catch(() => logFrontendStartup("failed to show input recovery"));
      }
    };

    // Only one check at a time. A late response after timeout or unmount
    // cannot complete onboarding or register a second listener.
    const start = async () => {
      let checking = false;
      try {
        if (attempt > 0 && !useSettingsStore.getState().settings) {
          await withTimeout(
            useSettingsStore.getState().refreshSettings(),
            5000,
          );
          if (disposed) return;
        }
        const settings = useSettingsStore.getState().settings;
        if (!settings) throw new Error("Settings unavailable");
        checking = true;
        const missing = await checkPermissions();
        if (disposed) return;
        checking = false;
        if (missing) {
          recover(missing);
          poll = window.setTimeout(start, 1000);
          return;
        }

        if (!settings.onboarding_completed) {
          if (platform() === "macos" && !settings.selected_model?.trim()) {
            await withTimeout(useModelStore.getState().initialize(), 5000);
            if (disposed) return;
            if (attempt > 0 && !useModelStore.getState().models.length) {
              await withTimeout(useModelStore.getState().loadModels(), 5000);
              if (disposed) return;
            }
            const { models, currentModel } = useModelStore.getState();
            if (!models.length) throw new Error("Models unavailable");
            const cohere = models.find(
              (model) => model.engine_type === "Cohere" && model.is_recommended,
            );
            if (!currentModel && cohere && !cohere.is_downloaded) {
              recover({ kind: "model" });
              return;
            }
          }
          const result = await withTimeout(commands.completeOnboarding(), 5000);
          if (disposed) return;
          if (result.status === "error") throw new Error("Onboarding failed");
          void useModelStore.getState().loadCurrentModel();
          useSettingsStore.setState((state) => ({
            settings: state.settings && {
              ...state.settings,
              onboarding_completed: true,
            },
          }));
        }

        logFrontendStartup("post onboarding init start");
        const input = await withTimeout(commands.initializeInput(), 5000);
        if (disposed) return;
        if (input.status === "error") throw new Error("Input unavailable");
        logFrontendStartup("post onboarding input init complete");
        setStep("done");
      } catch {
        if (disposed) return;
        logFrontendStartup(
          checking
            ? "permission check failed"
            : "post onboarding input init failed",
        );
        recover({
          kind: "error",
          reason: checking ? "checkFailed" : "startupFailed",
        });
      }
    };

    if (loading && !attempt) {
      poll = window.setTimeout(
        () => recover({ kind: "error", reason: "startupFailed" }),
        5000,
      );
    } else {
      void start();
    }
    return () => {
      disposed = true;
      window.clearTimeout(poll);
    };
  }, [loading, attempt]);

  const retry = () => {
    setStep(null);
    setAttempt((n) => n + 1);
  };

  return { step, retry };
}
