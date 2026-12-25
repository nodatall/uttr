import React, { useCallback, useEffect, useRef, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { TriangleAlert, X } from "lucide-react";
import { commands, type BindingResponse } from "@/bindings";
import { useSettings } from "../../hooks/useSettings";
import { useOsType } from "../../hooks/useOsType";
import { formatKeyCombination } from "../../lib/utils/keyboard";
import { ResetButton } from "../ui/ResetButton";
import { SettingContainer } from "../ui/SettingContainer";
import { GlobalShortcutInput } from "./GlobalShortcutInput";
import { HandyKeysShortcutInput } from "./HandyKeysShortcutInput";

interface ShortcutInputProps {
  descriptionMode?: "inline" | "tooltip";
  grouped?: boolean;
  shortcutId: string;
  disabled?: boolean;
  variant?: "setting" | "inline";
  label?: string;
}

export interface CaptureProps {
  shortcutId: string;
  onFinish: (value?: string) => void;
  onError: (error: unknown) => void;
}

type Notice = {
  shortcut: string;
  kind: BindingResponse["kind"] | "capture" | "save";
  owner?: string;
};

const prefix = "settings.general.shortcut";
const controlId = (id: string) => `shortcut-${id}`;

export const ShortcutInput: React.FC<ShortcutInputProps> = ({
  shortcutId,
  descriptionMode,
  grouped,
  disabled = false,
  variant = "setting",
  label,
}) => {
  const { t } = useTranslation();
  const os = useOsType();
  const { getSetting, isLoading, updateBinding, isUpdating } = useSettings();
  const bindings = getSetting("bindings");
  const binding = bindings?.[shortcutId];
  const handy = getSetting("keyboard_implementation") === "handy_keys";
  const [notice, setNotice] = useState<Notice | null>(null);
  const [editing, setEditing] = useState(false);
  const controls = useRef<HTMLDivElement>(null);
  const busy = isUpdating(`binding_${shortcutId}`);
  const defaultKey = binding?.default_binding;
  const save = useCallback(
    async (value?: string) => {
      setNotice(null);
      try {
        const response = await updateBinding(shortcutId, value);
        if (response.kind === "saved" && !response.macos_conflict) return;
        const owner = response.kind === "conflict" ? response.owner : undefined;
        setNotice({
          kind: response.kind,
          owner,
          shortcut:
            response.kind === "saved"
              ? response.binding.current_binding
              : ((owner && getSetting("bindings")?.[owner]?.current_binding) ??
                value ??
                defaultKey ??
                ""),
        });
      } catch (error) {
        console.error("Could not save shortcut", error);
        setNotice({ kind: "save", shortcut: "" });
      }
    },
    [defaultKey, getSetting, shortcutId, updateBinding],
  );

  useEffect(() => {
    // The other shortcut can be changed directly, without following the link.
    if (
      notice?.owner &&
      bindings?.[notice.owner]?.current_binding !== notice.shortcut
    ) {
      setNotice(null);
    }
  }, [bindings, notice]);

  const finish = useCallback(
    (value?: string) => {
      setEditing(false);
      if (value) void save(value);
    },
    [save],
  );

  const captureError = useCallback((error: unknown) => {
    console.error("Could not capture shortcut", error);
    setEditing(false);
    setNotice({ kind: "capture", shortcut: "" });
  }, []);

  useEffect(() => {
    if (!editing) return;
    let active = true;
    let started = false;
    const stop = async () => {
      const result = handy
        ? await commands.stopHandyKeysRecording()
        : await commands.resumeBinding(shortcutId);
      if (result.status === "error") console.error(result.error);
    };
    const start = handy
      ? commands.startHandyKeysRecording(shortcutId)
      : commands.suspendBinding(shortcutId);
    void start
      .then((result) => {
        if (result.status === "error") {
          if (active) captureError(result.error);
          return;
        }
        // A click away can happen before the native listener finishes starting.
        started = true;
        if (!active) void stop().catch(console.error);
      })
      .catch((error) => {
        if (active) captureError(error);
      });
    const outside = (event: MouseEvent) => {
      if (!controls.current?.contains(event.target as Node)) finish();
    };
    const cancel = () => finish();
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        cancel();
      }
    };
    window.addEventListener("keydown", escape, true);
    window.addEventListener("click", outside, true);
    // HandyKeys also gets key events for shortcuts that take focus from Uttr.
    if (!handy) window.addEventListener("blur", cancel);
    return () => {
      active = false;
      window.removeEventListener("keydown", escape, true);
      window.removeEventListener("click", outside, true);
      window.removeEventListener("blur", cancel);
      if (started) void stop().catch(console.error);
    };
  }, [editing, finish, handy, shortcutId, captureError]);

  const start = () => {
    setNotice(null);
    setEditing(true);
  };

  const title = binding
    ? t(`${prefix}.bindings.${shortcutId}.name`, binding.name)
    : t(`${prefix}.title`);
  const owner = notice?.owner;
  const ownerName = owner
    ? t(`${prefix}.actions.${owner}`, bindings?.[owner]?.name ?? owner)
    : "";
  const shown = notice && formatKeyCombination(notice.shortcut, os);
  const canEditOwner = owner && shortcutId !== "cancel" && owner !== "cancel";
  const feedback = notice && (
    <div id={`warning-${shortcutId}`} role="alert" className="shortcut-warning">
      <TriangleAlert size={16} aria-hidden="true" />
      <div className="min-w-0 flex-1">
        <Trans
          i18nKey={`${prefix}.warnings.${notice.kind}`}
          values={{ shortcut: shown, owner: ownerName }}
          components={{
            keycap: <strong />,
            action: canEditOwner ? (
              <button
                type="button"
                onClick={() => {
                  const target = document.getElementById(controlId(owner));
                  if (!target) return;
                  setNotice(null);
                  target.scrollIntoView({ block: "nearest" });
                  target.click();
                }}
              />
            ) : (
              <strong />
            ),
          }}
        />
      </div>
      <button
        type="button"
        aria-label={t(`${prefix}.dismiss`)}
        onClick={() => setNotice(null)}
      >
        <X size={16} aria-hidden="true" />
      </button>
    </div>
  );
  const Capture = handy ? HandyKeysShortcutInput : GlobalShortcutInput;
  const content =
    !binding || isLoading ? (
      <div className="text-sm text-mid-gray">
        {t(`${prefix}.${isLoading ? "loading" : "none"}`)}
      </div>
    ) : (
      <div ref={controls} className="flex items-center space-x-1">
        {editing ? (
          <Capture
            shortcutId={shortcutId}
            onFinish={finish}
            onError={captureError}
          />
        ) : (
          <button
            type="button"
            id={controlId(shortcutId)}
            aria-describedby={notice ? `warning-${shortcutId}` : undefined}
            className={`rounded-md border px-2 py-1 text-sm font-semibold ${
              disabled
                ? "cursor-not-allowed border-mid-gray/40 bg-mid-gray/5 text-text/40"
                : "cursor-pointer border-(--rule) bg-(--control) hover:border-logo-primary hover:bg-logo-primary/10"
            }`}
            disabled={disabled || busy}
            onClick={start}
          >
            {formatKeyCombination(binding.current_binding, os)}
          </button>
        )}
        <ResetButton
          ariaLabel={t(`${prefix}.reset`, { name: title })}
          onClick={() => void save()}
          disabled={disabled || busy || editing}
        />
      </div>
    );
  if (variant === "inline") {
    return (
      <div className="flex w-full flex-wrap items-center justify-between gap-3 rounded-xl border border-transparent bg-(--surface) p-3">
        <div className="text-sm font-medium text-text/88">{label ?? title}</div>
        {content}
        {feedback}
      </div>
    );
  }
  return (
    <SettingContainer
      title={title}
      description={t(
        `${prefix}.bindings.${shortcutId}.description`,
        binding?.description ?? "",
      )}
      descriptionMode={descriptionMode}
      grouped={grouped}
      disabled={disabled}
      feedback={feedback}
    >
      {content}
    </SettingContainer>
  );
};
