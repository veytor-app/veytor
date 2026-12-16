import { createFileRoute } from "@tanstack/react-router";

import { JobsPage } from "@/components/jobs/jobs-page";
import { RequireAccess } from "@/components/shell/forbidden-page";
import { shellPage } from "@/components/shell/route-shell-page";
import type { JobStatus } from "@/lib/jobs/api";
import { parseQuery, parseStatusList } from "@/lib/list-filters";

const page = shellPage("jobs");

/** `q`: title search text. `status`: the selected statuses, repeated or comma-joined in the URL. */
export type JobsSearch = { q?: string; status?: JobStatus[] };

export const Route = createFileRoute("/_app/jobs/")({
  validateSearch: (search: Record<string, unknown>): JobsSearch => {
    const query = parseQuery(search.q);
    const statuses = parseStatusList(search.status);
    return {
      ...(query ? { q: query } : {}),
      ...(statuses.length > 0 ? { status: statuses } : {}),
    };
  },
  staticData: { page: page.meta },
  component: JobsRoute,
});

function JobsRoute() {
  const { q, status } = Route.useSearch();
  const navigate = Route.useNavigate();
  return (
    <RequireAccess access={page.item.access}>
      <JobsPage
        filters={{ query: q ?? "", statuses: status ?? [] }}
        onFiltersChange={(next) =>
          void navigate({
            search: {
              ...(next.query.trim() ? { q: next.query.trim() } : {}),
              ...(next.statuses.length > 0 ? { status: next.statuses } : {}),
            },
            replace: true,
          })
        }
      />
    </RequireAccess>
  );
}
