import type { ReactNode } from "react";

import { I18nextProvider, useTranslation } from "react-i18next";

import { useContentLanguage, useHasChosenLocale } from "@/lib/content-language";

/**
 * A public careers page in the language of its job or site, until the visitor chooses one. Nothing
 * is stored, and the app's own language stays in use while the content's is unknown. The language
 * menu inside shows the language of the page.
 */
export function CareersLanguage({ language, children }: { language: string | undefined; children: ReactNode }) {
  const chosen = useHasChosenLocale();
  const { i18n } = useTranslation();
  const contentI18n = useContentLanguage(chosen ? i18n.language : language);
  // Always a provider, so a change of language never remounts a form with what was typed into it.
  return <I18nextProvider i18n={contentI18n ?? i18n}>{children}</I18nextProvider>;
}
