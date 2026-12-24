import { createFileRoute } from "@tanstack/react-router";

import { ApplyPage } from "@/components/careers/apply-page";
import { attributionSearch } from "@/lib/attribution";

export const Route = createFileRoute("/careers/$organizationSlug/jobs/$jobId_/apply")({
  // The attribution of the link the person followed (spec §7.7), kept for the form.
  validateSearch: attributionSearch,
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
