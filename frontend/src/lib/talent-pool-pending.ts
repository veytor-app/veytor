/**
 * A talent pool search on its way through sign-in: a shared link opened signed out, or a session
 * that ended on the page. The URL fragment holds recruiter text, so it must not travel in sign-in's
 * `redirect` query parameter (spec §9 S4 item 4): this tab keeps it instead.
 *
 * A search also stays in the browser history, where another account can reach it with Back. Each
 * history entry that holds one records its user, and it runs for that user only. A shared link has
 * no owner until someone opens it.
 */
const KEY = "talent-pool.pending-fragment";

export const TALENT_POOL_PATH = "/talent-pool";

type Kept = { hash: string; owner?: string };

/** The user of the search in the current history entry. */
export function searchOwner(state: object = window.history.state ?? {}): string | undefined {
  return (state as { talentPoolOwner?: string }).talentPoolOwner;
}

/** Puts `hash` in the current history entry as `owner`'s search. */
export function writeFragment(hash: string, owner: string | undefined): void {
  const { pathname, search } = window.location;
  // The URL moves before the page unmounts: never write the search onto the page being opened.
  if (pathname !== TALENT_POOL_PATH) {
    return;
  }
  const state = { ...window.history.state, talentPoolOwner: owner };
  window.history.replaceState(state, "", `${pathname}${search}${hash}`);
}

/**
 * The `redirect` of a sign-in that interrupts `location` (its `hash` without the `#`). On the talent
 * pool it is the path alone, and the fragment is kept for the page to take back. Its owner is the
 * history entry's, or `ended`, the user whose session ended there.
 */
export function signInRedirect(
  location: { pathname: string; hash: string; href: string; state: object },
  ended?: string,
): string {
  if (location.pathname !== TALENT_POOL_PATH || !location.hash) {
    return location.href;
  }
  keepPendingFragment({ hash: `#${location.hash}`, owner: searchOwner(location.state) ?? ended });
  return location.pathname;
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
