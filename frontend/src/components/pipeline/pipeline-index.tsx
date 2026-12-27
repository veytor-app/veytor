import { useQueries, useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { KanbanSquare } from "lucide-react";
import { useTranslation } from "react-i18next";

import { JobStatusBadge } from "@/components/jobs/job-status-badge";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { jobsQueryOptions } from "@/lib/jobs/api";
import { type Board, boardQuery } from "@/lib/pipeline/api";

import { pipelineError } from "./labels";

export function PipelineIndex() {
  const { unit } = useActiveBusinessUnit();
  return unit ? <UnitPipelineIndex key={unit.id} unit={unit.id} /> : null;
}

function UnitPipelineIndex({ unit }: { unit: string }) {
  const { t, i18n } = useTranslation();
  const me = useMe();
  const jobs = useQuery(jobsQueryOptions(unit, undefined));
  const available =
    jobs.data?.items.filter(({ status }) => status === "open" || status === "closed" || status === "filled") ?? [];
  const counts = useQueries({
    queries: available.map(({ id }) => ({
      ...boardQuery(unit, id, 1),
      select: (board: Board) => board.stages.reduce((total, column) => total + column.application_count, 0),
    })),
  });
  return (
    <div data-testid="page-pipeline">
      <PageHeader title={t("nav.pipeline")} />
      {jobs.isPending && <QueryLoading testId="pipeline-index-loading" label={t("pipeline.loading")} />}
      {jobs.isError && (
        <QueryError
          error={jobs.error}
          testId="pipeline-index-error"
          message={pipelineError(t, jobs.error)}
          retryLabel={t("pipeline.retry")}
          onRetry={() => void jobs.refetch()}
        />
      )}
      {jobs.isSuccess &&
        (available.length === 0 ? (
          <EmptyState
            icon={KanbanSquare}
            title={t("pipeline.noJobsTitle")}
            description={<span data-testid="pipeline-no-jobs">{t("pipeline.noJobs")}</span>}
            action={
              hasUnitPermission(me, unit, "jobs.manage") && (
                <Button variant="outline" asChild>
                  <Link to="/jobs" data-testid="pipeline-no-jobs-action">
                    {t("pipeline.noJobsAction")}
                  </Link>
                </Button>
              )
            }
          />
        ) : (
          <div className="bg-card shadow-card rounded-xl border">
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>{t("pipeline.job")}</TableHead>
                  <TableHead>{t("pipeline.status")}</TableHead>
                  <TableHead className="text-end">{t("pipeline.applications")}</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {available.map((job, index) => {
                  const count = counts[index];
                  return (
                    <TableRow key={job.id}>
                      <TableCell className="whitespace-normal">
                        <Link
                          to="/jobs/$jobId/pipeline"
                          params={{ jobId: job.id }}
                          search={{}}
                          data-testid={`pipeline-job-${job.id}`}
                          className="font-medium hover:underline"
                        >
                          <bdi {...USER_CONTENT}>{job.title}</bdi>
                        </Link>
                      </TableCell>
                      <TableCell>
                        <JobStatusBadge status={job.status} testId={`pipeline-index-status-${job.id}`} />
                      </TableCell>
                      <TableCell className="text-end tabular-nums">
                        {count?.data === undefined
                          ? count?.isError
                            ? t("pipeline.unavailable")
                            : t("pipeline.loadingCount")
                          : new Intl.NumberFormat(i18n.language).format(count.data)}
                      </TableCell>
                    </TableRow>
                  );
                })}
              </TableBody>
            </Table>
          </div>
        ))}
    </div>
  );
}
