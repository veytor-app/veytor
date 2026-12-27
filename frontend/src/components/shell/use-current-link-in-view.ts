import { type RefObject, useEffect } from "react";

import { useLocation } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

/** Scrolls a menu to the link of the open page, which a short window or a narrow row would leave out of sight. */
export function useCurrentLinkInView(menu: RefObject<HTMLElement | null>, links: number) {
  const pathname = useLocation({ select: (location) => location.pathname });

  const language = useTranslation().i18n.resolvedLanguage;

  // biome-ignore lint/correctness/useExhaustiveDependencies: a new page, links that arrive with the permissions, and names in another language move the mark
  useEffect(() => {
    menu.current?.querySelector('[aria-current="page"]')?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [menu, pathname, links, language]);
}
