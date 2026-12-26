/**
 * A talent pool search on its way through sign-in: a shared link opened signed out, or a session
 * that ended on the page. The URL fragment holds recruiter text, so it must not travel in sign-in's
 * `redirect` query parameter (spec §9 S4 item 4): this tab keeps it instead.
 */
const KEY = "talent-pool.pending-fragment";

export const TALENT_POOL_PATH = "/talent-pool";

type Kept = { hash: string; owner?: string };

/**
 * The `redirect` of a sign-in that interrupts `location` (its `hash` without the `#`). On the talent
 * pool it is the path alone, and the fragment is kept for the page to take back. `owner` is the user
 * whose session ended there; a link opened signed out has none.
 */
export function signInRedirect(location: { pathname: string; hash: string; href: string }, owner?: string): string {
  if (location.pathname !== TALENT_POOL_PATH || !location.hash) {
    return location.href;
  }
  keepPendingFragment({ hash: `#${location.hash}`, owner });
  return location.pathname;
}

/** Drops the search in the address bar: another account took over this tab, and never chose to run it. */
export function dropAddressSearch(): void {
  const { pathname, search, hash } = window.location;
  if (pathname === TALENT_POOL_PATH && hash) {
    window.history.replaceState(window.history.state, "", `${pathname}${search}`);
  }
}

function readKept(): Kept | null {
  const value = globalThis.sessionStorage?.getItem(KEY);
  return value ? (JSON.parse(value) as Kept) : null;
}

function keepPendingFragment(kept: Kept): void {
  // A guard that sees the same search again, already signed out, must not take its owner away.
  if (!kept.owner && readKept()?.hash === kept.hash) {
    return;
  }
  globalThis.sessionStorage?.setItem(KEY, JSON.stringify(kept));
}

/** The kept fragment for the signed-in user `userId`. Another user's search is dropped. */
export function takePendingFragment(userId: string): string {
  const kept = readKept();
  globalThis.sessionStorage?.removeItem(KEY);
  return kept && (!kept.owner || kept.owner === userId) ? kept.hash : "";
}
