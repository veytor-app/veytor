import { type RefObject, useLayoutEffect, useRef, useState } from "react";

/**
 * The control activated last. Safari, and Firefox on macOS, do not focus a button on click, so
 * `document.activeElement` alone cannot tell what opened a dialog there.
 */
let activated: HTMLElement | null = null;

if (typeof document !== "undefined") {
  document.addEventListener(
    "click",
    (event) => {
      if (!(event.target instanceof Element)) return;
      const control = event.target.closest<HTMLElement>('button, a[href], [role="button"], [role^="menuitem"]');
      if (control) activated = control;
    },
    true,
  );
  // A key or browser Back can open a dialog too, and then no older click opened it. A key that
  // activates a control raises its click afterwards.
  const forget = () => {
    activated = null;
  };
  document.addEventListener("keydown", forget, true);
  window.addEventListener("popstate", forget, true);
}

/** The element that opens a dialog. A menu item goes away with its menu, so its menu's button counts. */
function openerNow(): HTMLElement | null {
  const focused = document.activeElement;
  // A click that did not focus its control leaves focus on the body, or on a container around it.
  const clicked = activated?.isConnected && (focused === document.body || focused?.contains(activated));
  const element = clicked ? activated : focused;
  if (!(element instanceof HTMLElement) || element === document.body) return null;
  const labelledBy = element.closest('[role="menu"]')?.getAttribute("aria-labelledby");
  return (labelledBy ? document.getElementById(labelledBy) : null) ?? element;
}

/** Goes inside the dialog's content, so it renders at each opening, before anything in the dialog takes focus. */
function RememberOpener({ into }: { into: RefObject<HTMLElement | null> }) {
  const [opener] = useState(openerNow);
  useLayoutEffect(() => {
    into.current = opener;
  }, [into, opener]);
  return null;
}

function focusPage() {
  const target = document.querySelector<HTMLElement>("main h1") ?? document.querySelector<HTMLElement>("main");
  if (!target) return;
  if (!target.hasAttribute("tabindex")) target.tabIndex = -1;
  // The reader stays where they were on the page.
  target.focus({ preventScroll: true });
}

function returnFocus(opener: HTMLElement) {
  if (opener.isConnected) opener.focus();
  if (document.activeElement === opener) {
    // A list read again after the dialog closed can still remove the opener, a deleted row's button.
    const stop = () => {
      observer.disconnect();
      document.removeEventListener("focusin", stop);
    };
    const observer = new MutationObserver(() => {
      if (opener.isConnected) return;
      stop();
      focusPage();
    });
    observer.observe(document.body, { childList: true, subtree: true });
    document.addEventListener("focusin", stop);
    return;
  }
  // Something else has taken focus, such as the next dialog.
  if (document.activeElement && document.activeElement !== document.body) return;
  focusPage();
}

/**
 * Focus back to what opened a dialog. Dialogs here are opened by state, without a Radix trigger, so
 * Radix has nothing to return focus to. A dialog's own `onCloseAutoFocus` runs first and wins when
 * it calls `preventDefault`.
 */
export function useReturnFocus(onCloseAutoFocus?: (event: Event) => void) {
  const opener = useRef<HTMLElement | null>(null);
  return {
    remember: <RememberOpener into={opener} />,
    onCloseAutoFocus: (event: Event) => {
      onCloseAutoFocus?.(event);
      if (event.defaultPrevented) return;
      if (!opener.current) {
        // Radix's own return to a dialog's trigger runs next. Without a trigger, focus stays on the body.
        queueMicrotask(() => {
          if (document.activeElement === document.body) focusPage();
        });
        return;
      }
      event.preventDefault();
      returnFocus(opener.current);
    },
  };
}
