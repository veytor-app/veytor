import { createFileRoute } from "@tanstack/react-router";

import { PortalRequestPage, type PortalRequestSearch } from "@/components/privacy/portal-request-page";

export const Route = createFileRoute("/privacy/$organizationSlug/requests/$requestId")({
  validateSearch: (search: Record<string, unknown>): PortalRequestSearch =>
    search.sent === true || search.sent === "true" ? { sent: true } : {},
  staticData: { page: { titleKey: "privacy.requestPage.title" } },
  component: PortalRequestPage,
});
