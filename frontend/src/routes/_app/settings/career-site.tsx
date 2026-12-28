import { createFileRoute } from "@tanstack/react-router";

import { CareerSiteBuilder } from "@/components/career-site/builder";
import { ConfirmationEmailsCard } from "@/components/careers/confirmation-emails-card";
import { ForbiddenContent } from "@/components/shell/forbidden-page";
import { useUnitHold } from "@/components/shell/leave-guard";
import { settingsPage } from "@/components/shell/route-shell-page";
import { useCanAccess } from "@/components/shell/use-nav-access";

const page = settingsPage("nav-settings-career-site");

export const Route = createFileRoute("/_app/settings/career-site")({
  staticData: { page: page.meta },
  component: CareerSitePage,
});

function CareerSitePage() {
  const { unit, unitSwitch, onUnsavedChange } = useUnitHold();
  const canAccess = useCanAccess();
  // Not `RequireAccess`: a unit without the permission must not replace the editor before the answer.
  if (!unitSwitch && !canAccess(page.item.access)) return <ForbiddenContent />;
  return (
    <div className="grid gap-5">
      {unit && (
        <CareerSiteBuilder key={unit.id} unitId={unit.id} onUnsavedChange={onUnsavedChange} unitSwitch={unitSwitch} />
      )}
      <ConfirmationEmailsCard />
    </div>
  );
}
