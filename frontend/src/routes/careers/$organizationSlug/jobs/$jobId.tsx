import { createFileRoute } from "@tanstack/react-router";

import { CareersJob } from "@/components/jobs/careers-pages";
import { attributionSearch } from "@/lib/attribution";
import { headEntries } from "@/lib/careers/page-head";
import { pageHead } from "@/lib/careers/server-page";

export const Route = createFileRoute("/careers/$organizationSlug/jobs/$jobId")({
  // The attribution of the link the person followed (career site spec §7.7).
  validateSearch: attributionSearch,
  head: ({ match }) => headEntries(pageHead(match.pathname)),
  component: CareersJobRoute,
});

function CareersJobRoute() {
  const { organizationSlug, jobId } = Route.useParams();
  const attribution = Route.useSearch();
  return <CareersJob organizationSlug={organizationSlug} jobId={jobId} attribution={attribution} />;
}
