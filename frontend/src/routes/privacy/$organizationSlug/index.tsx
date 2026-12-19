import { createFileRoute } from "@tanstack/react-router";

import { PortalPage } from "@/components/privacy/portal-page";

/**
 * `notice`: why the portal needs a new overview or sign-in after a session ends or changes.
 */
export type PortalSearch = { notice?: PortalSearchNotice };
export type PortalSearchNotice = "signed-out" | "session-ended" | "session-changed";

const PORTAL_SEARCH_NOTICES: readonly PortalSearchNotice[] = ["signed-out", "session-ended", "session-changed"];

function isPortalSearchNotice(value: unknown): value is PortalSearchNotice {
  return PORTAL_SEARCH_NOTICES.some((notice) => notice === value);
}

export const Route = createFileRoute("/privacy/$organizationSlug/")({
  validateSearch: (search: Record<string, unknown>): PortalSearch =>
    isPortalSearchNotice(search.notice) ? { notice: search.notice } : {},
  staticData: { page: { titleKey: "privacy.home.title" } },
  component: PortalPage,
});
