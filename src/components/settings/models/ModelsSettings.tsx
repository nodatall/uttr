import React, { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { ask } from "@tauri-apps/plugin-dialog";
import { toast } from "sonner";
import type { ModelCardStatus } from "@/components/onboarding";
import { ModelCard } from "@/components/onboarding";
import { RoseThreeLoader } from "@/components/shared";
import { useModelStore } from "@/stores/modelStore";
import { GROQ_MODEL_ID, isCloudModel } from "@/lib/constants/models";
import type { ModelInfo } from "@/bindings";
import { useSettings } from "@/hooks/useSettings";
import { shouldShowModelControls } from "@/lib/utils/premiumFeatures";

const useModelsSettingsController = () => {
  const { t } = useTranslation();
  const { installAccess, settings } = useSettings();
  const showModelControls =
    shouldShowModelControls(installAccess) ||
    Boolean(
      settings?.byok_enabled ||
        settings?.debug_mode ||
        settings?.scribe_live_dictation ||
        settings?.soniox_live_dictation,
    );
  const {
    models,
    currentModel: savedModel,
    pendingModel,
    downloadingModels,
    downloadProgress,
    downloadStats,
    extractingModels,
    loading,
    downloadModel,
    cancelDownload,
    selectModel,
    deleteModel,
  } = useModelStore();
  // A cloud choice is a preference; only a local engine needs to finish loading.
  const currentModel =
    pendingModel && isCloudModel(pendingModel) ? pendingModel : savedModel;
  const getModelStatus = (model: ModelInfo): ModelCardStatus => {
    const modelId = model.id;
    if (modelId in extractingModels) {
      return "extracting";
    }
    if (modelId in downloadingModels) {
      return "downloading";
    }
    if (pendingModel === modelId && !isCloudModel(modelId)) {
      return "switching";
    }
    if (modelId === currentModel && model.is_downloaded) {
      return "active";
    }
    return isCloudModel(modelId) || model.is_downloaded
      ? "available"
      : "downloadable";
  };

  const handleModelSelect = async (modelId: string) => {
    if (modelId === pendingModel) return;
    if (!(await selectModel(modelId))) {
      toast.error(
        t("onboarding.errors.selectModel", {
          defaultValue: "Failed to switch model.",
        }),
        { description: useModelStore.getState().error },
      );
    }
  };

  const handleModelDownload = async (modelId: string) => {
    if (!(await downloadModel(modelId))) {
      const error = useModelStore.getState().error;
      if (error) toast.error(error);
    }
  };

  const handleModelDelete = async (modelId: string) => {
    const model = models.find((m: ModelInfo) => m.id === modelId);
    const modelName = model?.name || modelId;
    const isActive = modelId === currentModel;

    const confirmed = await ask(
      isActive
        ? t("settings.models.deleteActiveConfirm", { modelName })
        : t("settings.models.deleteConfirm", { modelName }),
      {
        title: t("settings.models.deleteTitle"),
        kind: "warning",
      },
    );

    if (confirmed) {
      try {
        await deleteModel(modelId);
      } catch (err) {
        console.error(`Failed to delete model ${modelId}:`, err);
      }
    }
  };

  const handleModelCancel = async (modelId: string) => {
    try {
      await cancelDownload(modelId);
    } catch (err) {
      console.error(`Failed to cancel download for ${modelId}:`, err);
    }
  };

  const cloudModels = useMemo(() => {
    // Keep the original built-in cloud route available after switching to local.
    return models
      .filter((model) =>
        showModelControls ? isCloudModel(model.id) : model.id === GROQ_MODEL_ID,
      )
      .sort((a, b) => a.id.localeCompare(b.id));
  }, [showModelControls, models]);

  const { downloadedModels, availableModels } = useMemo(() => {
    const downloaded: ModelInfo[] = [];
    const available: ModelInfo[] = [];

    for (const model of models) {
      if (isCloudModel(model.id)) continue;
      if (
        model.is_custom ||
        model.is_downloaded ||
        model.id in downloadingModels ||
        model.id in extractingModels
      ) {
        downloaded.push(model);
      } else {
        available.push(model);
      }
    }

    // Sort: active model first, then non-custom, then custom at the bottom
    downloaded.sort((a, b) => {
      if (a.id === currentModel) return -1;
      if (b.id === currentModel) return 1;
      if (a.is_custom !== b.is_custom) return a.is_custom ? 1 : -1;
      return 0;
    });

    return {
      downloadedModels: downloaded,
      availableModels: available.sort(
        (a, b) => Number(b.is_recommended) - Number(a.is_recommended),
      ),
    };
  }, [models, downloadingModels, extractingModels, currentModel]);

  return {
    t,
    loading,
    groups: [
      { label: t("settings.models.yourModels"), models: downloadedModels },
      { label: t("settings.models.availableModels"), models: availableModels },
      {
        label: t("settings.models.groq.cloudModelsTitle"),
        models: cloudModels,
      },
    ].filter((group) => group.models.length > 0),
    getModelStatus,
    handleModelSelect,
    handleModelDownload,
    handleModelDelete,
    handleModelCancel,
    downloadProgress,
    downloadStats,
  };
};

export const ModelsSettings: React.FC = () => {
  const {
    t,
    loading,
    groups,
    getModelStatus,
    handleModelSelect,
    handleModelDownload,
    handleModelDelete,
    handleModelCancel,
    downloadProgress,
    downloadStats,
  } = useModelsSettingsController();

  if (loading) {
    return (
      <div className="flex items-center justify-center py-16">
        <RoseThreeLoader
          className="h-24 w-24 text-logo-primary"
          ariaLabel={t("settings.models.loading", {
            defaultValue: "Loading models",
          })}
        />
      </div>
    );
  }

  return (
    <div className="mx-auto grid w-full max-w-3xl gap-5">
      <h1 className="page-title mb-1">{t("settings.models.title")}</h1>
      {groups.length === 0 && (
        <p className="panel px-4 py-8 text-center text-mid-gray">
          {t("modelSelector.noModelsAvailable")}
        </p>
      )}
      {groups.map(({ label, models }) => (
        <section key={label} className="grid min-w-0 gap-[9px]">
          <h2 className="section-title">{label}</h2>
          {models.map((model) => (
            <ModelCard
              key={model.id}
              variant="row"
              model={model}
              status={getModelStatus(model)}
              onSelect={handleModelSelect}
              onDownload={handleModelDownload}
              onDelete={handleModelDelete}
              onCancel={handleModelCancel}
              downloadProgress={downloadProgress[model.id]?.percentage ?? 0}
              downloadSpeed={downloadStats[model.id]?.speed}
              showRecommended={false}
            />
          ))}
        </section>
      ))}
    </div>
  );
};
