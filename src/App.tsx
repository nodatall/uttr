import {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useReducer,
  useRef,
  type FC,
} from "react";
import { Toaster, toast } from "sonner";
import { useTranslation } from "react-i18next";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import "./App.css";
import "./Desktop.css";
import { useInputStartup } from "./components/onboarding/useInputStartup";
import { MainWindowReady } from "./components/MainWindowReady";
import { DesktopTitleBar } from "./components/DesktopTitleBar";
import { Sidebar } from "./components/Sidebar";
import {
  SECTIONS_CONFIG,
  type SidebarSection,
} from "./components/sidebarSections";
import { ApiKeysSettings } from "./components/settings/api-keys/ApiKeysSettings";
import { FileTranscriptionSettings } from "./components/settings/file-transcription/FileTranscriptionSettings";
import { HistorySettings } from "./components/settings/history/HistorySettings";
import { ModelsSettings } from "./components/settings/models/ModelsSettings";
import {
  HomeWorkspace,
  type SessionWindowStage,
  type SessionWindowState,
} from "./components/workspace/HomeWorkspace";
import { SettingsWorkspace } from "./components/workspace/SettingsWorkspace";
import RoseThreeLoader from "./components/shared/RoseThreeLoader";
import { useSettings } from "./hooks/useSettings";
import { useModelStore } from "./stores/modelStore";
import { useSettingsStore } from "./stores/settingsStore";
import { syncLanguageFromSettings } from "@/i18n";
import { getLanguageDirection, initializeRTL } from "@/lib/utils/rtl";

const AccessibilityOnboarding = lazy(
  () => import("./components/onboarding/AccessibilityOnboarding"),
);

const SectionLoading = () => (
  <div className="flex min-h-[220px] items-center justify-center text-text">
    <RoseThreeLoader
      className="h-20 w-20 text-logo-primary drop-shadow-[0_0_24px_rgba(103,215,163,0.22)]"
      ariaLabel="Loading section"
    />
  </div>
);

type HistoryFocusRequest = {
  entryId: number | null;
  token: number;
};

const DEFAULT_SESSION_WINDOW_STATE: SessionWindowState = {
  stage: "idle",
  title: "Open Uttr",
  subtitle: "",
  progressLabel: "",
  progressValue: 0,
  summaryText: null,
  rawTranscriptText: null,
  historyEntryId: null,
};

const isLiveSessionStage = (stage: SessionWindowState["stage"]) =>
  stage === "active" ||
  stage === "preparing" ||
  stage === "transcribing" ||
  stage === "processing";

const isProcessingSessionStage = (stage: SessionWindowState["stage"]) =>
  stage === "preparing" || stage === "transcribing" || stage === "processing";

const getInitialSessionWindowState = (): SessionWindowState => ({
  ...DEFAULT_SESSION_WINDOW_STATE,
  ...(typeof window !== "undefined"
    ? window.__UTTR_E2E__?.sessionWindowState
    : null),
});

interface SettingsContentProps {
  section: SidebarSection;
  historyFocusRequest: HistoryFocusRequest | null;
  sessionWindowState: SessionWindowState;
  sessionClock: SessionClockState;
}

const SettingsContent: FC<SettingsContentProps> = ({
  section,
  historyFocusRequest,
  sessionWindowState,
  sessionClock,
}) => {
  switch (section) {
    case "files":
      return <FileTranscriptionSettings />;
    case "models":
      return <ModelsSettings />;
    case "apiKeys":
      return <ApiKeysSettings />;
    case "history":
      return (
        <HistorySettings
          key={historyFocusRequest?.token}
          focusRequest={historyFocusRequest}
        />
      );
    case "settings":
      return <SettingsWorkspace />;
    case "home":
    default:
      return (
        <HomeWorkspace
          sessionState={sessionWindowState}
          sessionClock={sessionClock}
        />
      );
  }
};

type SessionClockState = {
  recordingStartedAt: number | null;
  recordingStoppedAt: number | null;
  clockNow: number;
};

interface AppState {
  currentSection: SidebarSection;
  historyFocusRequest: HistoryFocusRequest | null;
  sessionWindowState: SessionWindowState;
  sessionClock: SessionClockState;
}

type AppAction =
  | { type: "section"; section: SidebarSection }
  | { type: "clock_tick"; now: number }
  | { type: "meeting_released"; operationId: number }
  | { type: "show_history_entry"; entryId: number | null; token: number }
  | {
      type: "session_window_state";
      nextState: SessionWindowState;
      previousStage: SessionWindowStage;
      now: number;
    };

const getClockForStage = (
  clock: SessionClockState,
  stage: SessionWindowStage,
  now: number,
): SessionClockState => {
  if (stage === "active") {
    const startedAt =
      clock.recordingStoppedAt === null ? clock.recordingStartedAt : null;

    return {
      ...clock,
      recordingStartedAt: startedAt ?? now,
      recordingStoppedAt: null,
      clockNow: now,
    };
  }

  if (isProcessingSessionStage(stage) || stage === "complete") {
    return clock.recordingStartedAt !== null &&
      clock.recordingStoppedAt === null
      ? { ...clock, recordingStoppedAt: now }
      : clock;
  }

  if (!isLiveSessionStage(stage)) {
    return {
      ...clock,
      recordingStartedAt: null,
      recordingStoppedAt: null,
    };
  }

  return clock;
};

const SECTION_KEY = "uttr.sidebar.section";
const sections = Object.keys(SECTIONS_CONFIG) as SidebarSection[];

function savedSection(): SidebarSection {
  try {
    const saved = localStorage.getItem(SECTION_KEY);
    return sections.find((id) => id === saved) ?? "home";
  } catch {
    return "home";
  }
}

const getInitialAppState = (): AppState => {
  const now = Date.now();
  const sessionWindowState = getInitialSessionWindowState();
  const sessionClock = getClockForStage(
    {
      recordingStartedAt: null,
      recordingStoppedAt: null,
      clockNow: now,
    },
    sessionWindowState.stage,
    now,
  );

  return {
    currentSection: isLiveSessionStage(sessionWindowState.stage)
      ? "home"
      : savedSection(),
    historyFocusRequest: null,
    sessionWindowState,
    sessionClock,
  };
};

const appReducer = (state: AppState, action: AppAction): AppState => {
  switch (action.type) {
    case "section":
      return {
        ...state,
        currentSection: action.section,
        historyFocusRequest: null,
      };
    case "clock_tick":
      return {
        ...state,
        sessionClock: { ...state.sessionClock, clockNow: action.now },
      };
    case "show_history_entry":
      return {
        ...state,
        currentSection: "history",
        historyFocusRequest: {
          entryId: action.entryId,
          token: action.token,
        },
      };
    case "meeting_released":
      if (state.sessionWindowState.finishingOperationId !== action.operationId)
        return state;
      return {
        ...state,
        sessionWindowState: {
          ...state.sessionWindowState,
          finishingOperationId: undefined,
        },
      };
    case "session_window_state": {
      const shouldShowHome =
        action.previousStage === "idle" &&
        action.nextState.stage !== "idle" &&
        action.nextState.stage !== "complete";

      return {
        ...state,
        currentSection: shouldShowHome ? "home" : state.currentSection,
        sessionWindowState: action.nextState,
        sessionClock: getClockForStage(
          state.sessionClock,
          action.nextState.stage,
          action.now,
        ),
      };
    }
  }
};

function useAppController() {
  const { i18n } = useTranslation();
  const [
    { currentSection, historyFocusRequest, sessionWindowState, sessionClock },
    dispatch,
  ] = useReducer(appReducer, undefined, getInitialAppState);
  const sessionStageRef = useRef(sessionWindowState.stage);
  const { settings, installAccess, updateSetting } = useSettings();
  const hasCohere = useModelStore((state) =>
    state.models.some((model) => model.engine_type === "Cohere"),
  );
  const availableSections = sections.filter((id) =>
    SECTIONS_CONFIG[id].enabled({ settings, installAccess, hasCohere }),
  );
  const direction = getLanguageDirection(i18n.language);
  const refreshInstallAccess = useSettingsStore(
    (state) => state.refreshInstallAccess,
  );

  // Keep the saved route while model and access information is still loading.
  useEffect(() => {
    try {
      localStorage.setItem(SECTION_KEY, currentSection);
    } catch {
      // The mounted window still remembers navigation without storage.
    }
  }, [currentSection]);

  useEffect(() => {
    if (sessionWindowState.stage !== "active") {
      return;
    }

    const timer = window.setInterval(() => {
      dispatch({ type: "clock_tick", now: Date.now() });
    }, 1000);
    return () => window.clearInterval(timer);
  }, [sessionWindowState.stage]);

  const appLanguage = settings?.app_language;
  const hasSettings = Boolean(settings);
  useEffect(() => {
    if (hasSettings) void syncLanguageFromSettings(appLanguage);
  }, [appLanguage, hasSettings]);

  // Initialize RTL direction when language changes
  useEffect(() => {
    initializeRTL(i18n.language);
  }, [i18n.language]);

  useEffect(() => {
    const refreshAccess = () => {
      void refreshInstallAccess();
    };
    const refreshWhenVisible = () => {
      if (document.visibilityState === "visible") {
        refreshAccess();
      }
    };

    window.addEventListener("focus", refreshAccess);
    document.addEventListener("visibilitychange", refreshWhenVisible);

    return () => {
      window.removeEventListener("focus", refreshAccess);
      document.removeEventListener("visibilitychange", refreshWhenVisible);
    };
  }, [refreshInstallAccess]);

  // Handle keyboard shortcuts for debug mode toggle
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      // Check for Ctrl+Shift+D (Windows/Linux) or Cmd+Shift+D (macOS)
      const isDebugShortcut =
        event.shiftKey &&
        event.key.toLowerCase() === "d" &&
        (event.ctrlKey || event.metaKey);

      if (isDebugShortcut) {
        event.preventDefault();
        const currentDebugMode = settings?.debug_mode ?? false;
        updateSetting("debug_mode", !currentDebugMode);
      }
    };

    // Add event listener when component mounts
    document.addEventListener("keydown", handleKeyDown);

    // Cleanup event listener when component unmounts
    return () => {
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [settings?.debug_mode, updateSetting]);

  // Surface backend transcription failures to the user.
  useEffect(() => {
    let unlistenFn: (() => void) | undefined;
    listen<string>("transcription-error", (event) => {
      const message = event.payload || "Transcription failed";
      toast.error(message);
    }).then((unlisten) => {
      unlistenFn = unlisten;
    });

    return () => {
      if (unlistenFn) unlistenFn();
    };
  }, []);

  useEffect(() => {
    let unlistenFn: (() => void) | undefined;
    listen<{ entryId?: number | null }>("show-history-entry", (event) => {
      dispatch({
        type: "show_history_entry",
        entryId: event.payload?.entryId ?? null,
        token: Date.now(),
      });
    }).then((unlisten) => {
      unlistenFn = unlisten;
    });

    return () => {
      if (unlistenFn) unlistenFn();
    };
  }, []);

  // Session ownership survives leaving the workspace and selecting a different
  // recording. Releasing it must not change the current route or player.
  useEffect(() => {
    const unlisten = listen<number>("meeting-released", ({ payload }) => {
      dispatch({ type: "meeting_released", operationId: payload });
    });
    return () => {
      void unlisten.then((stop) => stop());
    };
  }, []);

  useEffect(() => {
    let unlistenFn: (() => void) | undefined;
    listen<SessionWindowState>("session-window-state", (event) => {
      const nextState = event.payload;
      const previousStage = sessionStageRef.current;
      const now = Date.now();
      sessionStageRef.current = nextState.stage;

      dispatch({
        type: "session_window_state",
        nextState,
        previousStage,
        now,
      });
    }).then((unlisten) => {
      unlistenFn = unlisten;
    });

    return () => {
      if (unlistenFn) unlistenFn();
    };
  }, []);

  const selectSection = useCallback((section: SidebarSection) => {
    dispatch({ type: "section", section });
  }, []);

  return {
    direction,
    availableSections,
    currentSection: availableSections.includes(currentSection)
      ? currentSection
      : "home",
    historyFocusRequest,
    sessionWindowState,
    sessionClock,
    selectSection,
  };
}

function App() {
  const {
    direction,
    availableSections,
    currentSection,
    historyFocusRequest,
    sessionWindowState,
    sessionClock,
    selectSection,
  } = useAppController();

  const { step: onboardingStep, retry } = useInputStartup();

  useEffect(() => {
    if (onboardingStep !== "done") return;
    const closeOnEscape = (event: KeyboardEvent) => {
      if (
        event.key !== "Escape" ||
        event.defaultPrevented ||
        event.repeat ||
        event.isComposing ||
        event.altKey ||
        event.ctrlKey ||
        event.metaKey ||
        event.shiftKey ||
        document.querySelector('dialog[open], [role="dialog"]')
      ) {
        return;
      }
      event.preventDefault();
      void getCurrentWindow().close().catch(console.error);
    };
    window.addEventListener("keydown", closeOnEscape);
    return () => window.removeEventListener("keydown", closeOnEscape);
  }, [onboardingStep]);

  // Still checking onboarding status
  if (onboardingStep === null) {
    return (
      <div
        data-tauri-drag-region
        className="flex h-screen items-center justify-center bg-[#171819] text-text"
      >
        <RoseThreeLoader
          className="h-28 w-28 text-logo-primary drop-shadow-[0_0_28px_rgba(103,215,163,0.28)]"
          ariaLabel="Loading settings"
        />
      </div>
    );
  }

  if (onboardingStep !== "done") {
    return (
      <Suspense fallback={<SectionLoading />}>
        <AccessibilityOnboarding recovery={onboardingStep} retry={retry} />
        <MainWindowReady />
      </Suspense>
    );
  }

  return (
    <div
      dir={direction}
      className="desktop-window relative flex h-screen flex-col overflow-hidden bg-background text-text select-none cursor-default"
    >
      <Toaster
        theme="system"
        toastOptions={{
          unstyled: true,
          classNames: {
            toast:
              "bg-background border border-mid-gray/20 rounded-lg shadow-lg px-4 py-3 flex items-center gap-3 text-sm",
            title: "font-medium",
            description: "text-mid-gray",
          },
        }}
      />
      <MainWindowReady />
      <DesktopTitleBar />
      <div className="desktop-layout flex min-h-0 flex-1 max-[760px]:flex-col">
        <Sidebar
          availableSections={availableSections}
          activeSection={currentSection}
          onSectionChange={selectSection}
        />
        <main className="min-w-0 flex-1 overflow-x-hidden overflow-y-auto uttr-scrollbar">
          <div className="px-[30px] pt-7 pb-9 max-[880px]:p-6 max-[760px]:p-5 max-[580px]:px-4">
            <SettingsContent
              section={currentSection}
              historyFocusRequest={historyFocusRequest}
              sessionWindowState={sessionWindowState}
              sessionClock={sessionClock}
            />
          </div>
        </main>
      </div>
    </div>
  );
}

export default App;
