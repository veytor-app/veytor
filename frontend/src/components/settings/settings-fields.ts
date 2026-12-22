import { useTranslation } from "react-i18next";

import { isTranslationKey } from "@/lib/i18n";
import { FALLBACK_FIELD_ERROR_KEY } from "@/lib/server-errors";
export function useFormatDateTime(): (iso: string) => string {
  const { i18n } = useTranslation();
  const format = new Intl.DateTimeFormat(i18n.language, { dateStyle: "medium", timeStyle: "short" });
  return (iso) => format.format(new Date(iso));
}
/** The translated text of a field error: a key from the schema, the page, or a server error code. */
export function useErrorText(): (message: string | undefined) => string | undefined {
  const { t, i18n } = useTranslation();
  return (message) => {
    if (message === undefined) {
      return undefined;
    }
    return t(isTranslationKey(i18n, message) ? message : FALLBACK_FIELD_ERROR_KEY);
  };
}
