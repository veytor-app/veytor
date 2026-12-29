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

const served =
  typeof document !== "undefined" && document.getElementById(SERVER_PAGE_ID)
    ? { path: pagePath(window.location.pathname), head: readServerHead() }
    : undefined;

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
export function takeOverServerPage(): void {
  const serverPage = document.getElementById(SERVER_PAGE_ID);
  if (!serverPage) return;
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
