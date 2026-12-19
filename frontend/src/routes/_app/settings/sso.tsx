import { createFileRoute } from "@tanstack/react-router";

import { RequireAccess } from "@/components/shell/forbidden-page";
import { settingsPage } from "@/components/shell/route-shell-page";
import { SsoSettingsPage } from "@/components/sso/sso-settings-page";

const page = settingsPage("nav-settings-sso");

export const Route = createFileRoute("/_app/settings/sso")({
  staticData: { page: page.meta },
  component: () => (
    <RequireAccess access={page.item.access}>
      <SsoSettingsPage />
    </RequireAccess>
  ),
});
