import { createFileRoute } from "@tanstack/react-router";

import { TalentPoolPage } from "@/components/careers/talent-pool-page";

export const Route = createFileRoute("/careers/$organizationSlug/$careerSiteSlug_/talent-pool")({
  component: TalentPoolRoute,
});

function TalentPoolRoute() {
  const { organizationSlug, careerSiteSlug } = Route.useParams();
  return (
    <TalentPoolPage
      key={`${organizationSlug}/${careerSiteSlug}`}
      organizationSlug={organizationSlug}
      careerSiteSlug={careerSiteSlug}
    />
  );
}
