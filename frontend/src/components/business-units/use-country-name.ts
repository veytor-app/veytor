import { useTranslation } from "react-i18next";

import { isTranslationKey } from "@/lib/i18n";

/**
 * A country's name in the active locale, from the locale bundles (spec §7.8: the API sends codes,
 * never names). `null` for a code the bundles do not name, so the caller shows the code instead.
 */
export function useCountryName(locale?: "en-US" | "pt-BR"): (code: string) => string | null {
  const { t, i18n } = useTranslation(undefined, { lng: locale });
  return (code) => {
    const key = `common.countries.${code}`;
    return isTranslationKey(i18n, key) ? t(key) : null;
  };
}
