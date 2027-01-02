import { createFileRoute } from "@tanstack/react-router";

import { RequireAccess } from "@/components/shell/forbidden-page";
import { SpamClusterPage } from "@/components/spam/cluster-page";

export const Route = createFileRoute("/_app/spam-review/$clusterId")({
  staticData: { page: { titleKey: "spam.title", groupKey: "nav.groups.workspace" } },
  component: SpamClusterRoute,
});

function SpamClusterRoute() {
  const { clusterId } = Route.useParams();
  return (
    <RequireAccess access={{ unit: "spam.review" }}>
      <SpamClusterPage cluster={clusterId} />
    </RequireAccess>
  );
}
