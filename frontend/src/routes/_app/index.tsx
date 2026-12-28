import { createFileRoute } from "@tanstack/react-router";

import { OverviewPage } from "@/components/overview/overview-page";

export const Route = createFileRoute("/_app/")({
  staticData: { page: { titleKey: "nav.overview", groupKey: "nav.groups.workspace" } },
  component: OverviewPage,
});
