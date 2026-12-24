import { createFileRoute } from "@tanstack/react-router";

import { z } from "zod";

import { OffersPage } from "@/components/offers/offers-page";
import { RequireAccess } from "@/components/shell/forbidden-page";
import { OFFER_STATUSES } from "@/lib/offers/api";

export const Route = createFileRoute("/_app/offers")({
  staticData: { page: { titleKey: "nav.offers", groupKey: "nav.groups.workspace" } },
  validateSearch: z.object({
    view: z.literal("approvals").optional().catch(undefined),
    status: z.enum(OFFER_STATUSES).optional().catch(undefined),
  }),
  component: OffersRoute,
});

function OffersRoute() {
  const search = Route.useSearch();
  const navigate = Route.useNavigate();
  return (
    <RequireAccess access={{ unit: "offers.read" }}>
      <OffersPage search={search} change={(next) => void navigate({ search: next })} />
    </RequireAccess>
  );
}
