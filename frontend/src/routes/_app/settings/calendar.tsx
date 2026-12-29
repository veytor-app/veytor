import { createFileRoute } from "@tanstack/react-router";

import { CalendarPage } from "@/components/scheduling/calendar-page";
import { type CalendarResult, calendarResult } from "@/lib/scheduling/api";

export const Route = createFileRoute("/_app/settings/calendar")({
  // Every signed-in user manages their own connection and working hours, so no permission guards this page.
  staticData: { page: { titleKey: "interviews.scheduling.calendar.title", groupKey: "nav.settings" } },
  validateSearch: (search: Record<string, unknown>): { result?: CalendarResult } => {
    const result = calendarResult(search.result);
    return result ? { result } : {};
  },
  component: Calendar,
});

function Calendar() {
  return <CalendarPage result={Route.useSearch().result} />;
}
