import { useTranslation } from "react-i18next";

/**
 * Values from the API shown as they are: names, emails, dates. They are the candidate's or the
 * organization's data, not app copy, so the browser does not translate them and the E2E string
 * audit skips them.
 */
export const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;

/** Dates and IDs use tabular figures (`FRONTEND_GUIDELINES.md`). */
export const MONO_CLASSES = "text-xs tabular-nums";

/** A date in the app's locale, such as "Dec 2, 2026". */
export function useFormatDate(): (iso: string) => string {
  const { i18n } = useTranslation();
  const format = new Intl.DateTimeFormat(i18n.language, { dateStyle: "medium" });
  return (iso) => format.format(new Date(iso));
}

/** A date and time in the app's locale, for receipts, such as "Dec 2, 2026, 14:03 UTC". */
export function useFormatDateTime(): (iso: string) => string {
  const { i18n } = useTranslation();
  const format = new Intl.DateTimeFormat(i18n.language, { dateStyle: "medium", timeStyle: "long" });
  return (iso) => format.format(new Date(iso));
}
