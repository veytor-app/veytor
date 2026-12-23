import { createFileRoute } from "@tanstack/react-router";

import { LicensePage } from "@/components/license/license-page";
import { RequireAccess } from "@/components/shell/forbidden-page";
import { settingsPage } from "@/components/shell/route-shell-page";

const page = settingsPage("nav-settings-license");

export const Route = createFileRoute("/_app/settings/license")({
  staticData: { page: page.meta },
  component: () => (
    <RequireAccess access={page.item.access}>
      <LicensePage />
    </RequireAccess>
  ),
});
