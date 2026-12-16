import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { commands, type HistoryEntry, type MeetingPlayback } from "@/bindings";

interface SavedMeeting {
  id: number;
  entry: HistoryEntry | null;
  playback: MeetingPlayback | null;
  failed?: boolean;
}

export function useSavedMeeting(id?: number | null, fileName?: string) {
  const [result, setResult] = useState<SavedMeeting | null>(null);
  useEffect(() => {
    if (id == null) {
      setResult(null);
      return;
    }
    let active = true;
    let sequence = 0;
    const refresh = async () => {
      const token = ++sequence;
      try {
        const [detail, playback] = await Promise.all([
          commands.getHistoryEntry(id),
          commands.getMeetingPlayback(id).catch(() => undefined),
        ]);
        if (!active || token !== sequence) return;
        if (detail.status === "error") throw detail.error;
        const entry = detail.data;
        if (
          entry &&
          (entry.id !== id ||
            entry.recording_source !== "full_system_audio" ||
            (fileName && entry.file_name !== fileName))
        )
          return;
        setResult((current) => {
          // A failed media read during export must not tear down a working
          // player. A deleted row still invalidates everything immediately.
          const previous = current?.id === id ? current.playback : null;
          const hasMedia =
            entry?.meeting?.audio === "ready" ||
            entry?.meeting?.video === "ready";
          return {
            id,
            entry,
            playback: !entry
              ? null
              : playback === undefined || (!playback && hasMedia)
                ? previous
                : playback,
          };
        });
      } catch {
        if (!active || token !== sequence) return;
        setResult((current) =>
          current?.id === id && current.entry
            ? { ...current, failed: true }
            : { id, entry: null, playback: null, failed: true },
        );
      }
    };
    const unlisten = listen<number | null>("history-updated", ({ payload }) => {
      if (active && (payload == null || payload === id)) void refresh();
    });
    // Register before reading. Any change while the IPC read is in
    // flight then increments the sequence and supersedes the snapshot.
    const initialRead = () => {
      if (active && sequence === 0) void refresh();
    };
    void unlisten.then(initialRead, initialRead);
    return () => {
      active = false;
      void unlisten.then((stop) => stop()).catch(() => {});
    };
  }, [id, fileName]);
  return result?.id === id ? result : null;
}
