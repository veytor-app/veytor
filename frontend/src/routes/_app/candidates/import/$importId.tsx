import { createFileRoute } from "@tanstack/react-router";

import { ImportPage } from "@/components/imports/import-page";
import { ForbiddenContent } from "@/components/shell/forbidden-page";
import { useUnitHold } from "@/components/shell/leave-guard";
import { useCanAccess } from "@/components/shell/use-nav-access";

export const Route = createFileRoute("/_app/candidates/import/$importId")({
  staticData: { page: { titleKey: "imports.title", groupKey: "nav.groups.workspace" } },
  component: ImportRoute,
});

function ImportRoute() {
  const { importId } = Route.useParams();
  const held = useUnitHold();
  const canAccess = useCanAccess();
  // Not `RequireAccess`: a unit without the permission must not replace unsaved choices before the answer.
  if (!held.unitSwitch && !canAccess({ unit: "imports.manage" })) return <ForbiddenContent />;
  return <ImportPage importId={importId} {...held} />;
}
