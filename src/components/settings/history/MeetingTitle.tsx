import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Pencil } from "lucide-react";
import { toast } from "sonner";
import { commands } from "@/bindings";

export const MeetingTitle = ({ id, title }: { id: number; title: string }) => {
  const { t } = useTranslation();
  const [editing, setEditing] = useState(false);
  const [saving, setSaving] = useState(false);
  const label = t("workspace.home.meetingTitle");

  const save = async (value: string) => {
    setEditing(false);
    const next = value.trim();
    if (next === title) return;
    setSaving(true);
    try {
      const result = await commands.renameMeeting(id, next);
      if (result.status === "error") throw result.error;
    } catch {
      toast.error(
        t("settings.history.renameError", {
          defaultValue: "Could not save recording title.",
        }),
      );
    } finally {
      setSaving(false);
    }
  };

  return editing ? (
    <input
      autoFocus
      type="text"
      aria-label={label}
      placeholder={label}
      defaultValue={title}
      onFocus={(event) => event.currentTarget.select()}
      onBlur={(event) => void save(event.currentTarget.value)}
      onKeyDown={(event) => {
        if (event.nativeEvent.isComposing) return;
        if (event.key === "Escape") {
          event.preventDefault();
          event.currentTarget.value = title;
          event.currentTarget.blur();
        } else if (event.key === "Enter") {
          event.preventDefault();
          event.currentTarget.blur();
        }
      }}
      className="-my-0.5 h-6 w-56 max-w-full min-w-0 border px-1 py-0.5"
    />
  ) : (
    <button
      type="button"
      data-meeting-title
      title={label}
      disabled={saving}
      onClick={() => setEditing(true)}
      className={
        title
          ? "min-w-0 cursor-text text-start wrap-anywhere hover:text-logo-primary"
          : "order-last opacity-0 group-hover:opacity-100 focus-visible:opacity-100"
      }
    >
      {title || (
        <Pencil aria-label={label} className="size-3.5 text-mid-gray" />
      )}
    </button>
  );
};
