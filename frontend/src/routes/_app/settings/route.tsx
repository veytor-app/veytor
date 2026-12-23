import { createFileRoute, Outlet, useMatch } from "@tanstack/react-router";

import { SettingsNav } from "@/components/shell/settings-nav";

// The sub-nav lives in the layout, so it stays mounted (and keeps focus) while moving between pages.
export const Route = createFileRoute("/_app/settings")({
  component: SettingsLayout,
});

function SettingsLayout() {
  const builder = useMatch({ from: "/_app/settings/career-site", shouldThrow: false });
  return (
    <div
      className={
        builder
          ? "grid grid-cols-[minmax(0,1fr)] gap-6 xl:grid-cols-[200px_minmax(0,1fr)]"
          : "grid grid-cols-[minmax(0,1fr)] gap-6 md:grid-cols-[200px_minmax(0,1fr)]"
      }
    >
      <SettingsNav wide={!!builder} />
      <div className="min-w-0">
        <Outlet />
      </div>
    </div>
  );
}
