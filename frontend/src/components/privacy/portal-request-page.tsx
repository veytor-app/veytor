import { useQuery } from "@tanstack/react-query";
import { useParams, useSearch } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { AuthCard, AuthNotice } from "@/components/auth/auth-card";
import { useRequestLabels } from "@/components/candidates/candidate-labels";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { isApiError } from "@/lib/api-client";
import { isSignedOutOfPortal, type PortalRequestDetail, portalRequestQuery } from "@/lib/portal";

import { IncompleteExport } from "./incomplete-export";
import { MONO_CLASSES, USER_CONTENT, useFormatDate, useFormatDateTime } from "./portal-format";
import { PortalRequestCard } from "./portal-request-card";
import { PortalRequestStatus } from "./portal-request-status";
import { PortalBackLink, PortalPageHeader, PortalRow, PortalSection } from "./portal-section";

/** The request page's search: `sent` right after the candidate filed it. */
export type PortalRequestSearch = { sent?: boolean };

const REVIEW_KINDS: readonly string[] = ["human_review", "dispute"];

/**
 * `/privacy/{organization_slug}/requests/{request_id}` (spec §7.5, §9 S8 AC 1): one privacy request
 * of the candidate, with their message and, once a person resolved it, the outcome and the answer.
 * The answer is shown only here, behind the portal sign-in, never in an email. The request is read
 * again each time the page opens and leaves the cache with it, so a request read for an earlier
 * session never shows for the current one.
 */
export function PortalRequestPage() {
  const { organizationSlug, requestId } = useParams({ from: "/privacy/$organizationSlug/requests/$requestId" });
  const { t } = useTranslation();
  const request = useQuery(portalRequestQuery(requestId));

  if (request.isError && isSignedOutOfPortal(request.error)) {
    return <PortalRequestCard organizationSlug={organizationSlug} reason="session-ended" />;
  }
  if (request.isError && isApiError(request.error) && request.error.status === 404) {
    return (
      <AuthCard
        testId="page-privacy-request-not-found"
        title={t("privacy.requestPage.notFoundTitle")}
        description={t("privacy.requestPage.notFoundDescription")}
      >
        <PortalBackLink organizationSlug={organizationSlug} testId="privacy-request-back" />
      </AuthCard>
    );
  }
  if (request.isError) {
    return (
      <AuthCard
        testId="page-privacy-request-detail"
        title={t("privacy.requestPage.title")}
        description={t("privacy.requestPage.loadFailed")}
      >
        <QueryError
          error={request.error}
          testId="privacy-request-error"
          message={t("privacy.requestPage.loadFailed")}
          retryLabel={t("privacy.home.retry")}
          onRetry={() => void request.refetch()}
        />
        <PortalBackLink organizationSlug={organizationSlug} testId="privacy-request-back" />
      </AuthCard>
    );
  }
  if (request.data && !request.isFetching) {
    return <RequestView organizationSlug={organizationSlug} request={request.data} />;
  }
  return (
    <AuthCard
      testId="page-privacy-request-detail"
      title={t("privacy.requestPage.title")}
      description={t("privacy.requestPage.loading")}
    >
      <QueryLoading testId="privacy-request-loading" label={t("privacy.requestPage.loading")} />
    </AuthCard>
  );
}

function RequestView({ organizationSlug, request }: { organizationSlug: string; request: PortalRequestDetail }) {
  const { t } = useTranslation();
  const { sent } = useSearch({ from: "/privacy/$organizationSlug/requests/$requestId" });
  const labels = useRequestLabels();
  const formatDate = useFormatDate();
  const formatDateTime = useFormatDateTime();
  const isReview = REVIEW_KINDS.includes(request.kind);
  const response = request.response ?? null;

  return (
    <section
      data-testid="privacy-request-detail"
      data-kind={request.kind}
      data-status={request.status}
      aria-labelledby="privacy-request-title"
      className="flex w-full max-w-3xl flex-col gap-6"
    >
      <PortalBackLink organizationSlug={organizationSlug} testId="privacy-request-back" />
      <PortalPageHeader
        id="privacy-request-title"
        title={labels.kind(request.kind)}
        description={t("privacy.requestPage.description")}
      />
      <div role="status" aria-live="polite">
        {sent ? (
          <AuthNotice testId="privacy-request-sent">
            <p className="font-medium">{t("privacy.requestPage.sentTitle")}</p>
            <p>{t("privacy.requestPage.sentDescription")}</p>
          </AuthNotice>
        ) : null}
      </div>
      <dl className="bg-card text-card-foreground shadow-card rounded-xl border px-5 py-2">
        <PortalRow label={t("privacy.requestPage.status")} testId="privacy-request-detail-status">
          <PortalRequestStatus status={request.status} testId="privacy-request-detail-status-badge" />
          {request.completeness === "partial" ? (
            <span className="mt-1 block text-sm">
              <IncompleteExport audience="candidate" />
            </span>
          ) : null}
        </PortalRow>
        <PortalRow label={t("privacy.requestPage.created")} testId="privacy-request-detail-created">
          <span className={MONO_CLASSES} {...USER_CONTENT}>
            {formatDateTime(request.created_at)}
          </span>
        </PortalRow>
        <PortalRow label={t("privacy.requestPage.due")} testId="privacy-request-detail-due">
          <span className={MONO_CLASSES} {...USER_CONTENT}>
            {formatDate(request.due_at)}
          </span>
        </PortalRow>
        {request.execute_after ? (
          <PortalRow label={t("privacy.requestPage.executeAfter")} testId="privacy-request-detail-execute-after">
            <span className={MONO_CLASSES} {...USER_CONTENT}>
              {formatDate(request.execute_after)}
            </span>
          </PortalRow>
        ) : null}
        {request.completed_at ? (
          <PortalRow label={t("privacy.requestPage.completed")} testId="privacy-request-detail-completed">
            <span className={MONO_CLASSES} {...USER_CONTENT}>
              {formatDateTime(request.completed_at)}
            </span>
          </PortalRow>
        ) : null}
        {request.ai_audit_entry_id ? (
          <PortalRow label={t("privacy.requestPage.evaluation")} testId="privacy-request-detail-evaluation">
            <span className={`${MONO_CLASSES} break-all`} {...USER_CONTENT}>
              {request.ai_audit_entry_id}
            </span>
          </PortalRow>
        ) : null}
        <PortalRow label={t("privacy.requestPage.requestId")} testId="privacy-request-detail-id">
          <span className={`${MONO_CLASSES} break-all`} {...USER_CONTENT}>
            {request.id}
          </span>
        </PortalRow>
      </dl>
      {request.message ? (
        <PortalSection id="privacy-request-message" title={t("privacy.requestPage.messageTitle")}>
          <p
            className="bg-card text-card-foreground shadow-card rounded-xl border p-5 text-sm break-words whitespace-pre-wrap"
            data-testid="privacy-request-detail-message"
            {...USER_CONTENT}
          >
            {request.message}
          </p>
        </PortalSection>
      ) : null}
      {isReview ? (
        <PortalSection id="privacy-request-answer" title={t("privacy.requestPage.answerTitle")}>
          {response ? (
            <div className="bg-card text-card-foreground flex flex-col gap-3 shadow-card rounded-xl border p-5">
              {request.resolution ? (
                <p
                  className="text-sm"
                  data-testid="privacy-request-detail-resolution"
                  data-resolution={request.resolution}
                >
                  <span className="text-muted-foreground">{t("privacy.requestPage.resolution")} </span>
                  <span className="font-medium">{labels.resolution(request.resolution)}</span>
                </p>
              ) : null}
              <p
                className="text-sm break-words whitespace-pre-wrap"
                data-testid="privacy-request-detail-response"
                {...USER_CONTENT}
              >
                {response}
              </p>
            </div>
          ) : (
            <p
              className="bg-card text-muted-foreground shadow-card rounded-xl border p-5 text-sm"
              data-testid="privacy-request-detail-no-answer"
            >
              {t("privacy.requestPage.noAnswer", { date: formatDate(request.due_at) })}
            </p>
          )}
        </PortalSection>
      ) : null}
    </section>
  );
}
