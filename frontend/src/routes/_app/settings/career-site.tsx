import { createFileRoute } from "@tanstack/react-router";

import { CareerSiteBuilder } from "@/components/career-site/builder";
import { ConfirmationEmailsCard } from "@/components/careers/confirmation-emails-card";
import { RequireAccess } from "@/components/shell/forbidden-page";
import { settingsPage } from "@/components/shell/route-shell-page";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";

const page = settingsPage("nav-settings-career-site");

export const Route = createFileRoute("/_app/settings/career-site")({
  staticData: { page: page.meta },
  component: CareerSitePage,
});

function CareerSitePage() {
  const { unit } = useActiveBusinessUnit();
  return (
    <RequireAccess access={page.item.access}>
      <div className="grid gap-5">
        {unit && <CareerSiteBuilder key={unit.id} unitId={unit.id} />}
        <ConfirmationEmailsCard />
      </div>
    </RequireAccess>
  );
}
