import { type RefObject, useLayoutEffect, useRef, useState } from "react";

/** The element that opens a dialog. A menu item goes away with its menu, so its menu's button counts. */
function openerNow(): HTMLElement | null {
  const active = document.activeElement;
  if (!(active instanceof HTMLElement) || active === document.body) return null;
  const labelledBy = active.closest('[role="menu"]')?.getAttribute("aria-labelledby");
  return (labelledBy ? document.getElementById(labelledBy) : null) ?? active;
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
  target.focus();
}

function returnFocus(opener: HTMLElement | null) {
  if (opener?.isConnected) opener.focus();
  if (opener && document.activeElement === opener) {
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
      event.preventDefault();
      returnFocus(opener.current);
    },
  };
}
