import { useMemo, useState } from "react";

import { useQuery, useQueryClient } from "@tanstack/react-query";

import { I18nextProvider, useTranslation } from "react-i18next";

import { AuthCard } from "@/components/auth/auth-card";
import { AuthLayout } from "@/components/auth/auth-layout";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { type BookingPageApi, type BookingPageView, bookingPageApi, schedulingToken } from "@/lib/booking-page";
import { useContentLanguage } from "@/lib/content-language";
import { isEmptyLinkToken, useLinkToken } from "@/lib/link-token";

import { BookingDocument } from "./booking-document";

const QUERY_KEY = ["booking-page"] as const;
const PAGE = { titleKey: "bookingPage.title" } as const;

/**
 * `/schedule/open#token=…` (interview scheduling spec §7.5, §9 S6): public, outside the app shell.
 * It is written in the link's locale once that is known, without changing the browser's stored one.
 */
export function CandidateBookingPage() {
  const fromLink = useLinkToken("/schedule/open");
  // Read on the first render, before the fragment is removed.
  const [token] = useState(() => {
    const broken = typeof window !== "undefined" && isEmptyLinkToken(window.location.hash);
    return schedulingToken(broken ? "" : fromLink);
  });
  const api = useMemo(() => bookingPageApi(token ?? ""), [token]);
  const queryClient = useQueryClient();
  const query = useQuery({
    queryKey: QUERY_KEY,
    queryFn: async ({ signal }): Promise<BookingPageView> => (token ? api.load(signal) : { kind: "invalid" }),
    // Read on opening and when the page asks, never in the background under the candidate's hands.
    staleTime: Number.POSITIVE_INFINITY,
    gcTime: 0,
    retry: false,
    networkMode: "always",
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
  const view = query.data;
  const contentI18n = useContentLanguage(view?.kind === "state" ? view.state.locale : undefined);

  const page = (
    <AuthLayout page={PAGE} standalone localeSwitcher={!contentI18n}>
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
  return contentI18n ? <I18nextProvider i18n={contentI18n}>{page}</I18nextProvider> : page;
}

function Content({
  view,
  error,
  onRetry,
  api,
  reload,
  show,
}: {
  view: BookingPageView | undefined;
  error: Error | null;
  onRetry: () => void;
  api: BookingPageApi;
  reload: () => Promise<BookingPageView | null>;
  show: (view: BookingPageView) => void;
}) {
  const { t } = useTranslation();
  if (!view) {
    return (
      <AuthCard testId="booking-page-loading" title={t("bookingPage.title")} description={t("bookingPage.loading")}>
        {error ? (
          <QueryError
            error={error}
            testId="booking-page-error"
            message={t("bookingPage.loadFailed")}
            retryLabel={t("bookingPage.retry")}
            onRetry={onRetry}
          />
        ) : (
          <QueryLoading testId="booking-page-spinner" label={t("bookingPage.loading")} />
        )}
      </AuthCard>
    );
  }
  if (view.kind === "invalid") {
    if (view.cancelSent) {
      return (
        <AuthCard
          testId="booking-cancel-refused"
          title={t("bookingPage.cancelRefused.title")}
          description={t("bookingPage.cancelRefused.body")}
        />
      );
    }
    return (
      <AuthCard
        testId="booking-invalid"
        title={t("bookingPage.invalid.title")}
        description={t("bookingPage.invalid.body")}
      />
    );
  }
  return <BookingDocument state={view.state} api={api} reload={reload} show={show} />;
}
