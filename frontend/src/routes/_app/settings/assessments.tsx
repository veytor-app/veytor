import { createFileRoute } from "@tanstack/react-router";

import { z } from "zod";

import { TemplateLibrary } from "@/components/assessments/template-library";
import { RequireAccess } from "@/components/shell/forbidden-page";

export const Route = createFileRoute("/_app/settings/assessments")({
  staticData: { page: { titleKey: "nav.settingsAssessments", groupKey: "nav.settings" } },
  validateSearch: z.object({
    kind: z.enum(["questionnaire", "technical", "disc"]).optional().catch(undefined),
    archived: z.boolean().optional().catch(undefined),
  }),
  component: () => (
    <RequireAccess access={{ unit: "assessments.read" }}>
      <TemplateLibrary />
    </RequireAccess>
  ),
});
