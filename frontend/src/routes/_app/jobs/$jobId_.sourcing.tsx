import { createFileRoute } from "@tanstack/react-router";

import { z } from "zod";

import { RequireAccess } from "@/components/shell/forbidden-page";
import { SourcingPage } from "@/components/sourcing/sourcing-page";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";

export const Route = createFileRoute("/_app/jobs/$jobId_/sourcing")({
  staticData: { page: { titleKey: "sourcing.title", groupKey: "nav.groups.workspace" } },
  validateSearch: z.object({ status: z.enum(["sourced", "added", "dismissed"]).optional().catch(undefined) }),
  component: SourcingRoute,
});
function SourcingRoute() {
  const { jobId } = Route.useParams();
  const { status } = Route.useSearch();
  const { unit } = useActiveBusinessUnit();
  const navigate = Route.useNavigate();
  return (
    <RequireAccess access={{ unit: "outreach.read" }}>
      {unit && (
        <SourcingPage
          key={`${unit.id}:${jobId}`}
          unit={unit}
          jobId={jobId}
          status={status}
          onStatus={(status) => void navigate({ search: { status } })}
        />
      )}
    </RequireAccess>
  );
}
