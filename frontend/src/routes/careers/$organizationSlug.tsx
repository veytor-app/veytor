import { createFileRoute, Outlet, useMatch } from "@tanstack/react-router";

import { LocaleSwitcher } from "@/components/shell/locale-switcher";
import { ThemeToggle } from "@/components/theme/theme-toggle";

export const Route = createFileRoute("/careers/$organizationSlug")({
  component: CareersLayout,
});

function CareersLayout() {
  const site = useMatch({ from: "/careers/$organizationSlug/$careerSiteSlug", shouldThrow: false });
  if (site)
    return (
      <main data-testid="careers-layout">
        <Outlet />
      </main>
    );
  return (
    <div className="bg-background text-foreground min-h-dvh" data-testid="careers-layout">
      <header className="bg-card border-b">
        <div className="mx-auto flex max-w-4xl items-center justify-end gap-2 px-4 py-2 sm:px-6">
          <LocaleSwitcher />
          <ThemeToggle />
        </div>
      </header>
      <main className="mx-auto max-w-4xl px-4 py-8 sm:px-6 sm:py-12">
        <Outlet />
      </main>
    </div>
  );
}
