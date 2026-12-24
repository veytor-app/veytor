import { createFileRoute } from "@tanstack/react-router";

import { ConfirmApplicationsPage } from "@/components/privacy/confirm-applications-page";

/** The page a confirmation email links to (career site spec §7.6). */
export const Route = createFileRoute("/privacy/$organizationSlug/confirm")({
  staticData: { page: { titleKey: "jobs.fastApply.toConfirm.title" } },
  component: ConfirmApplicationsPage,
});
