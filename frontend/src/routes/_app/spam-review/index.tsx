import { createFileRoute } from "@tanstack/react-router";

import { z } from "zod";

import { RequireAccess } from "@/components/shell/forbidden-page";
import { SpamClustersPage } from "@/components/spam/clusters-page";

export const Route = createFileRoute("/_app/spam-review/")({
  staticData: { page: { titleKey: "spam.title", groupKey: "nav.groups.workspace" } },
  validateSearch: z.object({
    status: z.enum(["confirmed_spam", "dismissed"]).optional().catch(undefined),
    job: z.uuid().optional().catch(undefined),
  }),
  component: SpamReviewRoute,
});

function SpamReviewRoute() {
  const search = Route.useSearch();
  const navigate = Route.useNavigate();
  return (
    <RequireAccess access={{ unit: "spam.review" }}>
      <SpamClustersPage search={search} change={(next) => void navigate({ search: next })} />
    </RequireAccess>
  );
}
