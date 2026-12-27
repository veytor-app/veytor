import { useQuery } from "@tanstack/react-query";

import { I18nextProvider, useTranslation } from "react-i18next";

import { AuthCard } from "@/components/auth/auth-card";
import { AuthLayout } from "@/components/auth/auth-layout";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { useContentLanguage } from "@/lib/content-language";
import { useLinkToken } from "@/lib/link-token";
import { loadScreeningPage, type ScreeningPageView } from "@/lib/screening-page";

import { ScreeningDocument } from "./screening-document";

const PAGE = { titleKey: "screeningPage.title" } as const;

/**
 * `/screening/open#token=…` (screening spec §7.13): public, outside the app shell, read only. It
 * is written in the screening's language once that is known.
 */
export function CandidateScreeningPage() {
  const token = useLinkToken("/screening/open");
  const query = useQuery({
    // The token is no part of the key: it stays out of the cache.
    queryKey: ["screening-page"],
    queryFn: ({ signal }): Promise<ScreeningPageView> => loadScreeningPage(token, signal),
    staleTime: Number.POSITIVE_INFINITY,
    gcTime: 0,
    retry: false,
    // Offline, fail at once: the page then offers to try again.
    networkMode: "always",
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
  const view = query.data;
  const screeningI18n = useContentLanguage(view?.kind === "screening" ? view.screening.locale : undefined);

  const page = (
    <AuthLayout page={PAGE} standalone localeSwitcher={!screeningI18n}>
      <Content view={view} error={query.error} onRetry={() => void query.refetch()} />
    </AuthLayout>
  );
  return screeningI18n ? <I18nextProvider i18n={screeningI18n}>{page}</I18nextProvider> : page;
}

function Content({
  view,
  error,
  onRetry,
}: {
  view: ScreeningPageView | undefined;
  error: Error | null;
  onRetry: () => void;
}) {
  const { t } = useTranslation();
  if (!view) {
    return (
      <AuthCard
        testId="screening-page-loading"
        title={t("screeningPage.title")}
        description={t("screeningPage.loading")}
      >
        {error ? (
          <QueryError
            error={error}
            testId="screening-page-error"
            message={t("screeningPage.loadFailed")}
            retryLabel={t("screeningPage.retry")}
            onRetry={onRetry}
          />
        ) : (
          <QueryLoading testId="screening-page-spinner" label={t("screeningPage.loading")} />
        )}
      </AuthCard>
    );
  }
  if (view.kind === "invalid") {
    return (
      <AuthCard
        testId="screening-invalid"
        title={t("screeningPage.invalid.title")}
        description={t("screeningPage.invalid.body")}
      />
    );
  }
  return <ScreeningDocument screening={view.screening} />;
}
