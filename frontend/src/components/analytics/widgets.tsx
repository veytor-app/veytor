import { type ReactNode, useState } from "react";

import { Link } from "@tanstack/react-router";

import { BarChart3, Table2, TriangleAlert } from "lucide-react";
import { useTranslation } from "react-i18next";

import { useJobLabels } from "@/components/jobs/job-labels";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import {
  DRILLABLE_COLUMNS,
  formatCount,
  formatDay,
  formatDecimal,
  type Measure,
  type MetricValue,
  type WidgetOf,
} from "@/lib/analytics";
import type { JobStatus } from "@/lib/jobs/api";
import { cn } from "@/lib/utils";

import { analyticsLabel, barLabel } from "./labels";

/** A bar or cell the reader asked to see: the element gets the focus back when the list closes. */
export type Drill = (request: {
  bar: string;
  label: string;
  measure: Measure;
  /** The number the bar or cell shows. */
  count: number;
  opener: HTMLElement;
}) => void;

/** KPIs that must stay at zero (spec §7.8). */
const BACKLOGS = ["retention_backlog", "object_deletion_backlog"];

const NUMBER = "tabular-nums";
const DRILL_BUTTON =
  "focus-visible:ring-ring/50 hover:text-muted-foreground cursor-pointer rounded-sm underline decoration-dotted underline-offset-4 outline-none focus-visible:ring-[3px]";

/** A value the API has no number for: "—", and why. */
export function NoValue() {
  const { t } = useTranslation();
  return (
    <span data-testid="analytics-no-value" {...USER_CONTENT} title={t("analytics.noValue")}>
      <span aria-hidden="true">—</span>
      <span className="sr-only">{t("analytics.noValue")}</span>
    </span>
  );
}

function Card({
  widgetKey,
  actions,
  className,
  children,
}: {
  widgetKey: string;
  actions?: ReactNode;
  className?: string;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  return (
    <section
      data-testid={`analytics-widget-${widgetKey}`}
      aria-labelledby={`analytics-title-${widgetKey}`}
      className={cn("bg-card flex min-w-0 flex-col gap-3 shadow-card rounded-xl border p-5", className)}
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 id={`analytics-title-${widgetKey}`} className="font-display text-base font-semibold">
          {analyticsLabel(t, "widgets", widgetKey)}
        </h2>
        {actions}
      </div>
      {children}
    </section>
  );
}

/** A card with a chart and the same values as a table (spec §9 S4 AC 5). */
function ChartCard({ widgetKey, chart, table }: { widgetKey: string; chart: ReactNode; table: ReactNode }) {
  const { t } = useTranslation();
  const [asTable, setAsTable] = useState(false);
  const Icon = asTable ? BarChart3 : Table2;
  return (
    <Card
      widgetKey={widgetKey}
      className="col-span-full"
      actions={
        <Button
          variant="ghost"
          size="sm"
          onClick={() => setAsTable(!asTable)}
          data-testid={`analytics-view-${widgetKey}`}
        >
          <Icon size={16} strokeWidth={1.75} aria-hidden="true" />
          {asTable ? t("analytics.showChart") : t("analytics.showTable")}
        </Button>
      }
    >
      {asTable ? table : chart}
    </Card>
  );
}

export function KpiCard({ widget }: { widget: WidgetOf<"kpi"> }) {
  const { t, i18n } = useTranslation();
  const { value, numerator, denominator } = widget;
  const warns = BACKLOGS.includes(widget.key) && typeof value === "number" && value > 0;
  return (
    <Card widgetKey={widget.key} className={warns ? "border-warning" : undefined}>
      <p
        {...USER_CONTENT}
        data-testid={`analytics-value-${widget.key}`}
        className={cn(NUMBER, "font-display text-4xl font-bold tracking-tight")}
      >
        {typeof value === "number" ? (
          formatCount(i18n.language, value)
        ) : value === null ? (
          <NoValue />
        ) : (
          formatDecimal(i18n.language, value, widget.unit)
        )}
      </p>
      {value === null ? <p className="text-muted-foreground text-xs">{t("analytics.noValue")}</p> : null}
      {typeof numerator === "number" && typeof denominator === "number" ? (
        <p className="text-muted-foreground text-xs">
          {t("analytics.ratio", {
            numerator: formatCount(i18n.language, numerator),
            denominator: formatCount(i18n.language, denominator),
          })}
        </p>
      ) : null}
      {warns ? (
        <p data-testid={`analytics-warning-${widget.key}`} className="flex items-start gap-2 text-sm">
          <TriangleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="text-warning mt-0.5 shrink-0" />
          {t("analytics.backlogWarning")}
        </p>
      ) : null}
    </Card>
  );
}

export function DurationCard({ widget }: { widget: WidgetOf<"duration"> }) {
  const { t, i18n } = useTranslation();
  const show = (value: string | null | undefined) =>
    value == null ? <NoValue /> : formatDecimal(i18n.language, value, widget.unit);
  return (
    <Card widgetKey={widget.key}>
      <dl className="flex flex-col gap-1">
        <div>
          <dt className="text-muted-foreground text-xs">{t("analytics.median")}</dt>
          <dd
            {...USER_CONTENT}
            data-testid={`analytics-median-${widget.key}`}
            className={cn(NUMBER, "font-display text-4xl font-bold tracking-tight")}
          >
            {show(widget.median)}
          </dd>
        </div>
        <div className="flex justify-between gap-2 text-sm">
          <dt className="text-muted-foreground">{t("analytics.mean")}</dt>
          <dd {...USER_CONTENT} data-testid={`analytics-mean-${widget.key}`} className={NUMBER}>
            {show(widget.mean)}
          </dd>
        </div>
        <div className="flex justify-between gap-2 text-sm">
          <dt className="text-muted-foreground">{t("analytics.sample")}</dt>
          <dd {...USER_CONTENT} data-testid={`analytics-count-${widget.key}`} className={NUMBER}>
            {formatCount(i18n.language, widget.count)}
          </dd>
        </div>
      </dl>
      {widget.count === 0 ? <p className="text-muted-foreground text-xs">{t("analytics.noValue")}</p> : null}
    </Card>
  );
}

export function FunnelCard({ widget, drill }: { widget: WidgetOf<"funnel">; drill: Drill }) {
  const { t, i18n } = useTranslation();
  const offers = widget.key === "offer_funnel";
  const stepLabel = t(offers ? "analytics.step" : "analytics.stage");
  const passthroughLabel = t(offers ? "analytics.stepPassthrough" : "analytics.passthrough");
  const max = Math.max(1, ...widget.bars.map(({ reached }) => reached));
  const rate = (value: string | null | undefined) =>
    value == null ? <NoValue /> : formatDecimal(i18n.language, value, "percent");
  const open = (bar: WidgetOf<"funnel">["bars"][number], opener: HTMLElement) =>
    drill({ bar: bar.key, label: barLabel(t, widget.key, bar), measure: "reached", count: bar.reached, opener });
  return (
    <ChartCard
      widgetKey={widget.key}
      chart={
        <ol className="flex flex-col gap-1">
          {widget.bars.map((bar, index) => (
            <li key={bar.stage_id ?? bar.key}>
              <button
                type="button"
                onClick={(event) => open(bar, event.currentTarget)}
                data-testid={`analytics-bar-${bar.key}`}
                className="focus-visible:ring-ring/50 hover:bg-muted grid w-full cursor-pointer grid-cols-[minmax(0,6rem)_1fr_2.5rem] items-center gap-2 sm:grid-cols-[minmax(6rem,10rem)_1fr_4rem] sm:gap-3 rounded-md p-1 text-left text-sm outline-none focus-visible:ring-[3px]"
              >
                <span className="truncate" {...(bar.label ? USER_CONTENT : {})}>
                  {barLabel(t, widget.key, bar)}
                </span>
                <span aria-hidden="true" className="bg-muted h-5 rounded-sm">
                  <span
                    className="bg-chart-1 block h-full rounded-sm"
                    style={{ width: `${(bar.reached / max) * 100}%` }}
                  />
                </span>
                <span
                  {...USER_CONTENT}
                  data-testid={`analytics-reached-${bar.key}`}
                  className={cn(NUMBER, "text-right")}
                >
                  {formatCount(i18n.language, bar.reached)}
                </span>
              </button>
              {index < widget.bars.length - 1 ? (
                <p className="text-muted-foreground flex gap-2 py-0.5 pl-1 text-xs">
                  {passthroughLabel}
                  <span {...USER_CONTENT} data-testid={`analytics-rate-${bar.key}`} className={NUMBER}>
                    {rate(bar.passthrough_rate)}
                  </span>
                </p>
              ) : null}
            </li>
          ))}
        </ol>
      }
      table={
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>{stepLabel}</TableHead>
              <TableHead className="text-end">{t("analytics.columns.reached")}</TableHead>
              <TableHead className="text-end">{passthroughLabel}</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {widget.bars.map((bar, index) => (
              <TableRow key={bar.stage_id ?? bar.key}>
                <TableCell {...(bar.label ? USER_CONTENT : {})}>{barLabel(t, widget.key, bar)}</TableCell>
                <TableCell {...USER_CONTENT} className={cn(NUMBER, "text-end")}>
                  <button
                    type="button"
                    className={DRILL_BUTTON}
                    onClick={(event) => open(bar, event.currentTarget)}
                    data-testid={`analytics-cell-${widget.key}-${bar.key}`}
                  >
                    {formatCount(i18n.language, bar.reached)}
                  </button>
                </TableCell>
                <TableCell {...USER_CONTENT} className={cn(NUMBER, "text-end")}>
                  {index < widget.bars.length - 1 ? rate(bar.passthrough_rate) : null}
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      }
    />
  );
}

/** The breakdowns whose row keys are API values, and the group of their labels. */
const ROW_LABELS: Record<string, "purposes" | "requestKinds" | "cancelReasons" | "outcomes" | "declineReasons"> = {
  consents: "purposes",
  privacy_requests: "requestKinds",
  interviews_cancelled: "cancelReasons",
  offer_outcomes: "outcomes",
  decline_reasons: "declineReasons",
};

/** The heading of a breakdown's first column; a source otherwise. */
const FIRST_COLUMNS: Record<string, string> = {
  jobs: "job",
  feedback_by_job: "job",
  consents: "purpose",
  privacy_requests: "request",
  job_boards: "job_board",
  interviews_cancelled: "reason",
  decline_reasons: "reason",
  offer_outcomes: "outcome",
};

function useRowLabel(widgetKey: string) {
  const { t } = useTranslation();
  return (row: WidgetOf<"breakdown">["rows"][number]): string => {
    if (row.label != null) return row.label;
    // A board's row is the name the applicant's link carried, so only the missing one is translated.
    if (widgetKey === "job_boards") return row.key === "(unknown)" ? t("analytics.unknownBoard") : row.key;
    return analyticsLabel(t, ROW_LABELS[widgetKey] ?? "sources", row.key);
  };
}

export function BreakdownCard({
  widget,
  drill,
  selectJob,
}: {
  widget: WidgetOf<"breakdown">;
  drill: Drill;
  selectJob: (job: string) => void;
}) {
  const { t, i18n } = useTranslation();
  const jobLabels = useJobLabels();
  const rowLabel = useRowLabel(widget.key);
  const columns = Object.keys(widget.rows[0]?.values ?? {});
  // The API sorts the values by name; the reader gets them in the spec's order.
  const ordered = [
    "status",
    "applications",
    "reached_interview",
    "passthrough_to_interview",
    "hires",
    "conversion_rate",
    "share_of_hires",
    "time_to_fill",
    "open_openings",
    "active",
    "granted",
    "withdrawn",
    "expired",
    "opened",
    "completed",
    "open",
    "requested",
    "submitted",
    "within_sla_rate",
    "overdue",
    "on_time_rate",
    "interviews",
    "offers",
  ].filter((column) => columns.includes(column));
  const firstColumn = FIRST_COLUMNS[widget.key] ?? "source";

  function cell(row: WidgetOf<"breakdown">["rows"][number], column: string) {
    const value: MetricValue | undefined = row.values[column];
    if (column === "status") return jobLabels.status(value as JobStatus);
    if (value == null) return <NoValue />;
    if (typeof value === "string") {
      return formatDecimal(i18n.language, value, column === "time_to_fill" ? "days" : "percent");
    }
    const text = formatCount(i18n.language, value);
    if (!widget.drillable || !DRILLABLE_COLUMNS.includes(column)) return text;
    return (
      <button
        type="button"
        className={DRILL_BUTTON}
        aria-label={t("analytics.openList", {
          column: analyticsLabel(t, "columns", column),
          row: rowLabel(row),
          count: text,
        })}
        onClick={(event) =>
          drill({
            bar: row.key,
            label: rowLabel(row),
            measure: column as Measure,
            count: value,
            opener: event.currentTarget,
          })
        }
        data-testid={`analytics-cell-${widget.key}-${row.key}-${column}`}
      >
        {text}
      </button>
    );
  }

  const table =
    widget.rows.length === 0 ? (
      <p data-testid={`analytics-empty-${widget.key}`} className="text-muted-foreground text-sm">
        {t("analytics.emptyRows")}
      </p>
    ) : (
      <Table>
        <TableHeader>
          <TableRow>
            <TableHead>{analyticsLabel(t, "columns", firstColumn)}</TableHead>
            {ordered.map((column) => (
              <TableHead key={column} className={column === "status" ? undefined : "text-end"}>
                {analyticsLabel(t, "columns", column)}
              </TableHead>
            ))}
          </TableRow>
        </TableHeader>
        <TableBody>
          {widget.rows.map((row) => (
            <TableRow key={row.key} data-testid={`analytics-row-${widget.key}-${row.key}`}>
              <TableCell className="min-w-40 whitespace-normal">
                {widget.key === "jobs" ? (
                  <Link
                    to="."
                    search={(previous) => ({ ...previous, job: row.key })}
                    onClick={(event) => {
                      event.preventDefault();
                      selectJob(row.key);
                    }}
                    className="font-medium hover:underline"
                    data-testid={`analytics-job-${row.key}`}
                  >
                    <bdi {...USER_CONTENT}>{row.label}</bdi>
                  </Link>
                ) : row.label != null || (widget.key === "job_boards" && row.key !== "(unknown)") ? (
                  <bdi {...USER_CONTENT}>{rowLabel(row)}</bdi>
                ) : (
                  rowLabel(row)
                )}
              </TableCell>
              {ordered.map((column) => (
                <TableCell
                  key={column}
                  {...(column === "status" ? {} : USER_CONTENT)}
                  data-testid={`analytics-value-${widget.key}-${row.key}-${column}`}
                  className={column === "status" ? undefined : cn(NUMBER, "text-end")}
                >
                  {cell(row, column)}
                </TableCell>
              ))}
            </TableRow>
          ))}
        </TableBody>
      </Table>
    );

  if (widget.key !== "hires_by_source" || widget.rows.length === 0) {
    return (
      <Card widgetKey={widget.key} className="col-span-full">
        {table}
      </Card>
    );
  }
  const max = Math.max(1, ...widget.rows.map(({ values }) => Number(values.hires)));
  return (
    <ChartCard
      widgetKey={widget.key}
      table={table}
      chart={
        <ul className="flex flex-col gap-1">
          {widget.rows.map((row) => (
            <li key={row.key}>
              <button
                type="button"
                onClick={(event) =>
                  drill({
                    bar: row.key,
                    label: rowLabel(row),
                    measure: "hires",
                    count: Number(row.values.hires),
                    opener: event.currentTarget,
                  })
                }
                data-testid={`analytics-bar-${widget.key}-${row.key}`}
                className="focus-visible:ring-ring/50 hover:bg-muted grid w-full cursor-pointer grid-cols-[minmax(0,6rem)_1fr_2.5rem] items-center gap-2 sm:grid-cols-[minmax(6rem,10rem)_1fr_4rem] sm:gap-3 rounded-md p-1 text-left text-sm outline-none focus-visible:ring-[3px]"
              >
                <span className="truncate">{rowLabel(row)}</span>
                <span aria-hidden="true" className="bg-muted h-5 rounded-sm">
                  <span
                    className="bg-chart-1 block h-full rounded-sm"
                    style={{ width: `${(Number(row.values.hires) / max) * 100}%` }}
                  />
                </span>
                <span {...USER_CONTENT} className={cn(NUMBER, "text-right")}>
                  {formatCount(i18n.language, Number(row.values.hires))}
                </span>
              </button>
            </li>
          ))}
        </ul>
      }
    />
  );
}

export function SeriesCard({ widget }: { widget: WidgetOf<"series"> }) {
  const { t, i18n } = useTranslation();
  const max = Math.max(1, ...widget.points.map(({ value }) => value));
  const describe = (point: WidgetOf<"series">["points"][number]) =>
    t(point.partial ? "analytics.partialWeekValue" : "analytics.weekValue", {
      week: formatDay(i18n.language, point.week_start),
      value: formatCount(i18n.language, point.value),
    });
  const first = widget.points[0];
  const last = widget.points.at(-1);
  return (
    <ChartCard
      widgetKey={widget.key}
      chart={
        <figure className="flex flex-col gap-1">
          <p className="text-muted-foreground text-xs">
            {t("analytics.peak", { value: formatCount(i18n.language, max) })}
          </p>
          <ul className="border-border flex h-32 items-end gap-px border-b">
            {widget.points.map((point) => (
              <li key={point.week_start} className="flex h-full min-w-0 flex-1 items-end" title={describe(point)}>
                <span className="sr-only">{describe(point)}</span>
                <span
                  aria-hidden="true"
                  className={cn(
                    "block w-full rounded-t-sm",
                    point.partial ? "border-chart-1 bg-chart-1/30 border border-b-0 border-dashed" : "bg-chart-1",
                  )}
                  style={{ height: `${(point.value / max) * 100}%` }}
                />
              </li>
            ))}
          </ul>
          {first && last ? (
            <figcaption {...USER_CONTENT} className={cn(NUMBER, "text-muted-foreground flex justify-between text-xs")}>
              <span>{formatDay(i18n.language, first.week_start)}</span>
              <span>{formatDay(i18n.language, last.week_start)}</span>
            </figcaption>
          ) : null}
          {widget.points.some(({ partial }) => partial) ? (
            <p className="text-muted-foreground text-xs">{t("analytics.partialNote")}</p>
          ) : null}
        </figure>
      }
      table={
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>{t("analytics.week")}</TableHead>
              <TableHead className="text-end">{analyticsLabel(t, "widgets", widget.key)}</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {widget.points.map((point) => (
              <TableRow key={point.week_start}>
                <TableCell className={NUMBER}>
                  <span {...USER_CONTENT} data-testid={`analytics-week-${widget.key}`}>
                    {formatDay(i18n.language, point.week_start)}
                  </span>
                  {point.partial ? <span className="text-muted-foreground ml-2">{t("analytics.partial")}</span> : null}
                </TableCell>
                <TableCell
                  {...USER_CONTENT}
                  data-testid={`analytics-point-${widget.key}`}
                  className={cn(NUMBER, "text-end")}
                >
                  {formatCount(i18n.language, point.value)}
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      }
    />
  );
}
