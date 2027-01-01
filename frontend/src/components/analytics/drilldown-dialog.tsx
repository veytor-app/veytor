import { useEffect, useEffectEvent, useRef, useState } from "react";

import { useInfiniteQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { stageName } from "@/components/pipeline/labels";
import { MONO_CLASSES } from "@/components/privacy/portal-format";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import {
  type AnalyticsSearch,
  type DrilldownApplication,
  type DrilldownTarget,
  dashboardsKey,
  drilldownKey,
  drilldownQuery,
  formatCount,
  formatDay,
  isRefused,
  REFRESH_INTERVAL_MS,
} from "@/lib/analytics";
import { loadVisiblePage, refreshActive } from "@/lib/background-reads";

import { analyticsLabel } from "./labels";

export type OpenDrilldown = DrilldownTarget & {
  label: string;
  /** The number on the bar or cell that opened the list. */
  count: number;
  period: { from: string; to: string };
  opener: HTMLElement;
};

/** The funnels of spec §7.9: each bar lists who reached it, moved on, or did not. */
const FUNNELS = ["funnel", "offer_funnel"];
const FUNNEL_MEASURES = ["reached", "moved_on", "did_not_move_on"] as const;

/** The applications behind a bar or cell (spec §7.9, §9 S4 AC 4). */
export function DrilldownDialog({
  user,
  open,
  lastBar,
  search,
  onClose,
}: {
  user: string;
  open: OpenDrilldown;
  /** The funnel's last bar has no next stage, so it has no "moved on" list. */
  lastBar: boolean;
  search: AnalyticsSearch;
  onClose: () => void;
}) {
  const { t, i18n } = useTranslation();
  const [measure, setMeasure] = useState(open.measure);
  const { dashboard, widget, bar } = open;
  // The offer funnel counts offers, and an application can have more than one.
  const offers = widget === "offer_funnel";
  const options = drilldownQuery(user, { dashboard, widget, bar, measure }, open.period, search);
  const query = useInfiniteQuery(options);
  // A refused list closes; until then it shows none of the rows it had read.
  const refused = isRefused(query.error);
  const data = refused ? undefined : query.data;
  const items = data?.pages.flatMap((page) => page.items) ?? [];
  const total = data?.pages[0]?.total;
  const [scroller, setScroller] = useState<HTMLDivElement | null>(null);
  const sentinel = useRef<HTMLDivElement>(null);
  const { hasNextPage, isFetching, isFetchingNextPage, isError, fetchNextPage } = query;

  useEffect(() => {
    if (refused) onClose();
  }, [refused, onClose]);

  // An open list is read again, so an erased candidate does not stay on the screen.
  const client = useQueryClient();
  useEffect(() => {
    const timer = setInterval(() => {
      if (document.visibilityState === "visible" && !client.isFetching({ queryKey: drilldownKey })) {
        void refreshActive(client, drilldownKey).catch(() => undefined);
      }
    }, REFRESH_INTERVAL_MS);
    return () => clearInterval(timer);
  }, [client]);

  // A first total that differs from its tile shows that the dashboard is old: it is read again,
  // once for each opened list, so a difference that stays does not loop.
  const compared = useRef(false);
  useEffect(() => {
    if (compared.current || measure !== open.measure || total === undefined) return;
    compared.current = true;
    if (total !== open.count) void refreshActive(client, dashboardsKey).catch(() => undefined);
  }, [client, measure, open.measure, open.count, total]);

  // Nobody asks for a page that loads by itself, so it carries the background mark. Only the button does not.
  const loadNextInView = useEffectEvent(() => loadVisiblePage(client, options.queryKey));

  // biome-ignore lint/correctness/useExhaustiveDependencies: a new page observes again, so a short page loads the next one.
  useEffect(() => {
    const target = sentinel.current;
    if (!scroller || !target || !hasNextPage || isFetching || isError) return;
    const observer = new IntersectionObserver(
      (entries) => {
        // One report can hold several changes, oldest first: only the newest is current.
        if (entries.at(-1)?.isIntersecting) loadNextInView();
      },
      { root: scroller },
    );
    observer.observe(target);
    return () => observer.disconnect();
  }, [scroller, hasNextPage, isFetching, isError, items.length]);

  return (
    <Dialog open onOpenChange={(next) => !next && onClose()}>
      <DialogContent
        data-testid="analytics-drilldown"
        className="top-[10%] flex max-h-[80vh] flex-col gap-3 p-4 sm:max-w-2xl"
        onCloseAutoFocus={(event) => {
          event.preventDefault();
          open.opener.focus();
        }}
      >
        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0">
            <DialogTitle>
              <bdi {...USER_CONTENT}>{open.label}</bdi>
            </DialogTitle>
            <DialogDescription>
              {analyticsLabel(t, "widgets", widget)} · {analyticsLabel(t, "measures", measure)}
            </DialogDescription>
          </div>
          <Button
            variant="ghost"
            size="icon"
            onClick={onClose}
            aria-label={t("analytics.close")}
            data-testid="analytics-drilldown-close"
          >
            <X size={16} strokeWidth={1.75} aria-hidden="true" />
          </Button>
        </div>
        {FUNNELS.includes(widget) && !lastBar ? (
          <fieldset className="flex flex-wrap gap-1">
            <legend className="sr-only">{t(offers ? "analytics.offerMeasureGroup" : "analytics.measureGroup")}</legend>
            {FUNNEL_MEASURES.map((option) => (
              <Button
                key={option}
                size="sm"
                variant={measure === option ? "secondary" : "ghost"}
                aria-pressed={measure === option}
                onClick={() => setMeasure(option)}
                data-testid={`analytics-measure-${option}`}
              >
                {analyticsLabel(t, "measures", option)}
              </Button>
            ))}
          </fieldset>
        ) : null}
        {total === undefined ? null : (
          <p className="text-sm" aria-live="polite">
            {t(offers ? "analytics.offerTotal" : "analytics.total")}{" "}
            <span {...USER_CONTENT} data-testid="analytics-drilldown-total" className="tabular-nums">
              {formatCount(i18n.language, total)}
            </span>
          </p>
        )}
        <div ref={setScroller} className="min-h-0 overflow-y-auto" data-testid="analytics-drilldown-list">
          {query.isPending ? (
            <QueryLoading testId="analytics-drilldown-loading" label={t("analytics.loading")} />
          ) : null}
          {query.isError && !refused ? (
            <QueryError
              error={query.error}
              testId="analytics-drilldown-error"
              message={t("analytics.listFailed")}
              retryLabel={t("analytics.retry")}
              // Only a failed next page is asked for again: after a failed re-read, the pages are all old.
              onRetry={() => void (query.isFetchNextPageError ? query.fetchNextPage() : query.refetch())}
            />
          ) : null}
          {data && items.length === 0 ? (
            <p data-testid="analytics-drilldown-empty" className="text-muted-foreground text-sm">
              {t(offers ? "analytics.emptyOfferList" : "analytics.emptyList")}
            </p>
          ) : null}
          <ul className="divide-y">
            {items.map((item) => (
              <ApplicationRow key={item.offer_id ?? item.application_id} item={item} />
            ))}
          </ul>
          <div ref={sentinel} />
          {data && hasNextPage ? (
            <Button
              variant="outline"
              size="sm"
              // Not disabled by a repeated read, so the focus stays; a click meanwhile does nothing.
              disabled={isFetchingNextPage}
              onClick={() => {
                if (!isFetching) void fetchNextPage();
              }}
              data-testid="analytics-drilldown-more"
            >
              {t("analytics.loadMore")}
            </Button>
          ) : null}
        </div>
      </DialogContent>
    </Dialog>
  );
}

function ApplicationRow({ item }: { item: DrilldownApplication }) {
  const { t, i18n } = useTranslation();
  const { units, select } = useActiveBusinessUnit();
  const { candidate, current_stage: stage } = item;
  const rowId = item.offer_id ?? item.application_id;
  const name = candidate.anonymized
    ? t("pipeline.anonymizedCandidate")
    : (candidate.display_name ?? t("pipeline.maskedCandidate"));
  // The board shows the active unit, so an archived unit's application has no drawer to open.
  const linkable = units.some(({ id }) => id === item.business_unit_id);
  const nameMarks = candidate.display_name ? USER_CONTENT : {};
  return (
    <li
      data-testid={`analytics-application-${rowId}`}
      className="flex flex-wrap items-center justify-between gap-2 py-2 text-sm"
    >
      <div className="min-w-0">
        {linkable ? (
          <Link
            to="/jobs/$jobId/pipeline"
            params={{ jobId: item.job.id }}
            search={{ application: item.application_id }}
            onClick={() => select(item.business_unit_id)}
            // A middle click opens a tab without a click event, and that tab reads the stored unit.
            onAuxClick={(event) => {
              if (event.button === 1) select(item.business_unit_id);
            }}
            className="font-medium hover:underline"
            data-testid={`analytics-open-${rowId}`}
          >
            <bdi {...nameMarks}>{name}</bdi>
          </Link>
        ) : (
          <bdi {...nameMarks} className="font-medium">
            {name}
          </bdi>
        )}
        <p className="text-muted-foreground text-xs">
          <bdi {...USER_CONTENT}>{item.job.title}</bdi> ·{" "}
          <span {...(stage.name ? USER_CONTENT : {})}>{stageName(t, stage)}</span> ·{" "}
          {analyticsLabel(t, "sources", item.source)}
        </p>
      </div>
      <time dateTime={item.event_at} className={MONO_CLASSES} {...USER_CONTENT}>
        {/* The periods are UTC days, so the row shows the UTC day too. */}
        {formatDay(i18n.language, item.event_at)}
      </time>
    </li>
  );
}
