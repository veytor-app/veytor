import { useEffect, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { ArrowLeft } from "lucide-react";
import { useTranslation } from "react-i18next";

import { IdealDisc } from "@/components/assessments/ideal-disc";
import { JobReferral } from "@/components/referrals/job-referral";
import type { UnitSwitch, UnsavedInUnit } from "@/components/shell/leave-guard";
import { NotFoundContent } from "@/components/shell/not-found-page";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { hasUnitPermission, useMe } from "@/lib/access";
import type { MeBusinessUnit } from "@/lib/active-business-unit";
import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { jobQueryOptions } from "@/lib/jobs/api";
import { type JobTransition, transitionJob } from "@/lib/jobs/workflow";
import { onlineWrites } from "@/lib/not-sent";
import { canEditScreening } from "@/lib/screening-questions";

import { JobDetails } from "./job-details";
import { JobEditor } from "./job-editor";
import { JobStatusBadge } from "./job-status-badge";
import { JobValidThrough } from "./job-valid-through";
import { JobWorkflow, type WorkflowActions } from "./job-workflow";
import { ScreeningSection } from "./screening/screening-section";
import { USER_CONTENT } from "./user-content";

/**
 * `/jobs/{job_id}` (job requisitions spec §9 S5 AC 2): a job of the active business unit, in the
 * editor while it is a `draft` and the user has `jobs.manage` in the unit, read-only otherwise. A
 * job of another unit or organization is not found (`404`).
 */
export function JobPage(props: UnitJobPageProps) {
  // One page per unit and job: switching units never shows the previous unit's job.
  return <UnitJobPage key={`${props.unit.id}:${props.jobId}`} {...props} />;
}

type UnitJobPageProps = {
  unit: MeBusinessUnit;
  jobId: string;
  onUnsavedChange: (unsaved: UnsavedInUnit | null) => void;
  unitSwitch: UnitSwitch | null;
};

function UnitJobPage({ unit, jobId, onUnsavedChange, unitSwitch }: UnitJobPageProps) {
  const { t } = useTranslation();
  const me = useMe();
  const job = useQuery(jobQueryOptions(unit.id, jobId));
  const queryClient = useQueryClient();
  // A save whose answer was lost marks the cached job, which may not be what the server holds. The
  // page then waits for a new read, so the editor never starts from it.
  const [outdatedAt] = useState(() => {
    const state = queryClient.getQueryState(jobQueryOptions(unit.id, jobId).queryKey);
    return state?.isInvalidated ? state.dataUpdatedAt : null;
  });
  const outdated = job.dataUpdatedAt === outdatedAt;
  // The open posting whose date was refused because the job had closed: the card stays to say so.
  const [dateRefused, setDateRefused] = useState(false);
  // The job whose screening save was refused: its editor stays, with the message and the texts.
  const [screeningRefused, setScreeningRefused] = useState<string | null>(null);
  // One per action: the unknown outcome of one says nothing about another that was never sent.
  const [writes] = useState(() => new Map<string, ReturnType<typeof onlineWrites>>());
  const mutation = useMutation({
    mutationFn: (transition: JobTransition) => {
      const action = "openingId" in transition ? `${transition.action}:${transition.openingId}` : transition.action;
      const write = writes.get(action) ?? onlineWrites(isWriteOutcomeUnknown);
      writes.set(action, write);
      return write(() => transitionJob(queryClient, unit.id, jobId, transition));
    },
  });

  // The page's editors report apart: one that turns clean must not clear what another still holds.
  const [editorUnsaved, setEditorUnsaved] = useState<UnsavedInUnit | null>(null);
  const [screeningUnsaved, setScreeningUnsaved] = useState<UnsavedInUnit | null>(null);
  const unsaved = editorUnsaved ?? screeningUnsaved;
  useEffect(() => {
    onUnsavedChange(unsaved);
    return () => onUnsavedChange(null);
  }, [unsaved, onUnsavedChange]);

  // One question at a time about a unit switch: the screening editor asks only when it alone holds edits.
  const onlyScreening = screeningUnsaved !== null && editorUnsaved === null;

  const pendingWithoutId = job.data?.status === "pending_approval" && !job.data.pending_approval?.id;
  const refetchJob = job.refetch;
  useEffect(() => {
    if (pendingWithoutId) void refetchJob();
  }, [pendingWithoutId, refetchJob]);

  if (job.isPending || (outdated && !job.isError)) {
    return (
      <div data-testid="page-job">
        <BackLink />
        {job.fetchStatus === "paused" ? (
          // Offline, the read waits for the connection: a skeleton alone would not say why.
          <p role="status" data-testid="job-offline" className="bg-card shadow-card rounded-xl border p-5 text-sm">
            {t("jobs.editor.offline")}
          </p>
        ) : (
          <QueryLoading testId="job-loading" label={t("jobs.editor.loading")} />
        )}
      </div>
    );
  }
  if (job.isError && isApiError(job.error) && job.error.status === 404) {
    return <NotFoundContent />;
  }
  // A failed read of a job already shown keeps the editor and what was typed in it; only a refused
  // read replaces it.
  const refused = isApiError(job.error) && [401, 403].includes(job.error.status);
  if (!job.data || refused || outdated) {
    return (
      <div data-testid="page-job">
        <BackLink />
        <QueryError
          error={job.error}
          testId="job-error"
          message={t("jobs.editor.loadFailed")}
          retryLabel={t("jobs.retry")}
          onRetry={() => void job.refetch()}
        />
      </div>
    );
  }

  const canManage = hasUnitPermission(me, unit.id, "jobs.manage");
  const editable = job.data.status === "draft" && canManage;
  // The one content member an open job still changes.
  const extendable = job.data.status === "open" && canManage;
  const actions: WorkflowActions = {
    busy: mutation.isPending,
    error: mutation.error,
    run: mutation.mutate,
  };
  const workflow = (draftLocked = false) => (
    <JobWorkflow
      job={job.data}
      me={me}
      businessUnitId={unit.id}
      editable={editable}
      draftLocked={draftLocked}
      actions={actions}
    />
  );

  return (
    <div data-testid="page-job" data-job-id={job.data.id} data-editable={editable} className="flex flex-col">
      <BackLink />
      <PageHeader
        title={
          <span className="flex flex-wrap items-center gap-3">
            <span data-testid="job-heading" {...USER_CONTENT}>
              {job.data.title}
            </span>
            <JobStatusBadge status={job.data.status} testId="job-status" />
          </span>
        }
        description={
          editable
            ? t("jobs.editor.description")
            : job.data.status === "pending_approval" && hasUnitPermission(me, unit.id, "jobs.approve")
              ? t("jobs.workflow.reviewDescription")
              : canManage
                ? t(extendable ? "jobs.editor.readOnlyOpen" : "jobs.editor.readOnlyNotDraft")
                : t("jobs.editor.readOnlyNoPermission")
        }
      />
      {hasUnitPermission(me, unit.id, "applications.read") && (
        <div className="mb-4 flex flex-wrap gap-2">
          <Button asChild variant="outline" size="sm">
            <Link to="/jobs/$jobId/pipeline" params={{ jobId }} search={{}} data-testid="job-pipeline-link">
              {t("nav.pipeline")}
            </Link>
          </Button>
          <Button asChild variant="outline" size="sm">
            <Link to="/jobs/$jobId/matches" params={{ jobId }} search={{}} data-testid="job-matches-link">
              {t("jobs.matching.pageTitle")}
            </Link>
          </Button>
        </div>
      )}
      {job.data.status === "open" && hasUnitPermission(me, unit.id, "referrals.create") && (
        <JobReferral businessUnitId={unit.id} jobId={jobId} />
      )}
      {hasUnitPermission(me, unit.id, "assessments.read") && (
        <IdealDisc
          unit={unit.id}
          job={job.data}
          editable={canManage && job.data.status !== "closed" && job.data.status !== "filled"}
        />
      )}
      {editable ? (
        <JobEditor
          businessUnitId={unit.id}
          job={job.data}
          unitCurrency={unit.currency_code}
          transitioning={actions.busy}
          workflow={workflow}
          onUnsavedChange={setEditorUnsaved}
          unitSwitch={onlyScreening ? null : unitSwitch}
        />
      ) : (
        <div className="flex flex-col gap-6">
          {workflow()}
          {extendable || dateRefused ? (
            <JobValidThrough
              businessUnitId={unit.id}
              job={job.data}
              open={extendable}
              onRefused={() => setDateRefused(true)}
              onUnsavedChange={setEditorUnsaved}
              unitSwitch={onlyScreening ? null : unitSwitch}
            />
          ) : null}
          <JobDetails
            job={job.data}
            showValidThrough={!extendable}
            {...(canManage ? { openingActions: actions } : {})}
          />
        </div>
      )}
      {(canEditScreening(me, unit.id, job.data.status) || screeningRefused === job.data.id) && (
        <div className="mt-6">
          <ScreeningSection
            key={`${unit.id}/${job.data.id}`}
            onRefused={() => setScreeningRefused(job.data.id)}
            unitId={unit.id}
            job={job.data}
            onUnsavedChange={setScreeningUnsaved}
            unitSwitch={onlyScreening ? unitSwitch : null}
          />
        </div>
      )}
    </div>
  );
}

function BackLink() {
  const { t } = useTranslation();
  return (
    <div className="mb-4">
      <Button asChild variant="ghost" size="sm" className="-ml-2">
        <Link to="/jobs" data-testid="job-back">
          <ArrowLeft size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("jobs.editor.back")}
        </Link>
      </Button>
    </div>
  );
}
