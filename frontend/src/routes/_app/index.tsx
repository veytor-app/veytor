import { createFileRoute, Link } from "@tanstack/react-router";

import { ArrowRight, LayoutGrid } from "lucide-react";
import { useTranslation } from "react-i18next";

import { ActiveUnitCard } from "@/components/business-units/active-unit-card";
import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { Button } from "@/components/ui/button";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";

export const Route = createFileRoute("/_app/")({
  staticData: { page: { titleKey: "nav.overview", groupKey: "nav.groups.workspace" } },
  component: OverviewPage,
});

function OverviewPage() {
  const { t } = useTranslation();
  const me = useMe();
  const { unit } = useActiveBusinessUnit();
  const canManageJobs = hasUnitPermission(me, unit?.id, "jobs.manage");

  return (
    <div data-testid="page-overview">
      <PageHeader title={t("nav.overview")} />
      <div className="mb-6">
        <ActiveUnitCard />
      </div>
      <EmptyState
        icon={LayoutGrid}
        title={t("overview.empty.title")}
        description={t(canManageJobs ? "overview.empty.jobsDescription" : "overview.empty.description")}
        action={
          canManageJobs ? (
            <Button asChild variant="outline" size="sm">
              <Link to="/jobs" data-testid="overview-open-jobs">
                {t("overview.empty.openJobs")}
                <ArrowRight size={16} strokeWidth={1.75} aria-hidden="true" />
              </Link>
            </Button>
          ) : null
        }
      />
    </div>
  );
}
