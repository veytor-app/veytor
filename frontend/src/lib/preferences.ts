/**
 * Browser-persisted UI preferences: locale, theme, sidebar state, the last organization signed in to,
 * and each user's active business unit.
 * Every read and write tolerates a missing or blocked `localStorage`.
 */

export const LOCALES = ["en-US", "pt-BR"] as const;
export type Locale = (typeof LOCALES)[number];
export const DEFAULT_LOCALE: Locale = "en-US";

export const THEMES = ["light", "dark"] as const;
export type Theme = (typeof THEMES)[number];

export const STORAGE_KEYS = {
  locale: "talvoro.locale",
  theme: "talvoro.theme",
  sidebar: "talvoro.sidebar",
  /** The organization slug of the last successful sign-in on this device (ADR 0003 §2). */
  organization: "talvoro.organization",
  /** Prefix of each user's active business unit: `talvoro.activeBusinessUnit.<user ID>`. */
  activeBusinessUnit: "talvoro.activeBusinessUnit",
  /** Prefix of the Overview setup dismissal: `talvoro.overviewSetup.<org slug>.<unit ID>`. */
  overviewSetup: "talvoro.overviewSetup",
} as const;

export function isLocale(value: unknown): value is Locale {
  return typeof value === "string" && (LOCALES as readonly string[]).includes(value);
}

export function isTheme(value: unknown): value is Theme {
  return typeof value === "string" && (THEMES as readonly string[]).includes(value);
}

/** A first visit always shows `en-US`; the browser language is not detected (i18n rule 2). */
export function resolveLocale(stored: string | null): Locale {
  return isLocale(stored) ? stored : DEFAULT_LOCALE;
}

/** A first visit follows `prefers-color-scheme` (theming rule 3). */
export function resolveTheme(stored: string | null, prefersDark: boolean): Theme {
  if (isTheme(stored)) {
    return stored;
  }
  return prefersDark ? "dark" : "light";
}

export function readPreference(key: string): string | null {
  try {
    return globalThis.localStorage?.getItem(key) ?? null;
  } catch {
    return null;
  }
}

export function writePreference(key: string, value: string): void {
  try {
    globalThis.localStorage?.setItem(key, value);
  } catch {
    // Storage can be disabled (private mode, policy). The preference then lasts for this page only.
  }
}

/**
 * Inline script for `<head>`. It runs before the first paint, before any bundle loads, and
 * applies the stored theme and locale to `<html>` so a reload never flashes the wrong theme.
 */
export const PREFERENCES_BOOT_SCRIPT = `(function(){try{var d=document.documentElement;var t=null;var l=null;try{t=localStorage.getItem(${JSON.stringify(STORAGE_KEYS.theme)});l=localStorage.getItem(${JSON.stringify(STORAGE_KEYS.locale)})}catch(e){}if(${JSON.stringify(THEMES)}.indexOf(t)<0){t=window.matchMedia("(prefers-color-scheme: dark)").matches?"dark":"light"}d.classList.toggle("dark",t==="dark");d.style.colorScheme=t;if(${JSON.stringify(LOCALES)}.indexOf(l)>=0){d.lang=l}}catch(e){}})();`;
