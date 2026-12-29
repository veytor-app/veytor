import { Fragment } from "react";

import { createFileRoute, Outlet, useMatch } from "@tanstack/react-router";

import { CareersChrome } from "@/components/jobs/careers-pages";

export const Route = createFileRoute("/careers/$organizationSlug")({
  component: CareersLayout,
});

function CareersLayout() {
  const site = useMatch({ from: "/careers/$organizationSlug/$careerSiteSlug", shouldThrow: false });
  const job = useMatch({ from: "/careers/$organizationSlug/jobs/$jobId", shouldThrow: false });
  const apply = useMatch({ from: "/careers/$organizationSlug/jobs/$jobId_/apply", shouldThrow: false });
  const pool = useMatch({ from: "/careers/$organizationSlug/$careerSiteSlug_/talent-pool", shouldThrow: false });
  // These pages draw their own frame: a published site themes all of it, and the language menu of a
  // page in its content's language belongs to that page.
  const Frame = site || job || apply || pool ? Fragment : CareersChrome;
  return (
    <main data-testid="careers-layout" tabIndex={-1} className="outline-none">
      <Frame>
        <Outlet />
      </Frame>
    </main>
  );
}
