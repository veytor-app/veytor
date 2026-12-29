import { useEffect, useLayoutEffect, useRef, useState } from "react";

import { keepPreviousData, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { TriangleAlert } from "lucide-react";
import { useTranslation } from "react-i18next";

import { MONO_CLASSES, USER_CONTENT, useFormatDateTime } from "@/components/privacy/portal-format";
import { ForbiddenContent } from "@/components/shell/forbidden-page";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { useMe } from "@/lib/access";
import {
  type AnalyticsSearch,
  analyticsKey,
  type Dashboard,
  type DashboardId,
  dashboardQuery,
  dashboardsKey,
  isRefused,
  REFRESH_INTERVAL_MS,
  readableDashboards,
  type Widget,
} from "@/lib/analytics";
import { readInBackground, refreshActive } from "@/lib/background-reads";
import { cn } from "@/lib/utils";

import { DrilldownDialog, type OpenDrilldown } from "./drilldown-dialog";
import { FeedbackSlaFilter, JobFilter, PeriodPicker, UnitFilter } from "./filters";
import { analyticsLabel } from "./labels";
import { BreakdownCard, type Drill, DurationCard, FunnelCard, KpiCard, SeriesCard } from "./widgets";

type Change = (next: AnalyticsSearch) => void;

/** `/analytics`: one tab per dashboard the user can read, with the filters in the URL. */
export function AnalyticsPage({ search, changeSearch }: { search: AnalyticsSearch; changeSearch: Change }) {
  const { t } = useTranslation();
  const me = useMe();
  const client = useQueryClient();
  const tabs = readableDashboards(me);
  const tab = tabs.find((id) => id === search.tab) ?? tabs[0];

  useEffect(() => {
    // The page's own reads carry the background mark, so an open dashboard does not keep a session alive.
    const timer = setInterval(() => {
      if (document.visibilityState === "visible" && !client.isFetching({ queryKey: dashboardsKey })) {
        void refreshActive(client, dashboardsKey).catch(() => undefined);
      }
    }, REFRESH_INTERVAL_MS);
    return () => clearInterval(timer);
  }, [client]);

  // When access changes, the page can move to another tab by itself: that first read is marked
  // too. A layout effect runs before the new tab's query subscribes.
  const user = me?.user?.id;
  const shown = useRef({ user, tab, asked: search.tab });
  useLayoutEffect(() => {
    const previous = shown.current;
    shown.current = { user, tab, asked: search.tab };
    // The person did not ask for it: the same user, the same tab in the URL, another tab shown.
    if (user && tab && previous.user === user && previous.asked === search.tab && previous.tab !== tab) {
      readInBackground(client, dashboardQuery(user, tab, search));
    }
  }, [client, user, tab, search]);

  if (!me?.user || !tab) return <ForbiddenContent />;

  return (
    <div data-testid="page-analytics" className="flex flex-col gap-4">
      <PageHeader title={t("nav.analytics")} description={t("analytics.description")} />
      <nav aria-label={t("analytics.dashboards")} className="flex gap-1 overflow-x-auto border-b">
        {tabs.map((id) => (
          <Link
            key={id}
            to="/analytics"
            search={{ ...search, tab: id }}
            replace
            aria-current={id === tab ? "page" : undefined}
            className={cn(
              "focus-visible:ring-ring/50 -mb-px border-b-2 px-3 py-2 text-sm whitespace-nowrap outline-none focus-visible:ring-[3px]",
              id === tab ? "border-foreground font-medium" : "text-muted-foreground border-transparent",
            )}
            data-testid={`analytics-tab-${id}`}
          >
            {analyticsLabel(t, "tabs", id)}
          </Link>
        ))}
      </nav>
      <DashboardView key={tab} user={me.user.id} dashboard={tab} search={search} change={changeSearch} />
    </div>
  );
}

function DashboardView({
  user,
  dashboard,
  search,
  change,
}: {
  user: string;
  dashboard: DashboardId;
  search: AnalyticsSearch;
  change: Change;
}) {
  const { t } = useTranslation();
  const formatDateTime = useFormatDateTime();
  const client = useQueryClient();
  // Set from a refused read until a read succeeds again.
  const [withheld, setWithheld] = useState(false);
  // A filter change keeps the old widgets until the new ones arrive, so the focused control stays.
  const query = useQuery({
    ...dashboardQuery(user, dashboard, search),
    placeholderData: withheld ? undefined : keepPreviousData,
  });
  const [drilling, setDrilling] = useState<OpenDrilldown | null>(null);
  const { data, error } = query;
  // A permission or a job that is gone must not leave its numbers on the screen.
  const refused = isRefused(error);
  if (refused && !withheld) setWithheld(true);
  if (withheld && query.isSuccess && !query.isPlaceholderData) setWithheld(false);
  // The list closes with its dashboard, and does not come back with the next successful read.
  if (refused && drilling) setDrilling(null);
  useEffect(() => {
    // Nor may what was read before come back from the cache.
    if (refused) client.removeQueries({ queryKey: analyticsKey, type: "inactive" });
  }, [refused, client]);
  const shown = refused ? undefined : data;
  const jobs = shown?.widgets.find(
    (widget): widget is Extract<Widget, { kind: "breakdown" }> => widget.kind === "breakdown" && widget.key === "jobs",
  );
  const funnel = shown?.widgets.find((widget) => widget.kind === "funnel");

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-start gap-3">
        <PeriodPicker search={search} change={change} />
        {dashboard === "talent_privacy" ? (
          <p className="text-muted-foreground py-1 text-sm">{t("analytics.organizationWide")}</p>
        ) : (
          <UnitFilter search={search} change={change} />
        )}
        {dashboard === "jobs_funnel" && jobs ? <JobFilter search={search} change={change} jobs={jobs.rows} /> : null}
        {dashboard === "interviews" ? <FeedbackSlaFilter search={search} change={change} /> : null}
        {query.isPlaceholderData ? (
          <p role="status" className="text-muted-foreground ml-auto py-1 text-xs" data-testid="analytics-updating">
            {t("analytics.loading")}
          </p>
        ) : shown ? (
          <p className="text-muted-foreground ml-auto py-1 text-xs" data-testid="analytics-updated">
            {t("analytics.updatedAt")}{" "}
            <time dateTime={shown.as_of} className={MONO_CLASSES} {...USER_CONTENT}>
              {formatDateTime(shown.as_of)}
            </time>
          </p>
        ) : null}
      </div>
      {shown && query.isError ? (
        <div
          role="status"
          data-testid="analytics-stale"
          className="border-warning bg-card flex flex-wrap items-center gap-3 shadow-card rounded-xl border p-3 text-sm"
        >
          <TriangleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="text-warning shrink-0" />
          <p className="flex-1">{t("analytics.stale")}</p>
          <Button variant="outline" size="sm" onClick={() => void query.refetch()} data-testid="analytics-stale-retry">
            {t("analytics.retry")}
          </Button>
        </div>
      ) : null}
      {query.isPending ? <QueryLoading testId="analytics-loading" label={t("analytics.loading")} /> : null}
      {query.isError && !shown ? (
        <div className="flex flex-col items-start gap-2">
          <QueryError
            error={error}
            testId="analytics-error"
            message={t("analytics.loadFailed")}
            retryLabel={t("analytics.retry")}
            onRetry={() => void query.refetch()}
          />
          {search.job || search.unit ? (
            <Button
              variant="outline"
              size="sm"
              onClick={() => change({ ...search, job: undefined, unit: undefined })}
              data-testid="analytics-clear-filters"
            >
              {t("analytics.clearFilters")}
            </Button>
          ) : null}
        </div>
      ) : null}
      {shown ? (
        <div aria-busy={query.isPlaceholderData}>
          <Widgets
            dashboard={shown}
            selectJob={(job) => change({ ...search, job })}
            drill={(widget) =>
              ({ opener, ...request }) => {
                // The old numbers belong to the old filters, so they list nothing.
                if (query.isPlaceholderData) return;
                setDrilling({ dashboard, widget, ...request, period: shown.period, opener });
              }}
          />
        </div>
      ) : null}
      {drilling ? (
        <DrilldownDialog
          user={user}
          open={drilling}
          lastBar={funnel?.kind === "funnel" && funnel.bars.at(-1)?.key === drilling.bar}
          search={search}
          onClose={() => setDrilling(null)}
        />
      ) : null}
    </div>
  );
}

function Widgets({
  dashboard,
  drill,
  selectJob,
}: {
  dashboard: Dashboard;
  drill: (widget: string) => Drill;
  selectJob: (job: string) => void;
}) {
  return (
    <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-5">
      {dashboard.widgets.map((widget) => {
        switch (widget.kind) {
          case "kpi":
            return <KpiCard key={widget.key} widget={widget} />;
          case "duration":
            return <DurationCard key={widget.key} widget={widget} />;
          case "funnel":
            return <FunnelCard key={widget.key} widget={widget} drill={drill(widget.key)} />;
          case "breakdown":
            return <BreakdownCard key={widget.key} widget={widget} drill={drill(widget.key)} selectJob={selectJob} />;
          case "series":
            return <SeriesCard key={widget.key} widget={widget} />;
          default:
            return null;
        }
      })}
    </div>
  );
}
