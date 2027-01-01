/**
 * The page the API rendered (ADR 0025 §3): one `#server-page` element as the first child of
 * `<body>`, with its values in `<head>`. The app shows it until its own page is ready, then takes
 * over. Both are read when this module loads, before React hydrates the document.
 */
import type { PageHead } from "./page-head";

export const SERVER_PAGE_ID = "server-page";

function readServerHead(): PageHead {
  const content = (selector: string) => document.head.querySelector(selector)?.getAttribute("content") ?? undefined;
  return {
    title: document.title,
    description: content('meta[name="description"]'),
    image: content('meta[property="og:image"]'),
    url: content('meta[property="og:url"]'),
    canonical: document.head.querySelector('link[rel="canonical"]')?.getAttribute("href") ?? undefined,
    alternates: Array.from(document.head.querySelectorAll('link[rel="alternate"][hreflang]'), (link) => ({
      hrefLang: link.getAttribute("hreflang") ?? "",
      href: link.getAttribute("href") ?? "",
    })),
  };
}

/** A path without its trailing slash, so `/careers/acme/` and `/careers/acme` are one page. */
export const pagePath = (pathname: string) => pathname.replace(/(?<=.)\/$/, "");

// Keep the original anchor connected through native click activation. A roles response can arrive
// between pointerdown and pointerup, even before React has finished hydrating the document.
function trackLinkPress(page: HTMLElement) {
  const listeners = new AbortController();
  const options = { capture: true, signal: listeners.signal };
  let pointer: number | undefined;
  let pending = false;

  window.addEventListener(
    "pointerdown",
    (event) => {
      if (!event.isPrimary) return;
      // A new gesture also ends a touch that produced no click, such as a long press.
      const link = event.target instanceof Element && event.target.closest("a[href]");
      if (event.button === 0 && link && page.contains(link)) pointer = event.pointerId;
      else finish();
    },
    options,
  );

  function finish() {
    if (pointer === undefined) return;
    pointer = undefined;
    // Let the native click's default action run before removing the link.
    if (pending) requestAnimationFrame(() => takeOverServerPage());
  }
  // Touch browsers can send the compatibility click after the next frame. Wait for the click
  // itself. A mouse release outside the link may never produce one.
  window.addEventListener(
    "pointerup",
    (event) => {
      if (event.pointerId === pointer && event.pointerType !== "touch") finish();
    },
    options,
  );
  window.addEventListener("click", finish, options);
  window.addEventListener("contextmenu", finish, options);
  window.addEventListener(
    "pointercancel",
    (event) => {
      if (event.pointerId === pointer) finish();
    },
    options,
  );
  window.addEventListener("blur", finish, { signal: listeners.signal });

  return {
    defer() {
      pending = pointer !== undefined;
      return pending;
    },
    stop: () => listeners.abort(),
  };
}

const serverElement = typeof document !== "undefined" ? document.getElementById(SERVER_PAGE_ID) : null;
const press = serverElement && trackLinkPress(serverElement);

const served = serverElement ? { path: pagePath(window.location.pathname), head: readServerHead() } : undefined;

/** The path the server rendered a page for, if it did. */
export const servedPath = served?.path;

// The head of the page on screen. The server's values stand for its page until a reading of the
// public JSON says the page is gone.
let current: { path: string; head: PageHead | undefined; fromServer: boolean } | undefined = served && {
  ...served,
  fromServer: true,
};

export function pageHead(pathname: string): PageHead | undefined {
  return current?.path === pagePath(pathname) ? current.head : undefined;
}

/** Records the head of a page: `undefined` for a page that is not there. Answers whether it changed. */
export function setPageHead(pathname: string, head: PageHead | undefined): boolean {
  const path = pagePath(pathname);
  if (current?.path === path && current.fromServer && head) return false;
  const changed = JSON.stringify(pageHead(path)) !== JSON.stringify(head);
  current = { path, head, fromServer: false };
  return changed;
}

/**
 * Removes the server's page. The caller runs it in a layout effect, so the app's page is painted in
 * the same frame. The scroll position stays, and focus inside the server's page moves to the same
 * link of the app's page, or to its main region.
 */
export function takeOverServerPage(leaving = false): void {
  const serverPage = document.getElementById(SERVER_PAGE_ID);
  if (!serverPage) return;
  if (!leaving && press?.defer()) {
    // The app has committed its job data. Keep the pressed link, but retire the server's
    // JobPosting before paint even if the job has since expired.
    serverPage.querySelector('script[type="application/ld+json"]')?.remove();
    return;
  }
  press?.stop();
  const focused = document.activeElement;
  const hadFocus = serverPage.contains(focused);
  const href = hadFocus && focused instanceof HTMLAnchorElement ? focused.href : undefined;
  const { scrollX, scrollY } = window;
  serverPage.remove();
  window.scrollTo(scrollX, scrollY);
  if (!hadFocus) return;
  const link = Array.from(document.querySelectorAll("a")).find((anchor) => anchor.href === href);
  (link ?? document.querySelector("main"))?.focus({ preventScroll: true });
}
