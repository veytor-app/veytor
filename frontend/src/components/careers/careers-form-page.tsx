import type { ReactNode } from "react";

import type { UseQueryResult } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { CareersChrome } from "@/components/jobs/careers-pages";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { isApiError } from "@/lib/api-client";
import { useHasChosenLocale } from "@/lib/content-language";

import { CareersLanguage } from "./careers-language";

type FormPage = {
  /** The read of the job or the site the form belongs to, which names its language. */
  content: UseQueryResult<{ language: string }>;
  testId: "apply" | "pool";
  copy: "jobs.fastApply" | "jobs.poolForm";
};

/**
 * A public form in its content's language. The form is mounted, and so requested, only once that
 * language is known: from the content, or from the visitor's own choice.
 */
export function CareersFormPage({ children, ...page }: FormPage & { children: ReactNode }) {
  const chosen = useHasChosenLocale();
  const language = page.content.data?.language;
  return (
    <CareersLanguage language={language}>
      <CareersChrome>{chosen || language ? children : <ContentStatus {...page} />}</CareersChrome>
    </CareersLanguage>
  );
}

function ContentStatus({ content, testId, copy }: FormPage) {
  const { t } = useTranslation();
  if (content.isPending) return <QueryLoading testId={`${testId}-loading`} label={t(`${copy}.loading`)} />;
  if (isApiError(content.error) && content.error.status === 404) return <FormNotFound testId={testId} />;
  return (
    <QueryError
      error={content.error}
      testId={`${testId}-load-error`}
      message={t(`${copy}.loadFailed`)}
      retryLabel={t("jobs.retry")}
      onRetry={() => void content.refetch()}
    />
  );
}

export function FormNotFound({ testId }: { testId: FormPage["testId"] }) {
  const { t } = useTranslation();
  return (
    <div className="bg-card grid gap-2 shadow-card rounded-xl border p-5" data-testid={`${testId}-not-found`}>
      <h1 className="font-display text-2xl font-semibold">{t("jobs.careers.notFoundTitle")}</h1>
      <p className="text-muted-foreground">{t("jobs.careers.notFoundDescription")}</p>
    </div>
  );
}
