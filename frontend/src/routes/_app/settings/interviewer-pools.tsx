import { createFileRoute } from "@tanstack/react-router";

import { PoolsPage } from "@/components/scheduling/pools-page";
import { RequireAccess } from "@/components/shell/forbidden-page";

export const Route = createFileRoute("/_app/settings/interviewer-pools")({
  staticData: { page: { titleKey: "settings.interviewerPools.title", groupKey: "nav.settings" } },
  component: () => (
    <RequireAccess access={{ unit: "scheduling.read" }}>
      <PoolsPage />
    </RequireAccess>
  ),
});
