import { createFileRoute } from "@tanstack/react-router";

import { StageSettingsPage } from "@/components/pipeline/stage-settings";
import { RequireAccess } from "@/components/shell/forbidden-page";

export const Route = createFileRoute("/_app/jobs/$jobId_/pipeline_/settings")({
  staticData: { page: { titleKey: "pipeline.settings.title", groupKey: "nav.groups.workspace" } },
  component: SettingsRoute,
});

function SettingsRoute() {
  const { jobId } = Route.useParams();
  return (
    <RequireAccess access={{ unit: "jobs.manage" }}>
      <StageSettingsPage job={jobId} />
    </RequireAccess>
  );
}
