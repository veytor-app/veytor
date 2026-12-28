import { createFileRoute } from "@tanstack/react-router";

import { CareersList } from "@/components/jobs/careers-pages";
import { headEntries } from "@/lib/careers/page-head";
import { pageHead } from "@/lib/careers/server-page";

export const Route = createFileRoute("/careers/$organizationSlug/")({
  head: ({ match }) => headEntries(pageHead(match.pathname)),
  component: CareersIndex,
});

function CareersIndex() {
  const { organizationSlug } = Route.useParams();
  return <CareersList organizationSlug={organizationSlug} />;
}
