/**
 * Runs in the page. An observer made after this holds its "not in view" reports and delivers them
 * together with the next "in view" one, oldest first: what a browser may do when the page is busy.
 * A test waits for `heldIntersections` to rise before it scrolls; without a held report the "in
 * view" one arrives alone, and the test proves nothing.
 */
export function batchIntersections() {
  const Native = window.IntersectionObserver;
  window.IntersectionObserver = class extends Native {
    constructor(callback: IntersectionObserverCallback, options?: IntersectionObserverInit) {
      let held: IntersectionObserverEntry[] = [];
      super((entries, observer) => {
        held.push(...entries);
        if (!entries.at(-1)?.isIntersecting) {
          const page = window as HeldWindow;
          page.heldIntersections = (page.heldIntersections ?? 0) + 1;
          return;
        }
        const batch = held;
        held = [];
        callback(batch, observer);
      }, options);
    }
  };
}

type HeldWindow = Window & { heldIntersections?: number };

/** Runs in the page: how many "not in view" reports were held so far. */
export function heldIntersections(): number {
  return (window as HeldWindow).heldIntersections ?? 0;
}
