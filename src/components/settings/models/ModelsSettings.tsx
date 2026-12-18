import React, { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ask } from "@tauri-apps/plugin-dialog";
import { toast } from "sonner";
import { ChevronDown, Globe } from "lucide-react";
import type { ModelCardStatus } from "@/components/onboarding";
import { ModelCard } from "@/components/onboarding";
import { RoseThreeLoader } from "@/components/shared";
import { useModelStore } from "@/stores/modelStore";
import {
  getLocalizedLanguages,
  getLocalizedLanguageLabel,
} from "@/lib/constants/languages.ts";
import { GROQ_MODEL_ID, isCloudModel } from "@/lib/constants/models";
import type { ModelInfo } from "@/bindings";
import { useSettings } from "@/hooks/useSettings";
import { shouldShowModelControls } from "@/lib/utils/premiumFeatures";

// check if model supports a language based on its supported_languages list
const modelSupportsLanguage = (model: ModelInfo, langCode: string): boolean => {
  return model.supported_languages.includes(langCode);
};

const useModelsSettingsController = () => {
  const { t, i18n } = useTranslation();
  const { installAccess, settings } = useSettings();
  const showModelControls =
    shouldShowModelControls(installAccess) ||
    Boolean(
      settings?.byok_enabled ||
        settings?.debug_mode ||
        settings?.scribe_live_dictation ||
        settings?.soniox_live_dictation,
    );
  const [languageFilter, setLanguageFilter] = useState("all");
  const [languageDropdownOpen, setLanguageDropdownOpen] = useState(false);
  const [languageSearch, setLanguageSearch] = useState("");
  const languageDropdownRef = useRef<HTMLDivElement>(null);
  const languageSearchInputRef = useRef<HTMLInputElement>(null);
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
  const localizedLanguages = useMemo(
    () =>
      getLocalizedLanguages(
        t("settings.general.language.auto"),
        i18n.resolvedLanguage || i18n.language,
      ),
    [t, i18n.language, i18n.resolvedLanguage],
  );
  const currentModelInfo = useMemo(
    () => models.find((model: ModelInfo) => model.id === currentModel) ?? null,
    [models, currentModel],
  );

  // click outside handler for language dropdown
  useEffect(() => {
    const handleClickOutside = (event: MouseEvent) => {
      if (
        languageDropdownRef.current &&
        !languageDropdownRef.current.contains(event.target as Node)
      ) {
        setLanguageDropdownOpen(false);
        setLanguageSearch("");
      }
    };
    document.addEventListener("mousedown", handleClickOutside);
    return () => document.removeEventListener("mousedown", handleClickOutside);
  }, []);

  // focus search input when dropdown opens
  useEffect(() => {
    if (languageDropdownOpen && languageSearchInputRef.current) {
      languageSearchInputRef.current.focus();
    }
  }, [languageDropdownOpen]);

  // filtered languages for dropdown (exclude "auto")
  const filteredLanguages = useMemo(() => {
    return localizedLanguages.filter(
      (lang) =>
        lang.value !== "auto" &&
        lang.label.toLowerCase().includes(languageSearch.toLowerCase()),
    );
  }, [localizedLanguages, languageSearch]);

  // Get selected language label
  const selectedLanguageLabel = useMemo(() => {
    if (languageFilter === "all") {
      return t("settings.models.filters.allLanguages");
    }
    return getLocalizedLanguageLabel(
      languageFilter,
      t("settings.general.language.auto"),
      i18n.resolvedLanguage || i18n.language,
    );
  }, [languageFilter, t, i18n.language, i18n.resolvedLanguage]);

  const getModelStatus = (modelId: string): ModelCardStatus => {
    if (modelId in extractingModels) {
      return "extracting";
    }
    if (modelId in downloadingModels) {
      return "downloading";
    }
    if (pendingModel === modelId && !isCloudModel(modelId)) {
      return "switching";
    }
    if (modelId === currentModel && currentModelInfo?.is_downloaded) {
      return "active";
    }
    if (isCloudModel(modelId)) {
      return "available";
    }
    const model = models.find((m: ModelInfo) => m.id === modelId);
    if (model?.is_downloaded) {
      return "available";
    }
    return "downloadable";
  };

  const getDownloadProgress = (modelId: string): number | undefined => {
    const progress = downloadProgress[modelId];
    return progress?.percentage;
  };

  const getDownloadSpeed = (modelId: string): number | undefined => {
    const stats = downloadStats[modelId];
    return stats?.speed;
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

  // Filter local models based on language filter
  const filteredLocalModels = useMemo(() => {
    return models.filter((model: ModelInfo) => {
      if (isCloudModel(model.id)) return false;
      if (languageFilter !== "all") {
        if (!modelSupportsLanguage(model, languageFilter)) return false;
      }
      return true;
    });
  }, [models, languageFilter]);

  // Split filtered local models into downloaded (including custom) and available sections
  const { downloadedModels, availableModels } = useMemo(() => {
    const downloaded: ModelInfo[] = [];
    const available: ModelInfo[] = [];

    for (const model of filteredLocalModels) {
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
  }, [filteredLocalModels, downloadingModels, extractingModels, currentModel]);

  return {
    t,
    loading,
    currentModelInfo,
    filteredLocalModels,
    languageDropdownRef,
    languageSearchInputRef,
    languageDropdownOpen,
    setLanguageDropdownOpen,
    languageFilter,
    setLanguageFilter,
    languageSearch,
    setLanguageSearch,
    selectedLanguageLabel,
    filteredLanguages,
    downloadedModels,
    cloudModels,
    availableModels,
    getModelStatus,
    handleModelSelect,
    handleModelDownload,
    handleModelDelete,
    handleModelCancel,
    getDownloadProgress,
    getDownloadSpeed,
  };
};

export const ModelsSettings: React.FC = () => {
  const {
    t,
    loading,
    currentModelInfo,
    filteredLocalModels,
    languageDropdownRef,
    languageSearchInputRef,
    languageDropdownOpen,
    setLanguageDropdownOpen,
    languageFilter,
    setLanguageFilter,
    languageSearch,
    setLanguageSearch,
    selectedLanguageLabel,
    filteredLanguages,
    downloadedModels,
    cloudModels,
    availableModels,
    getModelStatus,
    handleModelSelect,
    handleModelDownload,
    handleModelDelete,
    handleModelCancel,
    getDownloadProgress,
    getDownloadSpeed,
  } = useModelsSettingsController();

  if (loading) {
    return (
      <div className="max-w-3xl w-full mx-auto">
        <div className="flex items-center justify-center py-16">
          <RoseThreeLoader
            className="h-24 w-24 text-logo-primary drop-shadow-[0_0_24px_rgba(103,215,163,0.24)]"
            ariaLabel={t("settings.models.loading", {
              defaultValue: "Loading models",
            })}
          />
        </div>
      </div>
    );
  }

  return (
    <div className="mx-auto w-full max-w-3xl space-y-6">
      <div className="flex flex-wrap items-end justify-between gap-4">
        <div className="space-y-2">
          <h1 className="text-[28px] font-semibold tracking-tight text-text">
            {t("settings.models.title")}
          </h1>
          <p className="max-w-2xl text-sm leading-relaxed text-text/52">
            {t("settings.models.description")}
          </p>
        </div>
        {currentModelInfo?.is_downloaded && (
          <div className="rounded-full border border-white/8 bg-white/[0.03] px-3 py-2 text-sm text-text/62">
            <span className="mr-2 text-text/40">
              {t("modelSelector.active", { defaultValue: "Active" })}
            </span>
            <span className="font-medium text-text/88">
              {currentModelInfo.name}
            </span>
          </div>
        )}
      </div>
      {filteredLocalModels.length > 0 ? (
        <div className="space-y-7">
          <div className="space-y-3">
            <div className="flex items-center justify-between gap-4">
              <div>
                <h2 className="text-[11px] font-medium uppercase tracking-[0.18em] text-text/34">
                  {t("settings.models.yourModels")}
                </h2>
              </div>
              <div className="relative" ref={languageDropdownRef}>
                <button
                  type="button"
                  onClick={() => setLanguageDropdownOpen(!languageDropdownOpen)}
                  className={`flex items-center gap-2 rounded-full border px-3 py-2 text-sm transition-colors ${
                    languageFilter !== "all"
                      ? "border-logo-primary/18 bg-logo-primary/10 text-text"
                      : "border-white/8 bg-white/[0.03] text-text/62 hover:bg-white/[0.05]"
                  }`}
                >
                  <Globe className="h-3.5 w-3.5" />
                  <span className="max-w-[120px] truncate">
                    {selectedLanguageLabel}
                  </span>
                  <ChevronDown
                    className={`h-3.5 w-3.5 transition-transform ${
                      languageDropdownOpen ? "rotate-180" : ""
                    }`}
                  />
                </button>

                {languageDropdownOpen && (
                  <div className="absolute top-full right-0 z-50 mt-2 w-56 overflow-hidden rounded-2xl border border-white/10 bg-[rgba(8,14,24,0.96)] shadow-[0_18px_40px_rgba(2,6,23,0.45)] backdrop-blur-xl">
                    <div className="border-b border-white/7 p-2">
                      <input
                        ref={languageSearchInputRef}
                        type="text"
                        aria-label={t(
                          "settings.general.language.searchPlaceholder",
                        )}
                        value={languageSearch}
                        onChange={(e) => setLanguageSearch(e.target.value)}
                        onKeyDown={(e) => {
                          if (
                            e.key === "Enter" &&
                            filteredLanguages.length > 0
                          ) {
                            setLanguageFilter(filteredLanguages[0].value);
                            setLanguageDropdownOpen(false);
                            setLanguageSearch("");
                          } else if (e.key === "Escape") {
                            setLanguageDropdownOpen(false);
                            setLanguageSearch("");
                          }
                        }}
                        placeholder={t(
                          "settings.general.language.searchPlaceholder",
                        )}
                        className="w-full rounded-xl border border-white/10 bg-white/[0.04] px-3 py-2 text-sm text-text/88 outline-none transition focus:border-logo-primary/35 focus:ring-1 focus:ring-logo-primary/30"
                      />
                    </div>
                    <div className="max-h-48 overflow-y-auto">
                      <button
                        type="button"
                        onClick={() => {
                          setLanguageFilter("all");
                          setLanguageDropdownOpen(false);
                          setLanguageSearch("");
                        }}
                        className={`w-full px-3 py-2 text-left text-sm transition-colors ${
                          languageFilter === "all"
                            ? "bg-logo-primary/10 font-semibold text-text"
                            : "hover:bg-white/[0.05]"
                        }`}
                      >
                        {t("settings.models.filters.allLanguages")}
                      </button>
                      {filteredLanguages.map((lang) => (
                        <button
                          key={lang.value}
                          type="button"
                          onClick={() => {
                            setLanguageFilter(lang.value);
                            setLanguageDropdownOpen(false);
                            setLanguageSearch("");
                          }}
                          className={`w-full px-3 py-2 text-left text-sm transition-colors ${
                            languageFilter === lang.value
                              ? "bg-logo-primary/10 font-semibold text-text"
                              : "hover:bg-white/[0.05]"
                          }`}
                        >
                          {lang.label}
                        </button>
                      ))}
                      {filteredLanguages.length === 0 && (
                        <div className="px-3 py-3 text-center text-sm text-text/46">
                          {t("settings.general.language.noResults")}
                        </div>
                      )}
                    </div>
                  </div>
                )}
              </div>
            </div>
            {downloadedModels.map((model: ModelInfo) => (
              <ModelCard
                key={model.id}
                model={model}
                status={getModelStatus(model.id)}
                onSelect={handleModelSelect}
                onDownload={handleModelDownload}
                onDelete={handleModelDelete}
                onCancel={handleModelCancel}
                downloadProgress={getDownloadProgress(model.id)}
                downloadSpeed={getDownloadSpeed(model.id)}
                showRecommended={false}
              />
            ))}
          </div>

          {availableModels.length > 0 && (
            <div className="space-y-3">
              <h2 className="text-[11px] font-medium uppercase tracking-[0.18em] text-text/34">
                {t("settings.models.availableModels")}
              </h2>
              {availableModels.map((model: ModelInfo) => (
                <ModelCard
                  key={model.id}
                  model={model}
                  status={getModelStatus(model.id)}
                  onSelect={handleModelSelect}
                  onDownload={handleModelDownload}
                  onDelete={handleModelDelete}
                  onCancel={handleModelCancel}
                  downloadProgress={getDownloadProgress(model.id)}
                  downloadSpeed={getDownloadSpeed(model.id)}
                  showRecommended={model.engine_type === "Cohere"}
                />
              ))}
            </div>
          )}

          {cloudModels.length > 0 && (
            <div className="space-y-3">
              <div className="flex items-center justify-between gap-4">
                <h2 className="text-[11px] font-medium uppercase tracking-[0.18em] text-text/34">
                  {t("settings.models.groq.cloudModelsTitle", {
                    defaultValue: "Cloud Models",
                  })}
                </h2>
              </div>
              {cloudModels.map((model: ModelInfo) => (
                <ModelCard
                  key={model.id}
                  model={model}
                  status={getModelStatus(model.id)}
                  onSelect={handleModelSelect}
                  onDownload={handleModelDownload}
                  onDelete={handleModelDelete}
                  onCancel={handleModelCancel}
                  downloadProgress={getDownloadProgress(model.id)}
                  downloadSpeed={getDownloadSpeed(model.id)}
                  showRecommended={false}
                />
              ))}
            </div>
          )}
        </div>
      ) : (
        <div className="rounded-[18px] border border-white/7 bg-white/[0.02] px-4 py-8 text-center text-text/46">
          {t("settings.models.noModelsMatch")}
        </div>
      )}
    </div>
  );
};
