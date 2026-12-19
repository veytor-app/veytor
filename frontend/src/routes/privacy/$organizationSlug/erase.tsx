import { createFileRoute } from "@tanstack/react-router";

import { ErasePage } from "@/components/privacy/erase-page";

export const Route = createFileRoute("/privacy/$organizationSlug/erase")({
  staticData: { page: { titleKey: "privacy.erase.title" } },
  component: ErasePage,
});
