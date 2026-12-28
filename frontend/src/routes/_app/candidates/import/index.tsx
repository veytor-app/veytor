import { createFileRoute } from "@tanstack/react-router";

import { ImportHistoryPage } from "@/components/imports/history-page";
import { RequireAccess } from "@/components/shell/forbidden-page";

export const Route = createFileRoute("/_app/candidates/import/")({
  staticData: { page: { titleKey: "imports.history.title", groupKey: "nav.groups.workspace" } },
  component: ImportHistoryRoute,
});

function ImportHistoryRoute() {
  return (
    <RequireAccess access={{ unit: "imports.manage" }}>
      <ImportHistoryPage />
    </RequireAccess>
  );
}
