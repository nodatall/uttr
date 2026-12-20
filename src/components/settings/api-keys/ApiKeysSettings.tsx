import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/Button";
import { CodexToggle } from "../CodexToggle";
import { Input } from "@/components/ui/Input";
import { useSettings } from "@/hooks/useSettings";
import { openUrl } from "@tauri-apps/plugin-opener";
import { toast } from "sonner";

const providers = [
  {
    id: "groq",
    name: "Groq Cloud",
    providerName: "Groq",
    keysUrl: "https://console.groq.com/keys",
  },
  {
    id: "openai",
    name: "OpenAI",
    providerName: "OpenAI",
    keysUrl: "https://platform.openai.com/api-keys",
  },
  {
    id: "elevenlabs",
    name: "ElevenLabs",
    providerName: "ElevenLabs",
    keysUrl: "https://elevenlabs.io/app/developers/api-keys",
  },
  {
    id: "soniox",
    name: "Soniox",
    providerName: "Soniox",
    keysUrl: "https://console.soniox.com/",
  },
] as const;

const surplus = {
  id: "surplus",
  name: "Surplus Intelligence",
  providerName: "Surplus Intelligence",
  keysUrl: "https://www.surplusintelligence.ai/app/buy/keys",
} as const;

const ProviderKeyField = ({
  id,
  name,
  providerName,
  keysUrl,
}: (typeof providers)[number] | typeof surplus) => {
  const { t } = useTranslation();
  const { postProcessApiKeyStatuses, updatePostProcessApiKey, isUpdating } =
    useSettings();
  const [draft, setDraft] = useState("");
  const saved = postProcessApiKeyStatuses[id] ?? false;
  const label = t(`settings.apiKeys.${id}.keyLabel`, {
    defaultValue: `${providerName} API key`,
  });
  const updating = isUpdating(`post_process_api_key:${id}`);

  const updateKey = async (value: string) => {
    try {
      await updatePostProcessApiKey(id, value);
      setDraft("");
    } catch (error) {
      toast.error(
        error instanceof Error
          ? error.message
          : t("settings.apiKeys.saveFailed", {
              defaultValue: "Unable to update API key.",
            }),
      );
    }
  };

  return (
    <section
      aria-labelledby={`title-${id}`}
      className="panel px-[18px] py-[15px] max-[420px]:px-3 max-[420px]:py-[13px]"
    >
      <h2 id={`title-${id}`} className="text-xs font-medium">
        {t(`settings.apiKeys.${id}.title`, {
          defaultValue: name,
        })}
      </h2>
      <button
        type="button"
        onClick={() => {
          void openUrl(keysUrl);
        }}
        className="mt-1 block text-start text-[12px] leading-[17px] text-(--soft-text) transition-colors hover:text-logo-primary wrap-anywhere"
      >
        {keysUrl}
      </button>

      <div className="provider-key-row">
        <Input
          id={`api-key-${id}`}
          aria-label={label}
          aria-description={saved ? t("settings.byok.secretStored") : undefined}
          autoComplete="off"
          type="password"
          value={saved ? "" : draft}
          onChange={(event) => setDraft(event.target.value)}
          placeholder={saved ? "••••••••••••••••" : label}
          readOnly={saved}
          disabled={updating}
          className="min-w-0 placeholder:text-mid-gray read-only:placeholder:text-text max-[420px]:px-2"
        />
        <Button
          variant="primary-soft"
          size="sm"
          onClick={() => void updateKey(saved ? "" : draft.trim())}
          disabled={updating || (!saved && !draft.trim())}
        >
          {saved
            ? t("settings.apiKeys.clear", { defaultValue: "Clear key" })
            : t("settings.apiKeys.save", { defaultValue: "Save key" })}
        </Button>
      </div>
    </section>
  );
};

export const ApiKeysSettings: React.FC = () => {
  const { t } = useTranslation();
  const { installAccess, refreshInstallAccess } = useSettings();
  useEffect(() => {
    if (installAccess === null) {
      void refreshInstallAccess();
    }
  }, [installAccess, refreshInstallAccess]);

  return (
    <div className="mx-auto grid w-full max-w-3xl gap-3.5">
      <h2 className="section-title">
        {t("settings.apiKeys.transcription", { defaultValue: "Transcription" })}
      </h2>
      {providers.map((provider) => (
        <ProviderKeyField key={provider.id} {...provider} />
      ))}
      <h2 className="section-title mt-2">
        {t("settings.apiKeys.languageModels", {
          defaultValue: "Language models",
        })}
      </h2>
      <ProviderKeyField {...surplus} />
      <section className="panel text-xs" aria-label="Codex CLI">
        <div className="settings-rows px-4 max-[420px]:px-[10px]">
          <CodexToggle />
        </div>
      </section>
    </div>
  );
};
