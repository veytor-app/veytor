import { createFileRoute } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { WorkingHoursEditor } from "@/components/scheduling/working-hours-editor";
import { PageHeader } from "@/components/shell/page-header";

export const Route = createFileRoute("/_app/settings/calendar")({
  // Every signed-in user manages their own working hours, so no permission guards this page.
  staticData: { page: { titleKey: "settings.workingHours.pageTitle", groupKey: "nav.settings" } },
  component: Calendar,
});

function Calendar() {
  const { t } = useTranslation();
  return (
    <div data-testid="page-calendar">
      <PageHeader
        title={t("settings.workingHours.pageTitle")}
        description={t("settings.workingHours.pageDescription")}
      />
      <WorkingHoursEditor />
    </div>
  );
}
