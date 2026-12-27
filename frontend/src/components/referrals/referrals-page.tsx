import { useInfiniteQuery } from "@tanstack/react-query";

import { Share2 } from "lucide-react";
import { useTranslation } from "react-i18next";

import { JobStatusBadge } from "@/components/jobs/job-status-badge";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { referralLinksQueryOptions } from "@/lib/referrals";

import { CopyLinkButton } from "./copy-link-button";

/** `/referrals` (career site spec §9 S5 AC 4): the caller's links in the active business unit. */
export function ReferralsPage() {
  const { unit } = useActiveBusinessUnit();
  return unit ? <UnitReferrals key={unit.id} unitId={unit.id} /> : null;
}

function UnitReferrals({ unitId }: { unitId: string }) {
  const { t } = useTranslation();
  const query = useInfiniteQuery(referralLinksQueryOptions(unitId));
  const items = query.data?.pages.flatMap((page) => page.items) ?? [];

  return (
    <div data-testid="page-referrals" className="flex flex-col">
      <PageHeader title={t("nav.referrals")} description={t("referrals.description")} />
      {query.isPending ? <QueryLoading testId="referrals-loading" label={t("referrals.loading")} /> : null}
      {query.isError ? (
        <QueryError
          error={query.error}
          testId="referrals-error"
          message={t("referrals.loadFailed")}
          retryLabel={t("referrals.retry")}
          onRetry={() => void (query.data ? query.fetchNextPage() : query.refetch())}
        />
      ) : null}
      {query.data && items.length === 0 ? (
        <EmptyState icon={Share2} title={t("referrals.empty.title")} description={t("referrals.empty.description")} />
      ) : null}
      {items.length > 0 ? (
        <div className="bg-card shadow-card rounded-xl border">
          <Table data-testid="referrals-table">
            <TableHeader>
              <TableRow>
                <TableHead>{t("referrals.columns.job")}</TableHead>
                <TableHead className="text-right max-sm:px-2">{t("referrals.columns.applications")}</TableHead>
                <TableHead className="max-sm:px-2">{t("referrals.columns.link")}</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {items.map((link) => (
                <TableRow key={link.id} data-testid={`referral-row-${link.id}`}>
                  <TableCell className="max-w-56 font-medium whitespace-normal">
                    <span className="flex flex-col items-start gap-1">
                      <span className="break-words" {...USER_CONTENT}>
                        {link.job.title}
                      </span>
                      <JobStatusBadge status={link.job.status} testId="referral-job-status" />
                    </span>
                  </TableCell>
                  <TableCell
                    className="text-right tabular-nums max-sm:px-2"
                    data-testid="referral-applications"
                    {...USER_CONTENT}
                  >
                    {link.applications}
                  </TableCell>
                  <TableCell className="max-sm:px-2">
                    <span className="flex items-center gap-3">
                      <span
                        className="text-muted-foreground hidden max-w-72 truncate font-mono text-xs xl:block"
                        data-testid="referral-url"
                        {...USER_CONTENT}
                      >
                        {link.url}
                      </span>
                      <CopyLinkButton
                        url={link.url}
                        label={t("referrals.copyFor", { title: link.job.title })}
                        testId={`referral-copy-${link.id}`}
                      />
                    </span>
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        </div>
      ) : null}
      {query.hasNextPage && !query.isError ? (
        <Button
          variant="outline"
          className="mt-4 self-start"
          disabled={query.isFetchingNextPage}
          onClick={() => void query.fetchNextPage()}
          data-testid="referrals-more"
        >
          {t("referrals.more")}
        </Button>
      ) : null}
    </div>
  );
}
