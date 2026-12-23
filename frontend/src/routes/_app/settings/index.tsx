import { createFileRoute, redirect } from "@tanstack/react-router";

import { ForbiddenContent } from "@/components/shell/forbidden-page";
import { SETTINGS_SUB_NAV } from "@/components/shell/nav-items";
import { isLicensed } from "@/components/shell/use-nav-access";
import { canAccess } from "@/lib/access";
import { loadSession } from "@/lib/session";

// `/settings` has no page of its own: it opens the first settings page the user may open (AC-R3,
// spec §11 S5 AC 5). Every settings page needs an organization permission, so the active business
// unit does not matter here. A user who may open none sees the `403` page.
export const Route = createFileRoute("/_app/settings/")({
  staticData: { page: { titleKey: "errors.forbidden.title", groupKey: "nav.settings" } },
  beforeLoad: async ({ context }) => {
    // The `_app` guard has just loaded the session, so this reads the cache.
    const me = await loadSession(context.queryClient).catch(() => null);
    const first = SETTINGS_SUB_NAV.find(
      (item) => isLicensed(me ?? undefined, item) && canAccess(me, null, item.access),
    );
    if (first) {
      throw redirect({ to: first.to, replace: true });
    }
  },
  component: ForbiddenContent,
});
