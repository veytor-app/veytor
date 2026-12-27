import { useEffect, useMemo, useState } from "react";

import { useTranslation } from "react-i18next";

import { resolveLocale } from "@/lib/preferences";

/**
 * A translation instance for a page written in its content's language, such as an offer's or a
 * screening's, without changing the browser's stored locale; `null` until that language is known.
 * A later response without a language, such as a refusal, keeps the one already in use.
 */
export function useContentLanguage(contentLanguage: string | undefined) {
  const [language, setLanguage] = useState<string>();
  if (contentLanguage && contentLanguage !== language) setLanguage(contentLanguage);
  const { i18n } = useTranslation();
  const contentI18n = useMemo(
    () => (language ? i18n.cloneInstance({ lng: resolveLocale(language) }) : null),
    [i18n, language],
  );
  const appLanguage = i18n.language;

  useEffect(() => {
    if (!contentI18n) return;
    document.documentElement.lang = contentI18n.language;
    return () => {
      document.documentElement.lang = appLanguage;
    };
  }, [contentI18n, appLanguage]);

  return contentI18n;
}
