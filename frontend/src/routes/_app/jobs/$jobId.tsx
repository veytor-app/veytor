import { createFileRoute } from "@tanstack/react-router";

import { JobPage } from "@/components/jobs/job-page";
import { ForbiddenContent } from "@/components/shell/forbidden-page";
import { useUnitHold } from "@/components/shell/leave-guard";
import { shellPage } from "@/components/shell/route-shell-page";
import { useCanAccess } from "@/components/shell/use-nav-access";

const page = shellPage("jobs");

export const Route = createFileRoute("/_app/jobs/$jobId")({
  staticData: { page: { titleKey: "jobs.editor.pageTitle", groupKey: "nav.groups.workspace" } },
  component: JobRoute,
});

function JobRoute() {
  const { jobId } = Route.useParams();
  const { unit, unitSwitch, onUnsavedChange } = useUnitHold();
  const canAccess = useCanAccess();
  // Not `RequireAccess`: a unit without the permission must not replace the editor before the answer.
  if (!unitSwitch && !canAccess(page.item.access)) return <ForbiddenContent />;
  return unit ? <JobPage unit={unit} jobId={jobId} onUnsavedChange={onUnsavedChange} unitSwitch={unitSwitch} /> : null;
}
