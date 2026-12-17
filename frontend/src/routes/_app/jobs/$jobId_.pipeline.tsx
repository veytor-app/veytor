import { createFileRoute } from "@tanstack/react-router";

import { z } from "zod";

import { PipelineBoardPage } from "@/components/pipeline/board";
import { RequireAccess } from "@/components/shell/forbidden-page";

export const Route = createFileRoute("/_app/jobs/$jobId_/pipeline")({
  staticData: { page: { titleKey: "nav.pipeline", groupKey: "nav.groups.workspace" } },
  validateSearch: z.object({ application: z.uuid().optional().catch(undefined) }),
  component: BoardRoute,
});

function BoardRoute() {
  const { jobId } = Route.useParams();
  const { application } = Route.useSearch();
  const navigate = Route.useNavigate();
  return (
    <RequireAccess access={{ unit: "applications.read" }}>
      <PipelineBoardPage
        job={jobId}
        applicationId={application}
        showApplication={(id) => void navigate({ search: { application: id }, replace: !id })}
      />
    </RequireAccess>
  );
}
