import { useState } from "react";

import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { FileClock, Plus, Upload, Users } from "lucide-react";
import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { MONO_CLASSES, USER_CONTENT, useFormatDate } from "@/components/privacy/portal-format";
import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import {
  CANDIDATE_KEYS,
  type Candidate,
  type CandidateHistoryState,
  candidatesQueryOptions,
  waitingForResumeReview,
} from "@/lib/candidates";

import { CandidateContact, CandidateName, visibleCandidateKey } from "./candidate-name";
import { ConsentSummary } from "./consent-summary";
import { CandidateDialog } from "./create-candidate-dialog";

/**
 * `/candidates` (consent, privacy, and AI audit spec §9 S9 AC 1): the active unit's candidates,
 * newest first, with their consent per purpose and the date their data is due for anonymization,
 * and "Add candidate" for users with `candidates.manage` in the unit. Candidates with a resume that
 * waits for review are counted above the table, marked on their row, and can be shown alone
 * (`?review=waiting`).
 */
export function CandidatesPage(filter: ReviewFilter) {
  const { t } = useTranslation();
  const me = useMe();
  const { unit } = useActiveBusinessUnit();
  const [creating, setCreating] = useState(false);
  const canManage = hasUnitPermission(me, unit?.id, "candidates.manage");

  return (
    <div data-testid="page-candidates" className="flex flex-col">
      <PageHeader
        title={t("nav.candidates")}
        description={t("candidates.description")}
        actions={
          <>
            {hasUnitPermission(me, unit?.id, "candidates.pii.read") ? (
              <Button size="sm" variant="outline" asChild>
                <Link to="/talent-pool" data-testid="candidates-talent-pool-link">
                  {t("talentPool.searchLink")}
                </Link>
              </Button>
            ) : null}
            {hasUnitPermission(me, unit?.id, "imports.manage") ? (
              <Button size="sm" variant="outline" asChild>
                <Link to="/candidates/import/new" data-testid="candidates-import">
                  <Upload size={16} strokeWidth={1.75} aria-hidden="true" />
                  {t("imports.title")}
                </Link>
              </Button>
            ) : null}
            {canManage ? (
              <Button size="sm" onClick={() => setCreating(true)} data-testid="candidate-create">
                <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
                {t("candidates.addCandidate")}
              </Button>
            ) : null}
          </>
        }
      />
      {/* One list per unit: switching units never shows the previous unit's candidates. */}
      {unit ? (
        <CandidatesList key={`list-${unit.id}`} businessUnitId={unit.id} canManage={canManage} {...filter} />
      ) : null}
      {unit && canManage ? (
        <CandidateDialog key={`create-${unit.id}`} unit={unit} open={creating} onOpenChange={setCreating} />
      ) : null}
    </div>
  );
}

type ReviewFilter = {
  waitingOnly: boolean;
  onWaitingOnlyChange: (waitingOnly: boolean) => void;
};

function CandidatesList({
  businessUnitId,
  canManage,
  waitingOnly,
  onWaitingOnlyChange,
}: ReviewFilter & { businessUnitId: string; canManage: boolean }) {
  const { t } = useTranslation();
  const candidates = useQuery(candidatesQueryOptions(businessUnitId));

  if (candidates.isPending) {
    return <QueryLoading testId="candidates-loading" label={t("candidates.loading")} />;
  }
  if (candidates.isError) {
    return (
      <QueryError
        error={candidates.error}
        testId="candidates-error"
        message={t("candidates.loadFailed")}
        retryLabel={t("candidates.retry")}
        onRetry={() => void candidates.refetch()}
      />
    );
  }
  const waiting = waitingForResumeReview(candidates.data.items);
  if (candidates.data.items.length === 0 && !waitingOnly) {
    return (
      <EmptyState
        icon={Users}
        title={t("candidates.empty.title")}
        description={t(canManage ? "candidates.empty.descriptionManage" : "candidates.empty.description")}
      />
    );
  }
  const shown = waitingOnly ? waiting : candidates.data.items;
  return (
    <div className="flex flex-col gap-4">
      {waiting.length > 0 || waitingOnly ? (
        <div
          className="bg-card flex flex-wrap items-center justify-between gap-3 shadow-card rounded-xl border px-4 py-3"
          data-testid="candidates-review-notice"
        >
          <p className="text-sm font-medium" data-testid="candidates-review-notice-text">
            {waiting.length > 0
              ? t("candidates.reviewWaiting.notice", { count: waiting.length })
              : t("candidates.reviewWaiting.none")}
          </p>
          <Button
            size="sm"
            variant="outline"
            onClick={() => onWaitingOnlyChange(!waitingOnly)}
            data-testid="candidates-review-filter"
          >
            {waitingOnly
              ? t("candidates.reviewWaiting.showAll")
              : t("candidates.reviewWaiting.showOnly", { count: waiting.length })}
          </Button>
        </div>
      ) : null}
      {shown.length > 0 ? (
        <div className="bg-card overflow-x-auto shadow-card rounded-xl border">
          <Table data-testid="candidates-table">
            <TableHeader>
              <TableRow>
                <TableHead scope="col">{t("candidates.columns.name")}</TableHead>
                <TableHead scope="col">{t("candidates.columns.identity")}</TableHead>
                <TableHead scope="col">{t("candidates.columns.consent")}</TableHead>
                <TableHead scope="col">{t("candidates.columns.retentionUntil")}</TableHead>
                <TableHead scope="col">{t("candidates.columns.added")}</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {shown.map((candidate) => (
                <CandidateRow key={candidate.id} candidate={candidate} waitingOnly={waitingOnly} />
              ))}
            </TableBody>
          </Table>
        </div>
      ) : null}
    </div>
  );
}

function CandidateRow({ candidate, waitingOnly }: { candidate: Candidate; waitingOnly: boolean }) {
  const formatDate = useFormatDate();
  const { t } = useTranslation();
  const pendingReviews = candidate.resume?.pending_review_count ?? 0;
  const keys = CANDIDATE_KEYS.filter((field) => visibleCandidateKey(candidate, field));
  return (
    <TableRow data-testid={`candidate-row-${candidate.id}`}>
      <TableCell className="max-w-64 align-top whitespace-normal">
        <div className="flex items-center gap-3">
          <PersonAvatar id={candidate.id} name={candidate.full_name} />
          <Link
            to="/candidates/$candidateId"
            params={{ candidateId: candidate.id }}
            // The candidate page's "Back to candidates" link returns to the filtered list.
            state={(previous) => ({
              ...previous,
              ...({ fromWaitingReview: waitingOnly } satisfies CandidateHistoryState),
            })}
            className="text-foreground block min-w-0 truncate font-semibold underline-offset-4 hover:underline"
            data-testid="candidate-row-link"
            // The cell truncates long names; the title shows the whole name on hover (FRONTEND_GUIDELINES §4.A).
            // The title is the candidate's name, so the link is user content; the erased placeholder is not.
            {...(candidate.full_name == null ? {} : { title: candidate.full_name, ...USER_CONTENT })}
          >
            <CandidateName candidate={candidate} testId="candidate-row-name" />
          </Link>
        </div>
        {pendingReviews > 0 ? (
          <p
            className="text-ember-foreground mt-1.5 flex items-start gap-1.5 text-xs font-semibold"
            data-testid="candidate-row-review-waiting"
          >
            <FileClock size={16} strokeWidth={1.75} aria-hidden="true" className="shrink-0" />
            {t("candidates.reviewWaiting.mark", { count: pendingReviews })}
          </p>
        ) : null}
      </TableCell>
      <TableCell className="max-w-64 align-top text-sm break-all whitespace-normal">
        <dl className="grid gap-1">
          {keys.map((field) => (
            <div key={field}>
              <dt className="text-muted-foreground text-xs">{t(`candidates.detail.fields.${field}`)}</dt>
              <dd>
                <CandidateContact candidate={candidate} field={field} testId={`candidate-row-${field}`} />
              </dd>
            </div>
          ))}
        </dl>
        {candidate.privacy_notice?.overdue ? (
          <p
            className="text-destructive mt-1 text-xs font-medium break-normal"
            data-testid="candidate-row-notice-overdue"
          >
            {t("candidates.notice.overdue")}{" "}
            {candidate.privacy_notice.due_at ? (
              <time
                className={`${MONO_CLASSES} whitespace-nowrap`}
                dateTime={candidate.privacy_notice.due_at}
                {...USER_CONTENT}
              >
                {formatDate(candidate.privacy_notice.due_at)}
              </time>
            ) : null}
          </p>
        ) : null}
      </TableCell>
      <TableCell className="align-top">
        <ConsentSummary consents={candidate.consents} testIdPrefix="candidate-row-consent" />
      </TableCell>
      <TableCell className={`${MONO_CLASSES} align-top`} data-testid="candidate-row-retention" {...USER_CONTENT}>
        {formatDate(candidate.retention_until)}
      </TableCell>
      <TableCell className={`${MONO_CLASSES} align-top`} data-testid="candidate-row-added" {...USER_CONTENT}>
        {formatDate(candidate.created_at)}
      </TableCell>
    </TableRow>
  );
}
