import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { AuthNotice } from "@/components/auth/auth-card";
import { QueryError } from "@/components/shell/query-status";
import { Skeleton } from "@/components/ui/skeleton";
import { fetchPortalRequest, PORTAL_ME_QUERY_KEY, portalRequestQueryKey } from "@/lib/portal";

import { MONO_CLASSES, USER_CONTENT, useFormatDate } from "./portal-format";
import { PortalBackLink, PortalPageHeader, PortalRow } from "./portal-section";

/**
 * What an erasure shows once the overview it started from cannot: no data of the candidate. The
 * erase page and the overview's own confirmation share these.
 */
type ErasureViewProps = {
  organizationSlug: string;
  /** Called on the way to the overview by a view that is shown on the overview's own route. */
  onLeave?: () => void;
};

/** The answer of an erasure was lost: only a fresh overview can tell what happened. */
export function UnconfirmedNotice({ organizationSlug, onLeave }: ErasureViewProps) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  return (
    <AuthNotice testId="privacy-erase-unconfirmed" tone="error">
      <p className="font-medium">{t("privacy.erase.unconfirmedTitle")}</p>
      <p>{t("privacy.erase.unconfirmedDescription")}</p>
      <p>
        <Link
          to="/privacy/$organizationSlug"
          params={{ organizationSlug }}
          data-testid="privacy-erase-unconfirmed-check"
          // The cached overview predates the erasure: the home page reads it again.
          onClick={() => {
            onLeave?.();
            void queryClient.resetQueries({ queryKey: PORTAL_ME_QUERY_KEY });
          }}
          className="text-foreground focus-visible:ring-ring/50 rounded-sm font-medium underline underline-offset-4 outline-hidden focus-visible:ring-[3px]"
        >
          {t("privacy.erase.unconfirmedCheck")}
        </Link>
      </p>
    </AuthNotice>
  );
}

/** The unconfirmed result without the overview it was started from: no data of the candidate. */
export function ErasureUnknownView({ organizationSlug, onLeave }: ErasureViewProps) {
  const { t } = useTranslation();
  return (
    <section
      data-testid="privacy-erase-unknown"
      aria-labelledby="privacy-erase-title"
      className="flex w-full max-w-3xl flex-col gap-6"
    >
      <PortalPageHeader
        id="privacy-erase-title"
        title={t("privacy.erase.title")}
        description={t("privacy.erase.description")}
      />
      <div role="alert" aria-live="assertive">
        <UnconfirmedNotice organizationSlug={organizationSlug} onLeave={onLeave} />
      </div>
    </section>
  );
}

/** The overview is gone while the erasure has not answered: the page waits for that answer. */
export function ErasureWaitingView() {
  const { t } = useTranslation();
  return (
    <section
      data-testid="privacy-erase-waiting"
      aria-labelledby="privacy-erase-title"
      className="flex w-full max-w-3xl flex-col gap-6"
    >
      <PortalPageHeader
        id="privacy-erase-title"
        title={t("privacy.erase.title")}
        description={t("privacy.erase.description")}
      />
      <div role="status" aria-live="polite">
        <AuthNotice testId="privacy-erase-waiting-notice">
          <p>{t("privacy.erase.erasing")}</p>
        </AuthNotice>
      </div>
    </section>
  );
}

/** An erasure that waits for the end of a legal hold: the date is the request's own `execute_after`. */
export function ErasureScheduledView({
  organizationSlug,
  requestId,
  known,
  onLeave,
}: ErasureViewProps & {
  requestId: string;
  /** The date of the erasure the API just answered with; `null` when the page is read on a return visit. */
  known: { executeAfter: string | null } | null;
}) {
  const { t } = useTranslation();
  const formatDate = useFormatDate();
  const request = useQuery({
    queryKey: portalRequestQueryKey(requestId),
    queryFn: ({ signal }) => fetchPortalRequest(requestId, signal),
    enabled: known === null && requestId !== "",
    // The date is fixed when the erasure is scheduled, but a visit always reads it afresh.
    staleTime: 0,
    refetchOnMount: "always",
  });
  const executeAfter = known
    ? known.executeAfter
    : request.data && "execute_after" in request.data
      ? (request.data.execute_after ?? null)
      : null;

  return (
    <section
      data-testid="privacy-erasure-scheduled"
      aria-labelledby="privacy-erasure-scheduled-title"
      className="flex w-full max-w-3xl flex-col gap-6"
    >
      <PortalBackLink organizationSlug={organizationSlug} testId="privacy-erase-back" onClick={onLeave} />
      <PortalPageHeader
        id="privacy-erasure-scheduled-title"
        title={t("privacy.erase.scheduledTitle")}
        description={t("privacy.erase.scheduledDescription")}
      />
      <dl className="bg-card text-card-foreground shadow-card rounded-xl border px-5 py-2">
        <PortalRow label={t("privacy.erase.scheduledFor")} testId="privacy-erasure-scheduled-date">
          {known === null && request.isError ? (
            <QueryError
              error={request.error}
              testId="privacy-erasure-scheduled-date-error"
              message={t("privacy.home.loadFailed")}
              retryLabel={t("privacy.home.retry")}
              onRetry={() => void request.refetch()}
            />
          ) : known === null && request.isPending ? (
            <div role="status" data-testid="privacy-erasure-scheduled-date-loading">
              <span className="sr-only">{t("privacy.home.loading")}</span>
              <Skeleton className="h-5 w-28" />
            </div>
          ) : executeAfter ? (
            <span className={MONO_CLASSES} {...USER_CONTENT}>
              {formatDate(executeAfter)}
            </span>
          ) : null}
        </PortalRow>
        <PortalRow label={t("privacy.receipt.receiptId")} testId="privacy-erasure-scheduled-id">
          <span className={`${MONO_CLASSES} break-all`} {...USER_CONTENT}>
            {requestId}
          </span>
        </PortalRow>
      </dl>
    </section>
  );
}
