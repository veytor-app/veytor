import { useState } from "react";

import { keepPreviousData, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate, useParams, useSearch } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { AuthCard, AuthNotice } from "@/components/auth/auth-card";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import {
  currentPortalMe,
  fetchPortalOverview,
  isSignedOutOfPortal,
  lastPortalMe,
  PORTAL_ME_QUERY_KEY,
} from "@/lib/portal";
import { isRecordedForAddress, readPortalSessionRecord } from "@/lib/portal-session";

import { type Erased, ErasureReceiptView } from "./erasure-receipt";
import { ErasureScheduledView, ErasureUnknownView, ErasureWaitingView } from "./erasure-states";
import { PhoneReceipts, usePhoneReceipts } from "./phone-receipts";
import { PortalHome } from "./portal-home";
import { PortalRequestCard, type PortalRequestReason } from "./portal-request-card";
import { useErasureConfirmation } from "./use-erasure-confirmation";

/**
 * The overview's query, read again each time a page opens and when the tab regains focus: who may
 * read it can change at any time. It leaves the cache once no page shows it, so a later visit never
 * starts from the data of an earlier session. A `401` is an answer (no session), not a failure to
 * retry. The hook's `current` is the overview a page may show (`currentPortalMe`), and `last` is
 * what this mount read even when the latest refetch failed, for a page that holds a form.
 */
export function usePortalMe(enabled = true) {
  const { i18n } = useTranslation();
  const [mountedAt] = useState(() => Date.now());
  const locale = readPortalSessionRecord()?.phoneSession ? (i18n.resolvedLanguage ?? i18n.language) : undefined;
  const query = useQuery({
    queryKey: locale ? [...PORTAL_ME_QUERY_KEY, locale] : PORTAL_ME_QUERY_KEY,
    placeholderData: locale ? keepPreviousData : undefined,
    queryFn: ({ signal }) =>
      fetchPortalOverview(signal, undefined, readPortalSessionRecord()?.phoneSession ? locale : undefined),
    refetchOnWindowFocus: "always",
    staleTime: 0,
    gcTime: 0,
    retry: (count, error) => !isSignedOutOfPortal(error) && count < 2,
    enabled,
  });
  return {
    ...query,
    current: query.isFetchedAfterMount ? currentPortalMe(query, mountedAt) : undefined,
    last: lastPortalMe(query, mountedAt),
  };
}

/**
 * `/privacy/{organization_slug}` (spec §7.3, §9 S4 AC 1 and AC 2): the portal home with a portal
 * session, the magic link request form without one.
 */
export function PortalPage() {
  const { organizationSlug } = useParams({ from: "/privacy/$organizationSlug/" });
  const { notice } = useSearch({ from: "/privacy/$organizationSlug/" });
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const sessionChanged = notice === "session-changed";
  const [visit, setVisit] = useState(0);
  if (sessionChanged) {
    return (
      <AuthCard
        testId="page-privacy-session-changed"
        title={t("privacy.home.title")}
        description={t("privacy.home.description")}
      >
        <div role="alert" aria-live="assertive">
          <AuthNotice testId="privacy-session-changed" tone="error">
            <p>{t("privacy.request.sessionChanged")}</p>
          </AuthNotice>
        </div>
        <Button
          data-testid="privacy-refresh-overview"
          onClick={() => {
            void queryClient.resetQueries({ queryKey: PORTAL_ME_QUERY_KEY });
            void navigate({
              to: "/privacy/$organizationSlug",
              params: { organizationSlug },
              search: {},
              replace: true,
            });
          }}
        >
          {t("privacy.request.refreshOverview")}
        </Button>
      </AuthCard>
    );
  }

  // A query reset clears its fetch count. Mount a fresh observer after the warning
  // so the replacement overview must pass its own post-mount freshness check.
  // Leaving an erasure's result does the same, on the same route.
  return <PortalOverview key={visit} notice={notice} onLeaveErasure={() => setVisit((count) => count + 1)} />;
}

function PortalOverview({ notice, onLeaveErasure }: { notice?: PortalRequestReason; onLeaveErasure: () => void }) {
  const { organizationSlug } = useParams({ from: "/privacy/$organizationSlug/" });
  const { t } = useTranslation();
  const [erased, setErased] = useState<Erased | null>(null);
  const me = usePortalMe(!erased);
  const signedOut = me.isError && isSignedOutOfPortal(me.error);
  const phoneReceipts = usePhoneReceipts(
    erased || signedOut || me.current?.signed_in_with === "email_link" ? null : me.current?.session_reference,
  );
  // A signed-out overview that is read again (on reconnect or focus) stays signed out until the
  // answer, so the request form keeps what the person typed.
  const [wasSignedOut, setWasSignedOut] = useState(false);
  if ((me.isError || me.current) && wasSignedOut !== signedOut) setWasSignedOut(signedOut);
  const erasure = useErasureConfirmation(
    organizationSlug,
    me.current?.session_reference,
    setErased,
    me.current ? me.dataUpdatedAt : undefined,
  );
  const navigate = useNavigate();
  const overviewGone = signedOut || (wasSignedOut && !me.isError && !me.current);
  const leaveErasure = () => {
    erasure.clear();
    onLeaveErasure();
    // A notice that brought the person here says nothing about what comes after the erasure.
    void navigate({ to: "/privacy/$organizationSlug", params: { organizationSlug }, search: {}, replace: true });
  };
  if (erased) return <ErasureReceiptView erased={erased} organizationSlug={organizationSlug} onBack={leaveErasure} />;

  // An erasure this page confirmed outlives its overview: none of what follows may say that the
  // session ended with nothing changed.
  if (erasure.accepted && (erasure.accepted.overviewGone || overviewGone)) {
    return (
      <ErasureScheduledView
        organizationSlug={organizationSlug}
        requestId={erasure.accepted.receipt.request_id}
        known={{ executeAfter: erasure.accepted.receipt.execute_after ?? null }}
        onLeave={leaveErasure}
      />
    );
  }
  if (erasure.ended || (erasure.lost && overviewGone)) {
    return <ErasureUnknownView organizationSlug={organizationSlug} onLeave={leaveErasure} />;
  }
  if (erasure.action.isPending && overviewGone) {
    return <ErasureWaitingView />;
  }

  // The error comes first: a failed read hides the data of the read before it.
  if (overviewGone) {
    return <PortalRequestCard organizationSlug={organizationSlug} reason={notice ?? "visit"} />;
  }
  if (me.isError) {
    return (
      <AuthCard testId="page-privacy-error" title={t("privacy.home.title")} description={t("privacy.home.loadFailed")}>
        <QueryError
          error={me.error}
          testId="privacy-portal-error"
          message={t("privacy.home.loadFailed")}
          retryLabel={t("privacy.home.retry")}
          onRetry={() => void me.refetch()}
        />
      </AuthCard>
    );
  }
  // Preserve session-keyed mutation observers and retry keys while the translated
  // overview loads. Never display or enable the previous locale's notices.
  const current =
    me.current ?? (me.isPlaceholderData && me.data?.signed_in_with !== "email_link" ? me.data : undefined);
  if (current) {
    return isRecordedForAddress(organizationSlug, current.controller) ? (
      <PhoneReceipts value={phoneReceipts}>
        <div className={me.isPlaceholderData ? "hidden" : "contents"}>
          <PortalHome
            key={current.session_reference}
            erasure={erasure}
            organizationSlug={organizationSlug}
            me={current}
            readAt={me.dataUpdatedAt}
          />
        </div>
        {me.isPlaceholderData && <QueryLoading testId="privacy-portal-loading" label={t("privacy.home.loading")} />}
      </PhoneReceipts>
    ) : (
      <PortalRequestCard organizationSlug={organizationSlug} reason="organization-mismatch" />
    );
  }
  return (
    <AuthCard testId="page-privacy-loading" title={t("privacy.home.title")} description={t("privacy.home.loading")}>
      <QueryLoading testId="privacy-portal-loading" label={t("privacy.home.loading")} />
    </AuthCard>
  );
}
