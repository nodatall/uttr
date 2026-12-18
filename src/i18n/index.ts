import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import { locale } from "@tauri-apps/plugin-os";
import { LANGUAGE_METADATA } from "./languages";
import enTranslation from "./locales/en/translation.json";
import { commands } from "@/bindings";
import {
  getLanguageDirection,
  updateDocumentDirection,
  updateDocumentLanguage,
} from "@/lib/utils/rtl";

// Auto-discover translation files without loading every locale into startup.
const localeModules = import.meta.glob<{ default: Record<string, unknown> }>([
  "./locales/*/translation.json",
  "!./locales/en/translation.json",
]);

const localeCodes = [
  "en",
  ...Object.keys(localeModules)
    .map((path) => path.match(/\.\/locales\/(.+)\/translation\.json/)?.[1])
    .filter((code): code is string => Boolean(code)),
];

// Build supported languages list from discovered locales + metadata
export const SUPPORTED_LANGUAGES = localeCodes
  .map((code) => {
    const meta = LANGUAGE_METADATA[code];
    if (!meta) {
      console.warn(`Missing metadata for locale "${code}" in languages.ts`);
      return { code, name: code, nativeName: code, priority: undefined };
    }
    return {
      code,
      name: meta.name,
      nativeName: meta.nativeName,
      priority: meta.priority,
    };
  })
  .sort((a, b) => {
    // Sort by priority first (lower = higher), then alphabetically
    if (a.priority !== undefined && b.priority !== undefined) {
      return a.priority - b.priority;
    }
    if (a.priority !== undefined) return -1;
    if (b.priority !== undefined) return 1;
    return a.name.localeCompare(b.name);
  });

export type SupportedLanguageCode = string;

// Check if a language code is supported
const getSupportedLanguage = (
  langCode: string | null | undefined,
): SupportedLanguageCode | null => {
  if (!langCode) return null;
  const normalizedCode = langCode.toLowerCase();
  const exactMatch = SUPPORTED_LANGUAGES.find(
    (lang) => lang.code.toLowerCase() === normalizedCode,
  );
  if (exactMatch) {
    return exactMatch.code;
  }

  const baseCode = langCode.split("-")[0].toLowerCase();
  const baseMatch = SUPPORTED_LANGUAGES.find(
    (lang) => lang.code.toLowerCase() === baseCode,
  );
  return baseMatch ? baseMatch.code : null;
};

// Initialize i18n with English as default
// Language will be synced from settings after init
i18n.use(initReactI18next).init({
  resources: {
    en: { translation: enTranslation },
  },
  lng: "en",
  fallbackLng: "en",
  interpolation: {
    escapeValue: false, // React already escapes values
  },
  react: {
    useSuspense: false, // Disable suspense for SSR compatibility
  },
});

const loadLanguageResource = async (langCode: SupportedLanguageCode) => {
  if (i18n.hasResourceBundle(langCode, "translation")) {
    return;
  }

  const loadLocale = localeModules[`./locales/${langCode}/translation.json`];
  if (!loadLocale) {
    return;
  }

  const module = await loadLocale();
  i18n.addResourceBundle(langCode, "translation", module.default, true, true);
};

export const changeAppLanguage = async (
  langCode: string | null | undefined,
): Promise<SupportedLanguageCode | null> => {
  const supported = getSupportedLanguage(langCode);
  if (!supported) {
    return null;
  }

  await loadLanguageResource(supported);
  if (supported !== i18n.language) {
    await i18n.changeLanguage(supported);
  }

  return supported;
};

// Sync language from app settings
export const syncLanguageFromSettings = async (language?: string) => {
  try {
    if (language) {
      await changeAppLanguage(language);
    } else {
      // Fall back to system locale detection if no saved preference
      const systemLocale = await locale();
      await changeAppLanguage(systemLocale);
    }
  } catch (e) {
    console.warn("Failed to sync language from settings:", e);
  }
};

// Panels run in separate webviews. Never fetch a full settings snapshot there.
export const syncPanelLanguage = () =>
  commands
    .getAppLanguage()
    .then(syncLanguageFromSettings)
    .catch(() => console.warn("Failed to read panel language"));

// Listen for language changes to update HTML dir and lang attributes
i18n.on("languageChanged", (lng) => {
  const dir = getLanguageDirection(lng);
  updateDocumentDirection(dir);
  updateDocumentLanguage(lng);
});

// Re-export RTL utilities for convenience
export { getLanguageDirection, isRTLLanguage } from "@/lib/utils/rtl";

export default i18n;
