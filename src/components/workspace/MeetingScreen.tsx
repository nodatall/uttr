import React, { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Monitor } from "lucide-react";
import { toast } from "sonner";
import { commands, type MeetingDisplay } from "@/bindings";
import { Button } from "@/components/ui/Button";
import { SettingsGroup } from "@/components/ui/SettingsGroup";

// Only keep a name and id after the dialog closes. Previews can contain private content.
export type ScreenChoice = Pick<MeetingDisplay, "id" | "name"> & {
  multiple: boolean;
};

interface MeetingScreenProps {
  choice: ScreenChoice | null;
  onChange: (choice: ScreenChoice | null) => void;
}

const outline = (id: number | null, close = false) => {
  void commands.setMeetingDisplayOutline(id, close).catch(() => {});
};

export const MeetingScreen: React.FC<MeetingScreenProps> = ({
  choice,
  onChange,
}) => {
  const { t } = useTranslation();
  const dialog = useRef<HTMLDialogElement>(null);
  const request = useRef(0);
  const [displays, setDisplays] = useState<MeetingDisplay[]>([]);
  const [candidate, setCandidate] = useState<number | null>(null);
  const [highlight, setHighlight] = useState<number | null>(null);
  const selected = displays.find(({ id }) => id === candidate);

  function identify(id: number | null) {
    if (!dialog.current?.open) return;
    setHighlight(id);
    outline(id);
  }

  useEffect(() => {
    const picker = dialog.current!;
    const hide = () => {
      if (picker.open) identify(null);
    };
    window.addEventListener("blur", hide);
    return () => {
      window.removeEventListener("blur", hide);
      request.current++;
      if (picker.open) outline(null, true);
    };
  }, []);

  function dismiss() {
    request.current++;
    dialog.current?.close();
    outline(null, true);
    setDisplays([]);
    setHighlight(null);
  }

  function select({ id, name }: MeetingDisplay, multiple: boolean) {
    dismiss();
    onChange({ id, name, multiple });
  }

  async function choose() {
    const current = ++request.current;
    setCandidate(choice?.id ?? null);
    dialog.current?.showModal();
    try {
      const result = await commands.getMeetingDisplays();
      if (request.current !== current) return;
      if (result.status === "error") throw new Error(result.error);
      if (result.data.length === 1 && !choice) {
        select(result.data[0], false);
      } else {
        setDisplays(result.data);
      }
    } catch (error) {
      if (request.current !== current) return;
      dismiss();
      toast.error(error instanceof Error ? error.message : String(error));
    }
  }

  return (
    <>
      <SettingsGroup>
        <div className="flex min-h-14 items-center justify-between gap-3 px-4 py-3">
          <div className="min-w-0">
            <label
              htmlFor="meeting-screen"
              className="cursor-pointer font-medium text-text/92"
            >
              {t("workspace.home.recordScreen", {
                defaultValue: "Record screen",
              })}
            </label>
            {choice && (
              <p className="mt-1 truncate text-sm text-text/58">
                {choice.name}
              </p>
            )}
          </div>
          <div className="flex shrink-0 items-center gap-3">
            {choice?.multiple && (
              <Button
                variant="secondary"
                aria-haspopup="dialog"
                onClick={choose}
              >
                {t("workspace.home.changeScreen", { defaultValue: "Change…" })}
              </Button>
            )}
            <input
              id="meeting-screen"
              type="checkbox"
              role="switch"
              checked={!!choice}
              onChange={() => (choice ? onChange(null) : void choose())}
              className="relative h-6 w-11 cursor-pointer appearance-none rounded-full bg-white/[0.09] transition-colors after:absolute after:start-[2px] after:top-[2px] after:h-5 after:w-5 after:rounded-full after:bg-white after:transition-transform checked:bg-background-ui checked:after:translate-x-full focus-visible:ring-4 focus-visible:ring-logo-primary/25"
            />
          </div>
        </div>
      </SettingsGroup>
      <dialog
        ref={dialog}
        aria-labelledby="choose-monitor"
        aria-describedby="monitor-help"
        onCancel={(event) => {
          event.preventDefault();
          dismiss();
        }}
        className="m-auto max-h-[calc(100dvh-32px)] w-[min(760px,calc(100vw-32px))] rounded-[18px] border border-white/12 bg-[#131a23] p-5 text-text backdrop:bg-black/55"
      >
        <h2 id="choose-monitor" className="text-xl font-semibold">
          {t("workspace.home.chooseMonitor", {
            defaultValue: "Choose a monitor",
          })}
        </h2>
        <p
          id="monitor-help"
          className="mt-1 text-sm text-text/60"
          role="status"
        >
          {displays.length === 0
            ? t("workspace.home.findMonitors", {
                defaultValue: "Finding monitors…",
              })
            : t("workspace.home.monitorHelp", {
                defaultValue:
                  "Hover over a preview to outline that monitor in green.",
              })}
        </p>
        {displays.length > 0 && (
          <div className="mt-4 grid grid-cols-1 gap-3 min-[420px]:grid-cols-2 min-[640px]:grid-cols-3">
            {displays.map(({ id, name, thumbnail }) => (
              <label
                key={id}
                onMouseEnter={() => identify(id)}
                onMouseLeave={() => identify(null)}
                className="grid min-w-0 cursor-pointer gap-2 rounded-xl border border-white/8 bg-white/[0.025] p-2 has-checked:border-logo-primary/50 has-checked:bg-logo-primary/7"
              >
                <span
                  className={`grid aspect-[16/10] place-items-center overflow-hidden rounded-lg border border-white/12 bg-black/30 ${highlight === id ? "outline-2 outline-offset-2 outline-logo-primary" : ""}`}
                >
                  {thumbnail ? (
                    <img
                      className="h-full w-full object-contain"
                      src={`data:image/jpeg;base64,${thumbnail}`}
                      alt=""
                    />
                  ) : (
                    <Monitor aria-hidden className="text-text/50" />
                  )}
                </span>
                <span className="flex items-center gap-2 text-sm">
                  <input
                    type="radio"
                    name="meeting-monitor"
                    value={id}
                    checked={candidate === id}
                    onChange={() => setCandidate(id)}
                    onFocus={() => identify(id)}
                    onBlur={() => identify(null)}
                    className="accent-background-ui"
                  />
                  <span className="break-words">{name}</span>
                </span>
              </label>
            ))}
          </div>
        )}
        <div className="mt-4 flex justify-end gap-2">
          <Button variant="secondary" onClick={dismiss}>
            {t("common.cancel", { defaultValue: "Cancel" })}
          </Button>
          <Button
            variant="primary-soft"
            disabled={!selected}
            onClick={() => selected && select(selected, displays.length > 1)}
          >
            {t("workspace.home.selectMonitor", {
              defaultValue: "Select monitor",
            })}
          </Button>
        </div>
      </dialog>
    </>
  );
};
