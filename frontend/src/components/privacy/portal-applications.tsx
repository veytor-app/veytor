import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { MessageSquare } from "lucide-react";
import { useTranslation } from "react-i18next";

import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import {
  type PortalApplication,
  type PortalEvaluation,
  portalApplicationsQueryOptions,
} from "@/lib/portal-applications";

import { MONO_CLASSES, USER_CONTENT, useFormatDate } from "./portal-format";
import { PortalRequestStatus } from "./portal-request-status";
import { PortalSection } from "./portal-section";

/**
 * "Your applications" (resume parsing and matching spec §7.10, §9 S6 AC 4): each application and,
 * when the API sends one, the criteria of its AI evaluation in plain language, never a score.
 */
export function PortalApplications({
  organizationSlug,
  sessionReference,
  phone,
  signInByEmail = false,
}: {
  organizationSlug: string;
  sessionReference: string;
  phone: boolean;
  /** An unenrolled phone, which reads no application at all. */
  signInByEmail?: boolean;
}) {
  const { t } = useTranslation();
  const list = useQuery(portalApplicationsQueryOptions(sessionReference));

  return (
    <PortalSection
      id="privacy-applications"
      title={t("privacy.applications.title")}
      description={t(phone ? "privacy.applications.phoneDescription" : "privacy.applications.description")}
    >
      {list.isPending ? (
        <QueryLoading testId="privacy-applications-loading" label={t("privacy.applications.loading")} />
      ) : list.isError ? (
        // A failed read hides what an earlier one showed: an evaluation can be withdrawn.
        <QueryError
          error={list.error}
          testId="privacy-applications-error"
          message={t("privacy.applications.loadFailed")}
          retryLabel={t("privacy.home.retry")}
          onRetry={() => void list.refetch()}
        />
      ) : (
        <>
          {list.data.status === "partial" && list.data.omitted.length > 0 ? (
            <p className="bg-card shadow-card rounded-xl border p-5 text-sm" data-testid="privacy-applications-partial">
              {t("privacy.applications.partial")}
            </p>
          ) : null}
          {list.data.items.length === 0 ? (
            <p
              className="bg-card text-muted-foreground shadow-card rounded-xl border p-5 text-sm"
              data-testid={signInByEmail ? "privacy-applications-phone" : "privacy-applications-empty"}
            >
              {t(signInByEmail ? "privacy.applications.signInByEmail" : "privacy.applications.empty")}
            </p>
          ) : (
            <ul className="flex flex-col gap-4">
              {list.data.items.map((application) => (
                <Application
                  key={application.id}
                  application={application}
                  organizationSlug={organizationSlug}
                  phone={phone}
                />
              ))}
            </ul>
          )}
        </>
      )}
    </PortalSection>
  );
}

function Application({
  application,
  organizationSlug,
  phone,
}: {
  application: PortalApplication;
  organizationSlug: string;
  phone: boolean;
}) {
  const formatDate = useFormatDate();
  return (
    <li
      className="bg-card text-card-foreground flex flex-col gap-4 shadow-card rounded-xl border p-5"
      data-testid={`privacy-application-${application.id}`}
    >
      <div className="flex min-w-0 flex-col gap-1">
        <h3 className="font-display text-base font-semibold tracking-tight break-words" {...USER_CONTENT}>
          {application.job.title}
        </h3>
        <p className="text-muted-foreground flex flex-wrap gap-x-3 text-sm">
          <span {...USER_CONTENT}>{application.business_unit_name}</span>
          <span className={MONO_CLASSES} {...USER_CONTENT}>
            {formatDate(application.created_at)}
          </span>
        </p>
      </div>
      {!phone && application.evaluation ? (
        <Evaluation id={application.id} evaluation={application.evaluation} organizationSlug={organizationSlug} />
      ) : null}
    </li>
  );
}

function Evaluation({
  id,
  evaluation,
  organizationSlug,
}: {
  id: string;
  evaluation: PortalEvaluation;
  organizationSlug: string;
}) {
  const { t } = useTranslation();
  const formatDate = useFormatDate();
  const review = evaluation.human_review;
  return (
    <div className="flex flex-col gap-3 border-t pt-4" data-testid={`privacy-application-evaluation-${id}`}>
      <div className="flex flex-col gap-1">
        <h4 className="font-display text-sm font-semibold">{t("privacy.applications.evaluationTitle")}</h4>
        <p className="text-muted-foreground text-sm">
          {t("privacy.applications.evaluatedOn")}{" "}
          <span className={MONO_CLASSES} {...USER_CONTENT}>
            {formatDate(evaluation.evaluated_at)}
          </span>
        </p>
      </div>
      <ul className="divide-y rounded-md border">
        {evaluation.criteria.map((criterion, index) => (
          <li
            // biome-ignore lint/suspicious/noArrayIndexKey: A criterion has no ID, and the list is read only.
            key={index}
            className="flex min-w-0 flex-col gap-2 p-3 text-sm break-words"
            data-testid={`privacy-criterion-${id}-${index}`}
            data-polarity={criterion.polarity}
          >
            <div className="flex flex-col gap-0.5">
              <span className="font-medium" {...USER_CONTENT}>
                {criterion.name}
              </span>
              <span className="text-muted-foreground text-xs">
                {t(`privacy.applications.dimensions.${criterion.dimension}`)}
                {" · "}
                {t(`privacy.applications.polarities.${criterion.polarity}`)}
              </span>
            </div>
            <p {...USER_CONTENT}>{criterion.statement}</p>
            {criterion.quote ? (
              <figure className="flex flex-col gap-1 border-l-2 pl-3">
                <figcaption className="text-muted-foreground text-xs">{t("privacy.applications.quote")}</figcaption>
                <blockquote
                  className="whitespace-pre-wrap"
                  data-testid={`privacy-criterion-quote-${id}-${index}`}
                  {...USER_CONTENT}
                >
                  {criterion.quote}
                </blockquote>
              </figure>
            ) : null}
          </li>
        ))}
      </ul>
      {review ? (
        <p className="flex flex-wrap items-center gap-2 text-sm">
          <Link
            to="/privacy/$organizationSlug/requests/$requestId"
            params={{ organizationSlug, requestId: review.request_id }}
            data-testid={`privacy-application-review-link-${id}`}
            className="text-foreground focus-visible:ring-ring/50 rounded-sm font-medium underline underline-offset-4 outline-hidden focus-visible:ring-[3px]"
          >
            {t("privacy.applications.reviewRequest")}
          </Link>
          <PortalRequestStatus status={review.status} testId={`privacy-application-review-status-${id}`} />
        </p>
      ) : (
        <Button variant="outline" className="w-full sm:w-fit" asChild>
          <Link
            to="/privacy/$organizationSlug/requests/new"
            params={{ organizationSlug }}
            search={{ evaluation: evaluation.ai_audit_entry_id }}
            data-testid={`privacy-application-review-${id}`}
          >
            <MessageSquare size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("privacy.applications.requestReview")}
          </Link>
        </Button>
      )}
    </div>
  );
}
