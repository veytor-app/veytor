import { useEffect, useLayoutEffect } from "react";

import { useLocation, useMatch, useRouter } from "@tanstack/react-router";

import type { PageHead } from "./page-head";
import { pagePath, servedPath, setPageHead, takeOverServerPage } from "./server-page";

/** Takes over from the server's page once the app has something of its own to show. */
export function useServerPageTakeover(ready: boolean): void {
  useLayoutEffect(() => {
    if (ready) takeOverServerPage();
  }, [ready]);
}

/** Any navigation away from the path the server rendered removes its page. */
export function useServerPageLeave(): void {
  const pathname = useLocation({ select: (location) => location.pathname });
  useLayoutEffect(() => {
    if (servedPath !== undefined && pagePath(pathname) !== servedPath) takeOverServerPage(true);
  }, [pathname]);
}

/**
 * Gives the route `head` of the current page its values. `"keep"` while they are still unknown, and
 * `undefined` for a page that is not there.
 */
export function usePageHead(head: PageHead | "keep" | undefined): void {
  const router = useRouter();
  // The path of the match this component renders for. The router's location changes before the page
  // it leaves is unmounted, so reading it would give that page's head to the next one.
  const pathname = useMatch({ strict: false, select: (match) => match.pathname });
  const key = JSON.stringify(head) ?? "";
  // biome-ignore lint/correctness/useExhaustiveDependencies: `key` stands for `head`, a new object on every render.
  useEffect(() => {
    // The router reads a route's `head` again only when it loads its matches.
    if (head !== "keep" && setPageHead(pathname, head)) void router.invalidate();
  }, [key, pathname, router]);
}
