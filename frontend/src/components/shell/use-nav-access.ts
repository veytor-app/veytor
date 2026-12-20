import { canAccess, type PageAccess, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";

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

/** Whether the build of `me` offers a nav item: an Enterprise-only item is hidden in Community. */
export function inEdition(me: ReturnType<typeof useMe>, item: Pick<NavItem, "edition">): boolean {
  return item.edition === undefined || me?.edition === item.edition;
}

/** Whether a nav item is shown: the user's permissions allow its page, in a build that has it. */
export function useCanOpen(): (item: NavItem) => boolean {
  const me = useMe();
  const canAccessPage = useCanAccess();
  return (item) => inEdition(me, item) && canAccessPage(item.access);
}
