import { Link } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarGroup,
  SidebarGroupContent,
  SidebarGroupLabel,
  SidebarHeader,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
} from "@/components/ui/sidebar";

import { BusinessUnitSwitcher } from "./business-unit-switcher";
import { type NavItem, SETTINGS_NAV, SETTINGS_SUB_NAV, WORKSPACE_NAV } from "./nav-items";
import { useCanAccess } from "./use-nav-access";

// The active item gets the Signal Teal indicator (theming rule 7). TanStack Router sets
// `aria-current="page"` on the active link.
const ACTIVE_LINK_CLASSES =
  "relative aria-[current=page]:bg-sidebar-accent aria-[current=page]:font-medium aria-[current=page]:text-sidebar-accent-foreground aria-[current=page]:before:absolute aria-[current=page]:before:inset-y-1.5 aria-[current=page]:before:left-0 aria-[current=page]:before:w-0.5 aria-[current=page]:before:rounded-full aria-[current=page]:before:bg-signal";

function NavLink({ item }: { item: NavItem }) {
  const { t } = useTranslation();
  const label = t(item.labelKey);
  const Icon = item.icon;

  return (
    <SidebarMenuItem>
      <SidebarMenuButton asChild tooltip={label} className={ACTIVE_LINK_CLASSES}>
        <Link to={item.to} activeOptions={{ exact: item.to === "/" }} data-testid={item.testId}>
          <Icon size={16} strokeWidth={1.75} aria-hidden="true" />
          <span>{label}</span>
        </Link>
      </SidebarMenuButton>
    </SidebarMenuItem>
  );
}

export function AppSidebar() {
  const { t } = useTranslation();
  // Pages the user's permissions do not allow are not listed (spec §11 S5 AC 5).
  const canAccess = useCanAccess();
  const workspaceNav = WORKSPACE_NAV.filter((item) => canAccess(item.access));
  const showSettings = SETTINGS_SUB_NAV.some((item) => canAccess(item.access));

  return (
    <Sidebar
      collapsible="icon"
      data-testid="app-sidebar"
      aria-label={t("shell.navigationLabel")}
      mobileTitle={t("shell.navigationLabel")}
      mobileDescription={t("shell.mobileNavigationDescription")}
    >
      <SidebarHeader className="gap-0 p-0">
        <div className="border-sidebar-border flex h-13 flex-col justify-center border-b px-3">
          <Link
            to="/"
            className="focus-visible:ring-sidebar-ring flex items-center gap-2 rounded-md outline-hidden focus-visible:ring-2"
            aria-label={t("shell.home")}
            data-testid="sidebar-home"
          >
            <img
              src="/veytor-mark-dark.svg"
              alt=""
              width={32}
              height={32}
              className="size-8 shrink-0 dark:hidden"
              data-testid="sidebar-mark-light-theme"
            />
            <img
              src="/veytor-mark-light.svg"
              alt=""
              width={32}
              height={32}
              className="hidden size-8 shrink-0 dark:block"
              data-testid="sidebar-mark-dark-theme"
            />
            <span className="font-display text-sidebar-foreground text-base font-semibold tracking-tight group-data-[collapsible=icon]:hidden">
              {t("common.appName")}
            </span>
          </Link>
        </div>
        <div className="border-sidebar-border border-b p-2 group-data-[collapsible=icon]:px-3">
          <BusinessUnitSwitcher />
        </div>
      </SidebarHeader>
      <SidebarContent>
        <SidebarGroup className="group-data-[collapsible=icon]:px-3">
          <SidebarGroupLabel className="text-muted-foreground">{t("nav.groups.workspace")}</SidebarGroupLabel>
          <SidebarGroupContent>
            <SidebarMenu>
              {workspaceNav.map((item) => (
                <NavLink key={item.testId} item={item} />
              ))}
            </SidebarMenu>
          </SidebarGroupContent>
        </SidebarGroup>
      </SidebarContent>
      {showSettings ? (
        <SidebarFooter className="border-sidebar-border border-t group-data-[collapsible=icon]:px-3">
          <SidebarMenu>
            <NavLink item={SETTINGS_NAV} />
          </SidebarMenu>
        </SidebarFooter>
      ) : null}
    </Sidebar>
  );
}
