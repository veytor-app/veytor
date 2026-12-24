import { createFileRoute } from "@tanstack/react-router";

import { CareersJob } from "@/components/jobs/careers-pages";
import { attributionSearch } from "@/lib/attribution";

export const Route = createFileRoute("/careers/$organizationSlug/jobs/$jobId")({
  // The attribution of the link the person followed (career site spec §7.7).
  validateSearch: attributionSearch,
  component: CareersJobRoute,
});

function CareersJobRoute() {
  const { organizationSlug, jobId } = Route.useParams();
  const attribution = Route.useSearch();
  return <CareersJob organizationSlug={organizationSlug} jobId={jobId} attribution={attribution} />;
}
