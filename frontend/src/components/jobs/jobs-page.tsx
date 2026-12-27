import { useState } from "react";

import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { Briefcase, Plus } from "lucide-react";
import { useTranslation } from "react-i18next";

import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { JOB_STATUSES, type Job, type JobStatus, jobsQueryOptions } from "@/lib/jobs/api";
import { countriesWithSubdivision, useSubdivisionNames } from "@/lib/jobs/subdivision-names";

import { CreateJobDialog } from "./create-job-dialog";
import { useJobLabels } from "./job-labels";
import { JobLocation } from "./job-location";
import { JobStatusBadge } from "./job-status-badge";
import { USER_CONTENT } from "./user-content";

/** The status filter's value for "every status": Radix selects have no empty value. */
const ALL = "all";

export type JobsPageProps = {
  status: JobStatus | undefined;
  onStatusChange: (status: JobStatus | undefined) => void;
};

/**
 * `/jobs` (job requisitions spec §9 S5 AC 1): the active unit's jobs, newest first, with their
 * status, headcount, location, and pay; a status filter kept in the URL; an empty state; and "New
 * job" for users with `jobs.manage` in the unit.
 */
export function JobsPage({ status, onStatusChange }: JobsPageProps) {
  const { t } = useTranslation();
  const me = useMe();
  const { unit } = useActiveBusinessUnit();
  const [creating, setCreating] = useState(false);
  const canManage = hasUnitPermission(me, unit?.id, "jobs.manage");

  return (
    <div data-testid="page-jobs" className="flex flex-col">
      <PageHeader
        title={t("nav.jobs")}
        description={t("jobs.description")}
        actions={
          canManage ? (
            <Button size="sm" onClick={() => setCreating(true)} data-testid="job-create">
              <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
              {t("jobs.newJob")}
            </Button>
          ) : null
        }
      />
      {/* One list per unit: switching units never shows the previous unit's jobs. */}
      {unit ? (
        <JobsList key={unit.id} businessUnitId={unit.id} status={status} onStatusChange={onStatusChange} />
      ) : null}
      {unit && canManage ? (
        <CreateJobDialog businessUnitId={unit.id} open={creating} onOpenChange={setCreating} />
      ) : null}
    </div>
  );
}

function JobsList({ businessUnitId, status, onStatusChange }: JobsPageProps & { businessUnitId: string }) {
  const { t } = useTranslation();
  const jobs = useQuery(jobsQueryOptions(businessUnitId, status));
  const subdivisions = useSubdivisionNames(countriesWithSubdivision(jobs.data?.items.map((job) => job.location) ?? []));
  const loading = jobs.isPending || subdivisions.pending;

  return (
    <div className="flex flex-col gap-4">
      <StatusFilter status={status} onStatusChange={onStatusChange} />
      {loading ? <QueryLoading testId="jobs-loading" label={t("jobs.loading")} /> : null}
      {jobs.isError ? (
        <QueryError
          error={jobs.error}
          testId="jobs-error"
          message={t("jobs.loadFailed")}
          retryLabel={t("jobs.retry")}
          onRetry={() => void jobs.refetch()}
        />
      ) : null}
      {jobs.data && jobs.data.items.length === 0 ? (
        status ? (
          <EmptyState
            icon={Briefcase}
            title={t("jobs.emptyFiltered.title")}
            description={t("jobs.emptyFiltered.description")}
          />
        ) : (
          <EmptyState icon={Briefcase} title={t("jobs.empty.title")} description={t("jobs.empty.description")} />
        )
      ) : null}
      {!loading && jobs.data && jobs.data.items.length > 0 ? (
        <div className="bg-card rounded-md border">
          <Table data-testid="jobs-table">
            <TableHeader>
              <TableRow>
                <TableHead scope="col">{t("jobs.columns.title")}</TableHead>
                <TableHead scope="col">{t("jobs.columns.status")}</TableHead>
                <TableHead scope="col" className="text-right">
                  {t("jobs.columns.headcount")}
                </TableHead>
                <TableHead scope="col">{t("jobs.columns.location")}</TableHead>
                <TableHead scope="col">{t("jobs.columns.salary")}</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {jobs.data.items.map((job) => (
                <JobRow key={job.id} job={job} />
              ))}
            </TableBody>
          </Table>
        </div>
      ) : null}
    </div>
  );
}

function StatusFilter({ status, onStatusChange }: JobsPageProps) {
  const { t } = useTranslation();
  const labels = useJobLabels();

  return (
    <div className="flex items-center gap-2">
      <span id="jobs-status-filter-label" className="text-muted-foreground text-sm">
        {t("jobs.filter.label")}
      </span>
      <Select
        value={status ?? ALL}
        onValueChange={(value) => onStatusChange(value === ALL ? undefined : (value as JobStatus))}
      >
        <SelectTrigger
          size="sm"
          className="w-52"
          aria-labelledby="jobs-status-filter-label"
          data-testid="jobs-status-filter"
        >
          <SelectValue />
        </SelectTrigger>
        <SelectContent position="popper" data-testid="jobs-status-options">
          <SelectItem value={ALL} data-testid="jobs-status-option-all">
            {t("jobs.filter.all")}
          </SelectItem>
          {JOB_STATUSES.map((option) => (
            <SelectItem key={option} value={option} data-testid={`jobs-status-option-${option}`}>
              {labels.status(option)}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </div>
  );
}

function JobRow({ job }: { job: Job }) {
  const { t } = useTranslation();
  const labels = useJobLabels();
  const salary = labels.salary(job.salary);
  // Glossary "Headcount": the openings that are not cancelled.
  const headcount = job.headcount.total - job.headcount.cancelled;

  return (
    <TableRow data-testid={`job-row-${job.id}`} data-status={job.status}>
      <TableCell className="max-w-80">
        <Link
          to="/jobs/$jobId"
          params={{ jobId: job.id }}
          className="text-foreground block truncate font-medium underline-offset-4 hover:underline"
          data-testid="job-row-title"
          {...USER_CONTENT}
        >
          {job.title}
        </Link>
      </TableCell>
      <TableCell>
        <JobStatusBadge status={job.status} testId="job-row-status" />
      </TableCell>
      <TableCell
        className="text-right font-mono text-sm tabular-nums"
        data-testid="job-row-headcount"
        {...USER_CONTENT}
      >
        {headcount}
      </TableCell>
      <TableCell>
        <JobLocation location={job.location} testId="job-row-location" />
      </TableCell>
      <TableCell data-testid="job-row-salary">
        {salary ?? <span className="text-muted-foreground">{t("jobs.noSalary")}</span>}
      </TableCell>
    </TableRow>
  );
}
