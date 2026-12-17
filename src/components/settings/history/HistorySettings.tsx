import React, { useState, useEffect, useCallback, useRef } from "react";
import { useTranslation } from "react-i18next";
import { AudioPlayer } from "../../ui/AudioPlayer";
import { Button } from "../../ui/Button";
import { Copy, Star, Check, Trash2, FolderOpen, Video } from "lucide-react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { readFile } from "@tauri-apps/plugin-fs";
import {
  commands,
  type HistoryPreview,
  type HistoryCursor,
  type MeetingPage,
} from "@/bindings";
import { MeetingProgress } from "./MeetingProgress";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { toast } from "sonner";
import { formatDateTime } from "@/utils/dateFormat";
import { useOsType } from "@/hooks/useOsType";
import { logFrontendStartup } from "@/lib/startupLog";

const MAX_VISIBLE_HISTORY = 20;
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

const toggleSaved = async (id: number) => {
  try {
    await commands.toggleHistoryEntrySaved(id);
    // No need to reload here - the event listener will handle it
  } catch (error) {
    console.error("Failed to toggle saved status:", error);
  }
};

const openRecordingsFolder = async () => {
  try {
    await commands.openRecordingsFolder();
  } catch (error) {
    console.error("Failed to open recordings folder:", error);
  }
};

interface HistorySettingsProps {
  onReady?: () => void;
  focusRequest?: { entryId: number | null; token: number } | null;
  onOpenSessionEntry?: (entry: HistoryPreview) => void;
  reviewing?: boolean;
  mode: "dictations" | "meetings";
  compact?: boolean;
}

export const HistorySettings: React.FC<HistorySettingsProps> = ({
  onReady,
  focusRequest,
  onOpenSessionEntry,
  reviewing,
  mode,
  compact,
}) => {
  const { t } = useTranslation();
  const osType = useOsType();
  const meetingsAreActive = mode === "meetings";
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
  const containerClass = compact
    ? "w-full space-y-4"
    : "mx-auto w-full max-w-3xl space-y-5";
  const titleLabel = meetingsAreActive
    ? t("settings.history.meetingsTitle", { defaultValue: "Past meetings" })
    : t("settings.history.title", { defaultValue: "Transcriptions" });
  const emptyLabel = meetingsAreActive
    ? t("settings.history.emptySessions", { defaultValue: "No meetings yet." })
    : t("settings.history.emptyDictations", {
        defaultValue: "No transcriptions yet.",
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
    if (reviewing || onReady || !page || restoreFocus.current === null) return;
    const id = restoreFocus.current;
    restoreFocus.current = null;
    const row =
      page.entries.find((entry) => entry.id === id) ?? page.entries[0];
    if (row)
      document
        .querySelector<HTMLButtonElement>(
          `[data-history-entry-id="${row.id}"] button:not(:disabled)`,
        )
        ?.focus();
  }, [page, onReady, reviewing]);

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
      const result = await commands.getHistoryEntry(entry.id);
      if (token !== action.current) return false;
      if (
        result.status === "error" ||
        !result.data ||
        result.data.id !== entry.id ||
        result.data.file_name !== entry.file_name
      )
        throw new Error();
      text = result.data.post_processed_text || result.data.transcription_text;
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

  useEffect(() => {
    if (!onReady) return;
    if (!loading) {
      onReady();
      return;
    }
    // Only show the loading panel if the read takes long enough to need feedback.
    const timeout = window.setTimeout(onReady, 300);
    return () => window.clearTimeout(timeout);
  }, [loading, onReady]);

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
      <div className={containerClass}>
        <div className="space-y-2">
          {!compact && (
            <div className="flex items-center justify-between">
              <div>
                <h2 className="text-[11px] font-medium uppercase tracking-[0.18em] text-text/34">
                  {titleLabel}
                </h2>
              </div>
              <OpenRecordingsButton
                onClick={openRecordingsFolder}
                label={t("settings.history.openFolder")}
              />
            </div>
          )}
          <div className="overflow-visible rounded-[18px] border border-white/7 bg-white/[0.02]">
            <div className="px-4 py-6 text-center text-text/50">
              {loading ? t("settings.history.loading") : emptyLabel}
            </div>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className={containerClass}>
      {!compact && (
        <div className="flex flex-wrap items-end justify-between gap-4">
          <div className="space-y-2">
            <h1 className="text-[28px] font-semibold tracking-tight text-text">
              {titleLabel}
            </h1>
            {!meetingsAreActive && (
              <p className="text-sm text-text/50">
                {t("settings.history.showingLatest", {
                  count: MAX_VISIBLE_HISTORY,
                })}
              </p>
            )}
          </div>
          <OpenRecordingsButton
            onClick={openRecordingsFolder}
            label={t("settings.history.openFolder")}
          />
        </div>
      )}
      <div className="space-y-2">
        <div className="overflow-visible rounded-[18px] border border-white/7 bg-white/[0.02]">
          <div className="divide-y divide-white/6">
            {visibleEntries.map((entry, index) => (
              <HistoryEntryComponent
                key={entry.id}
                entry={entry}
                highlighted={entry.id === highlightedEntryId}
                onToggleSaved={() => toggleSaved(entry.id)}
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
              {t("settings.history.newer", { defaultValue: "Newer meetings" })}
            </Button>
            <Button
              variant="secondary"
              disabled={!page?.next}
              onClick={() => page?.next && goToPage([...cursors, page.next])}
            >
              {t("settings.history.older", { defaultValue: "Older meetings" })}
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
  onToggleSaved: () => void;
  onCopyText: () => Promise<boolean>;
  onOpenSessionEntry?: () => void;
  getAudioUrl: (fileName: string) => Promise<string | null>;
  deleteAudio: () => Promise<void>;
}

const HistoryEntryComponent: React.FC<HistoryEntryProps> = ({
  entry,
  highlighted,
  onToggleSaved,
  onCopyText,
  onOpenSessionEntry,
  getAudioUrl,
  deleteAudio,
}) => {
  const { t, i18n } = useTranslation();
  const [showCopied, setShowCopied] = useState(false);
  const displayText = entry.display_text.trim();
  const isSession = !!entry.meeting;
  const videoLabel = t("settings.history.videoAvailable", {
    defaultValue: "Video available",
  });
  const previewText =
    formatHistoryPreviewText(displayText) ||
    (isSession
      ? t("settings.history.meetingRecording", {
          defaultValue: "Meeting recording",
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
          ? "bg-logo-primary/8 shadow-[inset_0_0_0_1px_rgba(103,215,163,0.18)]"
          : ""
      }`}
    >
      <div className="flex items-start justify-between gap-4">
        <div className="space-y-2">
          <p className="flex flex-wrap items-center gap-2 text-sm font-medium text-text/86">
            {formattedDate}
            {entry.meeting?.video === "ready" && (
              <span role="img" aria-label={videoLabel} title={videoLabel}>
                <Video className="h-4 w-4 text-logo-primary" />
              </span>
            )}
            <MeetingProgress status={entry.meeting} />
          </p>
          {!previewText ? (
            <p className="text-[15px] leading-7 text-text/74">
              {t("settings.history.failedDictation", {
                defaultValue: "Transcription failed. Play the recording below.",
              })}
            </p>
          ) : (
            <button
              type="button"
              onClick={handlePrimaryClick}
              className={`w-full text-left text-[15px] leading-7 text-text/74 transition-colors hover:text-text ${
                isSession ? "cursor-pointer" : "cursor-copy"
              }`}
              title={
                isSession
                  ? t("settings.history.openSession", {
                      defaultValue: "Open meeting",
                    })
                  : t("settings.history.copyToClipboard")
              }
              style={{
                display: "-webkit-box",
                WebkitLineClamp: 3,
                WebkitBoxOrient: "vertical",
                overflow: "hidden",
              }}
            >
              {previewText}
            </button>
          )}
        </div>
        <div className="flex items-center gap-1 opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100">
          <button
            type="button"
            onClick={handleCopyText}
            disabled={!displayText}
            className="disabled:opacity-40 rounded-lg p-2 text-text/42 transition-colors hover:bg-white/[0.04] hover:text-text"
            title={t("settings.history.copyToClipboard")}
          >
            {showCopied ? (
              <Check width={16} height={16} />
            ) : (
              <Copy width={16} height={16} />
            )}
          </button>
          <button
            type="button"
            onClick={onToggleSaved}
            className={`rounded-lg p-2 transition-colors cursor-pointer ${
              entry.saved
                ? "text-logo-primary hover:bg-logo-primary/10"
                : "text-text/42 hover:bg-white/[0.04] hover:text-text"
            }`}
            title={
              entry.saved
                ? t("settings.history.unsave")
                : t("settings.history.save")
            }
          >
            <Star
              width={16}
              height={16}
              fill={entry.saved ? "currentColor" : "none"}
            />
          </button>
          <button
            type="button"
            onClick={deleteAudio}
            className="rounded-lg p-2 text-text/42 transition-colors cursor-pointer hover:bg-white/[0.04] hover:text-text"
            title={t("settings.history.delete")}
          >
            <Trash2 width={16} height={16} />
          </button>
        </div>
      </div>
      {(!entry.meeting || entry.meeting.audio === "ready") && (
        <AudioPlayer
          onLoadRequest={handleLoadAudio}
          className="w-full border-t border-white/6 pt-3"
        />
      )}
    </div>
  );
};
