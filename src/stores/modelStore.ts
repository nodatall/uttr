import { create } from "zustand";
import { subscribeWithSelector } from "zustand/middleware";
import { produce } from "immer";
import { listen } from "@tauri-apps/api/event";
import { commands, type ModelInfo } from "@/bindings";
import { COHERE_MODEL_ID } from "@/lib/constants/models";

interface DownloadProgress {
  model_id: string;
  downloaded: number;
  total: number;
  percentage: number;
}

interface DownloadStats {
  startTime: number;
  lastUpdate: number;
  totalDownloaded: number;
  speed: number; // MB/s
}

const BACKGROUND_PARAKEET_MODEL_ID = "parakeet-tdt-0.6b-v3";
let initializePromise: Promise<void> | null = null;
let modelRevision = 0;
let lastSelection = Promise.resolve(true);

const clearDownloadState = (
  state: Pick<
    ModelsStore,
    | "downloadingModels"
    | "downloadProgress"
    | "downloadStats"
    | "extractingModels"
  >,
  modelId: string,
) => {
  delete state.downloadingModels[modelId];
  delete state.downloadProgress[modelId];
  delete state.downloadStats[modelId];
  delete state.extractingModels[modelId];
};

// Using Record instead of Set/Map for Immer compatibility
interface ModelsStore {
  models: ModelInfo[];
  currentModel: string;
  pendingModel: string | null;
  downloadingModels: Record<string, true>;
  extractingModels: Record<string, true>;
  downloadProgress: Record<string, DownloadProgress>;
  downloadStats: Record<string, DownloadStats>;
  loading: boolean;
  error: string | null;
  initialized: boolean;

  // Actions
  initialize: () => Promise<void>;
  loadModels: () => Promise<void>;
  loadCurrentModel: () => Promise<void>;
  selectModel: (modelId: string) => Promise<boolean>;
  downloadModel: (modelId: string) => Promise<boolean>;
  prefetchModel: (modelId: string) => Promise<boolean>;
  cancelDownload: (modelId: string) => Promise<boolean>;
  deleteModel: (modelId: string) => Promise<boolean>;
}

export const useModelStore = create<ModelsStore>()(
  subscribeWithSelector((set, get) => ({
    models: [],
    currentModel: "",
    pendingModel: null,
    downloadingModels: {},
    extractingModels: {},
    downloadProgress: {},
    downloadStats: {},
    loading: true,
    error: null,
    initialized: false,

    loadModels: async () => {
      try {
        const result = await commands.getAvailableModels();
        if (result.status === "ok") {
          set({ models: result.data, error: null });

          // Sync downloading state from backend
          set(
            produce((state) => {
              const backendDownloading: Record<string, true> = {};
              for (const model of result.data) {
                if (model.is_downloading) {
                  backendDownloading[model.id] = true;
                }
              }

              // Merge: keep frontend state if downloading, add backend state
              Object.keys(backendDownloading).forEach((id) => {
                state.downloadingModels[id] = true;
              });

              // Remove models that backend says are NOT downloading AND
              // frontend doesn't have progress for (completed/cancelled)
              Object.keys(state.downloadingModels).forEach((id) => {
                if (!backendDownloading[id] && !state.downloadProgress[id]) {
                  delete state.downloadingModels[id];
                }
              });
            }),
          );
        } else {
          set({ error: `Failed to load models: ${result.error}` });
        }
      } catch (err) {
        set({ error: `Failed to load models: ${err}` });
      } finally {
        set({ loading: false });
      }
    },

    loadCurrentModel: async () => {
      if (get().pendingModel !== null) return;
      const revision = ++modelRevision;
      try {
        const result = await commands.getCurrentModel();
        if (result.status === "ok" && revision === modelRevision) {
          set({ currentModel: result.data });
        }
      } catch (err) {
        console.error("Failed to load current model:", err);
      }
    },

    selectModel: (modelId: string) => {
      const { currentModel, pendingModel } = get();
      if (modelId === pendingModel) return lastSelection;
      if (pendingModel === null && modelId === currentModel) {
        return Promise.resolve(true);
      }

      const revision = ++modelRevision;
      set({ pendingModel: modelId, error: null });
      // Persist in click order. A superseded choice still in the queue can be skipped.
      lastSelection = lastSelection.then(async () => {
        if (revision !== modelRevision) return true;
        try {
          const result = await commands.setActiveModel(modelId);
          if (result.status === "error") throw result.error;
          set({ currentModel: modelId });
          return true;
        } catch (err) {
          if (revision !== modelRevision) return true;
          set({ error: String(err) });
          return false;
        } finally {
          if (revision === modelRevision) set({ pendingModel: null });
        }
      });
      return lastSelection;
    },

    downloadModel: async (modelId: string) => {
      try {
        set({ error: null });
        set(
          produce((state) => {
            state.downloadingModels[modelId] = true;
            state.downloadProgress[modelId] = {
              model_id: modelId,
              downloaded: 0,
              total: 0,
              percentage: 0,
            };
          }),
        );
        const result = await commands.downloadModel(modelId);
        if (result.status === "ok") {
          return true;
        } else {
          if (result.error !== "Download cancelled") {
            set({ error: `Failed to download model: ${result.error}` });
          }
          set(
            produce((state) => {
              clearDownloadState(state, modelId);
            }),
          );
          return false;
        }
      } catch (err) {
        set({ error: `Failed to download model: ${err}` });
        set(
          produce((state) => {
            clearDownloadState(state, modelId);
          }),
        );
        return false;
      }
    },

    prefetchModel: async (modelId: string) => {
      try {
        set({ error: null });
        const currentState = get();
        const existingModel = currentState.models.find(
          (model) => model.id === modelId,
        );

        if (
          existingModel?.is_downloaded ||
          currentState.downloadingModels[modelId] ||
          currentState.extractingModels[modelId] ||
          currentState.downloadProgress[modelId]
        ) {
          return true;
        }

        set(
          produce((state) => {
            state.downloadingModels[modelId] = true;
            state.downloadProgress[modelId] = {
              model_id: modelId,
              downloaded: 0,
              total: 0,
              percentage: 0,
            };
          }),
        );
        const result = await commands.downloadModel(modelId);
        if (result.status === "ok") {
          return true;
        } else {
          if (result.error !== "Download cancelled") {
            set({ error: `Failed to download model: ${result.error}` });
          }
          set(
            produce((state) => {
              clearDownloadState(state, modelId);
            }),
          );
          return false;
        }
      } catch (err) {
        set({ error: `Failed to download model: ${err}` });
        set(
          produce((state) => {
            clearDownloadState(state, modelId);
          }),
        );
        return false;
      }
    },

    cancelDownload: async (modelId: string) => {
      try {
        set({ error: null });
        const result = await commands.cancelDownload(modelId);
        if (result.status === "ok") {
          // Wait for the installer to release its staging directory.
          if (modelId === COHERE_MODEL_ID) return true;
          set(
            produce((state) => {
              clearDownloadState(state, modelId);
            }),
          );

          // Reload models to sync with backend state
          await get().loadModels();
          return true;
        } else {
          set({ error: `Failed to cancel download: ${result.error}` });
          return false;
        }
      } catch (err) {
        set({ error: `Failed to cancel download: ${err}` });
        return false;
      }
    },

    deleteModel: async (modelId: string) => {
      try {
        set({ error: null });
        const result = await commands.deleteModel(modelId);
        if (result.status === "ok") {
          await get().loadModels();
          await get().loadCurrentModel();
          return true;
        } else {
          set({ error: `Failed to delete model: ${result.error}` });
          return false;
        }
      } catch (err) {
        set({ error: `Failed to delete model: ${err}` });
        return false;
      }
    },

    initialize: async () => {
      if (get().initialized) return;
      if (initializePromise) {
        return initializePromise;
      }

      initializePromise = (async () => {
        const { loadModels, loadCurrentModel } = get();

        // Load initial data
        await Promise.all([loadModels(), loadCurrentModel()]);

        // Set up event listeners
        listen<DownloadProgress>("model-download-progress", (event) => {
          const progress = event.payload;
          set(
            produce((state) => {
              state.downloadProgress[progress.model_id] = progress;
            }),
          );

          // Update download stats for speed calculation
          const now = Date.now();
          set(
            produce((state) => {
              const current = state.downloadStats[progress.model_id];

              if (!current) {
                state.downloadStats[progress.model_id] = {
                  startTime: now,
                  lastUpdate: now,
                  totalDownloaded: progress.downloaded,
                  speed: 0,
                };
              } else {
                const timeDiff = (now - current.lastUpdate) / 1000;
                const bytesDiff = progress.downloaded - current.totalDownloaded;

                if (timeDiff > 0.5) {
                  const currentSpeed = bytesDiff / (1024 * 1024) / timeDiff;
                  const validCurrentSpeed = Math.max(0, currentSpeed);
                  const smoothedSpeed =
                    current.speed > 0
                      ? current.speed * 0.8 + validCurrentSpeed * 0.2
                      : validCurrentSpeed;

                  state.downloadStats[progress.model_id] = {
                    startTime: current.startTime,
                    lastUpdate: now,
                    totalDownloaded: progress.downloaded,
                    speed: Math.max(0, smoothedSpeed),
                  };
                }
              }
            }),
          );
        });

        listen<string>("model-download-complete", (event) => {
          const modelId = event.payload;
          set(
            produce((state) => {
              clearDownloadState(state, modelId);
            }),
          );
          get().loadModels();
        });

        listen<string>("model-extraction-started", (event) => {
          const modelId = event.payload;
          set(
            produce((state) => {
              state.extractingModels[modelId] = true;
            }),
          );
        });

        listen<string>("model-extraction-completed", (event) => {
          const modelId = event.payload;
          set(
            produce((state) => {
              delete state.extractingModels[modelId];
            }),
          );
          get().loadModels();
        });

        listen<{ model_id: string; error: string }>(
          "model-extraction-failed",
          (event) => {
            const modelId = event.payload.model_id;
            set(
              produce((state) => {
                delete state.extractingModels[modelId];
                state.error = `Failed to extract model: ${event.payload.error}`;
              }),
            );
          },
        );

        listen<string>("model-download-cancelled", (event) => {
          const modelId = event.payload;
          set(
            produce((state) => {
              clearDownloadState(state, modelId);
            }),
          );
        });

        listen<string>("model-deleted", () => {
          get().loadModels();
          get().loadCurrentModel();
        });

        listen("model-state-changed", (event) => {
          // A unit payload signals a saved preference. Engine load/unload events
          // have a payload and can arrive before that preference is written.
          if (event.payload == null) void get().loadCurrentModel();
        });

        set({ initialized: true });
        const state = get();
        if (
          state.currentModel.trim() &&
          state.currentModel !== COHERE_MODEL_ID
        ) {
          void state.prefetchModel(BACKGROUND_PARAKEET_MODEL_ID);
        }
      })().finally(() => {
        initializePromise = null;
      });

      return initializePromise;
    },
  })),
);
