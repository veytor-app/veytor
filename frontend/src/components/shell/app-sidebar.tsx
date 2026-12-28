import { useState } from "react";

import { Link } from "@tanstack/react-router";

import { ChevronDown } from "lucide-react";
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
  useSidebar,
} from "@/components/ui/sidebar";

import { BusinessUnitSwitcher } from "./business-unit-switcher";
import { NAV_SECTIONS, type NavItem, SETTINGS_NAV, SETTINGS_SUB_NAV, WORKSPACE_NAV } from "./nav-items";
import { useCurrentLinkInView } from "./use-current-link-in-view";
import { useMoreBelow } from "./use-more-below";
import { useCanOpen } from "./use-nav-access";

// The open item is the page itself reaching into the menu (`nav-tab` in tokens.css).
// TanStack Router sets `aria-current="page"` on it.
const NAV_LINK_CLASSES =
  "nav-tab scroll-my-6 overflow-visible! hover:aria-[current=page]:bg-background hover:aria-[current=page]:text-foreground aria-[current=page]:font-bold aria-[current=page]:[&>svg]:text-primary [@media(min-width:768px)_and_(max-height:879px)]:h-10";

function NavLink({ item }: { item: NavItem }) {
  const { t } = useTranslation();
  const label = t(item.labelKey);
  const Icon = item.icon;
  const { setOpenMobile } = useSidebar();

  return (
    <SidebarMenuItem>
      <SidebarMenuButton asChild tooltip={label} className={NAV_LINK_CLASSES}>
        <Link
          to={item.to}
          activeOptions={{ exact: item.to === "/" }}
          // On a phone the menu covers the page it opens.
          onClick={() => setOpenMobile(false)}
          data-testid={item.testId}
        >
          <Icon size={18} strokeWidth={1.75} aria-hidden="true" />
          <span className="truncate group-data-[collapsible=icon]:sr-only">{label}</span>
        </Link>
      </SidebarMenuButton>
    </SidebarMenuItem>
  );
}

export function AppSidebar() {
  const { t } = useTranslation();
  const { setOpenMobile } = useSidebar();
  // Pages the user's permissions do not allow are not listed (spec §11 S5 AC 5).
  const canOpen = useCanOpen();
  const sections = NAV_SECTIONS.map(({ id, labelKey, testIds }) => ({
    id,
    labelKey,
    items: testIds.flatMap((testId) => WORKSPACE_NAV.filter((item) => item.testId === testId && canOpen(item))),
  })).filter(({ items }) => items.length > 0);
  const showSettings = SETTINGS_SUB_NAV.some(canOpen);
  const [content, setContent] = useState<HTMLDivElement | null>(null);
  useCurrentLinkInView(content, sections.flatMap(({ items }) => items).length);
  const more = useMoreBelow(content);

  return (
    <Sidebar
      collapsible="icon"
      // The cobalt ring would vanish on the cobalt frame, so every focus ring in here uses the light one.
      className="[--ring:var(--sidebar-ring)]"
      data-testid="app-sidebar"
      aria-label={t("shell.navigationLabel")}
      mobileTitle={t("shell.navigationLabel")}
      mobileDescription={t("shell.mobileNavigationDescription")}
    >
      <SidebarHeader className="gap-6 px-5 pt-7 pb-0 group-data-[collapsible=icon]:items-center [@media(min-width:768px)_and_(max-height:879px)]:gap-3 [@media(min-width:768px)_and_(max-height:879px)]:pt-4">
        <Link
          to="/"
          className="focus-visible:ring-sidebar-ring flex w-fit items-center gap-3 rounded-md outline-hidden focus-visible:ring-2"
          aria-label={t("shell.home")}
          onClick={() => setOpenMobile(false)}
          data-testid="sidebar-home"
        >
          {/* The frame is cobalt in both themes, so it always shows the mark made for dark surfaces. */}
          <img
            src="/veytor-mark-light.svg"
            alt=""
            width={40}
            height={40}
            className="size-10 shrink-0"
            data-testid="sidebar-mark"
          />
          <span className="font-display text-sidebar-accent-foreground text-[1.75rem] leading-none font-bold tracking-tight group-data-[collapsible=icon]:hidden">
            {t("common.appName")}
          </span>
        </Link>
        <BusinessUnitSwitcher />
      </SidebarHeader>
      <SidebarContent
        ref={setContent}
        className="scrollbar-none gap-1 overflow-x-hidden pt-5 [@media(min-width:768px)_and_(max-height:879px)]:pt-3"
        data-testid="sidebar-content"
      >
        {sections.map(({ id, labelKey, items }) => (
          <SidebarGroup key={id} className="py-1 pr-0 pl-5 max-md:pr-5">
            {labelKey ? (
              <SidebarGroupLabel className="text-sidebar-muted px-4 text-sm font-medium">
                {t(labelKey)}
              </SidebarGroupLabel>
            ) : null}
            <SidebarGroupContent>
              <SidebarMenu>
                {items.map((item) => (
                  <NavLink key={item.testId} item={item} />
                ))}
              </SidebarMenu>
            </SidebarGroupContent>
          </SidebarGroup>
        ))}
      </SidebarContent>
      {/* The space under the list. The hidden scrollbar says nothing, so this says that the list goes on. */}
      <div className="text-sidebar-muted flex h-5 shrink-0 justify-center max-md:invisible" aria-hidden="true">
        {more ? <ChevronDown size={18} strokeWidth={1.75} data-testid="sidebar-more" /> : null}
      </div>
      {showSettings ? (
        <SidebarFooter className="pt-5 pr-0 pb-16 pl-5 max-md:pr-5 max-md:pb-6 [@media(min-width:768px)_and_(400px<=height<=879px)]:pt-2 [@media(min-width:768px)_and_(400px<=height<=879px)]:pb-4 [@media(min-width:768px)_and_(height<400px)]:pt-2 [@media(min-width:768px)_and_(height<400px)]:pb-2">
          <SidebarMenu>
            <NavLink item={SETTINGS_NAV} />
          </SidebarMenu>
        </SidebarFooter>
      ) : null}
    </Sidebar>
  );
}
