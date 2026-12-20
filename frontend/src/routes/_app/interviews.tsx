import { createFileRoute } from "@tanstack/react-router";

import { InterviewsList } from "@/components/pipeline/interviews-list";
import { RequireAccess } from "@/components/shell/forbidden-page";

export const Route = createFileRoute("/_app/interviews")({
  staticData: { page: { titleKey: "nav.interviews", groupKey: "nav.groups.workspace" } },
  component: () => (
    <RequireAccess access={{ unit: "interviews.feedback.write" }}>
      <InterviewsList />
    </RequireAccess>
  ),
});
