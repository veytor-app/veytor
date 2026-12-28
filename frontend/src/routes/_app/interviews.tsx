import { createFileRoute } from "@tanstack/react-router";

import { InterviewsList } from "@/components/pipeline/interviews-list";

export const Route = createFileRoute("/_app/interviews")({
  staticData: { page: { titleKey: "nav.interviews", groupKey: "nav.groups.workspace" } },
  component: InterviewsList,
});
