import { useState } from "react";

import { Link } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { SETTINGS_SUB_NAV } from "./nav-items";
import { useCurrentLinkInView } from "./use-current-link-in-view";
import { useCanOpen } from "./use-nav-access";

// The current item is marked with a neutral surface and weight; the frame's colour stays in the menu.
const SUB_NAV_LINK_CLASSES =
  "text-muted-foreground max-xl:scroll-mx-10 max-xl:shrink-0 max-xl:whitespace-nowrap hover:bg-secondary hover:text-secondary-foreground focus-visible:ring-ring flex h-11 items-center gap-3 rounded-md px-4 text-sm font-medium outline-hidden focus-visible:ring-2 aria-[current=page]:bg-card aria-[current=page]:shadow-card aria-[current=page]:font-bold aria-[current=page]:text-foreground";

/**
 * The settings sub-nav, rendered once by the settings layout for every settings page (AC-R3). It
 * lists only the pages the user's permissions allow (spec §11 S5 AC 5).
 */
export function SettingsNav() {
  const { t } = useTranslation();
  const canOpen = useCanOpen();
  const items = SETTINGS_SUB_NAV.filter(canOpen);
  const [nav, setNav] = useState<HTMLElement | null>(null);
  useCurrentLinkInView(nav, items.length);

  return (
    <nav
      ref={setNav}
      aria-label={t("settings.navLabel")}
      data-testid="settings-subnav"
      className="max-xl:-m-0.5 max-xl:overflow-x-auto max-xl:p-0.5"
    >
      <ul className="flex flex-row gap-1 xl:flex-col">
        {items.map((item) => {
          const Icon = item.icon;
          return (
            <li key={item.testId}>
              <Link to={item.to} data-testid={item.testId} className={SUB_NAV_LINK_CLASSES}>
                <Icon size={18} strokeWidth={1.75} aria-hidden="true" />
                <span>{t(item.labelKey)}</span>
              </Link>
            </li>
          );
        })}
      </ul>
    </nav>
  );
}
