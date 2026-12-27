import { useId } from "react";

import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/privacy/portal-format";
import { Button } from "@/components/ui/button";

import { type FlowColumn, RIBBON_HEIGHT, RIBBON_STEP, ribbonPath, ribbonStops } from "./flow";
import { MAX_FLOW_JOBS } from "./use-overview";

type FlowPanelProps = {
  flow: FlowColumn[];
  capped: boolean;
  pending: boolean;
  failed: boolean;
  onRetry: () => void;
};

/**
 * The Overview's one large picture: a ribbon that is as wide at each stage as the number of people in
 * it. The numbers are the content; the ribbon is decorative.
 */
export function FlowPanel({ flow, capped, pending, failed, onRetry }: FlowPanelProps) {
  const { t, i18n } = useTranslation();
  const number = new Intl.NumberFormat(i18n.language);
  const empty = flow.every(({ count }) => count === 0);
  const ribbon = useId();

  return (
    <section
      aria-labelledby="overview-flow-title"
      data-testid="overview-flow"
      className="bg-ink dark:bg-card overflow-hidden rounded-2xl"
    >
      {/* Ink in both themes, so what is on it always uses the dark tokens. */}
      <div className="dark text-ink-foreground flex flex-col gap-8 p-6 lg:p-10">
        <header className="flex flex-col gap-1">
          <h2 id="overview-flow-title" className="text-2xl font-bold">
            {t("overview.flow.title")}
          </h2>
          <p className="text-ink-muted text-base">
            {capped ? t("overview.flow.capped", { count: MAX_FLOW_JOBS }) : t("overview.flow.description")}
          </p>
        </header>
        {failed ? (
          <div role="alert" data-testid="overview-flow-error" className="flex flex-wrap items-center gap-3 text-sm">
            <p>{t("overview.flow.failed")}</p>
            <Button type="button" variant="outline" size="sm" onClick={onRetry} data-testid="overview-flow-retry">
              {t("overview.retry")}
            </Button>
          </div>
        ) : pending ? (
          <div role="status" data-testid="overview-flow-loading">
            <span className="sr-only">{t("overview.flow.loading")}</span>
            <div className="bg-sidebar-accent h-44 animate-pulse rounded-xl" />
          </div>
        ) : (
          <div className="@container flex flex-col gap-5">
            <dl
              className="grid grid-cols-2 gap-x-3 gap-y-4 @2xl:grid-flow-col @2xl:auto-cols-fr @2xl:grid-cols-none"
              data-testid="overview-flow-stages"
            >
              {flow.map(({ key, count, tone }) => (
                <div key={key} data-testid={`overview-flow-${key}`} className="flex min-w-0 flex-col-reverse gap-1">
                  <dt className="text-ink-muted flex items-baseline gap-2 text-sm">
                    <span aria-hidden="true" className="size-2 shrink-0 rounded-full" style={{ background: tone }} />
                    <span className="min-w-0 break-words">
                      {key === "other" ? t("overview.flow.other") : t(`pipeline.stages.${key}`)}
                    </span>
                  </dt>
                  <dd
                    className="font-display text-4xl font-bold tracking-tight tabular-nums @3xl:text-5xl"
                    {...USER_CONTENT}
                  >
                    {number.format(count)}
                  </dd>
                </div>
              ))}
            </dl>
            {empty ? (
              <p className="text-ink-muted text-sm" data-testid="overview-flow-none">
                {t("overview.flow.none")}
              </p>
            ) : (
              <svg
                viewBox={`0 0 ${flow.length * RIBBON_STEP} ${RIBBON_HEIGHT}`}
                preserveAspectRatio="none"
                aria-hidden="true"
                className="grow-x hidden h-40 w-full rounded-lg @2xl:block"
              >
                <defs>
                  <linearGradient id={ribbon}>
                    {ribbonStops(flow.map(({ tone }) => tone)).map(({ offset, tone }) => (
                      <stop key={offset} offset={offset} stopColor={tone} />
                    ))}
                  </linearGradient>
                </defs>
                <path d={ribbonPath(flow.map(({ count }) => count))} fill={`url(#${ribbon})`} />
              </svg>
            )}
          </div>
        )}
      </div>
    </section>
  );
}
