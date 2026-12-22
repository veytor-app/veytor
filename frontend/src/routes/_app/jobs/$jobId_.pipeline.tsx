import { createFileRoute } from "@tanstack/react-router";

import { z } from "zod";

import { PipelineBoardPage } from "@/components/pipeline/board";
import { RequireAccess } from "@/components/shell/forbidden-page";
import { ENTERED_PRESETS, type PipelineView, SCORECARD_STATUSES } from "@/lib/pipeline/filters";

export const Route = createFileRoute("/_app/jobs/$jobId_/pipeline")({
  staticData: { page: { titleKey: "nav.pipeline", groupKey: "nav.groups.workspace" } },
  validateSearch: z.object({
    application: z.uuid().optional().catch(undefined),
    q: z.string().max(100).optional().catch(undefined),
    stage: z.uuid().optional().catch(undefined),
    entered: z.enum(ENTERED_PRESETS).optional().catch(undefined),
    scorecards: z.enum(SCORECARD_STATUSES).optional().catch(undefined),
  }),
  component: BoardRoute,
});

function BoardRoute() {
  const { jobId } = Route.useParams();
  const { application, ...view } = Route.useSearch();
  const navigate = Route.useNavigate();
  return (
    <RequireAccess access={{ unit: "applications.read" }}>
      <PipelineBoardPage
        job={jobId}
        applicationId={application}
        view={view}
        showApplication={(id) =>
          void navigate({ search: (previous) => ({ ...previous, application: id }), replace: !id })
        }
        changeView={(next: PipelineView) =>
          void navigate({
            search: (previous) => ({ application: previous.application, ...next }),
            replace: true,
          })
        }
      />
    </RequireAccess>
  );
}
