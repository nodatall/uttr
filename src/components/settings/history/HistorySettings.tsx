import React, { useState, useEffect, useCallback, useRef } from "react";
import { useTranslation } from "react-i18next";
import { AudioPlayer } from "../../ui/AudioPlayer";
import { Button } from "../../ui/Button";
import { MeetingContent } from "../../workspace/HomeWorkspace";
import {
  ArrowLeft,
  AudioLines,
  Copy,
  Check,
  Trash2,
  FolderOpen,
  Video,
  Mic,
} from "lucide-react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { readFile } from "@tauri-apps/plugin-fs";
import {
  commands,
  type HistoryPreview,
  type HistoryCursor,
  type MeetingPage,
} from "@/bindings";
import { MeetingTitle } from "./MeetingTitle";
import { MeetingProgress } from "./MeetingProgress";
import { meetingCopyLabel, meetingCopyText } from "./meetingCopy";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { toast } from "sonner";
import { formatDateTime } from "@/utils/dateFormat";
import { useOsType } from "@/hooks/useOsType";
import { logFrontendStartup } from "@/lib/startupLog";

interface OpenRecordingsButtonProps {
  onClick: () => void;
  label: string;
}

const OpenRecordingsButton: React.FC<OpenRecordingsButtonProps> = ({
  onClick,
  label,
}) => (
  <Button
    onClick={onClick}
    variant="secondary"
    size="sm"
    className="flex items-center gap-2 rounded-full"
    title={label}
  >
    <FolderOpen className="w-4 h-4" />
    <span>{label}</span>
  </Button>
);

const formatHistoryPreviewText = (text: string): string => {
  const preview = text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0 && !/^#{1,6}\s+/.test(line))
    .map((line) => line.replace(/^\s*-\s*/, "").trim())
    .join(" ")
    .replace(/\s+/g, " ")
    .trim();

  return preview || text.replace(/\s+/g, " ").trim();
};

const openRecordingsFolder = async () => {
  try {
    await commands.openRecordingsFolder();
  } catch (error) {
    console.error("Failed to open recordings folder:", error);
  }
};

const HISTORY_TAB = "uttr.history.tab";

interface HistorySettingsProps {
  focusRequest?: { entryId: number | null; token: number } | null;
}

export const HistorySettings: React.FC<HistorySettingsProps> = ({
  focusRequest,
}) => {
  const { t } = useTranslation();
  const [meetings, setMeetings] = useState(() => {
    if (focusRequest) return false;
    try {
      return localStorage.getItem(HISTORY_TAB) === "meetings";
    } catch {
      return false;
    }
  });
  const selectTab = (showMeetings: boolean) => {
    setMeetings(showMeetings);
    try {
      localStorage.setItem(
        HISTORY_TAB,
        showMeetings ? "meetings" : "transcriptions",
      );
    } catch {
      // Still allow switching tabs when webview storage is unavailable.
    }
  };
  const [preview, setPreview] = useState<HistoryPreview | null>(null);
  const back = useCallback(() => setPreview(null), []);
  const backLabel = t("workspace.home.backToHistory", {
    defaultValue: "Back to history",
  });
  const recordingsLabel = t("settings.history.sessions");
  return (
    <div className="mx-auto w-full max-w-5xl space-y-5">
      {preview ? (
        <>
          <div className="flex items-center gap-2">
            <h1 className="page-title">{recordingsLabel}</h1>
            <button
              type="button"
              autoFocus
              onClick={back}
              title={backLabel}
              aria-label={backLabel}
              className="grid size-7 cursor-pointer place-items-center rounded-md text-mid-gray hover:bg-white/5 hover:text-text"
            >
              <ArrowLeft className="size-4" />
            </button>
          </div>
          <MeetingContent preview={preview} onMissing={back} />
        </>
      ) : (
        <div className="meeting-actions flex flex-wrap items-center justify-between gap-3">
          <fieldset className="flex min-w-0 overflow-hidden rounded-lg bg-(--field)">
            <legend className="sr-only">{t("sidebar.history")}</legend>
            <button
              type="button"
              aria-pressed={meetings}
              onClick={() => selectTab(true)}
            >
              <Mic className="size-4" />
              {recordingsLabel}
            </button>
            <button
              type="button"
              aria-pressed={!meetings}
              onClick={() => selectTab(false)}
            >
              <AudioLines className="size-4" />
              {t("settings.history.dictations")}
            </button>
          </fieldset>
          {!meetings && (
            <OpenRecordingsButton
              onClick={openRecordingsFolder}
              label={t("settings.history.openFolder")}
            />
          )}
        </div>
      )}
      <HistoryList
        key={meetings ? "meetings" : "dictations"}
        reviewing={!!preview}
        focusRequest={meetings ? null : focusRequest}
        onOpenSessionEntry={meetings ? setPreview : undefined}
      />
    </div>
  );
};

const HistoryList = ({
  focusRequest,
  reviewing,
  onOpenSessionEntry,
}: HistorySettingsProps & {
  reviewing: boolean;
  onOpenSessionEntry?: (entry: HistoryPreview) => void;
}) => {
  const { t } = useTranslation();
  const osType = useOsType();
  const meetingsAreActive = !!onOpenSessionEntry;
  const [page, setPage] = useState<MeetingPage | null>(null);
  const [failed, setFailed] = useState(false);
  const [cursors, setCursors] = useState<HistoryCursor[]>([]);
  const cursor = cursors[cursors.length - 1] ?? null;
  const [highlightedEntryId, setHighlightedEntryId] = useState<number | null>(
    null,
  );
  const restoreFocus = useRef<number | "first" | null>(null);
  const request = useRef(0);
  const action = useRef(0);
  const loading = !page && !failed;
  const visibleEntries = page?.entries ?? [];
  const focusedEntryId = focusRequest?.entryId ?? null;
  const containerClass = "w-full space-y-4";
  const emptyLabel = meetingsAreActive
    ? t("settings.history.emptySessions", {
        defaultValue: "No recordings yet.",
      })
    : t("settings.history.emptyDictations", {
        defaultValue: "No dictations yet.",
      });

  const load = useCallback(async () => {
    const token = ++request.current;
    try {
      const result = meetingsAreActive
        ? await commands.getMeetingHistory(cursor)
        : await commands.getDictationHistory();
      if (request.current !== token) return;
      if (result.status === "error") throw result.error;
      const next = Array.isArray(result.data)
        ? { entries: result.data, next: null }
        : result.data;
      if (!next.entries.length && cursor) {
        setCursors((current) => current.slice(0, -1));
        restoreFocus.current = "first";
        return;
      }
      setFailed(false);
      setPage(next);
    } catch {
      if (request.current === token) setFailed(true);
    }
  }, [meetingsAreActive, cursor]);

  useEffect(() => {
    if (reviewing) return;
    let active = true;
    const unlisten = listen<number | null>("history-updated", () => {
      if (!active) return;
      action.current++;
      void load();
    });
    const initialRead = () => {
      if (active) void load();
    };
    void unlisten.then(initialRead, initialRead);
    return () => {
      active = false;
      request.current++;
      action.current++;
      void unlisten.then((stop) => stop()).catch(() => {});
    };
  }, [load, reviewing]);

  const goToPage = (stack: HistoryCursor[]) => {
    request.current++;
    action.current++;
    restoreFocus.current = "first";
    setPage(null);
    setCursors(stack);
  };

  useEffect(() => {
    if (reviewing || !page || restoreFocus.current === null) return;
    const id = restoreFocus.current;
    restoreFocus.current = null;
    const row =
      page.entries.find((entry) => entry.id === id) ?? page.entries[0];
    if (row)
      document
        .querySelector<HTMLButtonElement>(
          `[data-history-entry-id="${row.id}"] button:not(:disabled, [data-meeting-title])`,
        )
        ?.focus();
  }, [page, reviewing]);

  useEffect(() => {
    if (focusedEntryId === null || loading) return;
    const entry = document.querySelector<HTMLElement>(
      `[data-history-entry-id="${focusedEntryId}"]`,
    );
    if (!entry) return;
    setHighlightedEntryId(focusedEntryId);
    entry.scrollIntoView({ behavior: "smooth", block: "center" });
    logFrontendStartup(`history settings visible id=${focusedEntryId}`);
    const timeout = window.setTimeout(() => setHighlightedEntryId(null), 3200);
    return () => window.clearTimeout(timeout);
  }, [focusedEntryId, focusRequest?.token, loading]);

  const copyEntry = async (entry: HistoryPreview) => {
    const token = ++action.current;
    let text = entry.display_text;
    if (entry.meeting) {
      const [result, playback] = await Promise.all([
        commands.getHistoryEntry(entry.id),
        entry.meeting.video === "ready"
          ? commands.getMeetingPlayback(entry.id)
          : null,
      ]);
      if (token !== action.current) return false;
      if (
        result.status === "error" ||
        !result.data ||
        result.data.id !== entry.id ||
        result.data.recording_source !== "full_system_audio" ||
        result.data.file_name !== entry.file_name
      )
        throw new Error();
      text = meetingCopyText(
        result.data.transcription_text,
        playback?.video_path,
      );
    }
    if (!text) return false;
    await writeText(text);
    return token === action.current;
  };

  const deleteEntry = async (index: number) => {
    action.current++;
    const neighbor = visibleEntries[index + 1] ?? visibleEntries[index - 1];
    restoreFocus.current = neighbor?.id ?? "first";
    try {
      const result = await commands.deleteHistoryEntry(
        visibleEntries[index].id,
      );
      if (result.status === "error") throw result.error;
    } catch {
      restoreFocus.current = null;
      toast.error(t("settings.history.deleteError"));
    }
  };

  const getAudioUrl = useCallback(
    async (fileName: string) => {
      try {
        const result = await commands.getAudioFilePath(fileName);
        if (result.status === "ok") {
          if (osType === "linux") {
            const fileData = await readFile(result.data);
            const blob = new Blob([fileData], { type: "audio/wav" });

            return URL.createObjectURL(blob);
          }

          return convertFileSrc(result.data, "asset");
        }
        return null;
      } catch (error) {
        console.error("Failed to get audio file path:", error);
        return null;
      }
    },
    [osType],
  );

  if (reviewing) return null;
  if (failed)
    return (
      <div className={containerClass}>
        <p role="alert">
          {t("settings.history.loadFailed", {
            defaultValue: "Could not load history.",
          })}
        </p>
        <Button variant="secondary" onClick={() => void load()}>
          {t("settings.history.retry", { defaultValue: "Retry" })}
        </Button>
      </div>
    );
  if (loading || !visibleEntries.length) {
    return (
      <div className={containerClass} data-page-loading={loading || undefined}>
        <div className="space-y-2">
          <div className="panel">
            <div className="px-4 py-6 text-center text-mid-gray">
              {loading ? t("settings.history.loading") : emptyLabel}
            </div>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className={containerClass}>
      <div className="space-y-2">
        <div className="panel">
          <div className="divide-y divide-white/6">
            {visibleEntries.map((entry, index) => (
              <HistoryEntryComponent
                key={entry.id}
                entry={entry}
                highlighted={entry.id === highlightedEntryId}
                onCopyText={() => copyEntry(entry)}
                onOpenSessionEntry={
                  onOpenSessionEntry &&
                  (() => {
                    action.current++;
                    restoreFocus.current = entry.id;
                    setPage(null);
                    onOpenSessionEntry(entry);
                  })
                }
                getAudioUrl={getAudioUrl}
                deleteAudio={() => deleteEntry(index)}
              />
            ))}
          </div>
        </div>
        {(cursor || page?.next) && (
          <div className="flex justify-between gap-3">
            <Button
              variant="secondary"
              disabled={!cursor}
              onClick={() => goToPage(cursors.slice(0, -1))}
            >
              {t("settings.history.newer", {
                defaultValue: "Newer recordings",
              })}
            </Button>
            <Button
              variant="secondary"
              disabled={!page?.next}
              onClick={() => page?.next && goToPage([...cursors, page.next])}
            >
              {t("settings.history.older", {
                defaultValue: "Older recordings",
              })}
            </Button>
          </div>
        )}
      </div>
    </div>
  );
};

interface HistoryEntryProps {
  entry: HistoryPreview;
  highlighted: boolean;
  onCopyText: () => Promise<boolean>;
  onOpenSessionEntry?: () => void;
  getAudioUrl: (fileName: string) => Promise<string | null>;
  deleteAudio: () => Promise<void>;
}

const HistoryEntryComponent: React.FC<HistoryEntryProps> = ({
  entry,
  highlighted,
  onCopyText,
  onOpenSessionEntry,
  getAudioUrl,
  deleteAudio,
}) => {
  const { t, i18n } = useTranslation();
  const [showCopied, setShowCopied] = useState(false);
  const displayText = entry.display_text.trim();
  const isSession = !!entry.meeting;
  const hasVideo = entry.meeting?.video === "ready";
  const copyLabel = isSession
    ? meetingCopyLabel(t, hasVideo)
    : t("settings.history.copyToClipboard");
  const videoLabel = t("settings.history.videoAvailable", {
    defaultValue: "Video available",
  });
  const previewText =
    formatHistoryPreviewText(displayText) ||
    (isSession
      ? t("settings.history.meetingRecording", {
          defaultValue: "Recording",
        })
      : "");

  const handleLoadAudio = useCallback(
    () => getAudioUrl(entry.file_name),
    [getAudioUrl, entry.file_name],
  );

  const handleCopyText = async () => {
    try {
      if (!(await onCopyText())) return;
      setShowCopied(true);
      setTimeout(() => setShowCopied(false), 2000);
    } catch {
      toast.error(
        t("settings.history.copyFailed", {
          defaultValue: "Could not copy text.",
        }),
      );
    }
  };

  const handlePrimaryClick = () => {
    if (isSession && onOpenSessionEntry) {
      onOpenSessionEntry();
      return;
    }

    handleCopyText();
  };

  const formattedDate = formatDateTime(String(entry.timestamp), i18n.language);

  return (
    <div
      data-history-entry-id={entry.id}
      className={`group flex flex-col gap-3 px-4 py-4 transition-colors ${
        highlighted
          ? "bg-logo-primary/8 inset-ring inset-ring-logo-primary/20"
          : ""
      }`}
    >
      <div className="relative flex items-start justify-between gap-4 max-[580px]:flex-col max-[580px]:gap-1.5">
        <div className="min-w-0 space-y-2">
          <p
            className={`flex flex-wrap items-center gap-2 leading-5 font-medium tabular-nums ${isSession ? "text-sm min-[581px]:pe-[72px]" : "text-[13px]"}`}
          >
            {isSession ? (
              <>
                <MeetingTitle id={entry.id} title={entry.meeting_title ?? ""} />
                <span className="text-[13px] whitespace-nowrap font-normal text-mid-gray">
                  {entry.meeting_title && "- "}
                  <time>{formattedDate}</time>
                </span>
              </>
            ) : (
              formattedDate
            )}
            {hasVideo && (
              <span role="img" aria-label={videoLabel} title={videoLabel}>
                <Video className="h-4 w-4 text-logo-primary" />
              </span>
            )}
            <MeetingProgress status={entry.meeting} />
          </p>
          {entry.meeting?.transcript === "ready" &&
            entry.meeting.summary === "pending" && (
              <p className="text-[13px] text-mid-gray" role="status">
                {t("workspace.home.generatingRecap", {
                  defaultValue: "Generating title and summary…",
                })}
              </p>
            )}
          {!previewText ? (
            <p className="text-sm leading-[22px] text-(--soft-text) wrap-anywhere">
              {t("settings.history.failedDictation", {
                defaultValue: "Transcription failed. Play the recording below.",
              })}
            </p>
          ) : (
            <button
              type="button"
              onClick={handlePrimaryClick}
              className={`w-full text-start text-sm leading-[22px] text-(--soft-text) wrap-anywhere transition-colors hover:text-logo-primary ${
                isSession ? "cursor-pointer" : "cursor-copy"
              }`}
              title={
                isSession
                  ? t("settings.history.openSession", {
                      defaultValue: "Open recording",
                    })
                  : t("settings.history.copyToClipboard")
              }
              style={{
                display: "-webkit-box",
                WebkitLineClamp:
                  entry.meeting?.summary === "ready" ? undefined : 3,
                WebkitBoxOrient: "vertical",
                overflow: "hidden",
              }}
            >
              {previewText}
            </button>
          )}
        </div>
        <div
          className={`flex shrink-0 items-center gap-1 opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100 max-[580px]:opacity-100 ${isSession ? "min-[581px]:absolute min-[581px]:-top-1.5 min-[581px]:-end-1" : ""}`}
        >
          <button
            type="button"
            onClick={handleCopyText}
            disabled={!isSession && !displayText}
            className="disabled:opacity-40 rounded-lg p-2 text-mid-gray transition-colors hover:bg-white/[0.04] hover:text-text"
            title={copyLabel}
          >
            {showCopied ? (
              <Check width={16} height={16} />
            ) : (
              <Copy width={16} height={16} />
            )}
          </button>
          <button
            type="button"
            onClick={deleteAudio}
            className="rounded-lg p-2 text-mid-gray transition-colors cursor-pointer hover:bg-white/[0.04] hover:text-text"
            title={t("settings.history.delete")}
          >
            <Trash2 width={16} height={16} />
          </button>
        </div>
      </div>
      {(!entry.meeting || entry.meeting.audio === "ready") && (
        <AudioPlayer
          onLoadRequest={handleLoadAudio}
          className="w-full pt-0.5"
        />
      )}
    </div>
  );
};
