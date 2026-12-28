import { useState } from "react";

import { useQuery } from "@tanstack/react-query";

import { CalendarClock } from "lucide-react";
import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { useFormatDateTime } from "@/components/privacy/portal-format";
import { MyInterviews } from "@/components/scheduling/my-interviews";
import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { type ScorecardRequest, type ScorecardStatus, scorecardRequestsQuery } from "@/lib/pipeline/scorecards";

import { scorecardError, stageName } from "./labels";
import { ScorecardSheet } from "./scorecard-sheet";

/**
 * The signed-in user's own interviews, and the scorecard list of an interviewer (spec §7.7):
 * requested first, then submitted.
 */
export function InterviewsList() {
  const { t } = useTranslation();
  const me = useMe();
  const { unit } = useActiveBusinessUnit();
  return (
    <div data-testid="page-interviews">
      <PageHeader title={t("nav.interviews")} description={t("interviews.description")} />
      <MyInterviews />
      {unit && hasUnitPermission(me, unit.id, "interviews.feedback.write") ? (
        <UnitInterviews key={unit.id} unit={unit.id} />
      ) : null}
    </div>
  );
}

function UnitInterviews({ unit }: { unit: string }) {
  const { t } = useTranslation();
  const requested = useQuery(scorecardRequestsQuery(unit, "requested"));
  const submitted = useQuery(scorecardRequestsQuery(unit, "submitted"));
  const [open, setOpen] = useState<ScorecardRequest>();
  const failed = requested.isError ? requested : submitted.isError ? submitted : undefined;
  const loading = requested.isPending || submitted.isPending;
  const empty = requested.data?.items.length === 0 && submitted.data?.items.length === 0;
  return (
    <>
      {loading && !failed && <QueryLoading testId="interviews-loading" label={t("pipeline.loading")} />}
      {failed && (
        <QueryError
          error={failed.error}
          testId="interviews-error"
          message={scorecardError(t, failed.error)}
          retryLabel={t("pipeline.retry")}
          onRetry={() => void failed.refetch()}
        />
      )}
      {empty && (
        <EmptyState
          icon={CalendarClock}
          title={t("interviews.empty.title")}
          description={t("interviews.empty.description")}
        />
      )}
      {requested.data && requested.data.items.length > 0 && (
        <RequestGroup status="requested" items={requested.data.items} onOpen={setOpen} />
      )}
      {submitted.data && submitted.data.items.length > 0 && (
        <RequestGroup status="submitted" items={submitted.data.items} onOpen={setOpen} />
      )}
      {open && (
        <ScorecardSheet
          unit={unit}
          applicationId={open.application_id}
          stageId={open.stage.id}
          stageLabel={stageName(t, open.stage)}
          close={() => setOpen(undefined)}
        />
      )}
    </>
  );
}

function RequestGroup({
  status,
  items,
  onOpen,
}: {
  status: ScorecardStatus;
  items: ScorecardRequest[];
  onOpen: (request: ScorecardRequest) => void;
}) {
  const { t } = useTranslation();
  const formatDate = useFormatDateTime();
  return (
    <section className="mb-6" data-testid={`interviews-${status}`}>
      <h2 className="font-display mb-2 text-xl font-bold">{t(`interviews.group.${status}`)}</h2>
      <ul className="bg-card divide-y shadow-card rounded-xl border">
        {items.map((request) => {
          const date = status === "submitted" ? request.submitted_at : request.requested_at;
          return (
            <li key={request.id}>
              <button
                type="button"
                className="hover:bg-secondary focus-visible:ring-ring/50 flex w-full flex-wrap items-center justify-between gap-2 p-3 text-start text-sm focus-visible:ring-[3px] focus-visible:outline-none"
                data-testid={`interviews-request-${request.id}`}
                onClick={() => onOpen(request)}
              >
                <PersonAvatar id={request.candidate.id} name={request.candidate.full_name} />
                <span className="min-w-0 flex-1">
                  <span className="block font-medium break-words">
                    <bdi {...USER_CONTENT}>{request.candidate.full_name ?? t("pipeline.maskedCandidate")}</bdi>
                  </span>
                  <span className="text-muted-foreground block break-words">
                    <bdi {...USER_CONTENT}>{request.job.title}</bdi> · {stageName(t, request.stage)}
                  </span>
                </span>
                {date && (
                  <time dateTime={date} className="text-muted-foreground text-xs tabular-nums">
                    {formatDate(date)}
                  </time>
                )}
              </button>
            </li>
          );
        })}
      </ul>
    </section>
  );
}
