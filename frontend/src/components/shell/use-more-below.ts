import { type RefObject, useEffect, useState } from "react";

/** Whether a scrolling list has more below what it shows, for a list whose scrollbar is hidden. */
export function useMoreBelow(list: RefObject<HTMLElement | null>): boolean {
  const [more, setMore] = useState(false);

  useEffect(() => {
    const element = list.current;
    if (!element) {
      return;
    }
    // A pixel of slack: zoomed windows leave fractions.
    const measure = () => setMore(element.scrollHeight - element.clientHeight - element.scrollTop > 1);
    // The list changes with the window, and its groups with the permissions and the language.
    const sizes = new ResizeObserver(measure);
    const watch = () => {
      sizes.disconnect();
      for (const node of [element, ...element.children]) {
        sizes.observe(node);
      }
      measure();
    };
    const groups = new MutationObserver(watch);
    groups.observe(element, { childList: true });
    element.addEventListener("scroll", measure, { passive: true });
    watch();
    return () => {
      sizes.disconnect();
      groups.disconnect();
      element.removeEventListener("scroll", measure);
    };
  }, [list]);

  return more;
}
