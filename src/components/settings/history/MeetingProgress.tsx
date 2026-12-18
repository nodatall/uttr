import { useTranslation } from "react-i18next";
import type { MeetingStatus } from "@/bindings";

export function MeetingProgress({ status }: { status?: MeetingStatus | null }) {
  const { t } = useTranslation();
  if (!status) return null;
  const warnings: string[] = [];
  const pending: string[] = [];
  const parts = [
    ["audio", "Saving audio", "Audio save failed.", "Audio save interrupted."],
    [
      "transcript",
      "Finishing transcript",
      "Transcription failed.",
      "Transcription interrupted.",
    ],
    ["summary", "Finishing summary", "Summary failed.", "Summary interrupted."],
    [
      "video",
      "Preparing video",
      "Video export failed.",
      "Video export interrupted.",
    ],
  ] as const;

  for (const [part, working, failed, interrupted] of parts) {
    const state = status[part];
    const key = `settings.history.progress.${part}.${state}`;
    if (state === "pending") pending.push(t(key, { defaultValue: working }));
    if (state === "failed" || state === "interrupted")
      warnings.push(
        t(key, { defaultValue: state === "failed" ? failed : interrupted }),
      );
  }
  if (status.audio === "unavailable" && status.video !== "ready")
    warnings.push(
      t("settings.history.audioUnavailable", {
        defaultValue: "Audio unavailable.",
      }),
    );
  if (!warnings.length && !pending.length) return null;
  if (status.audio === "ready") {
    if (warnings.length)
      warnings.push(
        t("settings.history.savedAudio", { defaultValue: "Audio saved." }),
      );
    else
      pending.unshift(
        t("settings.history.audioSaved", { defaultValue: "Audio saved" }),
      );
  }
  return (
    <span
      role="status"
      className={
        warnings.length ? "text-sm text-amber-200" : "text-sm text-text/65"
      }
    >
      {[warnings.join(" "), pending.join(" · ")].filter(Boolean).join(" ")}
    </span>
  );
}
