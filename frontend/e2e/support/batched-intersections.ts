/**
 * Runs in the page. An observer made after this holds its "not in view" reports and delivers them
 * together with the next "in view" one, oldest first: what a browser may do when the page is busy.
 */
export function batchIntersections() {
  const Native = window.IntersectionObserver;
  window.IntersectionObserver = class extends Native {
    constructor(callback: IntersectionObserverCallback, options?: IntersectionObserverInit) {
      let held: IntersectionObserverEntry[] = [];
      super((entries, observer) => {
        held.push(...entries);
        if (!entries.at(-1)?.isIntersecting) return;
        const batch = held;
        held = [];
        callback(batch, observer);
      }, options);
    }
  };
}
