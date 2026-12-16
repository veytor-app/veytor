/**
 * `/jobs` (job requisitions spec §9 S5 AC 1): the active unit's jobs, newest first, with their
 * status, headcount, location, and pay; a search and status multi-select kept in the URL (the
 * Deel "Filtering People" pattern); distinct empty-data and no-matches states; and "New job"
 * for users with `jobs.manage` in the unit. The API takes a single `status` and no search
 * text, so the page fetches the unit's jobs and filters them with `list-filters.ts`.
 */
import { useState } from "react";

import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { Briefcase, Plus } from "lucide-react";
import { useTranslation } from "react-i18next";

import { EmptyState } from "@/components/shell/empty-state";
import { ListFilterBar } from "@/components/shell/list-filter-bar";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { JOB_STATUSES, type Job, type JobStatus, jobsQueryOptions } from "@/lib/jobs/api";
import { filterJobs, hasActiveFilters } from "@/lib/list-filters";

import { CreateJobDialog } from "./create-job-dialog";
import { useJobLabels } from "./job-labels";
import { JobLocation } from "./job-location";
import { JobStatusBadge } from "./job-status-badge";
import { USER_CONTENT } from "./user-content";

export type JobsFilters = { query: string; statuses: JobStatus[] };

export type JobsPageProps = {
  filters: JobsFilters;
  onFiltersChange: (filters: JobsFilters) => void;
};

export function JobsPage({ filters, onFiltersChange }: JobsPageProps) {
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
        <JobsList key={unit.id} businessUnitId={unit.id} filters={filters} onFiltersChange={onFiltersChange} />
      ) : null}
      {unit && canManage ? (
        <CreateJobDialog businessUnitId={unit.id} open={creating} onOpenChange={setCreating} />
      ) : null}
    </div>
  );
}

function JobsList({ businessUnitId, filters, onFiltersChange }: JobsPageProps & { businessUnitId: string }) {
  const { t } = useTranslation();
  const labels = useJobLabels();
  const jobs = useQuery(jobsQueryOptions(businessUnitId, undefined));
  const all = jobs.data?.items ?? [];
  const visible = filterJobs(all, filters);
  const active = hasActiveFilters({ query: filters.query, selected: filters.statuses });
  const clear = () => onFiltersChange({ query: "", statuses: [] });

  return (
    <div className="flex flex-col gap-4">
      <ListFilterBar
        testIdPrefix="jobs"
        query={filters.query}
        onQueryChange={(query) => onFiltersChange({ ...filters, query })}
        searchLabel={t("jobs.filters.searchLabel")}
        searchPlaceholder={t("jobs.filters.searchPlaceholder")}
        filterLabel={t("jobs.filter.label")}
        options={JOB_STATUSES.map((status) => ({ value: status, label: labels.status(status) }))}
        selected={filters.statuses}
        onSelectedChange={(statuses) => onFiltersChange({ ...filters, statuses })}
        resultCount={visible.length}
        hasFilters={active}
        onClear={clear}
      />
      {jobs.isPending ? <QueryLoading testId="jobs-loading" label={t("jobs.loading")} /> : null}
      {jobs.isError ? (
        <QueryError
          error={jobs.error}
          testId="jobs-error"
          message={t("jobs.loadFailed")}
          retryLabel={t("jobs.retry")}
          onRetry={() => void jobs.refetch()}
        />
      ) : null}
      {jobs.data && all.length === 0 ? (
        <EmptyState icon={Briefcase} title={t("jobs.empty.title")} description={t("jobs.empty.description")} />
      ) : null}
      {jobs.data && all.length > 0 && visible.length === 0 ? (
        <EmptyState
          icon={Briefcase}
          title={t("jobs.emptyFiltered.title")}
          description={t("jobs.emptyFiltered.description")}
          action={
            <Button variant="outline" size="sm" onClick={clear} data-testid="jobs-empty-clear">
              {t("common.filters.clear")}
            </Button>
          }
        />
      ) : null}
      {jobs.data && visible.length > 0 ? (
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
              {visible.map((job) => (
                <JobRow key={job.id} job={job} />
              ))}
            </TableBody>
          </Table>
        </div>
      ) : null}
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
