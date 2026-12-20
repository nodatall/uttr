import { useState } from "react";
import { useTranslation } from "react-i18next";
import type { ModelInfo } from "@/bindings";
import { COHERE_MODEL_ID, GROQ_MODEL_ID } from "@/lib/constants/models";
import { formatModelSize } from "@/lib/utils/format";
import { getTranslatedModelName } from "@/lib/utils/modelTranslation";
import { useModelStore } from "@/stores/modelStore";
import { Button } from "@/components/ui/Button";
import WindowDragRegion from "@/components/ui/WindowDragRegion";
import ModelCard from "./ModelCard";

export default function ModelSetup({ onReady }: { onReady: () => void }) {
  const { t } = useTranslation();
  const {
    models,
    downloadModel,
    cancelDownload,
    selectModel,
    downloadingModels,
    extractingModels,
    downloadProgress,
    downloadStats,
    error,
  } = useModelStore();
  const [choice, setChoice] = useState<string | null>(null);
  const active = models.find((model) => model.id === choice);

  const choose = async (model: ModelInfo) => {
    if (choice) return;
    setChoice(model.id);
    if (!model.is_downloaded && !(await downloadModel(model.id))) {
      setChoice(null);
      return;
    }
    if (await selectModel(model.id)) onReady();
    else setChoice(null);
  };

  const cohere = models.find((model) => model.id === COHERE_MODEL_ID);
  const parakeet = models.find((model) => model.engine_type === "Parakeet");
  const cloud = models.find((model) => model.id === GROQ_MODEL_ID);

  return (
    <div className="relative flex h-screen w-screen flex-col overflow-y-auto text-text">
      <WindowDragRegion />
      <div className="mx-auto my-auto flex w-full max-w-xl flex-col gap-6 p-6">
        <div className="space-y-2 text-center">
          <h1 className="text-2xl font-semibold tracking-tight">
            {t("onboarding.setupTitle")}
          </h1>
          <p className="text-sm leading-relaxed text-text/65">
            {t("onboarding.setupDescription")}
          </p>
        </div>
        {active ? (
          <ModelCard
            model={active}
            status={
              extractingModels[active.id]
                ? "extracting"
                : downloadingModels[active.id]
                  ? "downloading"
                  : "switching"
            }
            onSelect={() => {}}
            onCancel={cancelDownload}
            downloadProgress={downloadProgress[active.id]?.percentage ?? 0}
            downloadSpeed={downloadStats[active.id]?.speed}
          />
        ) : (
          <div className="flex flex-col gap-3">
            {[cohere, parakeet].map(
              (model) =>
                model && (
                  <Button
                    key={model.id}
                    className="flex items-center justify-between gap-3 py-3 text-left"
                    variant={model.is_recommended ? "primary" : "secondary"}
                    onClick={() => void choose(model)}
                  >
                    <span>
                      {t(
                        model.is_downloaded
                          ? "onboarding.useModel"
                          : "onboarding.downloadAndUse",
                        {
                          model: getTranslatedModelName(model, t),
                        },
                      )}
                    </span>
                    {!model.is_downloaded && (
                      <span className="shrink-0 text-xs tabular-nums opacity-80">
                        {formatModelSize(model.size_mb)}
                      </span>
                    )}
                  </Button>
                ),
            )}
            {cloud && (
              <Button
                variant="ghost"
                className="text-text/62"
                onClick={() => void choose(cloud)}
              >
                {t("onboarding.useCloud")}
              </Button>
            )}
          </div>
        )}
        {error && (
          <p role="alert" className="text-center text-sm text-red-400">
            {error}
          </p>
        )}
      </div>
    </div>
  );
}
