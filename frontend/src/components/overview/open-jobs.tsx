import { Link } from "@tanstack/react-router";

import { ArrowRight } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/privacy/portal-format";
import { Button } from "@/components/ui/button";

import type { JobFlow } from "./use-overview";

/** The open jobs, each with its own small journey. A row opens the job's board. */
export function OpenJobs({ rows, readsApplications }: { rows: JobFlow[]; readsApplications: boolean }) {
  const { t, i18n } = useTranslation();
  const number = new Intl.NumberFormat(i18n.language);

  return (
    <section
      aria-labelledby="overview-jobs-title"
      data-testid="overview-jobs"
      className="bg-card shadow-card flex flex-col rounded-2xl border"
    >
      <header className="flex items-center justify-between gap-3 px-7 pt-6 pb-3">
        <h2 id="overview-jobs-title" className="text-2xl font-bold">
          {t("overview.jobs.title")}
        </h2>
        <Button asChild variant="ghost" size="sm" className="-me-2">
          <Link to="/jobs" data-testid="overview-all-jobs">
            {t("overview.jobs.all")}
            <ArrowRight size={16} strokeWidth={1.75} aria-hidden="true" className="rtl:rotate-180" />
          </Link>
        </Button>
      </header>
      <ul className="flex flex-col px-3 pb-3">
        {rows.map(({ job, stages }) => {
          const total = stages?.reduce((sum, { count }) => sum + count, 0);
          const link = {
            className:
              "group hover:bg-muted focus-visible:ring-ring/50 grid gap-x-6 gap-y-2 rounded-xl px-4 py-4 outline-hidden transition-colors focus-visible:ring-[3px] sm:grid-cols-[minmax(0,1fr)_minmax(0,14rem)] sm:items-center",
            "data-testid": `overview-job-${job.id}`,
          };
          const content = (
            <>
              <span className="flex min-w-0 flex-col gap-0.5">
                <span className="truncate text-lg font-semibold" {...USER_CONTENT}>
                  {job.title}
                </span>
                <span className="text-muted-foreground text-sm tabular-nums">
                  {t("overview.jobs.filled", {
                    filled: job.headcount.filled,
                    total: job.headcount.total - job.headcount.cancelled,
                  })}
                </span>
              </span>
              {stages && total !== undefined ? (
                <span className="flex items-center gap-3">
                  <span aria-hidden="true" className="bg-muted flex h-3 flex-1 gap-0.5 overflow-hidden rounded-full">
                    {stages
                      .filter(({ count }) => count > 0)
                      .map(({ id, count, tone }) => (
                        <span key={id} className="h-full" style={{ flexGrow: count, background: tone }} />
                      ))}
                  </span>
                  <span className="sr-only">{t("overview.jobs.applications")}</span>
                  <span className="w-8 text-end text-sm font-semibold tabular-nums" {...USER_CONTENT}>
                    {number.format(total)}
                  </span>
                </span>
              ) : null}
            </>
          );
          return (
            <li key={job.id}>
              {readsApplications ? (
                <Link to="/jobs/$jobId/pipeline" params={{ jobId: job.id }} search={{}} {...link}>
                  {content}
                </Link>
              ) : (
                <Link to="/jobs/$jobId" params={{ jobId: job.id }} {...link}>
                  {content}
                </Link>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
}
