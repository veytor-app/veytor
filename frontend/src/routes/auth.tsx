import { createFileRoute, Outlet, useMatches } from "@tanstack/react-router";

import { AuthLayout } from "@/components/auth/auth-layout";
import type { PageMeta } from "@/components/shell/page-meta";

const FALLBACK_PAGE: PageMeta = { titleKey: "auth.signIn.title" };

/** `/auth/*` renders in the auth layout, outside the app shell (spec section 4). */
export const Route = createFileRoute("/auth")({
  component: AuthRouteLayout,
});

function AuthRouteLayout() {
  const page = useMatches({
    select: (matches) => matches.findLast((match) => match.staticData.page)?.staticData.page ?? FALLBACK_PAGE,
  });

  return (
    <AuthLayout page={page} showcase>
      <Outlet />
    </AuthLayout>
  );
}
