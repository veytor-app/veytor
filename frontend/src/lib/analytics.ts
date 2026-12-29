/**
 * The recruiting dashboards (analytics spec §6, §7.2, §7.9): the URL filters, the queries, and the
 * number formats.
 */
import { infiniteQueryOptions, queryOptions } from "@tanstack/react-query";

import { z } from "zod";

import { apiClient, isApiError } from "./api-client";
import type { components } from "./api-types.gen";
import { backgroundHeaders, liveReads } from "./background-reads";
import type { Session } from "./session";

export type Dashboard = components["schemas"]["AnalyticsDashboard"];
export type Widget = components["schemas"]["Widget"];
export type WidgetOf<Kind extends Widget["kind"]> = Extract<Widget, { kind: Kind }>;
export type MetricValue = components["schemas"]["MetricValue"];
export type DrilldownApplication = components["schemas"]["DrilldownApplication"];

export const DASHBOARDS = ["executive", "jobs_funnel", "sourcing", "interviews", "offers", "talent_privacy"] as const;
export type DashboardId = (typeof DASHBOARDS)[number];

export const PERIOD_PRESETS = [30, 90, 365] as const;
export const DEFAULT_PERIOD: (typeof PERIOD_PRESETS)[number] = 90;
export const MAX_PERIOD_DAYS = 366;
export const REFRESH_INTERVAL_MS = 60_000;
/** The hours within which feedback is on time, when the URL names none (spec §7.6). */
export const DEFAULT_FEEDBACK_SLA_HOURS = 48;
export const MAX_FEEDBACK_SLA_HOURS = 336;

/** The columns of a breakdown that list their applications (spec §7.4, §7.5). */
export const DRILLABLE_COLUMNS: readonly string[] = ["applications", "reached_interview", "hires"];

const day = z.iso.date().optional().catch(undefined);

export const feedbackSlaSchema = z.number().int().min(1).max(MAX_FEEDBACK_SLA_HOURS);

export const analyticsSearchSchema = z.object({
  tab: z.enum(DASHBOARDS).optional().catch(undefined),
  period: z
    .union([z.literal(30), z.literal(90), z.literal(365)])
    .optional()
    .catch(undefined),
  from: day,
  to: day,
  unit: z.array(z.uuid()).optional().catch(undefined),
  job: z.uuid().optional().catch(undefined),
  feedback_sla_hours: feedbackSlaSchema.optional().catch(undefined),
});
export type AnalyticsSearch = z.infer<typeof analyticsSearchSchema>;

const DAY_MS = 86_400_000;
const EARLIEST_DAY = "2000-01-01";
const utcDay = (time: number) => new Date(time).toISOString().slice(0, 10);

/** The number of days of an inclusive period. */
export function periodDays(from: string, to: string): number {
  return Math.round((Date.parse(to) - Date.parse(from)) / DAY_MS) + 1;
}

/** The bounds of the API: from 2000-01-01 to the day after `now`'s UTC day, at most 366 days. */
export function periodProblem(
  from: string,
  to: string,
  now = Date.now(),
): "incomplete" | "order" | "outOfRange" | "tooLong" | undefined {
  if (!from || !to) return "incomplete";
  const days = periodDays(from, to);
  if (days < 1) return "order";
  if (from < EARLIEST_DAY || to > utcDay(now + DAY_MS)) return "outOfRange";
  return days > MAX_PERIOD_DAYS ? "tooLong" : undefined;
}

/** The period's dates (UTC, inclusive): the custom range, else the preset that ends on `now`'s day. */
export function periodRange(search: AnalyticsSearch, now = Date.now()): { from: string; to: string } {
  if (search.from && search.to && !periodProblem(search.from, search.to, now)) {
    return { from: search.from, to: search.to };
  }
  const days = search.period ?? DEFAULT_PERIOD;
  return { from: utcDay(now - (days - 1) * DAY_MS), to: utcDay(now) };
}

export function hasCustomRange(search: AnalyticsSearch): boolean {
  return search.from !== undefined && search.to !== undefined && !periodProblem(search.from, search.to);
}

/** A permission or a record that is gone: what was read before must not stay on the screen. */
export function isRefused(error: unknown): boolean {
  return isApiError(error) && (error.status === 403 || error.status === 404);
}

/** The dashboards the user can read, in tab order. */
export function readableDashboards(me: Session | undefined): DashboardId[] {
  const units = analyticsUnitIds(me).length > 0;
  const privacy = me?.permissions.organization.includes("privacy.read") ?? false;
  return DASHBOARDS.filter((id) => (id === "talent_privacy" ? privacy : units));
}

export function analyticsUnitIds(me: Session | undefined): string[] {
  return Object.entries(me?.permissions.business_units ?? {})
    .filter(([, permissions]) => permissions.includes("analytics.read"))
    .map(([unit]) => unit);
}

/** The filters the dashboard and its drill-down share; `talent_privacy` covers the organization. */
export function dashboardFilters(dashboard: DashboardId, search: AnalyticsSearch) {
  return {
    ...(dashboard !== "talent_privacy" && search.unit?.length ? { business_unit_id: search.unit } : {}),
    ...(dashboard === "jobs_funnel" && search.job ? { job_id: search.job } : {}),
    ...(dashboard === "interviews" && search.feedback_sla_hours
      ? { feedback_sla_hours: search.feedback_sla_hours }
      : {}),
  };
}

export const analyticsKey = ["analytics"] as const;
export const dashboardsKey = [...analyticsKey, "dashboard"] as const;

export function dashboardQuery(user: string, dashboard: DashboardId, search: AnalyticsSearch) {
  const filters = dashboardFilters(dashboard, search);
  const custom = hasCustomRange(search);
  return queryOptions({
    queryKey: [
      ...dashboardsKey,
      user,
      dashboard,
      custom ? { from: search.from, to: search.to } : { period: search.period ?? DEFAULT_PERIOD },
      filters,
    ] as const,
    ...liveReads,
    // Always stale, so the window focus reads again (spec §9 S4 AC 3).
    staleTime: 0,
    queryFn: (context) =>
      apiClient.GET("/v1/analytics/dashboards/{dashboard}", {
        // The preset's dates are taken at each read, so the period moves with the day.
        params: { path: { dashboard }, query: { ...periodRange(search), ...filters } },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

export type Measure = "reached" | "moved_on" | "did_not_move_on" | "applications" | "reached_interview" | "hires";

export type DrilldownTarget = {
  dashboard: DashboardId;
  widget: string;
  bar: string;
  measure: Measure;
};

export const drilldownKey = [...analyticsKey, "drilldown"] as const;

export function drilldownQuery(
  user: string,
  target: DrilldownTarget,
  period: { from: string; to: string },
  search: AnalyticsSearch,
) {
  const filters = dashboardFilters(target.dashboard, search);
  // Only the funnel is narrowed to the job: the jobs table lists every job.
  if (target.widget !== "funnel") delete filters.job_id;
  const query = { ...target, ...period, ...filters };
  return infiniteQueryOptions({
    queryKey: [...drilldownKey, user, query] as const,
    ...liveReads,
    staleTime: 0,
    // The rows are personal data: a closed list is dropped, so it never shows again from the cache.
    gcTime: 0,
    initialPageParam: null as string | null,
    queryFn: (context) =>
      apiClient.GET("/v1/analytics/drilldown", {
        params: { query: { ...query, ...(context.pageParam ? { cursor: context.pageParam } : {}) } },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
    getNextPageParam: (page) => page.next_cursor ?? null,
  });
}

export function formatCount(locale: string, value: number): string {
  return new Intl.NumberFormat(locale).format(value);
}

/**
 * A two-decimal string of the API in the locale's format. The string goes to `Intl.NumberFormat`
 * as it is, so no float rounds it (spec §9 S4 AC 2).
 */
export function formatDecimal(locale: string, value: string, unit: "percent" | "days" | "hours" | "count"): string {
  const style: Intl.NumberFormatOptions =
    unit === "count"
      ? {}
      : {
          style: "unit",
          unit: unit === "days" ? "day" : unit === "hours" ? "hour" : "percent",
          unitDisplay: "short",
        };
  return new Intl.NumberFormat(locale, { ...style, minimumFractionDigits: 2, maximumFractionDigits: 2 }).format(
    value as Intl.StringNumericLiteral,
  );
}

/** An API date (`YYYY-MM-DD`) in the locale's format, without moving it to the local time zone. */
export function formatDay(locale: string, value: string): string {
  return new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeZone: "UTC" }).format(new Date(value));
}
