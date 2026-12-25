import { createFileRoute } from "@tanstack/react-router";

import { AnalyticsPage } from "@/components/analytics/analytics-page";
import { RequireAccess } from "@/components/shell/forbidden-page";
import { ANALYTICS_ACCESS } from "@/components/shell/nav-items";
import { analyticsSearchSchema } from "@/lib/analytics";

export const Route = createFileRoute("/_app/analytics")({
  staticData: { page: { titleKey: "nav.analytics", groupKey: "nav.groups.workspace" } },
  validateSearch: analyticsSearchSchema,
  component: AnalyticsRoute,
});

function AnalyticsRoute() {
  const search = Route.useSearch();
  const navigate = Route.useNavigate();
  return (
    <RequireAccess access={ANALYTICS_ACCESS}>
      <AnalyticsPage search={search} changeSearch={(next) => void navigate({ search: next, replace: true })} />
    </RequireAccess>
  );
}
