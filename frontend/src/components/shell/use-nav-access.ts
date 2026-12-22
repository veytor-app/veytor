import { canAccess, type PageAccess, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { hasEnterpriseModule } from "@/lib/license";

import type { NavItem } from "./nav-items";

/**
 * Whether the signed-in user may open a page that needs `access` (spec §11 S5 AC 5): organization
 * permissions from `Me`, and unit permissions in the active business unit.
 */
export function useCanAccess(): (access: PageAccess | undefined) => boolean {
  const me = useMe();
  const { unit } = useActiveBusinessUnit();
  return (access) => canAccess(me, unit?.id, access);
}

/** Whether the license of `me` offers a nav item: an item of a module it lacks is hidden. */
export function isLicensed(me: ReturnType<typeof useMe>, item: Pick<NavItem, "module">): boolean {
  return item.module === undefined || hasEnterpriseModule(me, item.module);
}

/** Whether a nav item is shown: the user's permissions allow its page, and the license offers it. */
export function useCanOpen(): (item: NavItem) => boolean {
  const me = useMe();
  const canAccessPage = useCanAccess();
  return (item) => isLicensed(me, item) && canAccessPage(item.access);
}
