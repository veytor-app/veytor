/**
 * A talent pool search on its way through sign-in: a shared link opened signed out, or a session
 * that ended on the page. The URL fragment holds recruiter text, so it must not travel in sign-in's
 * `redirect` query parameter (spec §9 S4 item 4): this tab keeps it instead.
 */
const KEY = "talent-pool.pending-fragment";

export const TALENT_POOL_PATH = "/talent-pool";

/**
 * The `redirect` of a sign-in that interrupts `location` (its `hash` without the `#`). On the talent
 * pool it is the path alone, and the fragment is kept for the page to take back.
 */
export function signInRedirect(location: { pathname: string; hash: string; href: string }): string {
  if (location.pathname !== TALENT_POOL_PATH || !location.hash) {
    return location.href;
  }
  keepPendingFragment(`#${location.hash}`);
  return location.pathname;
}

function keepPendingFragment(hash: string): void {
  globalThis.sessionStorage?.setItem(KEY, hash);
}

export function takePendingFragment(): string {
  const hash = globalThis.sessionStorage?.getItem(KEY) ?? "";
  globalThis.sessionStorage?.removeItem(KEY);
  return hash;
}
