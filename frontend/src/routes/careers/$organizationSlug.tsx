import { Fragment } from "react";

import { createFileRoute, Outlet, useMatch } from "@tanstack/react-router";

import { CareersChrome } from "@/components/jobs/careers-pages";

export const Route = createFileRoute("/careers/$organizationSlug")({
  component: CareersLayout,
});

function CareersLayout() {
  const site = useMatch({ from: "/careers/$organizationSlug/$careerSiteSlug", shouldThrow: false });
  const job = useMatch({ from: "/careers/$organizationSlug/jobs/$jobId", shouldThrow: false });
  // A site page and a job page draw their own frame: a published site themes all of it.
  const Frame = site || job ? Fragment : CareersChrome;
  return (
    <main data-testid="careers-layout" tabIndex={-1} className="outline-none">
      <Frame>
        <Outlet />
      </Frame>
    </main>
  );
}
