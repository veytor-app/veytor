import { createFileRoute } from "@tanstack/react-router";

import { CareersJob } from "@/components/jobs/careers-pages";

export const Route = createFileRoute("/careers/$organizationSlug/jobs/$jobId")({
  // The attribution of the link the person followed (career site spec §7.7).
  validateSearch: (search: Record<string, unknown>): { ref?: string; utm_source?: string } => ({
    ...(typeof search.ref === "string" ? { ref: search.ref } : {}),
    ...(typeof search.utm_source === "string" ? { utm_source: search.utm_source } : {}),
  }),
  component: CareersJobRoute,
});

function CareersJobRoute() {
  const { organizationSlug, jobId } = Route.useParams();
  const attribution = Route.useSearch();
  return <CareersJob organizationSlug={organizationSlug} jobId={jobId} attribution={attribution} />;
}
