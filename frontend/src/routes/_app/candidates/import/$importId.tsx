import { createFileRoute } from "@tanstack/react-router";

import { ImportPage } from "@/components/imports/import-page";
import { RequireAccess } from "@/components/shell/forbidden-page";

export const Route = createFileRoute("/_app/candidates/import/$importId")({
  staticData: { page: { titleKey: "imports.title", groupKey: "nav.groups.workspace" } },
  component: ImportRoute,
});

function ImportRoute() {
  const { importId } = Route.useParams();
  return (
    <RequireAccess access={{ unit: "imports.manage" }}>
      <ImportPage importId={importId} />
    </RequireAccess>
  );
}
