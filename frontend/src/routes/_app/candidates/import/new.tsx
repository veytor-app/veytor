import { createFileRoute } from "@tanstack/react-router";

import { NewImportPage } from "@/components/imports/new-import-page";
import { RequireAccess } from "@/components/shell/forbidden-page";

export const Route = createFileRoute("/_app/candidates/import/new")({
  staticData: { page: { titleKey: "imports.title", groupKey: "nav.groups.workspace" } },
  component: NewImportRoute,
});

function NewImportRoute() {
  return (
    <RequireAccess access={{ unit: "imports.manage" }}>
      <NewImportPage />
    </RequireAccess>
  );
}
