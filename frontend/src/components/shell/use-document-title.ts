import { useEffect } from "react";

import { useTranslation } from "react-i18next";

import type { PageMeta } from "./page-meta";

/** Keeps `document.title` as `<page heading> · Veytor` in the active locale (AC-G8). */
export function useDocumentTitle(page: PageMeta): void {
  const { t } = useTranslation();
  const title = t("common.titleTemplate", { page: t(page.titleKey) });

  useEffect(() => {
    document.title = title;
  }, [title]);
}
