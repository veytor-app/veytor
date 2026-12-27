import { useState } from "react";

import { createFileRoute } from "@tanstack/react-router";

import { CareerSiteBuilder, type UnsavedSite } from "@/components/career-site/builder";
import { ConfirmationEmailsCard } from "@/components/careers/confirmation-emails-card";
import { ForbiddenContent } from "@/components/shell/forbidden-page";
import { settingsPage } from "@/components/shell/route-shell-page";
import { useCanAccess } from "@/components/shell/use-nav-access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { getIdentityEpoch } from "@/lib/session";

const page = settingsPage("nav-settings-career-site");

export const Route = createFileRoute("/_app/settings/career-site")({
  staticData: { page: page.meta },
  component: CareerSitePage,
});

function CareerSitePage() {
  const { unit, units, select } = useActiveBusinessUnit();
  const canAccess = useCanAccess();
  const [unsaved, setUnsaved] = useState<UnsavedSite | null>(null);
  // Another unit was picked while this one has unsaved edits. Its builder stays until the answer,
  // unless the edited unit can no longer be selected (archived): then nobody can stay on it.
  const held =
    unsaved &&
    unit &&
    unsaved.unitId !== unit.id &&
    units.some(({ id }) => id === unsaved.unitId) &&
    unsaved.epoch === getIdentityEpoch()
      ? unsaved
      : null;
  const shownId = held?.unitId ?? unit?.id;
  // Not `RequireAccess`: a unit without the permission must not replace the editor before the answer.
  if (!held && !canAccess(page.item.access)) return <ForbiddenContent />;
  return (
    <div className="grid gap-5">
      {shownId && (
        <CareerSiteBuilder
          key={shownId}
          unitId={shownId}
          onUnsavedChange={setUnsaved}
          unitSwitch={held && { stay: () => select(held.unitId), leave: () => setUnsaved(null) }}
        />
      )}
      <ConfirmationEmailsCard />
    </div>
  );
}
