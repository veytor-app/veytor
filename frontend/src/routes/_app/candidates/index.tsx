import { createFileRoute } from "@tanstack/react-router";

import { CandidatesPage } from "@/components/candidates/candidates-page";
import { RequireAccess } from "@/components/shell/forbidden-page";
import { shellPage } from "@/components/shell/route-shell-page";
import { type ConsentFilter, parseConsent, parseQuery } from "@/lib/list-filters";

const page = shellPage("candidates");

/** `q`: candidate-name search text. `consent`: the single selected consent state. */
export type CandidatesSearch = { q?: string; consent?: ConsentFilter };

export const Route = createFileRoute("/_app/candidates/")({
  validateSearch: (search: Record<string, unknown>): CandidatesSearch => {
    const query = parseQuery(search.q);
    const consent = parseConsent(search.consent);
    return {
      ...(query ? { q: query } : {}),
      ...(consent ? { consent } : {}),
    };
  },
  staticData: { page: page.meta },
  component: CandidatesRoute,
});

function CandidatesRoute() {
  const { q, consent } = Route.useSearch();
  const navigate = Route.useNavigate();
  return (
    <RequireAccess access={page.item.access}>
      <CandidatesPage
        filters={{ query: q ?? "", consent: consent ?? null }}
        onFiltersChange={(next) =>
          void navigate({
            search: {
              ...(next.query.trim() ? { q: next.query.trim() } : {}),
              ...(next.consent ? { consent: next.consent } : {}),
            },
            replace: true,
          })
        }
      />
    </RequireAccess>
  );
}
