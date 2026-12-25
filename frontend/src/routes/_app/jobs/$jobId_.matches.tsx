import { createFileRoute } from "@tanstack/react-router";

import { z } from "zod";

import { MatchesPage } from "@/components/matching/matches-page";
import { RequireAccess } from "@/components/shell/forbidden-page";

export const Route = createFileRoute("/_app/jobs/$jobId_/matches")({
  staticData: { page: { titleKey: "jobs.matching.pageTitle", groupKey: "nav.groups.workspace" } },
  validateSearch: z.object({
    stage: z.uuid().optional().catch(undefined),
    cursor: z.string().max(512).optional().catch(undefined),
    unscored: z.string().max(512).optional().catch(undefined),
  }),
  component: MatchesRoute,
});

function MatchesRoute() {
  const { jobId } = Route.useParams();
  const view = Route.useSearch();
  const navigate = Route.useNavigate();
  return (
    <RequireAccess access={{ unit: "applications.read" }}>
      <MatchesPage job={jobId} view={view} changeView={(next) => void navigate({ search: next })} />
    </RequireAccess>
  );
}
