import { createFileRoute } from "@tanstack/react-router";

import { ReferralsPage } from "@/components/referrals/referrals-page";
import { RequireAccess } from "@/components/shell/forbidden-page";
import { workspacePage } from "@/components/shell/route-shell-page";

const page = workspacePage("nav-referrals");

export const Route = createFileRoute("/_app/referrals")({
  staticData: { page: page.meta },
  component: () => (
    <RequireAccess access={page.item.access}>
      <ReferralsPage />
    </RequireAccess>
  ),
});
