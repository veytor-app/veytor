import { createFileRoute, redirect } from "@tanstack/react-router";

import { ForbiddenContent } from "@/components/shell/forbidden-page";
import { SETTINGS_SUB_NAV } from "@/components/shell/nav-items";
import { isLicensed } from "@/components/shell/use-nav-access";
import { canAccess } from "@/lib/access";
import { activeBusinessUnitKey, resolveActiveBusinessUnit, selectableBusinessUnits } from "@/lib/active-business-unit";
import { readPreference } from "@/lib/preferences";
import { loadSession } from "@/lib/session";

// `/settings` has no page of its own: it opens the first settings page the user may open (AC-R3,
// spec §11 S5 AC 5). Unit-scoped settings use the same active unit as the navigation.
export const Route = createFileRoute("/_app/settings/")({
  staticData: { page: { titleKey: "errors.forbidden.title", groupKey: "nav.settings" } },
  beforeLoad: async ({ context }) => {
    // The `_app` guard has just loaded the session, so this reads the cache.
    const me = await loadSession(context.queryClient).catch(() => null);
    const storedUnit = me?.user ? readPreference(activeBusinessUnitKey(me.user.id)) : null;
    const unit = resolveActiveBusinessUnit(selectableBusinessUnits(me ?? undefined), storedUnit);
    const first = SETTINGS_SUB_NAV.find(
      (item) => isLicensed(me ?? undefined, item) && canAccess(me, unit?.id, item.access),
    );
    if (first) {
      throw redirect({ to: first.to, replace: true });
    }
  },
  component: ForbiddenContent,
});
