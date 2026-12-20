/**
 * Reads the client makes on its own carry `X-Talvoro-Background: 1` (spec §7.10): the API then
 * reads the session without extending its idle timeout. Only a request a person starts extends it,
 * so a board that nobody touches still ends with its session at the idle timeout.
 */
const BACKGROUND_HEADER = { "X-Talvoro-Background": "1" } as const;

let depth = 0;

/** Whether the read in progress was started by the client itself (a live event, a resync, the poll). */
export function isBackgroundRead(): boolean {
  return depth > 0;
}

/** The header a query adds to its read: the background marker, or nothing for a person's own read. */
export function backgroundHeaders(): { headers?: typeof BACKGROUND_HEADER } {
  return isBackgroundRead() ? { headers: BACKGROUND_HEADER } : {};
}

/** Runs `work` with every API read inside it marked as a background read. */
export async function backgroundReads<T>(work: () => Promise<T>): Promise<T> {
  depth += 1;
  try {
    return await work();
  } finally {
    depth -= 1;
  }
}
