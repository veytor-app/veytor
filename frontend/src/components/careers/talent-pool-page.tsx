import { useState } from "react";

import { keepPreviousData, useQuery } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { isApiError } from "@/lib/api-client";
import {
  type ApplicationReceipt,
  type FormLocale,
  submitToTalentPool,
  type TalentPoolForm as TalentPoolFormData,
  talentPoolFormQueryOptions,
} from "@/lib/fast-apply";
import { talentPoolInput } from "@/lib/talent-pool-form";

import { ApplyReceipt } from "./apply-receipt";
import { TalentPoolForm } from "./talent-pool-form";

export function TalentPoolPage({
  organizationSlug,
  careerSiteSlug,
}: {
  organizationSlug: string;
  careerSiteSlug: string;
}) {
  const { t, i18n } = useTranslation();
  const locale: FormLocale = i18n.resolvedLanguage === "pt-BR" ? "pt-BR" : "en-US";
  // Changing the language keeps what is typed while the other locale's notices load.
  const query = useQuery({
    ...talentPoolFormQueryOptions(organizationSlug, careerSiteSlug, locale),
    placeholderData: keepPreviousData,
  });
  const [receipt, setReceipt] = useState<ApplicationReceipt | null>(null);
  // The last form that loaded stays on screen when another language's form fails to load.
  const [loaded, setLoaded] = useState<{ form: TalentPoolFormData; locale: FormLocale } | null>(null);
  const fresh = query.isPlaceholderData ? undefined : query.data;
  if (fresh && (loaded?.form !== fresh || loaded.locale !== locale)) setLoaded({ form: fresh, locale });
  const shown = fresh ? { form: fresh, locale } : loaded;

  if (receipt) {
    return (
      <ApplyReceipt
        organizationSlug={organizationSlug}
        organizationName={shown?.form.privacy.controller.display_name ?? ""}
        receipt={receipt}
        copy="jobs.poolForm.receipt"
      />
    );
  }
  // A site that stopped offering the pool answers 404 in every language, so no retry can bring its form.
  const gone = !fresh && isApiError(query.error) && query.error.status === 404;
  if (shown && !gone) {
    return (
      <TalentPoolForm
        siteHref={`/careers/${encodeURIComponent(organizationSlug)}/${encodeURIComponent(careerSiteSlug)}`}
        locale={locale}
        textLocale={shown.locale}
        form={shown.form}
        stale={!fresh}
        loadError={
          query.isError && !fresh ? (
            <QueryError
              error={query.error}
              testId="pool-language-error"
              message={t("jobs.fastApply.languageFailed")}
              retryLabel={t("jobs.retry")}
              onRetry={() => void query.refetch()}
            />
          ) : null
        }
        submit={(fields, resume) =>
          submitToTalentPool(organizationSlug, careerSiteSlug, talentPoolInput(fields, shown.form, locale), resume)
        }
        reload={() => query.refetch()}
        onSent={setReceipt}
      />
    );
  }
  if (query.isPending) return <QueryLoading testId="pool-loading" label={t("jobs.poolForm.loading")} />;
  if (gone) {
    return (
      <div className="bg-card grid gap-2 shadow-card rounded-xl border p-5" data-testid="pool-not-found">
        <h1 className="font-display text-2xl font-semibold">{t("jobs.careers.notFoundTitle")}</h1>
        <p className="text-muted-foreground">{t("jobs.careers.notFoundDescription")}</p>
      </div>
    );
  }
  return (
    <QueryError
      error={query.error}
      testId="pool-load-error"
      message={t("jobs.poolForm.loadFailed")}
      retryLabel={t("jobs.retry")}
      onRetry={() => void query.refetch()}
    />
  );
}
