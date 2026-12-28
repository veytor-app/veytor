import { type ReactNode, useState } from "react";

import { useIsMutating, useQuery } from "@tanstack/react-query";
import { Link, useRouterState } from "@tanstack/react-router";

import { ArrowLeft, Lock } from "lucide-react";
import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { useCountryName } from "@/components/business-units/use-country-name";
import { CandidateApplicationsSection } from "@/components/pipeline/intake";
import { IncompleteExport } from "@/components/privacy/incomplete-export";
import { MONO_CLASSES, USER_CONTENT, useFormatDate, useFormatDateTime } from "@/components/privacy/portal-format";
import { ResumeSection } from "@/components/resumes/resume-section";
import { NotFoundContent } from "@/components/shell/not-found-page";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { hasOrgPermission, hasUnitPermission, useMe } from "@/lib/access";
import { type MeBusinessUnit, useActiveBusinessUnit } from "@/lib/active-business-unit";
import { isApiError } from "@/lib/api-client";
import {
  CANDIDATE_KEYS,
  type Candidate,
  type CandidateHistoryState,
  candidateAiAuditQueryOptions,
  candidateQueryOptions,
  candidateWriteMutationKey,
  isResolvable,
  type PrivacyRequest,
  unitPrivacyRequestsQueryOptions,
} from "@/lib/candidates";
import type { ExportGap } from "@/lib/export-completeness";

import { CandidateDocumentsSection } from "./candidate-documents";
import { useRequestLabels } from "./candidate-labels";
import { CandidateContact, CandidateName, visibleCandidateKey } from "./candidate-name";
import { CandidateNotice } from "./candidate-notice";
import { ConsentSummary } from "./consent-summary";
import { CandidateDialog } from "./create-candidate-dialog";
import { PrivacyRequestStatus } from "./privacy-request-status";
import { type Completion, RequestCompletion } from "./request-completion";
import { RequestIdentity } from "./request-identity";
import { ReviewResolutionDialog } from "./review-resolution-dialog";
import { StaffPhone } from "./staff-phone";
import { StaffRecord } from "./staff-record";
import { TalentPoolSection } from "./talent-pool-section";

/**
 * `/candidates/{candidate_id}` (spec §9 S9 AC 1): a candidate of the active business unit, with
 * their details, consent status, privacy requests, and AI evaluations. Privacy requests need
 * `candidates.manage` in the unit (spec §7.5), and resolving a review happens here; AI evaluations
 * come from the AI audit log, which needs `privacy.read` (spec §7.7). A section the user may not
 * read says so instead of asking the API. A candidate of another unit or organization is not
 * found (`404`).
 */
export function CandidatePage({ candidateId }: { candidateId: string }) {
  const { unit } = useActiveBusinessUnit();
  // One page per unit and candidate: switching units never shows the previous unit's candidate.
  return unit ? <UnitCandidatePage key={`${unit.id}:${candidateId}`} unit={unit} candidateId={candidateId} /> : null;
}

function UnitCandidatePage({ unit, candidateId }: { unit: MeBusinessUnit; candidateId: string }) {
  const { t } = useTranslation();
  const candidate = useQuery(candidateQueryOptions(unit.id, candidateId));
  const me = useMe();
  const [editing, setEditing] = useState(false);
  const writing = useIsMutating({ mutationKey: candidateWriteMutationKey(unit.id, candidateId) }) > 0;

  if (candidate.isPending) {
    return (
      <div data-testid="page-candidate">
        <BackLink />
        <QueryLoading testId="candidate-loading" label={t("candidates.detail.loading")} />
      </div>
    );
  }
  if (candidate.isError) {
    if (isApiError(candidate.error) && candidate.error.status === 404) {
      return <NotFoundContent />;
    }
    return (
      <div data-testid="page-candidate">
        <BackLink />
        <QueryError
          error={candidate.error}
          testId="candidate-error"
          message={t("candidates.detail.loadFailed")}
          retryLabel={t("candidates.retry")}
          onRetry={() => void candidate.refetch()}
        />
      </div>
    );
  }

  const canManage = hasUnitPermission(me, unit.id, "candidates.manage");
  const unmasked = candidate.data.masked_fields.length === 0;
  const live = candidate.data.anonymized_at == null;
  const canEdit = canManage && unmasked && live;

  return (
    <div
      data-testid="page-candidate"
      data-candidate-id={candidate.data.id}
      data-masked={candidate.data.masked_fields.length > 0}
      className="flex flex-col"
    >
      <BackLink />
      <PageHeader
        media={<PersonAvatar id={candidate.data.id} name={candidate.data.full_name} size="lg" />}
        title={<CandidateName candidate={candidate.data} testId="candidate-heading" />}
        actions={
          canEdit ? (
            <Button
              size="sm"
              variant="outline"
              disabled={writing}
              onClick={() => setEditing(true)}
              data-testid="candidate-edit"
            >
              {t("candidates.edit.title")}
            </Button>
          ) : null
        }
        description={
          candidate.data.masked_fields.length > 0
            ? t("candidates.detail.maskedNote")
            : t("candidates.detail.description")
        }
      />
      {canEdit ? (
        <CandidateDialog unit={unit} candidate={candidate.data} open={editing} onOpenChange={setEditing} />
      ) : null}
      <div className="flex flex-col gap-8">
        <div className="grid gap-4 lg:grid-cols-2">
          <DetailsCard candidate={candidate.data} canManage={canManage && live} />
          <Card
            id="candidate-consent"
            title={t("candidates.detail.consentTitle")}
            description={t("candidates.detail.consentDescription")}
          >
            {live &&
            unmasked &&
            !candidate.data.email &&
            !candidate.data.phone &&
            Object.values(candidate.data.consents).every(({ status }) => status !== "active") ? (
              <p className="text-muted-foreground text-sm" data-testid="candidate-no-consent-channel">
                {t("candidates.detail.noConsentChannel")}
              </p>
            ) : null}
            <ConsentSummary consents={candidate.data.consents} testIdPrefix="candidate-consent" detailed />
            {live && unmasked && hasOrgPermission(me, "privacy.manage") ? (
              <>
                {" "}
                <StaffRecord key={candidate.data.id} candidate={candidate.data} writing={writing} />
                <StaffPhone candidate={candidate.data} writing={writing} />
              </>
            ) : null}
          </Card>
        </div>
        {live && hasUnitPermission(me, unit.id, "candidates.read") ? (
          <ResumeSection key={candidate.data.id} unit={unit.id} candidateId={candidate.data.id} canManage={canManage} />
        ) : null}
        {live && unmasked && hasUnitPermission(me, unit.id, "candidates.pii.read") ? (
          <TalentPoolSection unit={unit} candidate={candidate.data} />
        ) : null}
        <CandidateApplicationsSection unit={unit.id} candidate={candidate.data} />
        <CandidateDocumentsSection unit={unit.id} candidate={candidate.data.id} />
        <PrivacyRequestsSection unit={unit} candidate={candidate.data} />
        <AiEvaluationsSection unit={unit} candidate={candidate.data} />
      </div>
    </div>
  );
}

function Card({
  id,
  title,
  description,
  children,
}: {
  id: string;
  title: string;
  description?: string;
  children: ReactNode;
}) {
  return (
    <section
      aria-labelledby={`${id}-title`}
      data-testid={id}
      className="bg-card text-card-foreground flex flex-col gap-3 shadow-card rounded-xl border p-5"
    >
      <header className="flex flex-col gap-1">
        <h2 id={`${id}-title`} className="font-display text-xl font-bold tracking-tight">
          {title}
        </h2>
        {description ? <p className="text-muted-foreground text-sm">{description}</p> : null}
      </header>
      {children}
    </section>
  );
}

function Section({
  id,
  title,
  description,
  children,
}: {
  id: string;
  title: string;
  description: string;
  children: ReactNode;
}) {
  return (
    <section aria-labelledby={`${id}-title`} data-testid={id} className="flex flex-col gap-3">
      <header className="flex flex-col gap-1">
        <h2 id={`${id}-title`} className="font-display text-xl font-bold tracking-tight">
          {title}
        </h2>
        <p className="text-muted-foreground text-sm">{description}</p>
      </header>
      {children}
    </section>
  );
}

function Detail({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex min-w-0 flex-col gap-0.5">
      <dt className="text-muted-foreground text-xs">{label}</dt>
      <dd className="text-sm break-words">{children}</dd>
    </div>
  );
}

function DetailsCard({ candidate, canManage }: { candidate: Candidate; canManage: boolean }) {
  const { t } = useTranslation();
  const formatDate = useFormatDate();
  const countryName = useCountryName();

  return (
    <Card id="candidate-details" title={t("candidates.detail.detailsTitle")}>
      <dl className="grid gap-3 sm:grid-cols-2">
        {CANDIDATE_KEYS.filter((field) => visibleCandidateKey(candidate, field)).map((field) => (
          <Detail key={field} label={t(`candidates.detail.fields.${field}`)}>
            <CandidateContact candidate={candidate} field={field} testId={`candidate-${field}`} />
          </Detail>
        ))}
        <Detail label={t("candidates.detail.fields.locale")}>
          <span data-testid="candidate-locale">{t(`jobs.languages.${candidate.locale}`)}</span>
        </Detail>
        <Detail label={t("candidates.detail.fields.country")}>
          {candidate.country_code ? (
            <span data-testid="candidate-country">
              {countryName(candidate.country_code) ?? (
                <span className={MONO_CLASSES} {...USER_CONTENT}>
                  {candidate.country_code}
                </span>
              )}
            </span>
          ) : (
            <span className="text-muted-foreground" data-testid="candidate-country">
              {t("candidates.notGiven")}
            </span>
          )}
        </Detail>
        {candidate.masked_fields.includes("postal_code") ? null : (
          <Detail label={t("candidates.detail.fields.postalCode")}>
            {candidate.postal_code ? (
              <span className={MONO_CLASSES} data-testid="candidate-postal-code" {...USER_CONTENT}>
                {candidate.postal_code}
              </span>
            ) : (
              <span className="text-muted-foreground" data-testid="candidate-postal-code">
                {t("candidates.notGiven")}
              </span>
            )}
          </Detail>
        )}
        <Detail label={t("candidates.detail.fields.added")}>
          <span className={MONO_CLASSES} data-testid="candidate-added" {...USER_CONTENT}>
            {formatDate(candidate.created_at)}
          </span>
        </Detail>
        <Detail label={t("candidates.detail.fields.lastActivity")}>
          <span className={MONO_CLASSES} data-testid="candidate-last-activity" {...USER_CONTENT}>
            {formatDate(candidate.last_activity_at)}
          </span>
        </Detail>
        <Detail label={t("candidates.detail.fields.retentionUntil")}>
          <span className={MONO_CLASSES} data-testid="candidate-retention" {...USER_CONTENT}>
            {formatDate(candidate.retention_until)}
          </span>
        </Detail>
        <Detail label={t("candidates.detail.fields.id")}>
          <span className={`${MONO_CLASSES} break-all`} data-testid="candidate-id" {...USER_CONTENT}>
            {candidate.id}
          </span>
        </Detail>
      </dl>
      {candidate.masked_fields.length === 0 ? <CandidateNotice candidate={candidate} canManage={canManage} /> : null}
    </Card>
  );
}

/** A section the user's permissions do not cover: it says who can see it, and asks the API nothing. */
function Restricted({ testId, text }: { testId: string; text: string }) {
  return (
    <div
      data-testid={testId}
      className="bg-card text-muted-foreground flex items-start gap-3 shadow-card rounded-xl border p-5 text-sm"
    >
      <Lock size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
      <p>{text}</p>
    </div>
  );
}

function PrivacyRequestsSection({ unit, candidate }: { unit: MeBusinessUnit; candidate: Candidate }) {
  const { t } = useTranslation();
  const me = useMe();
  const canManage = hasUnitPermission(me, unit.id, "candidates.manage");

  return (
    <Section
      id="candidate-requests"
      title={t("candidates.detail.requestsTitle")}
      description={t("candidates.detail.requestsDescription")}
    >
      {canManage ? (
        <CandidateRequests
          businessUnitId={unit.id}
          candidateId={candidate.id}
          checkCandidate={
            hasOrgPermission(me, "privacy.manage") && !candidate.anonymized_at && !candidate.masked_fields.length
              ? candidate
              : null
          }
        />
      ) : (
        <Restricted testId="candidate-requests-restricted" text={t("candidates.detail.requestsRestricted")} />
      )}
    </Section>
  );
}

function CandidateRequests({
  businessUnitId,
  candidateId,
  checkCandidate,
}: {
  checkCandidate: Candidate | null;
  businessUnitId: string;
  candidateId: string;
}) {
  const { t } = useTranslation();
  const requests = useQuery({
    ...unitPrivacyRequestsQueryOptions(businessUnitId),
    // The unit's list has no candidate filter: keep this candidate's, in the API's order.
    select: (list) => list.items.filter((request) => request.candidate_id === candidateId),
  });
  const [resolving, setResolving] = useState<PrivacyRequest | null>(null);

  if (requests.isPending) {
    return <QueryLoading testId="candidate-requests-loading" label={t("candidates.detail.requestsLoading")} />;
  }
  if (requests.isError) {
    return (
      <QueryError
        error={requests.error}
        testId="candidate-requests-error"
        message={t("candidates.detail.requestsLoadFailed")}
        retryLabel={t("candidates.retry")}
        onRetry={() => void requests.refetch()}
      />
    );
  }
  if (requests.data.length === 0) {
    return (
      <p
        data-testid="candidate-requests-empty"
        className="bg-card text-muted-foreground shadow-card rounded-xl border p-5 text-sm"
      >
        {t("candidates.detail.requestsEmpty")}
      </p>
    );
  }
  return (
    <>
      <RequestsTable checkCandidate={checkCandidate} requests={requests.data} onResolve={setResolving} />
      <ReviewResolutionDialog
        request={resolving}
        onOpenChange={(open) => {
          if (!open) {
            setResolving(null);
          }
        }}
      />
    </>
  );
}

function RequestsTable({
  checkCandidate,
  requests,
  onResolve,
}: {
  checkCandidate: Candidate | null;
  requests: PrivacyRequest[];
  onResolve: (request: PrivacyRequest) => void;
}) {
  const { t } = useTranslation();
  const labels = useRequestLabels();
  const [completion, setResult] = useState<{ result: Completion; gap?: ExportGap | null | undefined } | null>(null);
  const formatDate = useFormatDate();

  return (
    <div className="bg-card overflow-x-auto shadow-card rounded-xl border">
      {completion && (
        <p
          role={completion.result === "uncertain" || completion.result === "notSent" ? "alert" : "status"}
          className="p-3 text-sm"
          data-testid="request-completion-result"
        >
          {t(completion.result === "notSent" ? "errors.notSent" : `privacy.staffRecord.${completion.result}`)}
          {completion.gap ? (
            <>
              {" "}
              <IncompleteExport audience="staff" gap={completion.gap} />
            </>
          ) : null}
        </p>
      )}
      <Table data-testid="candidate-requests-table">
        <TableHeader>
          <TableRow>
            <TableHead scope="col">{t("candidates.requests.columns.kind")}</TableHead>
            <TableHead scope="col">{t("candidates.requests.columns.status")}</TableHead>
            <TableHead scope="col">{t("candidates.requests.columns.message")}</TableHead>
            <TableHead scope="col">{t("candidates.requests.columns.received")}</TableHead>
            <TableHead scope="col">{t("candidates.requests.columns.due")}</TableHead>
            <TableHead scope="col">
              <span className="sr-only">{t("candidates.requests.columns.actions")}</span>
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {requests.map((request) => (
            <TableRow
              key={request.id}
              data-testid={`candidate-request-${request.id}`}
              data-kind={request.kind}
              data-status={request.status}
              data-overdue={request.overdue}
            >
              <TableCell className="align-top text-sm font-medium" data-testid="candidate-request-kind">
                {labels.kind(request.kind)}
              </TableCell>
              <TableCell className="min-w-40 align-top whitespace-normal">
                <PrivacyRequestStatus request={request} testIdPrefix="candidate-request" />
              </TableCell>
              <TableCell className="max-w-96 min-w-48 align-top text-sm whitespace-normal">
                {request.message ? (
                  <span
                    className="line-clamp-3 break-words whitespace-pre-wrap"
                    data-testid="candidate-request-message"
                    {...USER_CONTENT}
                  >
                    {request.message}
                  </span>
                ) : (
                  <span className="text-muted-foreground" data-testid="candidate-request-message">
                    {t("candidates.requests.noMessage")}
                  </span>
                )}
              </TableCell>
              <TableCell className={`${MONO_CLASSES} align-top`} {...USER_CONTENT}>
                {formatDate(request.created_at)}
              </TableCell>
              <TableCell className={`${MONO_CLASSES} align-top`} data-testid="candidate-request-due" {...USER_CONTENT}>
                {formatDate(request.due_at)}
              </TableCell>
              <TableCell className="text-right align-top">
                {checkCandidate &&
                  request.status === "awaiting_identity_check" &&
                  (request.kind === "export" || request.kind === "erasure") && (
                    <RequestIdentity candidate={checkCandidate} request={request} />
                  )}
                {checkCandidate &&
                  request.status === "open" &&
                  (request.kind === "export" || request.kind === "erasure") && (
                    <RequestCompletion
                      candidate={checkCandidate}
                      request={request}
                      onResult={(result, gap) => setResult(result && { result, gap })}
                    />
                  )}
                {isResolvable(request) ? (
                  <Button
                    size="sm"
                    variant="outline"
                    onClick={() => onResolve(request)}
                    data-testid="candidate-request-resolve"
                  >
                    {t("candidates.requests.resolve")}
                  </Button>
                ) : null}
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </div>
  );
}

function AiEvaluationsSection({ unit, candidate }: { unit: MeBusinessUnit; candidate: Candidate }) {
  const { t } = useTranslation();
  const me = useMe();
  const canRead = hasOrgPermission(me, "privacy.read");

  return (
    <Section
      id="candidate-ai"
      title={t("candidates.detail.aiTitle")}
      description={t("candidates.detail.aiDescription")}
    >
      {canRead ? (
        <AiEvaluations businessUnitId={unit.id} candidateId={candidate.id} />
      ) : (
        <Restricted testId="candidate-ai-restricted" text={t("candidates.detail.aiRestricted")} />
      )}
    </Section>
  );
}

function AiEvaluations({ businessUnitId, candidateId }: { businessUnitId: string; candidateId: string }) {
  const { t } = useTranslation();
  const formatDateTime = useFormatDateTime();
  const entries = useQuery(candidateAiAuditQueryOptions(businessUnitId, candidateId));

  if (entries.isPending) {
    return <QueryLoading testId="candidate-ai-loading" label={t("candidates.detail.aiLoading")} />;
  }
  if (entries.isError) {
    return (
      <QueryError
        error={entries.error}
        testId="candidate-ai-error"
        message={t("candidates.detail.aiLoadFailed")}
        retryLabel={t("candidates.retry")}
        onRetry={() => void entries.refetch()}
      />
    );
  }
  if (entries.data.items.length === 0) {
    return (
      <p
        data-testid="candidate-ai-empty"
        className="bg-card text-muted-foreground shadow-card rounded-xl border p-5 text-sm"
      >
        {t("candidates.detail.aiEmpty")}
      </p>
    );
  }
  return (
    <div className="bg-card overflow-x-auto shadow-card rounded-xl border">
      <Table data-testid="candidate-ai-table">
        <TableHeader>
          <TableRow>
            <TableHead scope="col">{t("candidates.detail.aiColumns.occurred")}</TableHead>
            <TableHead scope="col">{t("candidates.detail.aiColumns.feature")}</TableHead>
            <TableHead scope="col">{t("candidates.detail.aiColumns.model")}</TableHead>
            <TableHead scope="col">{t("candidates.detail.aiColumns.purpose")}</TableHead>
            <TableHead scope="col">{t("candidates.detail.aiColumns.evaluation")}</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {entries.data.items.map((entry) => (
            <TableRow key={entry.id} data-testid={`candidate-ai-entry-${entry.id}`}>
              <TableCell className={MONO_CLASSES} {...USER_CONTENT}>
                {formatDateTime(entry.occurred_at)}
              </TableCell>
              <TableCell className={MONO_CLASSES} {...USER_CONTENT}>
                {entry.feature}
              </TableCell>
              <TableCell className={MONO_CLASSES} {...USER_CONTENT}>
                {entry.provider} / {entry.model}
              </TableCell>
              <TableCell className="text-sm">
                {entry.purpose === "ai_scoring" || entry.purpose === "interview_recording" ? (
                  t(`privacy.purposes.${entry.purpose}.title`)
                ) : (
                  <span className={MONO_CLASSES} {...USER_CONTENT}>
                    {entry.purpose}
                  </span>
                )}
              </TableCell>
              <TableCell>
                <Badge variant="outline" className="font-normal">
                  {entry.payload_erased ? t("candidates.detail.aiPayloadErased") : t("candidates.detail.aiPayloadKept")}
                </Badge>
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </div>
  );
}

function BackLink() {
  const { t } = useTranslation();
  const fromWaitingReview = useRouterState({
    select: (state) => (state.location.state as CandidateHistoryState).fromWaitingReview,
  });
  return (
    <div className="mb-4">
      <Button asChild variant="ghost" size="sm" className="-ml-2">
        <Link
          to="/candidates"
          search={{ review: fromWaitingReview ? "waiting" : undefined }}
          data-testid="candidate-back"
        >
          <ArrowLeft size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("candidates.detail.back")}
        </Link>
      </Button>
    </div>
  );
}
