import { useInfiniteQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { ShieldCheck } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { useFormatDateTime } from "@/components/privacy/portal-format";
import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { SPAM_STATUSES, type SpamStatus, spamClustersQuery } from "@/lib/spam/api";

import { SpamReasons, SpamStatusBadge } from "./parts";

export type SpamSearch = { status?: Exclude<SpamStatus, "open"> | undefined; job?: string | undefined };

export function SpamClustersPage({ search, change }: { search: SpamSearch; change: (next: SpamSearch) => void }) {
  const { t } = useTranslation();
  const { unit } = useActiveBusinessUnit();
  const status = search.status ?? "open";
  return (
    <div data-testid="spam-page">
      <PageHeader title={t("spam.title")} description={t("spam.list.description")} />
      <div className="mb-4 flex flex-wrap items-center gap-2 border-b pb-3">
        {SPAM_STATUSES.map((value) => (
          <Button
            key={value}
            variant={status === value ? "secondary" : "ghost"}
            size="sm"
            aria-pressed={status === value}
            data-testid={`spam-status-${value}`}
            onClick={() => change({ job: search.job, status: value === "open" ? undefined : value })}
          >
            {t(`spam.statuses.${value}`)}
          </Button>
        ))}
        {search.job ? (
          <span className="text-muted-foreground ml-auto flex flex-wrap items-center gap-2 text-sm">
            {t("spam.list.oneJob")}
            <Button
              variant="outline"
              size="sm"
              data-testid="spam-all-jobs"
              onClick={() => change({ status: search.status })}
            >
              {t("spam.list.allJobs")}
            </Button>
          </span>
        ) : null}
      </div>
      {unit ? <Clusters key={unit.id} unit={unit.id} status={status} job={search.job} /> : null}
    </div>
  );
}

function Clusters({ unit, status, job }: { unit: string; status: SpamStatus; job: string | undefined }) {
  const { t } = useTranslation();
  const formatDate = useFormatDateTime();
  const clusters = useInfiniteQuery(spamClustersQuery(unit, status, job));
  if (clusters.isPending) return <QueryLoading testId="spam-loading" label={t("spam.loading")} />;
  if (clusters.isError && !clusters.data) {
    return (
      <QueryError
        error={clusters.error}
        testId="spam-error"
        message={t("spam.errors.load")}
        retryLabel={t("spam.retry")}
        onRetry={() => void clusters.refetch()}
      />
    );
  }
  const items = clusters.data.pages.flatMap((page) => page.items);
  if (items.length === 0) {
    return (
      <EmptyState
        icon={ShieldCheck}
        title={t(`spam.list.empty.${status}`)}
        description={t("spam.list.emptyDescription")}
      />
    );
  }
  return (
    <div className="bg-card shadow-card rounded-xl border">
      <Table data-testid="spam-table">
        <TableHeader>
          <TableRow>
            <TableHead>{t("spam.list.group")}</TableHead>
            <TableHead>{t("spam.list.jobs")}</TableHead>
            <TableHead>{t("spam.columns.reasons")}</TableHead>
            <TableHead>{t("spam.list.latest")}</TableHead>
            <TableHead>{t("spam.list.status")}</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {items.map((cluster) => (
            <TableRow key={cluster.id} data-testid="spam-row" data-cluster={cluster.id}>
              <TableCell>
                <Button asChild variant="link" className="h-auto p-0">
                  <Link to="/spam-review/$clusterId" params={{ clusterId: cluster.id }} data-testid="spam-row-open">
                    {t("spam.applications", { count: cluster.member_count })}
                  </Link>
                </Button>
                <span className="text-muted-foreground block text-xs">
                  {t("spam.candidates", { count: cluster.candidate_count })}
                </span>
              </TableCell>
              <TableCell className="whitespace-normal">
                <ul className="min-w-40">
                  {cluster.jobs.map((entry) => (
                    <li key={entry.id}>
                      <bdi {...USER_CONTENT}>{entry.title}</bdi>
                    </li>
                  ))}
                </ul>
                {cluster.job_count > cluster.jobs.length ? (
                  <span className="text-muted-foreground text-xs">
                    {t("spam.list.moreJobs", { count: cluster.job_count - cluster.jobs.length })}
                  </span>
                ) : null}
              </TableCell>
              <TableCell className="min-w-48 whitespace-normal">
                <SpamReasons reasons={cluster.reasons} />
              </TableCell>
              <TableCell className="tabular-nums">{formatDate(cluster.last_member_at)}</TableCell>
              <TableCell>
                <SpamStatusBadge status={cluster.status} testId="spam-row-status" />
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
      {clusters.hasNextPage ? (
        <div className="border-t p-3">
          <Button
            variant="outline"
            size="sm"
            data-testid="spam-load-more"
            disabled={clusters.isFetchingNextPage}
            onClick={() => void clusters.fetchNextPage()}
          >
            {t("spam.list.more")}
          </Button>
        </div>
      ) : null}
    </div>
  );
}
