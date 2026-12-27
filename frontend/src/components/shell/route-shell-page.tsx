import { type NavItem, SETTINGS_SUB_NAV, WORKSPACE_NAV } from "./nav-items";
import type { PageMeta } from "./page-meta";

/** The slug of a route shell: also the prefix of its `<slug>.empty.*` translation keys. */
export type ShellPageSlug = "jobs" | "candidates" | "pipeline";

/** What a route shell is made of, derived from its slug and the nav item that links to it. */
export type ShellPage = {
  slug: ShellPageSlug;
  item: NavItem;
  meta: PageMeta;
};

/**
 * Looks up the nav item of a route shell, so the label, icon, and breadcrumb are declared once in
 * `nav-items.ts`.
 */
export function shellPage(slug: ShellPageSlug): ShellPage {
  const testId = `nav-${slug}`;
  const item = WORKSPACE_NAV.find((navItem) => navItem.testId === testId);
  if (!item) {
    throw new Error(`No nav item ${testId} for the route shell ${slug}`);
  }
  return { slug, item, meta: { titleKey: item.labelKey, groupKey: "nav.groups.workspace" } };
}

/** A workspace page with feature logic: its nav item and breadcrumb, looked up by the item's test ID. */
export function workspacePage(testId: string): { item: NavItem; meta: PageMeta } {
  const item = WORKSPACE_NAV.find((navItem) => navItem.testId === testId);
  if (!item) {
    throw new Error(`No workspace nav item ${testId}`);
  }
  return { item, meta: { titleKey: item.labelKey, groupKey: "nav.groups.workspace" } };
}

/** A settings page with feature logic: its nav item and breadcrumb, looked up by the item's test ID. */
export function settingsPage(testId: string): { item: NavItem; meta: PageMeta } {
  const item = SETTINGS_SUB_NAV.find((navItem) => navItem.testId === testId);
  if (!item) {
    throw new Error(`No settings nav item ${testId}`);
  }
  return { item, meta: { titleKey: item.labelKey, groupKey: "nav.settings" } };
}
