import { Link } from "@tanstack/react-router";

import { ArrowRight, LayoutGrid } from "lucide-react";
import { useTranslation } from "react-i18next";

import { ActiveUnitCard } from "@/components/business-units/active-unit-card";
import { USER_CONTENT } from "@/components/privacy/portal-format";
import { EmptyState } from "@/components/shell/empty-state";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";

import { Attention } from "./attention";
import { FlowPanel } from "./flow-panel";
import { dayPart } from "./greeting";
import { OpenJobs } from "./open-jobs";
import { useJobFlow } from "./use-overview";

/** The first page after sign-in: who is where, what waits for the user, and the open jobs. */
export function OverviewPage() {
  const { t } = useTranslation();
  const me = useMe();
  const { unit } = useActiveBusinessUnit();

  return (
    <div data-testid="page-overview" className="flex flex-col gap-7">
      <header className="flex flex-col gap-2">
        <h1 className="text-muted-foreground font-sans text-sm font-semibold tracking-normal">{t("nav.overview")}</h1>
        {me?.user ? (
          <p className="font-display text-4xl font-bold tracking-tight text-balance sm:text-[3.25rem] sm:leading-[1.05]">
            <span>{t(`overview.greeting.${dayPart(new Date().getHours())}`)}</span>{" "}
            <span {...USER_CONTENT}>{me.user.display_name}</span>
          </p>
        ) : null}
      </header>
      {/* One set of reads per unit: switching units never shows the previous unit's numbers. */}
      {unit ? <UnitOverview key={unit.id} unit={unit.id} /> : <Welcome canManageJobs={false} />}
      <ActiveUnitCard />
    </div>
  );
}

function UnitOverview({ unit }: { unit: string }) {
  const { t } = useTranslation();
  const me = useMe();
  const jobs = useJobFlow(unit);

  if (jobs.isPending) {
    return <QueryLoading testId="overview-loading" label={t("jobs.loading")} />;
  }
  if (jobs.error) {
    return (
      <QueryError
        error={jobs.error}
        testId="overview-error"
        message={t("jobs.loadFailed")}
        retryLabel={t("jobs.retry")}
        onRetry={jobs.retry}
      />
    );
  }
  if (jobs.rows.length === 0) {
    return (
      <>
        <Welcome canManageJobs={hasUnitPermission(me, unit, "jobs.manage")} />
        <Attention unit={unit} />
      </>
    );
  }
  return (
    <>
      {jobs.readsApplications ? (
        <FlowPanel
          flow={jobs.flow}
          capped={jobs.capped}
          pending={jobs.boardsPending}
          failed={jobs.boardsFailed}
          onRetry={jobs.retry}
        />
      ) : null}
      <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,5fr)_minmax(0,3fr)]">
        <OpenJobs rows={jobs.rows} readsApplications={jobs.readsApplications} />
        <Attention unit={unit} />
      </div>
    </>
  );
}

function Welcome({ canManageJobs }: { canManageJobs: boolean }) {
  const { t } = useTranslation();
  return (
    <EmptyState
      icon={LayoutGrid}
      title={t("overview.empty.title")}
      description={t(canManageJobs ? "overview.empty.jobsDescription" : "overview.empty.description")}
      action={
        canManageJobs ? (
          <Button asChild className="mt-2">
            <Link to="/jobs" data-testid="overview-open-jobs">
              {t("overview.empty.openJobs")}
              <ArrowRight size={16} strokeWidth={1.75} aria-hidden="true" />
            </Link>
          </Button>
        ) : null
      }
    />
  );
}
