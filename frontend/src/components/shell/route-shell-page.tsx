import { useTranslation } from "react-i18next";

import { EmptyState } from "./empty-state";
import { RequireAccess } from "./forbidden-page";
import { type NavItem, SETTINGS_SUB_NAV, WORKSPACE_NAV } from "./nav-items";
import { PageHeader } from "./page-header";
import type { PageMeta } from "./page-meta";

/** The slug of a route shell: also the prefix of its `<slug>.empty.*` translation keys. */
export type ShellPageSlug = "jobs" | "candidates" | "pipeline" | "inbox" | "documents";

/** Everything a route shell renders, derived from its slug and the nav item that links to it. */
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

/**
 * A route shell: the page heading and one empty state, with no feature logic yet (spec section 11).
 * A user whose permissions do not allow the page sees the `403` page instead (spec §11 S5 AC 5).
 */
export function RouteShellPage({ page }: { page: ShellPage }) {
  const { t } = useTranslation();
  const { slug, item } = page;

  return (
    <RequireAccess access={item.access}>
      <div data-testid={`page-${slug}`}>
        <PageHeader title={t(item.labelKey)} />
        <EmptyState icon={item.icon} title={t(`${slug}.empty.title`)} description={t(`${slug}.empty.description`)} />
      </div>
    </RequireAccess>
  );
}
