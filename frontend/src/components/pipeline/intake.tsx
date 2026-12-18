import { useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { CandidateDialog } from "@/components/candidates/create-candidate-dialog";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { useFormatDate } from "@/components/privacy/portal-format";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { hasUnitPermission, useMe } from "@/lib/access";
import type { MeBusinessUnit } from "@/lib/active-business-unit";
import { isApiError } from "@/lib/api-client";
import { type Candidate, candidatesQueryOptions } from "@/lib/candidates";
import { jobsQueryOptions } from "@/lib/jobs/api";
import { addApplication, candidateApplicationsQuery, pipelineKey } from "@/lib/pipeline/api";
import { bindToIdentity } from "@/lib/session";

import { pipelineError } from "./labels";

function useIntake(unit: string, done: () => void) {
  const client = useQueryClient();
  return useMutation({
    mutationFn: async ({
      job,
      candidate,
      identity,
    }: {
      job: string;
      candidate: string;
      identity: ReturnType<typeof bindToIdentity>;
    }) => {
      const application = await identity(() => addApplication(unit, job, candidate));
      if (!application) return identity;
      await identity(() => client.invalidateQueries({ queryKey: pipelineKey(unit) }));
      return identity;
    },
    onSuccess: (identity) => {
      identity(done);
    },
  });
}

function IntakeError({
  error,
  job,
  inspect,
}: {
  error: unknown;
  job: string;
  inspect?: ((id: string) => void) | undefined;
}) {
  const { t } = useTranslation();
  if (!error) return null;
  const id = isApiError(error) ? error.pipelineConflict?.application_id : undefined;
  return (
    <div role="alert" className="space-y-2 text-sm" data-testid="pipeline-intake-error">
      <p>{pipelineError(t, error)}</p>
      {id &&
        (inspect ? (
          <Button variant="outline" size="sm" data-testid="pipeline-existing-application" onClick={() => inspect(id)}>
            {t("pipeline.intake.viewExisting")}
          </Button>
        ) : (
          <Button asChild variant="outline" size="sm">
            <Link
              to="/jobs/$jobId/pipeline"
              params={{ jobId: job }}
              search={{ application: id }}
              data-testid="pipeline-existing-application"
            >
              {t("pipeline.intake.viewExisting")}
            </Link>
          </Button>
        ))}
    </div>
  );
}

export function AddCandidateDialog({
  unit: businessUnit,
  job,
  canCreate,
  close,
  inspect,
}: {
  unit: MeBusinessUnit;
  job: string;
  canCreate: boolean;
  close: () => void;
  inspect: (id: string) => void;
}) {
  const unit = businessUnit.id;
  const { t, i18n } = useTranslation();
  const [create, setCreate] = useState(false);
  const [filter, setFilter] = useState("");
  const [candidate, setCandidate] = useState("");
  const [created, setCreated] = useState<Candidate>();
  const candidates = useQuery(candidatesQueryOptions(unit));
  const intake = useIntake(unit, close);
  const query = filter.trim().toLocaleLowerCase(i18n.language);
  const options = (candidates.data?.items ?? []).filter(
    (item) =>
      !item.anonymized_at &&
      (!query ||
        item.id === candidate ||
        item.full_name?.toLocaleLowerCase(i18n.language).includes(query) ||
        item.email?.toLocaleLowerCase(i18n.language).includes(query)),
  );
  if (created && !options.some((item) => item.id === created.id)) options.unshift(created);
  if (create) {
    return (
      <CandidateDialog
        unit={businessUnit}
        open
        onOpenChange={setCreate}
        onCreated={(item, identity) => {
          setCreated(item);
          setCandidate(item.id);
          setFilter("");
          setCreate(false);
          intake.mutate({ job, candidate: item.id, identity });
        }}
      />
    );
  }
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !intake.isPending) close();
      }}
    >
      <DialogContent
        className="top-[50%] max-h-[calc(100dvh-2rem)] -translate-y-1/2 grid-cols-1 overflow-y-auto"
        data-testid="pipeline-intake-dialog"
      >
        <form
          className="flex min-w-0 flex-col gap-4 p-6"
          onSubmit={(event) => {
            event.preventDefault();
            if (candidate && !intake.isPending) intake.mutate({ job, candidate, identity: bindToIdentity() });
          }}
        >
          <DialogTitle className="font-display">{t("pipeline.intake.addCandidate")}</DialogTitle>
          <DialogDescription>{t("pipeline.intake.candidateDescription")}</DialogDescription>
          {candidates.isError && (
            <QueryError
              error={candidates.error}
              testId="pipeline-candidate-options-error"
              message={pipelineError(t, candidates.error)}
              retryLabel={t("pipeline.retry")}
              onRetry={() => void candidates.refetch()}
            />
          )}
          <div className="grid min-w-0 grid-cols-1 gap-2">
            <Label htmlFor="pipeline-candidate-search">{t("pipeline.intake.search")}</Label>
            <Input
              id="pipeline-candidate-search"
              autoComplete="off"
              value={filter}
              onChange={(event) => setFilter(event.target.value)}
              data-testid="pipeline-candidate-search"
              disabled={intake.isPending}
            />
            <Select value={candidate} disabled={intake.isPending || options.length === 0} onValueChange={setCandidate}>
              <SelectTrigger
                className="min-h-9 w-full min-w-0 whitespace-normal data-[size=default]:h-auto *:data-[slot=select-value]:line-clamp-none *:data-[slot=select-value]:min-w-0"
                data-testid="pipeline-candidate-select"
                aria-label={t("pipeline.intake.chooseCandidate")}
              >
                <SelectValue placeholder={t("pipeline.intake.chooseCandidate")} />
              </SelectTrigger>
              <SelectContent position="popper" className="w-(--radix-select-trigger-width)">
                {options.map((item) => (
                  <SelectItem
                    key={item.id}
                    value={item.id}
                    className="*:[span]:last:min-w-0"
                    data-testid={`pipeline-candidate-option-${item.id}`}
                  >
                    <span className="min-w-0 space-y-0.5 text-start wrap-anywhere whitespace-normal">
                      <bdi className="block" {...USER_CONTENT}>
                        {item.full_name ?? t("pipeline.maskedCandidate")}
                      </bdi>
                      {item.email && (
                        <bdi className="text-muted-foreground block" {...USER_CONTENT}>
                          {item.email}
                        </bdi>
                      )}
                    </span>
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            {options.length === 0 && candidates.isSuccess && (
              <p className="text-muted-foreground text-sm">{t("pipeline.intake.noCandidates")}</p>
            )}
          </div>
          <IntakeError error={intake.error} job={job} inspect={inspect} />
          <div className="flex flex-wrap justify-end gap-2">
            {canCreate && (
              <Button
                type="button"
                variant="outline"
                data-testid="pipeline-create-candidate"
                disabled={intake.isPending}
                onClick={() => setCreate(true)}
              >
                {t("pipeline.intake.createCandidate")}
              </Button>
            )}
            <Button type="submit" disabled={!candidate || intake.isPending} data-testid="pipeline-intake-submit">
              {intake.isPending ? t("pipeline.intake.adding") : t("pipeline.intake.add")}
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}

export function CandidateApplicationsSection({ unit, candidate }: { unit: string; candidate: Candidate }) {
  const me = useMe();
  if (!hasUnitPermission(me, unit, "applications.read")) return null;
  return (
    <CandidateApplications
      unit={unit}
      candidate={candidate}
      writable={!candidate.anonymized_at && hasUnitPermission(me, unit, "applications.manage")}
    />
  );
}

function CandidateApplications({
  unit,
  candidate,
  writable,
}: {
  unit: string;
  candidate: Candidate;
  writable: boolean;
}) {
  const { t } = useTranslation();
  const format = useFormatDate();
  const [adding, setAdding] = useState(false);
  const applications = useQuery(candidateApplicationsQuery(unit, candidate.id));
  const jobs = useQuery({ ...jobsQueryOptions(unit, undefined), enabled: Boolean(applications.data?.items.length) });
  const jobNames = new Map(jobs.data?.items.map((job) => [job.id, job.title]));
  return (
    <section className="bg-card grid gap-3 rounded-md border p-4" data-testid="candidate-applications">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="font-display text-base font-semibold">{t("pipeline.applications")}</h2>
        {writable && (
          <Button variant="outline" size="sm" onClick={() => setAdding(true)} data-testid="candidate-add-to-job">
            {t("pipeline.intake.addToJob")}
          </Button>
        )}
      </div>
      {applications.isPending && <QueryLoading testId="candidate-applications-loading" label={t("pipeline.loading")} />}
      {applications.isError && (
        <QueryError
          error={applications.error}
          testId="candidate-applications-error"
          message={pipelineError(t, applications.error)}
          retryLabel={t("pipeline.retry")}
          onRetry={() => void applications.refetch()}
        />
      )}
      {applications.data &&
        (applications.data.items.length === 0 ? (
          <p className="text-muted-foreground text-sm">{t("pipeline.intake.noApplications")}</p>
        ) : (
          <ul className="divide-y border-t">
            {applications.data.items.map((app) => (
              <li key={app.id} className="flex flex-wrap items-center justify-between gap-2 py-2 text-sm">
                <Link
                  to="/jobs/$jobId/pipeline"
                  params={{ jobId: app.job_id }}
                  search={{ application: app.id }}
                  className="font-medium hover:underline"
                  data-testid={`candidate-application-${app.id}`}
                >
                  <bdi {...USER_CONTENT}>{jobNames.get(app.job_id) ?? t("pipeline.application")}</bdi>
                </Link>
                <time className="text-muted-foreground font-mono text-xs tabular-nums" dateTime={app.created_at}>
                  {format(app.created_at)}
                </time>
              </li>
            ))}
          </ul>
        ))}
      {adding && <AddToJobDialog unit={unit} candidate={candidate.id} close={() => setAdding(false)} />}
    </section>
  );
}

function AddToJobDialog({ unit, candidate, close }: { unit: string; candidate: string; close: () => void }) {
  const { t } = useTranslation();
  const [job, setJob] = useState("");
  const jobs = useQuery(jobsQueryOptions(unit, "open"));
  const intake = useIntake(unit, close);
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !intake.isPending) close();
      }}
    >
      <DialogContent data-testid="candidate-add-to-job-dialog">
        <form
          className="grid gap-4 p-6"
          onSubmit={(event) => {
            event.preventDefault();
            if (job && !intake.isPending) intake.mutate({ job, candidate, identity: bindToIdentity() });
          }}
        >
          <DialogTitle className="font-display">{t("pipeline.intake.addToJob")}</DialogTitle>
          <DialogDescription>{t("pipeline.intake.jobDescription")}</DialogDescription>
          {jobs.isError && (
            <QueryError
              error={jobs.error}
              testId="pipeline-open-jobs-error"
              message={pipelineError(t, jobs.error)}
              retryLabel={t("pipeline.retry")}
              onRetry={() => void jobs.refetch()}
            />
          )}
          {jobs.data?.items.length === 0 && (
            <p className="text-muted-foreground text-sm">{t("pipeline.intake.noOpenJobs")}</p>
          )}
          <Select value={job} onValueChange={setJob} disabled={intake.isPending || !jobs.data?.items.length}>
            <SelectTrigger
              aria-label={t("pipeline.intake.chooseJob")}
              className="w-full"
              data-testid="pipeline-open-job-select"
            >
              <SelectValue placeholder={t("pipeline.intake.chooseJob")} />
            </SelectTrigger>
            <SelectContent position="popper">
              {jobs.data?.items.map((item) => (
                <SelectItem key={item.id} value={item.id} data-testid={`pipeline-open-job-${item.id}`}>
                  <bdi {...USER_CONTENT}>{item.title}</bdi>
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <IntakeError error={intake.error} job={job} />
          <Button
            type="submit"
            className="justify-self-end"
            disabled={!job || intake.isPending}
            data-testid="candidate-add-to-job-submit"
          >
            {intake.isPending ? t("pipeline.intake.adding") : t("pipeline.intake.add")}
          </Button>
        </form>
      </DialogContent>
    </Dialog>
  );
}
