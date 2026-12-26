import React, {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import { convertFileSrc } from "@tauri-apps/api/core";
import { platform, version } from "@tauri-apps/plugin-os";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Activity, Copy, LoaderCircle, Play, Square } from "lucide-react";
import { RecordingWaveform } from "./RecordingWaveform";
import { toast } from "sonner";
import { commands } from "@/bindings";
import { Button } from "@/components/ui/Button";
import type {
  HistoryEntry,
  HistoryPreview,
  MeetingFeedStatus,
  MeetingPlayback,
  MeetingTurn,
} from "@/bindings";
import { formatDateTime } from "@/utils/dateFormat";
import { MeetingTitle } from "@/components/settings/history/MeetingTitle";
import { MeetingProgress } from "@/components/settings/history/MeetingProgress";
import {
  meetingCopyLabel,
  meetingCopyText,
} from "@/components/settings/history/meetingCopy";
import { indexTurns } from "./activeTurns";
import { useSavedMeeting } from "./useSavedMeeting";
import { MeetingScreen, type ScreenChoice } from "./MeetingScreen";

export type SessionWindowStage =
  | "idle"
  | "active"
  | "preparing"
  | "transcribing"
  | "processing"
  | "complete";

export interface SessionWindowState {
  stage: SessionWindowStage;
  title: string;
  subtitle: string;
  progressLabel: string;
  progressValue: number;
  summaryText?: string | null;
  rawTranscriptText?: string | null;
  historyEntryId?: number | null;
  finishingOperationId?: number;
}

interface HomeWorkspaceProps {
  sessionState: SessionWindowState;
  sessionClock: {
    recordingStartedAt: number | null;
    recordingStoppedAt: number | null;
    clockNow: number;
  };
}

const isLiveSession = (stage: SessionWindowStage) =>
  stage === "active" ||
  stage === "preparing" ||
  stage === "transcribing" ||
  stage === "processing";

const isSessionProcessing = (stage: SessionWindowStage) =>
  stage === "preparing" || stage === "transcribing" || stage === "processing";

type PendingSessionAction = "start" | "stop" | null;

interface SessionActionState {
  observedState: SessionWindowState;
  pending: PendingSessionAction;
}

type RawTranscriptSpeaker = "Me" | "Them";

interface RawTranscriptTurn {
  speaker: RawTranscriptSpeaker;
  text: string;
}

const parseLabeledRawTranscript = (
  transcript: string,
  limit: number,
): RawTranscriptTurn[] => {
  const turns: RawTranscriptTurn[] = [];
  let current: RawTranscriptTurn | null = null;
  let sawLabel = false;

  const flush = () => {
    if (!current) {
      return;
    }
    const text = current.text.trim();
    if (text.length > 0) {
      turns.push({ ...current, text });
    }
    current = null;
  };

  for (const line of transcript.split(/\r?\n/)) {
    const match = line.match(/^(Me|Them):\s*(.*)$/);
    if (match) {
      sawLabel = true;
      flush();
      if (turns.length >= limit) return turns;
      current = {
        speaker: match[1] as RawTranscriptSpeaker,
        text: match[2] ?? "",
      };
      continue;
    }

    if (!sawLabel && line.trim().length > 0) {
      return [];
    }

    if (current) {
      current.text = current.text ? `${current.text}\n${line}` : line;
    }
  }

  flush();
  return turns;
};

const formatElapsedTime = (elapsedMs: number): string => {
  const totalSeconds = Math.max(0, Math.floor(elapsedMs / 1000));
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;

  if (hours > 0) {
    return `${hours}:${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
  }

  return `${minutes}:${String(seconds).padStart(2, "0")}`;
};

interface RecordingControlsProps {
  recording: boolean;
  complete: boolean;
  elapsedLabel: string;
  progressLabel: string;
  pending: PendingSessionAction;
  processing: boolean;
  onStartSession: () => void;
  onStopSession: () => void;
}

const RecordingControls: React.FC<RecordingControlsProps> = ({
  recording,
  complete,
  elapsedLabel,
  progressLabel,
  pending,
  processing,
  onStartSession,
  onStopSession,
}) => {
  const { t } = useTranslation();
  const start = processing
    ? progressLabel ||
      t("workspace.home.processing", { defaultValue: "Processing" })
    : t("workspace.home.start", { defaultValue: "Start" });
  const stop = t("workspace.home.stop", { defaultValue: "Stop" });
  const pendingLabel =
    pending === "start"
      ? t("workspace.home.starting", { defaultValue: "Starting" })
      : pending === "stop"
        ? t("workspace.home.stopping", { defaultValue: "Stopping" })
        : null;
  return (
    <section
      className={
        complete ? "flex items-center justify-between" : "panel record-panel"
      }
      data-recording={recording}
    >
      {complete && (
        <span className="font-mono text-lg tabular-nums">{elapsedLabel}</span>
      )}
      <button
        type="button"
        className="record-button"
        aria-label={pendingLabel ?? (recording ? stop : start)}
        aria-busy={!!pending || processing}
        disabled={!!pending || processing}
        onClick={recording ? onStopSession : onStartSession}
      >
        <span className="record-action" aria-hidden="true">
          <span className="record-start">
            {processing || pending === "start" ? <Activity /> : <Play />}
            {start}
          </span>
          <span className="record-stop">
            <Square fill="currentColor" />
            {stop}
          </span>
        </span>
        <span className="record-time" aria-hidden="true">
          <span dir="ltr">{recording ? elapsedLabel : "0:00"}</span>
        </span>
      </button>
      {!complete && <RecordingWaveform recording={recording} />}
    </section>
  );
};

function useMeetingFeed(recording: boolean) {
  const [feed, setFeed] = useState<MeetingFeedStatus | null>(null);

  useEffect(() => {
    if (!recording) {
      setFeed(null);
      return;
    }
    let active = true;
    let timer: number;
    async function refresh() {
      try {
        const next = await commands.getMeetingFeedStatus();
        if (active) setFeed(next);
      } catch {
        // Keep the current status across transient IPC failures.
      }
      if (active) timer = window.setTimeout(refresh, 1000);
    }
    void refresh();
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, [recording]);
  return feed;
}

const MeetingFeedControls = ({ feed }: { feed: MeetingFeedStatus }) => {
  const { t } = useTranslation();
  async function copyFolder() {
    try {
      const current = await commands.getMeetingFeedStatus();
      if (!current?.folder || current.folder !== feed.folder) return;
      await writeText(current.folder);
      toast.success(
        t("workspace.home.feedCopied", { defaultValue: "Feed folder copied" }),
      );
    } catch {
      toast.error(
        t("workspace.home.feedCopyFailed", {
          defaultValue: "Could not copy the feed folder",
        }),
      );
    }
  }

  const status = {
    off: "",
    starting: t("workspace.home.screenStarting", {
      defaultValue: "Starting screen capture…",
    }),
    recording: t("workspace.home.screenRecording", {
      defaultValue: "Recording screen",
    }),
    video_failed: feed.folder
      ? t("workspace.home.videoFailedWithFeed", {
          defaultValue: "Video failed · Screenshots and audio continue",
        })
      : t("workspace.home.videoFailed", {
          defaultValue: "Video failed · Audio continues",
        }),
    interrupted: t("workspace.home.screenInterrupted", {
      defaultValue: "Screen paused · Audio continues",
    }),
    failed: t("workspace.home.screenFailed", {
      defaultValue: "Screen unavailable · Audio continues",
    }),
    disconnected: t("workspace.home.screenDisconnected", {
      defaultValue: "Monitor disconnected · Audio continues",
    }),
  }[feed.screen];
  const warning = [
    "video_failed",
    "interrupted",
    "failed",
    "disconnected",
  ].includes(feed.screen);
  return (
    <div className="flex flex-wrap items-center gap-3">
      {status && (
        <span
          role="status"
          className={
            warning ? "text-sm text-amber-200" : "text-sm text-text/65"
          }
        >
          {status}
        </span>
      )}
      {feed.folder ? (
        <Button
          type="button"
          variant="secondary"
          size="sm"
          onClick={copyFolder}
          className="flex items-center gap-2 rounded-full"
        >
          <Copy className="h-3.5 w-3.5" />
          {t("workspace.home.copyFeedFolder", {
            defaultValue: "Copy feed folder",
          })}
        </Button>
      ) : (
        <span role="status" className="text-sm text-amber-200">
          {t("workspace.home.feedUnavailable", {
            defaultValue: "Feed unavailable",
          })}
        </span>
      )}
    </div>
  );
};

const TURN_GROUP_SIZE = 64;

// History groups adjacent phrases from each speaker. The playback feed keeps
// individual timestamps and can miss a phrase, or interleave speakers differently.
function playbackRows(saved: RawTranscriptTurn[] | null, timed: MeetingTurn[]) {
  if (!timed.length || !saved) return { turns: timed, positions: [] };
  const bySpeaker: Record<RawTranscriptSpeaker, number[]> = {
    Me: [],
    Them: [],
  };
  timed.forEach((turn, i) =>
    bySpeaker[turn.source === "microphone" ? "Me" : "Them"].push(i),
  );
  const next = { Me: 0, Them: 0 };
  const gaps = new Map<number, RawTranscriptTurn[]>();
  let after = -1;
  for (const { speaker, text } of saved) {
    // The recorder joins adjacent phrases with a space. Match whole phrases
    // so a short cue like "I" cannot land in an earlier word like "If".
    const paragraph = ` ${text} `;
    let offset = 0;
    while (offset < text.length) {
      const index = bySpeaker[speaker][next[speaker]];
      const phrase = timed[index]?.text.trim();
      const start = phrase ? paragraph.indexOf(` ${phrase} `, offset) : -1;
      const gap = paragraph.slice(offset, start < 0 ? undefined : start).trim();
      if (gap) {
        if (!gaps.has(after)) gaps.set(after, []);
        gaps.get(after)!.push({ speaker, text: gap });
      }
      if (start < 0) break;
      after = index;
      next[speaker]++;
      offset = start + phrase.length + 1;
    }
  }
  // If the two snapshots disagree, prefer the complete saved text.
  if (next.Me + next.Them !== timed.length) return { turns: [], positions: [] };
  if (!gaps.size) return { turns: timed, positions: [] };
  const turns: (MeetingTurn | RawTranscriptTurn)[] = [...(gaps.get(-1) ?? [])];
  const positions = timed.map((turn, index) => {
    const position = turns.length;
    turns.push(turn, ...(gaps.get(index) ?? []));
    return position;
  });
  return { turns, positions };
}

const TurnGroup = React.memo(function TurnGroup({
  turns,
  start,
  duration,
  seek,
}: {
  turns: (MeetingTurn | RawTranscriptTurn)[];
  start: number;
  duration: number;
  seek: (start: number) => void;
}) {
  return (
    <div
      style={{
        contentVisibility: "auto",
        containIntrinsicBlockSize: `auto ${Math.min(TURN_GROUP_SIZE, turns.length - start) * 56}px`,
      }}
    >
      {turns.slice(start, start + TURN_GROUP_SIZE).map((turn, index) => {
        const timed = "start_ms" in turn;
        const speaker = timed
          ? turn.source === "microphone"
            ? "Me"
            : "Them"
          : turn.speaker;
        const Row = timed ? "button" : "div";
        return (
          <Row
            key={index}
            type={timed ? "button" : undefined}
            data-start-ms={timed ? turn.start_ms : undefined}
            disabled={timed ? turn.start_ms >= duration : undefined}
            onClick={timed ? () => seek(turn.start_ms) : undefined}
            className="grid w-full grid-cols-[6rem_minmax(0,1fr)] gap-3 rounded-xl px-3 py-2 text-left text-sm enabled:cursor-pointer enabled:hover:bg-white/[0.045] focus-visible:outline-logo-primary disabled:cursor-default disabled:opacity-60 aria-[current=time]:bg-logo-primary/10"
          >
            <span className="flex flex-col text-xs leading-5 text-text/60">
              <span
                className={
                  speaker === "Me"
                    ? "font-semibold text-logo-primary"
                    : "font-semibold text-text/85"
                }
              >
                {speaker}
              </span>
              {timed && (
                <span className="tabular-nums">
                  {formatElapsedTime(turn.start_ms)}
                </span>
              )}
            </span>
            <span className="whitespace-pre-wrap break-words leading-6 text-text/85">
              {turn.text}
            </span>
          </Row>
        );
      })}
    </div>
  );
});

const MeetingPlayer = ({
  playback,
  saved,
  children,
}: React.PropsWithChildren<{
  playback: MeetingPlayback | null;
  saved: RawTranscriptTurn[] | null;
}>) => {
  const { t } = useTranslation();
  const media = useRef<HTMLMediaElement | null>(null);
  const [videoFailed, setVideoFailed] = useState(false);
  const [audioFailed, setAudioFailed] = useState(false);
  const [duration, setDuration] = useState(0);
  const { turns, positions } = useMemo(
    () => playbackRows(saved, playback?.turns ?? []),
    [saved, playback?.turns],
  );
  // Keep the source selected when meeting detail opened. Updated speech and a
  // finished video can arrive during playback without resetting the media.
  const [source] = useState(() => ({
    video: playback?.video_path,
    audio: playback?.audio_path,
  }));
  const video = !videoFailed && source.video;
  const path = video || (!audioFailed && source.audio);
  const rows = useRef<HTMLDivElement>(null);
  // Mount the player and first phrases immediately. Add the rest in small
  // groups so a long transcript doesn't block playback, scrolling or Escape.
  const groups = Math.ceil(turns.length / TURN_GROUP_SIZE);
  const [showRemaining, setShowRemaining] = useState(false);
  useEffect(() => {
    if (groups > 1 && !showRemaining) {
      React.startTransition(() => setShowRemaining(true));
    }
  }, [groups, showRemaining]);
  const activeAt = useMemo(
    () => indexTurns(playback?.turns ?? []),
    [playback?.turns],
  );
  const highlighted = useRef(new Set<Element>());
  useLayoutEffect(() => {
    const player = media.current;
    const list = rows.current;
    if (!player || !list) return;
    // Media time is independent of React rendering. Change only the rows
    // crossing a boundary, including both speakers when turns overlap.
    const rowAt = (i: number) =>
      list.children[Math.floor(i / TURN_GROUP_SIZE)]?.children[
        i % TURN_GROUP_SIZE
      ];
    const update = () => {
      const next = new Set<Element>();
      for (const i of activeAt(player.currentTime * 1000)) {
        const row = rowAt(positions[i] ?? i);
        if (!row?.hasAttribute("data-start-ms")) continue;
        next.add(row);
        if (!highlighted.current.has(row))
          row.setAttribute("aria-current", "time");
      }
      for (const row of highlighted.current)
        if (!next.has(row)) row.removeAttribute("aria-current");
      highlighted.current = next;
    };
    update();
    player.addEventListener("timeupdate", update);
    player.addEventListener("seeking", update);
    return () => {
      player.removeEventListener("timeupdate", update);
      player.removeEventListener("seeking", update);
    };
  }, [activeAt, path, positions, showRemaining]);

  const seek = useCallback(
    (startMs: number) => {
      const player = media.current;
      if (!player) return;
      player.currentTime = startMs / 1000;
      void player.play().catch((error) => {
        if (error.name !== "AbortError") {
          toast.error(
            t("workspace.home.playFailed", {
              defaultValue: "Could not play the recording.",
            }),
          );
        }
      });
    },
    [t],
  );

  if (!playback) return children;
  const Player = video ? "video" : "audio";
  return (
    <>
      {path && (
        // WebKit sizes native controls to the element width, including its padding.
        <div
          className={video ? "min-w-0 shrink-0" : "min-w-0 shrink-0 px-5 pt-3"}
        >
          <Player
            ref={(element) => {
              media.current = element;
            }}
            src={convertFileSrc(path, "asset")}
            controls
            playsInline
            preload="metadata"
            className={
              video
                ? "block max-h-[40vh] w-full bg-black"
                : "block w-full min-w-0"
            }
            onLoadedMetadata={(event) =>
              setDuration(event.currentTarget.duration * 1000)
            }
            onError={() => {
              setDuration(0);
              if (video) setVideoFailed(true);
              else setAudioFailed(true);
            }}
          />
        </div>
      )}
      {!path && (
        <p role="alert" className="p-5 text-sm text-amber-200">
          {t("workspace.home.playFailed", {
            defaultValue: "Could not play the recording.",
          })}
        </p>
      )}
      {path && turns.length > 0 ? (
        <div className="overflow-auto p-3" ref={rows}>
          {Array.from(
            {
              length: showRemaining ? groups : 1,
            },
            (_, i) => (
              <TurnGroup
                key={i}
                start={i * TURN_GROUP_SIZE}
                turns={turns}
                duration={duration}
                seek={seek}
              />
            ),
          )}
        </div>
      ) : (
        children
      )}
    </>
  );
};

const MeetingCopyButton = ({
  text,
  label,
}: {
  text: string;
  label: string;
}) => {
  const [copied, setCopied] = useState(false);
  const copiedResetTimerRef = useRef<ReturnType<typeof setTimeout> | null>(
    null,
  );

  useEffect(
    () => () => {
      if (copiedResetTimerRef.current) {
        clearTimeout(copiedResetTimerRef.current);
      }
    },
    [],
  );

  const copy = async () => {
    try {
      await writeText(text);
      setCopied(true);
      if (copiedResetTimerRef.current) {
        clearTimeout(copiedResetTimerRef.current);
      }
      copiedResetTimerRef.current = setTimeout(() => {
        setCopied(false);
        copiedResetTimerRef.current = null;
      }, 1000);
    } catch (error) {
      toast.error(String(error));
    }
  };
  return (
    <button
      type="button"
      onClick={copy}
      data-copy-state={copied ? "copied" : "idle"}
      className={`group grid h-9 w-9 cursor-pointer place-items-center rounded-full border transition-all duration-150 ${
        copied
          ? "border-logo-primary/35 bg-logo-primary/12 text-logo-primary shadow-[inset_0_0_0_1px_rgba(103,215,163,0.12)]"
          : "border-white/10 bg-white/[0.04] text-text/70 hover:border-white/20 hover:bg-white/[0.09] hover:text-text"
      }`}
      aria-label={label}
      title={label}
    >
      <Copy
        className={`h-4 w-4 transition-transform duration-150 ${
          copied ? "scale-110" : "group-hover:scale-110"
        }`}
      />
    </button>
  );
};

const MeetingRecap = ({ entry }: { entry: HistoryEntry }) => {
  const { t, i18n } = useTranslation();
  // Older rows can contain live notes or diagnostics in the same text column.
  if (
    entry.post_process_prompt !== "surplus-recording-recap-v1" &&
    entry.post_process_prompt !== "codex-recording-recap-v1"
  )
    return null;
  if (entry.meeting?.summary === "pending") {
    return (
      <div
        role="status"
        className="flex items-center gap-2 text-[13px] text-mid-gray"
      >
        <LoaderCircle
          aria-hidden
          className="size-4 text-logo-primary motion-safe:animate-spin"
        />
        {t("workspace.home.generatingRecap", {
          defaultValue: "Generating title and summary…",
        })}
      </div>
    );
  }
  const summary = entry.post_processed_text?.trim();
  if (entry.meeting?.summary !== "ready" || !summary) return null;

  return (
    <section
      aria-label={t("workspace.home.summary")}
      className="panel group relative px-5 pt-[17px] pb-[18px] max-sm:p-3.5"
    >
      <div className="flex min-h-7 flex-wrap items-center gap-[7px] text-[16px] leading-[22px] font-medium tracking-[-0.015em]">
        <MeetingTitle id={entry.id} title={entry.title} />
        <span className="text-[13px] leading-5 font-normal tracking-normal whitespace-nowrap text-mid-gray tabular-nums">
          {entry.title && "- "}
          <time>{formatDateTime(String(entry.timestamp), i18n.language)}</time>
        </span>
      </div>
      <p className="mt-[9px] text-sm leading-[22px] text-(--soft-text) wrap-anywhere select-text">
        {summary}
      </p>
    </section>
  );
};

function LabeledTranscript({ turns }: { turns: RawTranscriptTurn[] }) {
  const groups = Math.ceil(turns.length / TURN_GROUP_SIZE);
  const [showRemaining, setShowRemaining] = useState(false);
  useEffect(() => {
    if (groups <= 1 || showRemaining) return;
    // Give WebKit a frame for the player before it lays out the rest.
    const frame = requestAnimationFrame(() => {
      React.startTransition(() => setShowRemaining(true));
    });
    return () => cancelAnimationFrame(frame);
  }, [groups, showRemaining]);

  const renderTurn = (turn: RawTranscriptTurn, index: number) => (
    <article
      key={`${turn.speaker}-${index}`}
      className="grid grid-cols-[4.25rem_minmax(0,1fr)] items-start gap-3 max-sm:grid-cols-1 max-sm:gap-2"
    >
      <span
        className={`inline-grid min-h-7 place-items-center justify-self-start rounded-full border px-3 text-xs font-semibold ${
          turn.speaker === "Me"
            ? "border-logo-primary/25 bg-logo-primary/12 text-logo-primary"
            : "border-white/10 bg-white/[0.045] text-text/68"
        }`}
      >
        {turn.speaker}
      </span>
      <p className="whitespace-pre-wrap text-sm leading-7 text-text/72">
        {turn.text}
      </p>
    </article>
  );
  if (groups <= 1) {
    return <div className="grid gap-4">{turns.map(renderTurn)}</div>;
  }

  // An older recording may have speaker labels without any timestamps.
  // Leave every phrase searchable and defer layout of offscreen groups.
  return (
    <div className="grid gap-4">
      {Array.from({ length: showRemaining ? groups : 1 }, (_, i) => {
        const start = i * TURN_GROUP_SIZE;
        const group = turns.slice(start, start + TURN_GROUP_SIZE);
        return (
          <div
            key={i}
            className="grid gap-4"
            style={{
              contentVisibility: "auto",
              // One 28px line per speaker, with 16px between rows.
              containIntrinsicBlockSize: `auto ${group.length * 44 - 16}px`,
            }}
          >
            {group.map(renderTurn)}
          </div>
        );
      })}
    </div>
  );
}

// Live speech arrives as a complete snapshot. Keep earlier paragraphs in
// stable blocks so a new phrase only needs layout in the last block.
const LiveTranscript = React.memo(function LiveTranscript({
  text,
}: {
  text: string;
}) {
  const blocks = [];
  let start = 0;
  while (start < text.length) {
    // Split only between paragraphs, keeping the original blank line.
    const gap = text.indexOf("\n\n", start + 1600);
    const end = gap < 0 ? text.length : gap + 2;
    blocks.push(
      <span className="block" key={start}>
        {text.slice(start, end)}
      </span>,
    );
    start = end;
  }
  return blocks;
});

const MeetingDetail: React.FC<{
  playback: MeetingPlayback | null;
  progress: React.ReactNode;
  rawTranscript: string;
  message: string;
}> = ({ rawTranscript, playback, progress, message }) => {
  const { t } = useTranslation();
  // Without playback we only need to know if the live text exceeds one group.
  const limit = playback ? Infinity : TURN_GROUP_SIZE + 1;
  const labeledTranscriptTurns = useMemo(
    () => parseLabeledRawTranscript(rawTranscript, limit),
    [rawTranscript, limit],
  );
  const videoPath = playback?.video_path;
  const copyLabel = rawTranscript
    ? meetingCopyLabel(t, !!videoPath)
    : t("workspace.home.copyVideoPath", { defaultValue: "Copy video path" });

  const copyText = rawTranscript
    ? meetingCopyText(rawTranscript, videoPath)
    : videoPath;

  return (
    <section
      aria-labelledby="raw-transcript-title"
      className="panel flex min-h-0 flex-col overflow-hidden"
    >
      <div className="flex items-center justify-between gap-4 border-b border-white/8 px-5 py-4">
        <div className="space-y-1">
          <h2
            id="raw-transcript-title"
            className="text-base font-semibold text-text"
          >
            {rawTranscript
              ? t("settings.fileTranscription.transcriptLabel", {
                  defaultValue: "Transcript",
                })
              : t("settings.history.meetingRecording", {
                  defaultValue: "Recording",
                })}
          </h2>
        </div>
        {copyText && <MeetingCopyButton text={copyText} label={copyLabel} />}
      </div>
      {progress}
      {message && (
        <p role="status" className="px-5 py-3 text-sm text-mid-gray">
          {message}
        </p>
      )}
      <MeetingPlayer
        key={playback ? "media" : "text"}
        playback={playback}
        saved={rawTranscript ? labeledTranscriptTurns : null}
      >
        {rawTranscript && (
          <div className="overflow-auto p-5">
            {labeledTranscriptTurns.length > 0 &&
            (playback || labeledTranscriptTurns.length <= TURN_GROUP_SIZE) ? (
              <LabeledTranscript turns={labeledTranscriptTurns} />
            ) : (
              <p className="whitespace-pre-wrap text-sm leading-7 text-text/72">
                {labeledTranscriptTurns.length ? (
                  <LiveTranscript text={rawTranscript} />
                ) : (
                  rawTranscript
                )}
              </p>
            )}
          </div>
        )}
      </MeetingPlayer>
    </section>
  );
};

type MeetingContentProps =
  | {
      sessionState: SessionWindowState;
      preview?: never;
      onMissing?: never;
    }
  | {
      preview: HistoryPreview;
      onMissing: () => void;
      sessionState?: never;
    };

export const MeetingContent = ({
  sessionState,
  preview,
  onMissing,
}: MeetingContentProps) => {
  const { t } = useTranslation();
  const complete = !!preview || sessionState?.stage === "complete";
  const historyEntryId = preview?.id ?? sessionState?.historyEntryId;
  const saved = useSavedMeeting(
    complete ? historyEntryId : null,
    preview?.file_name,
  );
  const entry = saved?.entry;
  useEffect(() => {
    if (saved && !entry && !saved.failed) onMissing?.();
  }, [saved, entry, onMissing]);
  const rawTranscript =
    (entry?.transcription_text ?? sessionState?.rawTranscriptText)?.trim() ??
    "";
  const message =
    rawTranscript || saved?.playback || entry?.meeting?.transcript === "pending"
      ? ""
      : saved?.failed
        ? t("settings.history.loadFailed", {
            defaultValue: "Could not load history.",
          })
        : preview && !entry
          ? t("settings.history.loading")
          : complete && sessionState?.title !== "Recording interrupted"
            ? t("workspace.home.noTranscript", {
                defaultValue: "No transcript was captured for this session.",
              })
            : (sessionState?.subtitle ?? "");
  return (
    <>
      {entry && <MeetingRecap key={entry.id} entry={entry} />}
      <MeetingDetail
        key={`transcript-${historyEntryId}`}
        playback={saved?.playback ?? null}
        progress={
          saved?.failed && entry ? (
            <span role="status" className="text-sm text-amber-200">
              {t("settings.history.refreshFailed", {
                defaultValue:
                  "Could not refresh recording details. Showing the last saved version.",
              })}
            </span>
          ) : (
            entry?.meeting && <MeetingProgress status={entry.meeting} />
          )
        }
        rawTranscript={rawTranscript}
        message={message}
      />
    </>
  );
};

export const HomeWorkspace: React.FC<HomeWorkspaceProps> = ({
  sessionState,
  sessionClock,
}) => {
  const { t } = useTranslation();
  const [sessionAction, setSessionAction] = useState<SessionActionState>({
    observedState: sessionState,
    pending: null,
  });
  const [screen, setScreen] = useState<ScreenChoice | null>(null);
  const { recordingStartedAt, recordingStoppedAt, clockNow } = sessionClock;
  const live = isLiveSession(sessionState.stage);
  const recording = sessionState.stage === "active";
  const complete = sessionState.stage === "complete";
  // A committed WAV is playable while Stop still owns the speech workers.
  const processing =
    isSessionProcessing(sessionState.stage) ||
    sessionState.finishingOperationId != null;

  const elapsedMs = recordingStartedAt
    ? Math.max(0, (recordingStoppedAt ?? clockNow) - recordingStartedAt)
    : 0;
  const elapsedLabel = formatElapsedTime(elapsedMs);
  const feed = useMeetingFeed(recording);
  const pendingAction =
    sessionState === sessionAction.observedState ? sessionAction.pending : null;
  const isStarting = pendingAction === "start";
  const isStopping = pendingAction === "stop";

  // A shortcut can start an audio-only meeting while a screen is selected.
  useEffect(() => {
    if (live) {
      setScreen(null);
    }
  }, [live]);

  const handleStartSession = useCallback(async () => {
    if (live || processing || isStarting) {
      return;
    }

    setSessionAction({
      observedState: sessionState,
      pending: "start",
    });
    try {
      setScreen(null);
      const result = await commands.startFullSystemAudioSession(
        screen?.id ?? null,
      );
      if (result.status === "error") {
        setSessionAction((current) => ({ ...current, pending: null }));
        toast.error(
          t("workspace.home.startFailed", {
            defaultValue: "Could not start the session",
          }),
          {
            description: result.error,
          },
        );
      }
    } catch (error) {
      setSessionAction((current) => ({ ...current, pending: null }));
      toast.error(
        t("workspace.home.startFailed", {
          defaultValue: "Could not start the session",
        }),
        {
          description: error instanceof Error ? error.message : String(error),
        },
      );
    }
  }, [isStarting, live, processing, screen, sessionState, t]);

  const handleStopSession = useCallback(async () => {
    if (!live || isStopping) {
      return;
    }

    setSessionAction({
      observedState: sessionState,
      pending: "stop",
    });
    try {
      const result = await commands.stopFullSystemAudioSession();
      if (result.status === "error") {
        setSessionAction((current) => ({ ...current, pending: null }));
        toast.error(
          t("workspace.home.stopFailed", {
            defaultValue: "Could not stop the session",
          }),
          {
            description: result.error,
          },
        );
      }
    } catch (error) {
      setSessionAction((current) => ({ ...current, pending: null }));
      toast.error(
        t("workspace.home.stopFailed", {
          defaultValue: "Could not stop the session",
        }),
        {
          description: error instanceof Error ? error.message : String(error),
        },
      );
    }
  }, [isStopping, live, sessionState, t]);

  return (
    <div
      data-testid="home-workspace"
      className={`mx-auto flex w-full max-w-5xl flex-col gap-5 ${complete ? "-mt-[16px]" : ""}`}
    >
      {platform() === "macos" && Number.parseInt(version(), 10) >= 15 && (
        <MeetingScreen
          key={live ? "live" : "ready"}
          choice={screen}
          onChange={setScreen}
          locked={live || isStarting}
          capturing={
            recording &&
            (feed?.screen === "recording" || feed?.screen === "starting")
          }
        />
      )}
      <RecordingControls
        complete={complete}
        elapsedLabel={
          recordingStartedAt !== null || recording ? elapsedLabel : ""
        }
        progressLabel={complete ? "" : sessionState.progressLabel.trim()}
        recording={recording}
        processing={processing}
        pending={pendingAction}
        onStartSession={handleStartSession}
        onStopSession={handleStopSession}
      />
      {recording && feed && <MeetingFeedControls feed={feed} />}
      {(complete ||
        (live && (!recording || sessionState.rawTranscriptText?.trim()))) && (
        <MeetingContent sessionState={sessionState} />
      )}
    </div>
  );
};
