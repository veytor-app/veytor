import { createFileRoute } from "@tanstack/react-router";

import { RequireAccess } from "@/components/shell/forbidden-page";
import { WORKSPACE_NAV } from "@/components/shell/nav-items";
import { TalentPoolPage } from "@/components/talent-pool/talent-pool-page";

const item = WORKSPACE_NAV.find((navItem) => navItem.testId === "nav-talent-pool");

export const Route = createFileRoute("/_app/talent-pool")({
  staticData: { page: { titleKey: "nav.talentPool", groupKey: "nav.groups.workspace" } },
  component: () => (
    <RequireAccess access={item?.access}>
      <TalentPoolPage />
    </RequireAccess>
  ),
});
