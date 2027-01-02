import { createFileRoute } from "@tanstack/react-router";

import { MessagingPage } from "@/components/messaging/messaging-page";
import { RequireAccess } from "@/components/shell/forbidden-page";
import { settingsPage } from "@/components/shell/route-shell-page";

const page = settingsPage("nav-settings-messaging");

export const Route = createFileRoute("/_app/settings/messaging")({
  staticData: { page: page.meta },
  component: () => (
    <RequireAccess access={page.item.access}>
      <MessagingPage />
    </RequireAccess>
  ),
});
