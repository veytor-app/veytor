/**
 * A shared talent pool link opened signed out. Its fragment holds recruiter text, so it must not
 * travel in sign-in's `redirect` query parameter (spec §9 S4 item 4): this tab keeps it instead.
 */
const KEY = "talent-pool.pending-fragment";

export const TALENT_POOL_PATH = "/talent-pool";

export function keepPendingFragment(hash: string): void {
  globalThis.sessionStorage?.setItem(KEY, hash);
}

export function takePendingFragment(): string {
  const hash = globalThis.sessionStorage?.getItem(KEY) ?? "";
  globalThis.sessionStorage?.removeItem(KEY);
  return hash;
}
