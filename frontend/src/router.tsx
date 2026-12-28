import type { QueryClient } from "@tanstack/react-query";
import { createRouter } from "@tanstack/react-router";

import { parseSearch, stringifySearch } from "@/lib/attribution";
import { SERVER_PAGE_ID } from "@/lib/careers/server-page";
import { createQueryClient } from "@/lib/query-client";
import { watchSessionExpiry, watchSessionIdentity } from "@/lib/session";
import { signInRedirect } from "@/lib/talent-pool-pending";

import { routeTree } from "./routeTree.gen";

/** What every route's `beforeLoad` receives: the app's one React Query client. */
export type RouterContext = { queryClient: QueryClient };

export function getRouter() {
  // One client per app instance; it only fetches when a guard or a component asks (spec section 8 rule 5).
  const queryClient = createQueryClient();
  const router = createRouter({
    routeTree,
    context: { queryClient },
    parseSearch,
    stringifySearch,
    // Unknown paths always render the root not-found page inside the app shell (AC-R5).
    notFoundMode: "root",
    // A visitor may scroll the server's page before the app loads: the first render leaves it there.
    scrollRestoration: () => typeof document === "undefined" || !document.getElementById(SERVER_PAGE_ID),
    defaultPreload: false,
  });

  if (typeof window !== "undefined") {
    // Another account signing in from a second tab must not show this tab the first one's data.
    watchSessionIdentity(queryClient);
    // AC 6: a session that ends while the app is open sends the user to sign-in, once, with the
    // path they were opening as `redirect`.
    watchSessionExpiry(queryClient, (ended) => {
      void router.navigate({
        to: "/auth/sign-in",
        search: { redirect: signInRedirect(router.latestLocation, ended.user?.id) },
        replace: true,
      });
    });
  }
  return router;
}

declare module "@tanstack/react-router" {
  interface Register {
    router: ReturnType<typeof getRouter>;
  }
}
