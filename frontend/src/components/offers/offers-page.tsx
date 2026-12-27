import { useInfiniteQuery, useQueries } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { jobsQueryOptions } from "@/lib/jobs/api";
import { myApprovalsQuery, OFFER_STATUSES, type Offer, type OfferStatus, unitOffersQuery } from "@/lib/offers/api";

import { OfferDeadline, OfferStatusBadge, useFormatAmount, useFormatDay } from "./offer-display";

export type OffersSearch = { view?: "approvals" | undefined; status?: OfferStatus | undefined };

export function OffersPage({ search, change }: { search: OffersSearch; change: (next: OffersSearch) => void }) {
  const { t } = useTranslation();
  const { unit } = useActiveBusinessUnit();
  const me = useMe();
  // An approver from another unit reaches this page without reading the active unit's offers.
  const readsUnit = hasUnitPermission(me, unit?.id, "offers.read");
  const approvals = !readsUnit || search.view === "approvals";
  const chip = (label: string, testId: string, active: boolean, next: OffersSearch) => (
    <Button
      key={testId}
      variant={active ? "secondary" : "ghost"}
      size="sm"
      aria-pressed={active}
      data-testid={testId}
      onClick={() => change(next)}
    >
      {label}
    </Button>
  );
  return (
    <div data-testid="offers-page">
      <PageHeader
        title={t("nav.offers")}
        description={t(approvals ? "offers.page.mineDescription" : "offers.page.description")}
      />
      <div className="mb-4 flex flex-wrap gap-2 border-b pb-3">
        {readsUnit ? chip(t("offers.page.all"), "offers-view-all", !approvals, {}) : null}
        {chip(t("offers.page.mine"), "offers-view-approvals", approvals, { view: "approvals" })}
      </div>
      {approvals ? (
        <MyApprovals />
      ) : (
        <>
          <div className="mb-4 flex flex-wrap gap-1" data-testid="offers-status-filters">
            {chip(t("offers.page.anyStatus"), "offers-status-all", !search.status, {})}
            {OFFER_STATUSES.map((status) =>
              chip(t(`offers.statuses.${status}`), `offers-status-${status}`, search.status === status, { status }),
            )}
          </div>
          {unit ? <UnitOffers key={unit.id} unit={unit.id} status={search.status} /> : null}
        </>
      )}
    </div>
  );
}

function UnitOffers({ unit, status }: { unit: string; status: OfferStatus | undefined }) {
  const offers = useInfiniteQuery(unitOffersQuery(unit, status));
  return <OfferList query={offers} units={[unit]} />;
}

function MyApprovals() {
  const me = useMe();
  const { units } = useActiveBusinessUnit();
  const offers = useInfiniteQuery(myApprovalsQuery(me?.user?.id ?? ""));
  const approving = units.filter((unit) => hasUnitPermission(me, unit.id, "offers.approve")).map((unit) => unit.id);
  return <OfferList query={offers} units={approving} />;
}

/**
 * The rows of a list of offers. An offer names its job but not the job's title or unit, so both
 * come from the job lists of the units the offer can be in.
 */
function OfferList({
  query,
  units,
}: {
  query: {
    data?: { pages: { items: Offer[] }[] } | undefined;
    error: unknown;
    isPending: boolean;
    isError: boolean;
    hasNextPage: boolean;
    isFetchingNextPage: boolean;
    fetchNextPage: () => unknown;
    refetch: () => unknown;
  };
  units: string[];
}) {
  const { t } = useTranslation();
  const money = useFormatAmount();
  const day = useFormatDay();
  const navigate = useNavigate();
  const { unit: active, select } = useActiveBusinessUnit();
  const jobs = useQueries({ queries: units.map((unit) => jobsQueryOptions(unit, undefined)) });
  const found = new Map(
    jobs.flatMap((result, index) =>
      (result.data?.items ?? []).map((job) => [job.id, { title: job.title, unit: units[index] ?? "" }] as const),
    ),
  );
  if (query.isPending || jobs.some((result) => result.isPending)) {
    return <QueryLoading testId="offers-loading" label={t("offers.loading")} />;
  }
  if (query.isError) {
    return (
      <QueryError
        error={query.error}
        testId="offers-error"
        message={t("offers.errors.load")}
        retryLabel={t("offers.retry")}
        onRetry={() => void query.refetch()}
      />
    );
  }
  const items = query.data?.pages.flatMap((page) => page.items) ?? [];
  if (items.length === 0) {
    return (
      <p className="bg-card text-muted-foreground shadow-card rounded-xl border p-6 text-sm" data-testid="offers-empty">
        {t("offers.page.empty")}
      </p>
    );
  }
  const open = (offer: Offer) => {
    const unit = found.get(offer.job_id)?.unit;
    if (!unit) return;
    if (unit !== active?.id) select(unit);
    void navigate({
      to: "/jobs/$jobId/pipeline",
      params: { jobId: offer.job_id },
      search: { application: offer.application_id },
    });
  };
  return (
    <div className="bg-card shadow-card rounded-xl border">
      <Table data-testid="offers-table">
        <TableHeader>
          <TableRow>
            <TableHead>{t("offers.page.candidate")}</TableHead>
            <TableHead>{t("offers.page.job")}</TableHead>
            <TableHead>{t("offers.page.status")}</TableHead>
            <TableHead className="text-right">{t("offers.fields.base_salary_cents")}</TableHead>
            <TableHead>{t("offers.fields.start_date")}</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {items.map((offer) => (
            <TableRow key={offer.id} data-testid="offers-row" data-offer={offer.id}>
              <TableCell>
                <Button
                  variant="link"
                  className="h-auto p-0"
                  disabled={!found.has(offer.job_id)}
                  data-testid={`offers-open-${offer.id}`}
                  onClick={() => open(offer)}
                >
                  <bdi {...USER_CONTENT}>{offer.candidate.full_name ?? t("offers.page.unnamed")}</bdi>
                </Button>
              </TableCell>
              <TableCell>
                <bdi {...USER_CONTENT}>{found.get(offer.job_id)?.title}</bdi>
              </TableCell>
              <TableCell>
                <OfferStatusBadge status={offer.status} testId="offers-row-status" />
                <OfferDeadline offer={offer} />
              </TableCell>
              <TableCell className="text-right tabular-nums">
                {money(offer.base_salary_cents, offer.currency)}
              </TableCell>
              <TableCell className="font-mono text-xs">{offer.start_date ? day(offer.start_date) : null}</TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
      {query.hasNextPage ? (
        <div className="border-t p-3">
          <Button
            variant="outline"
            size="sm"
            data-testid="offers-load-more"
            disabled={query.isFetchingNextPage}
            onClick={() => void query.fetchNextPage()}
          >
            {t("offers.page.more")}
          </Button>
        </div>
      ) : null}
    </div>
  );
}
