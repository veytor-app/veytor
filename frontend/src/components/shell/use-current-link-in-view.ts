import { type RefObject, useEffect } from "react";

import { useLocation } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

/** Scrolls a menu to the link of the open page, which a short window or a narrow row would leave out of sight. */
export function useCurrentLinkInView(menu: RefObject<HTMLElement | null>, links: number) {
  const pathname = useLocation({ select: (location) => location.pathname });

  const language = useTranslation().i18n.resolvedLanguage;

  // biome-ignore lint/correctness/useExhaustiveDependencies: a new page, links that arrive with the permissions, and names in another language move the mark
  useEffect(() => {
    const scroller = menu.current;
    const link = scroller?.querySelector<HTMLElement>('[aria-current="page"]');
    if (!scroller || !link) {
      return;
    }
    // Only the menu moves. `scrollIntoView` would also scroll the page under a reader.
    const view = scroller.getBoundingClientRect();
    const box = link.getBoundingClientRect();
    const margin = getComputedStyle(link);
    scroller.scrollBy({
      top: distance(
        box.top - (Number.parseFloat(margin.scrollMarginTop) || 0),
        box.bottom + (Number.parseFloat(margin.scrollMarginBottom) || 0),
        view.top,
        view.bottom,
      ),
      left: distance(
        box.left - (Number.parseFloat(margin.scrollMarginLeft) || 0),
        box.right + (Number.parseFloat(margin.scrollMarginRight) || 0),
        view.left,
        view.right,
      ),
    });
  }, [menu, pathname, links, language]);
}

/** How far to scroll along one axis so that `start`..`end` is inside `from`..`to`; 0 when it already is. */
function distance(start: number, end: number, from: number, to: number): number {
  if (start < from) {
    return start - from;
  }
  return end > to ? Math.min(end - to, start - from) : 0;
}
