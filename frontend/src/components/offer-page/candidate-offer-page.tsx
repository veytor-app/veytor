import { useEffect, useMemo, useState } from "react";

import { useQuery, useQueryClient } from "@tanstack/react-query";

import { I18nextProvider, useTranslation } from "react-i18next";

import { AuthCard, AuthNotice } from "@/components/auth/auth-card";
import { AuthLayout } from "@/components/auth/auth-layout";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { isEmptyLinkToken, useLinkToken } from "@/lib/link-token";
import { type OfferPageView, offerPageApi, offerToken } from "@/lib/offer-page";
import { resolveLocale } from "@/lib/preferences";

import { OfferDocument } from "./offer-document";
import { PrivacyLink } from "./parts";

const QUERY_KEY = ["offer-page"] as const;
const PAGE = { titleKey: "offerPage.title" } as const;

function languageOf(view: OfferPageView | undefined): string | undefined {
  return view?.kind === "offer" || view?.kind === "expired" ? view.offer.language : undefined;
}

/**
 * `/offer/open#token=…` (offers spec §7.6, §9 S5): public, outside the app shell. It is written in
 * the offer's language once that is known, without changing the browser's stored locale.
 */
export function CandidateOfferPage() {
  const fromLink = useLinkToken("/offer/open");
  // Read on the first render, before the fragment is removed.
  const [token] = useState(() => {
    const broken = typeof window !== "undefined" && isEmptyLinkToken(window.location.hash);
    return offerToken(broken ? "" : fromLink);
  });
  const api = useMemo(() => offerPageApi(token ?? ""), [token]);
  const queryClient = useQueryClient();
  const query = useQuery({
    queryKey: QUERY_KEY,
    queryFn: async ({ signal }): Promise<OfferPageView> => (token ? api.load(signal) : { kind: "invalid" }),
    // Read on opening and when the page asks, never in the background under the candidate's hands.
    staleTime: Number.POSITIVE_INFINITY,
    gcTime: 0,
    retry: false,
    // Offline, fail at once: a paused read would leave a failed answer without its message.
    networkMode: "always",
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
  const view = query.data;
  // A refusal carries no language, so the page keeps the one it was already written in.
  const [language, setLanguage] = useState<string>();
  const viewLanguage = languageOf(view);
  if (viewLanguage && viewLanguage !== language) setLanguage(viewLanguage);
  const { i18n } = useTranslation();
  const offerI18n = useMemo(
    () => (language ? i18n.cloneInstance({ lng: resolveLocale(language) }) : null),
    [i18n, language],
  );
  const appLanguage = i18n.language;

  useEffect(() => {
    if (!offerI18n) return;
    document.documentElement.lang = offerI18n.language;
    return () => {
      document.documentElement.lang = appLanguage;
    };
  }, [offerI18n, appLanguage]);

  const page = (
    <AuthLayout page={PAGE} standalone localeSwitcher={!offerI18n}>
      <Content
        view={view}
        error={query.error}
        onRetry={() => void query.refetch()}
        api={api}
        reload={async () => {
          // `refetch` does not throw: a failed read is reported as no view.
          const result = await query.refetch();
          return result.isError ? null : (result.data ?? null);
        }}
        show={(next) => queryClient.setQueryData(QUERY_KEY, next)}
      />
    </AuthLayout>
  );
  return offerI18n ? <I18nextProvider i18n={offerI18n}>{page}</I18nextProvider> : page;
}

function Content({
  view,
  error,
  onRetry,
  api,
  reload,
  show,
}: {
  view: OfferPageView | undefined;
  error: Error | null;
  onRetry: () => void;
  api: ReturnType<typeof offerPageApi>;
  reload: () => Promise<OfferPageView | null>;
  show: (view: OfferPageView) => void;
}) {
  const { t } = useTranslation();
  if (!view) {
    return (
      <AuthCard testId="offer-page-loading" title={t("offerPage.title")} description={t("offerPage.loading")}>
        {error ? (
          <QueryError
            error={error}
            testId="offer-page-error"
            message={t("offerPage.loadFailed")}
            retryLabel={t("offerPage.retry")}
            onRetry={onRetry}
          />
        ) : (
          <QueryLoading testId="offer-page-spinner" label={t("offerPage.loading")} />
        )}
      </AuthCard>
    );
  }
  switch (view.kind) {
    case "invalid":
      return (
        <AuthCard
          testId="offer-invalid"
          title={t("offerPage.invalid.title")}
          description={t("offerPage.invalid.body")}
        />
      );
    case "expired":
      return (
        <AuthCard
          testId="offer-expired"
          title={t("offerPage.expired.title")}
          description={t("offerPage.expired.body", { organization: view.offer.organization_name })}
        >
          <AuthNotice testId="offer-expired-notice" tone="info">
            <PrivacyLink href={view.offer.notice.privacy_portal_url} />
          </AuthNotice>
        </AuthCard>
      );
    case "offer":
      return <OfferDocument offer={view.offer} api={api} reload={reload} show={show} />;
  }
}
