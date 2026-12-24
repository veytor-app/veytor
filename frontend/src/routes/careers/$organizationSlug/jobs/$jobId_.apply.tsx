import { createFileRoute } from "@tanstack/react-router";

import { ApplyPage } from "@/components/careers/apply-page";

export const Route = createFileRoute("/careers/$organizationSlug/jobs/$jobId_/apply")({
  // The attribution of the link the person followed (spec §7.7), kept for the form.
  validateSearch: (search: Record<string, unknown>): { ref?: string; utm_source?: string } => ({
    ...(typeof search.ref === "string" ? { ref: search.ref } : {}),
    ...(typeof search.utm_source === "string" ? { utm_source: search.utm_source } : {}),
  }),
  component: ApplyRoute,
});

function ApplyRoute() {
  const { organizationSlug, jobId } = Route.useParams();
  const attribution = Route.useSearch();
  return (
    <ApplyPage
      key={`${organizationSlug}/${jobId}`}
      organizationSlug={organizationSlug}
      jobId={jobId}
      attribution={attribution}
    />
  );
}
