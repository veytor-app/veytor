import { useEffect, useLayoutEffect, useRef, useState } from "react";

import { useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { FitBreakdown } from "@/components/matching/fit-breakdown";
import { OfferSection } from "@/components/offers/offer-section";
import { ResumeSection } from "@/components/resumes/resume-section";
import { InterviewsSection } from "@/components/scheduling/interviews-section";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import { hasUnitPermission, useMe } from "@/lib/access";
import { isApiError } from "@/lib/api-client";
import { readInBackground, refreshActive } from "@/lib/background-reads";
import { candidateDocumentsQueryOptions } from "@/lib/fast-apply";
import { applicationOffersQuery } from "@/lib/offers/api";
import { applicationQuery, pipelineKey, stagesQuery } from "@/lib/pipeline/api";
import { scorecardsQuery } from "@/lib/pipeline/scorecards";
import { shouldRetryQuery } from "@/lib/query-client";
import { resumeParsesQuery } from "@/lib/resume-matching";

import { ApplicationAssessments, ApplicationHistory } from "./application-assessments";
import { ApplicationIntakeSection } from "./application-intake";
import { ApplicationScorecardsSection } from "./application-scorecards";
import { AutomationRuns } from "./automation-runs";
import { cardName, pipelineError, stageName } from "./labels";
import { RecordedInterviews } from "./recorded-interviews";
import { DrawerDraft, useScorecardDraft } from "./scorecard-sheet";

export function ApplicationSheet({
  unit,
  job,
  applicationId,
  close,
  restoreFocus,
}: {
  unit: string;
  job: string;
  applicationId?: string | undefined;
  close: () => void;
  restoreFocus: () => void;
}) {
  const { t } = useTranslation();
  const viewer = useMe();
  return (
    <Sheet
      open={Boolean(applicationId)}
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <SheetContent
        closeLabel={t("pipeline.close")}
        closeTestId="pipeline-application-close"
        className="w-full overflow-y-auto sm:max-w-lg"
        data-testid="pipeline-application-sheet"
        onCloseAutoFocus={(event) => {
          event.preventDefault();
          restoreFocus();
        }}
      >
        <SheetHeader>
          <SheetTitle className="text-muted-foreground font-sans text-sm font-semibold tracking-normal">
            {t("pipeline.application")}
          </SheetTitle>
          <SheetDescription className="sr-only">{t("pipeline.applicationDescription")}</SheetDescription>
        </SheetHeader>
        {applicationId && (
          <ApplicationDetails
            key={`${viewer?.organization.id}:${viewer?.user?.id}:${unit}:${job}:${applicationId}`}
            unit={unit}
            job={job}
            id={applicationId}
          />
        )}
      </SheetContent>
    </Sheet>
  );
}

function ApplicationDetails({ unit, job, id }: { unit: string; job: string; id: string }) {
  const { t } = useTranslation();
  const me = useMe();
  const client = useQueryClient();
  const application = useQuery(applicationQuery(unit, id));
  const pending = application.data?.automation_runs.some(({ status }) => status === "pending" || status === "sending");
  useEffect(() => {
    if (!pending) return;
    const timer = setInterval(() => {
      const key = [...pipelineKey(unit), "application", id];
      if (!client.isFetching({ queryKey: key })) void refreshActive(client, key).catch(() => undefined);
    }, 2000);
    return () => clearInterval(timer);
  }, [client, unit, id, pending]);
  const valid = application.data?.job_id === job;
  // The drawer key scopes confirmation to this viewer, unit, job and application.
  // A transient reset failure can outlast every retry. Keep observers active so
  // the next live refresh supplies background metadata even after that error.
  const [confirmed, setConfirmed] = useState(valid);
  const recovering = application.isPending || (application.isError && shouldRetryQuery(0, application.error));
  useEffect(() => {
    if (!recovering) setConfirmed(valid);
  }, [recovering, valid]);
  const enabled = recovering ? confirmed : valid;
  const scorecards = useQuery({ ...scorecardsQuery(unit, id), enabled });
  const stages = useQuery({ ...stagesQuery(unit, job), enabled });
  const draft = useScorecardDraft();
  const { open, setOpen, setDrafts, setRecommendation, setNotes } = draft;
  const denied = [application.error, scorecards.error, stages.error].some(
    (error) => isApiError(error) && [401, 403, 404].includes(error.status),
  );
  const erased = application.data?.candidate.anonymized;
  // A submitted member stays on the panel: what was typed is kept when another tab submitted first.
  const onPanel = scorecards.data?.stages
    .find((entry) => entry.stage_id === open)
    ?.panel.some((member) => member.user.id === me?.user?.id);
  useEffect(() => {
    if (denied || (application.isSuccess && !valid)) setOpen(undefined);
    if (!open || denied || erased || (scorecards.isSuccess && !onPanel)) {
      setDrafts({});
      setRecommendation(undefined);
      setNotes("");
    }
  }, [
    open,
    denied,
    erased,
    application.isSuccess,
    valid,
    scorecards.isSuccess,
    onPanel,
    setOpen,
    setDrafts,
    setRecommendation,
    setNotes,
  ]);
  // The offers have their own query key, which the board's reset leaves alone. They are dropped
  // here when this viewer loses the application, and once when the candidate turns out erased.
  const lost =
    [application.error, stages.error].some((error) => isApiError(error) && [401, 403, 404].includes(error.status)) ||
    (application.isSuccess && !valid);
  const [wiped, setWiped] = useState(false);
  useEffect(() => {
    if (lost || (erased && !wiped)) {
      client.removeQueries({ queryKey: applicationOffersQuery(unit, id).queryKey });
    }
    // The section mounts again below: that read is the app's, not the user's.
    if (erased && !wiped && !lost && confirmed && hasUnitPermission(me, unit, "offers.read")) {
      readInBackground(client, applicationOffersQuery(unit, id));
    }
    if (erased) setWiped(true);
  }, [client, me, unit, id, lost, erased, wiped, confirmed]);
  // A reload of the same application must not unmount the offer section: it would close its
  // dialogs and lose what was typed, and a share link that is shown only once.
  const offers = confirmed && !lost && (!erased || wiped);
  // The assessments follow the same rule: erasure and lost access drop the scores at once, and a
  // reload keeps the dialogs and the share link.
  const assessments = offers && hasUnitPermission(me, unit, "assessments.read");

  // The resume section stays mounted while the application is loaded again, as the stages and
  // scorecards reads do: mounting it again would read without the background marker and close an
  // open viewer.
  const current = valid && !application.data?.candidate.anonymized ? application.data?.candidate.id : undefined;
  const [remembered, setRemembered] = useState(current);
  useEffect(() => {
    if (application.data) setRemembered(current);
  }, [application.data, current]);
  const gone = [application.error, stages.error].some((error) => error && !shouldRetryQuery(0, error));
  const kept = application.data ? current : recovering ? remembered : undefined;
  // A panelist sees the recorded interviews through the scorecards, which a reload may reset too.
  const panelRead = scorecards.isSuccess
    ? scorecards.data
    : scorecards.isError && !shouldRetryQuery(0, scorecards.error)
      ? null
      : undefined;
  const [panels, setPanels] = useState(panelRead);
  useEffect(() => {
    if (panelRead !== undefined) setPanels(panelRead);
  }, [panelRead]);
  const candidate = gone || !hasUnitPermission(me, unit, "candidates.read") ? undefined : kept;
  // A candidate merge gives the open application another candidate: the app's reads, not the
  // user's. A layout effect runs before the section subscribes, so its queries join these reads.
  const read = useRef(candidate);
  useLayoutEffect(() => {
    if (!candidate) return;
    if (read.current && read.current !== candidate) {
      readInBackground(client, resumeParsesQuery(unit, candidate));
      readInBackground(client, candidateDocumentsQueryOptions(unit, candidate));
    }
    read.current = candidate;
  }, [client, unit, candidate]);
  const loading = application.isPending || (valid && stages.isPending);
  const failed = application.isError ? application : stages.isError ? stages : undefined;
  const ready = !loading && !failed && valid ? application.data : undefined;
  const [stageId, setStageId] = useState(ready?.stage_id);
  useEffect(() => {
    if (ready) setStageId(ready.stage_id);
  }, [ready]);
  const status = loading ? (
    <QueryLoading testId="pipeline-application-loading" label={t("pipeline.loading")} />
  ) : failed ? (
    <QueryError
      error={failed.error}
      testId="pipeline-application-error"
      message={pipelineError(t, failed.error)}
      retryLabel={t("pipeline.retry")}
      onRetry={() => void failed.refetch()}
    />
  ) : !ready ? (
    <p className="px-6" role="alert">
      {t("pipeline.applicationUnavailable")}
    </p>
  ) : null;
  const name = (stage: string) =>
    stageName(
      t,
      stages.data?.items.find(({ id }) => id === stage),
    );
  // Each child keeps its place while the application reloads, so React keeps the offer section.
  return (
    <div className={ready ? "space-y-6 px-6 pb-6" : undefined}>
      {status}
      {ready && (
        <>
          <div className="flex items-center gap-4">
            <PersonAvatar id={ready.candidate.id} name={ready.candidate.full_name} size="lg" />
            <div className="min-w-0">
              <h3 className="font-display text-2xl font-bold tracking-tight break-words">
                <bdi {...USER_CONTENT}>{cardName(t, ready)}</bdi>
              </h3>
              <p className="text-muted-foreground text-sm" data-testid="pipeline-application-stage">
                {t("pipeline.currentStage", { stage: name(ready.stage_id) })}
              </p>
            </div>
          </div>
        </>
      )}
      {/*
        The fit is derived from the candidate's data: an anonymized candidate has none. It stays
        mounted while the application is loaded again, as the resume below does: mounting it again
        would read without the background marker and forget a requested scoring.
      */}
      {!gone && kept && (
        <div hidden={!ready}>
          <FitBreakdown
            key={id}
            unit={unit}
            candidateId={kept}
            applicationId={id}
            canManage={hasUnitPermission(me, unit, "applications.manage")}
            canReadCandidate={hasUnitPermission(me, unit, "candidates.read")}
          />
        </div>
      )}
      {ready && (
        <>
          {ready.intake && (
            <ApplicationIntakeSection intake={ready.intake} unit={unit} candidate={ready.candidate.id} />
          )}
          {/* A mailed-in resume leaves no submission, so the application states its source itself. */}
          {!ready.intake && ready.source === "email" && (
            <p className="text-sm" data-testid="application-source">
              <span className="text-muted-foreground">{t("jobs.fastApply.intake.source")}: </span>
              {t("jobs.fastApply.intake.sources.email")}
            </p>
          )}
        </>
      )}
      {/* The resume is the candidate's data: an erased candidate has none. */}
      {candidate && (
        <div hidden={!ready}>
          <ResumeSection
            key={candidate}
            unit={unit}
            candidateId={candidate}
            applicationId={id}
            resumeDocumentId={application.data?.resume_document_id}
            resumeReadAt={application.dataUpdatedAt}
            canSelect={hasUnitPermission(me, unit, "applications.manage")}
            canManage={hasUnitPermission(me, unit, "candidates.manage")}
            reloading={application.isPending}
          />
        </div>
      )}
      {/* Hidden, not unmounted, during a reload: a share link is shown only once. */}
      {assessments && (
        <div hidden={Boolean(status)} className="space-y-6 empty:hidden">
          <ApplicationAssessments
            unit={unit}
            application={id}
            viewer={`${me?.organization.id}:${me?.user?.id}`}
            stages={stages.data?.items ?? []}
            currentStageId={ready?.stage_id ?? stageId ?? ""}
            canManage={hasUnitPermission(me, unit, "assessments.manage")}
            history={ready?.history}
            name={name}
          />
        </div>
      )}
      {ready && (
        <>
          {!hasUnitPermission(me, unit, "assessments.read") && (
            <ApplicationHistory history={ready.history} name={name} />
          )}
          <AutomationRuns runs={ready.automation_runs} history={ready.history} stageName={name} />
        </>
      )}
      {/* Hidden, not unmounted, so a booking link that is shown once stays during a reload. */}
      <div hidden={Boolean(status)} className="empty:hidden">
        <InterviewsSection unit={unit} applicationId={id} />
        {/* Mounted through a reload too: mounting it again would read without the background
            marker and close its upload dialog. */}
        {!gone && kept && (
          <RecordedInterviews
            key={id}
            unit={unit}
            applicationId={id}
            jobId={job}
            stageId={application.data?.stage_id ?? ""}
            candidateId={kept}
            scorecards={(panelRead === undefined ? panels : panelRead) ?? undefined}
          />
        )}
      </div>
      {/* Hidden, not unmounted, while the application is not shown: the candidate may have been
          erased since the last read. */}
      {offers && (
        <div hidden={Boolean(status)} className="empty:hidden">
          <OfferSection unit={unit} job={job} applicationId={id} />
        </div>
      )}
      {ready && (
        <DrawerDraft.Provider value={draft}>
          <ApplicationScorecardsSection
            scorecards={scorecards.isSuccess ? scorecards.data : undefined}
            unit={unit}
            applicationId={id}
            canManage={hasUnitPermission(me, unit, "applications.manage")}
            stageName={name}
          />
        </DrawerDraft.Provider>
      )}
    </div>
  );
}
