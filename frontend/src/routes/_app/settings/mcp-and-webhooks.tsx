import { createFileRoute } from "@tanstack/react-router";

import { McpPage } from "@/components/mcp/mcp-page";
import { RequireAccess } from "@/components/shell/forbidden-page";
import { settingsPage } from "@/components/shell/route-shell-page";

const page = settingsPage("nav-settings-mcp");

export const Route = createFileRoute("/_app/settings/mcp-and-webhooks")({
  staticData: { page: page.meta },
  component: () => (
    <RequireAccess access={page.item.access}>
      <McpPage />
    </RequireAccess>
  ),
});
