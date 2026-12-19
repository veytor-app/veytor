import { createFileRoute } from "@tanstack/react-router";

import { PipelineIndex } from "@/components/pipeline/pipeline-index";
import { RequireAccess } from "@/components/shell/forbidden-page";

export const Route = createFileRoute("/_app/pipeline")({
  staticData: { page: { titleKey: "nav.pipeline", groupKey: "nav.groups.workspace" } },
  component: () => (
    <RequireAccess access={{ unit: "applications.read" }}>
      <PipelineIndex />
    </RequireAccess>
  ),
});
