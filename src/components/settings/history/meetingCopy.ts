import type { TFunction } from "i18next";

export function meetingCopyLabel(t: TFunction, hasVideo: boolean) {
  return hasVideo
    ? t("workspace.home.copyRawTranscriptWithVideoPath", {
        defaultValue: "Copy raw transcript and video path",
      })
    : t("workspace.home.copyRawTranscript", {
        defaultValue: "Copy raw transcript",
      });
}

export function meetingCopyText(
  rawTranscript: string,
  videoPath?: string | null,
) {
  const text = rawTranscript.trim();
  if (!text) throw new Error("Missing raw transcript");
  return videoPath ? `${text}\n\nVideo: ${videoPath}` : text;
}
