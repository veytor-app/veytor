import { createFileRoute } from "@tanstack/react-router";

import { CareersList } from "@/components/jobs/careers-pages";

export const Route = createFileRoute("/careers/$organizationSlug/")({
  component: CareersIndex,
});

function CareersIndex() {
  const { organizationSlug } = Route.useParams();
  return <CareersList organizationSlug={organizationSlug} />;
}
