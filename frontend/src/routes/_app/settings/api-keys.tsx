import { createFileRoute } from "@tanstack/react-router";

import { ApiKeysPage } from "@/components/api-keys/api-keys-page";
import { RequireAccess } from "@/components/shell/forbidden-page";
import { settingsPage } from "@/components/shell/route-shell-page";

const page = settingsPage("nav-settings-api-keys");

export const Route = createFileRoute("/_app/settings/api-keys")({
  staticData: { page: page.meta },
  component: () => (
    <RequireAccess access={page.item.access}>
      <ApiKeysPage />
    </RequireAccess>
  ),
});
