import { createFileRoute } from "@tanstack/react-router";

import { CareersJob } from "@/components/jobs/careers-pages";

export const Route = createFileRoute("/careers/$organizationSlug/jobs/$jobId")({
  component: CareersJobRoute,
});

function CareersJobRoute() {
  const { organizationSlug, jobId } = Route.useParams();
  return <CareersJob organizationSlug={organizationSlug} jobId={jobId} />;
}
