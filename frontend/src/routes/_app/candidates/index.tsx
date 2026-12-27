import { createFileRoute } from "@tanstack/react-router";

import { z } from "zod";

import { CandidatesPage } from "@/components/candidates/candidates-page";
import { RequireAccess } from "@/components/shell/forbidden-page";
import { shellPage } from "@/components/shell/route-shell-page";

const page = shellPage("candidates");

export const Route = createFileRoute("/_app/candidates/")({
  staticData: { page: page.meta },
  validateSearch: z.object({ review: z.literal("waiting").optional().catch(undefined) }),
  component: CandidatesRoute,
});

function CandidatesRoute() {
  const { review } = Route.useSearch();
  const navigate = Route.useNavigate();
  return (
    <RequireAccess access={page.item.access}>
      <CandidatesPage
        waitingOnly={review === "waiting"}
        onWaitingOnlyChange={(waitingOnly) =>
          void navigate({ search: { review: waitingOnly ? "waiting" : undefined } })
        }
      />
    </RequireAccess>
  );
}
