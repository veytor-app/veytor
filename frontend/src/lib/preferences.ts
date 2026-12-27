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
  locale: "veytor.locale",
  theme: "veytor.theme",
  sidebar: "veytor.sidebar",
  /** The organization slug of the last successful sign-in on this device (ADR 0003 §2). */
  organization: "veytor.organization",
  /** Prefix of each user's active business unit: `veytor.activeBusinessUnit.<user ID>`. */
  activeBusinessUnit: "veytor.activeBusinessUnit",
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

/** The name 1.0.0 stored a preference under. */
function oldKey(key: string): string {
  return key.replace(/^veytor\./, "talvoro.");
}

/**
 * The stored value of `key`. A value still under its 1.0.0 name moves to `key` here, so the
 * update keeps every preference.
 */
export function readPreference(key: string): string | null {
  try {
    const storage = globalThis.localStorage;
    const value = storage?.getItem(key) ?? null;
    if (value !== null) return value;
    const old = storage?.getItem(oldKey(key)) ?? null;
    if (old !== null) movePreference(key, old);
    return old;
  } catch {
    return null;
  }
}

/** Removes the old entry only once the new one is stored: a refused write keeps the value. */
function movePreference(key: string, value: string): void {
  try {
    globalThis.localStorage.setItem(key, value);
    globalThis.localStorage.removeItem(oldKey(key));
  } catch {
    // The value stays under its old name and is read from there.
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
 * It falls back to the 1.0.0 names and leaves moving the values to `readPreference`.
 */
export const PREFERENCES_BOOT_SCRIPT = `(function(){try{var d=document.documentElement;var t=null;var l=null;function r(k,o){var v=localStorage.getItem(k);return v===null?localStorage.getItem(o):v}try{t=r(${JSON.stringify(STORAGE_KEYS.theme)},${JSON.stringify(oldKey(STORAGE_KEYS.theme))});l=r(${JSON.stringify(STORAGE_KEYS.locale)},${JSON.stringify(oldKey(STORAGE_KEYS.locale))})}catch(e){}if(${JSON.stringify(THEMES)}.indexOf(t)<0){t=window.matchMedia("(prefers-color-scheme: dark)").matches?"dark":"light"}d.classList.toggle("dark",t==="dark");d.style.colorScheme=t;if(${JSON.stringify(LOCALES)}.indexOf(l)>=0){d.lang=l}}catch(e){}})();`;
