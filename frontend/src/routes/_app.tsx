import { useSyncExternalStore } from "react";

import { createFileRoute, Outlet, redirect, useMatches } from "@tanstack/react-router";

import { SessionUnavailablePage } from "@/components/auth/session-unavailable-page";
import { AppShell } from "@/components/shell/app-shell";
import type { PageMeta } from "@/components/shell/page-meta";
import { getIdentityEpoch, loadSession, subscribeIdentityEpoch } from "@/lib/session";
import { keepPendingFragment, TALENT_POOL_PATH } from "@/lib/talent-pool-pending";

const FALLBACK_PAGE: PageMeta = { titleKey: "nav.overview", groupKey: "nav.groups.workspace" };

export const Route = createFileRoute("/_app")({
  // AC 4: every app-shell route needs a session. Signed out, the app opens sign-in with the path
  // the user was opening as `redirect`. The session is checked again on each navigation.
  beforeLoad: async ({ context, location }) => {
    let session: Awaited<ReturnType<typeof loadSession>>;
    try {
      session = await loadSession(context.queryClient);
    } catch {
      // The API could not say whether the user is signed in (it is down or unreachable). The
      // layout shows a retry instead of the page; nothing is thrown, so nothing is logged.
      return { sessionUnavailable: true };
    }
    if (!session) {
      let target = location.href;
      if (location.pathname === TALENT_POOL_PATH && location.hash) {
        keepPendingFragment(`#${location.hash}`);
        target = location.pathname;
      }
      throw redirect({ to: "/auth/sign-in", search: { redirect: target }, replace: true });
    }
    return { sessionUnavailable: false };
  },
  component: AppLayout,
});

function AppLayout() {
  const { sessionUnavailable } = Route.useRouteContext();
  const page = useMatches({
    select: (matches) => matches.findLast((match) => match.staticData.page)?.staticData.page ?? FALLBACK_PAGE,
  });

  // The signed-in identity changed (another account signed in from a second tab): key the page
  // subtree with the epoch so every page remounts and every open dialog drops the first
  // account's records, which live in page state and not in the query cache.
  const identityEpoch = useSyncExternalStore(subscribeIdentityEpoch, getIdentityEpoch, getIdentityEpoch);

  if (sessionUnavailable) {
    return <SessionUnavailablePage />;
  }
  return (
    <AppShell page={page}>
      <Outlet key={identityEpoch} />
    </AppShell>
  );
}
