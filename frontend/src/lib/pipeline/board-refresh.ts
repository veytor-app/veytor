import type { QueryClient } from "@tanstack/react-query";

import { isApiError } from "@/lib/api-client";
import { readAfter, refreshActive } from "@/lib/background-reads";
import { OFFERS_QUERY_KEY } from "@/lib/offers/api";

import { pipelineKey } from "./api";
import type { LiveEvent } from "./live";

/** How many polls wait for a running refresh before one gives it up as hung and starts again. */
export const HUNG_REFRESH_POLLS = 8;

/** A read of the cards alone, for a score that no board event records. */
const CARDS: LiveEvent = { kind: "cards_pending", id: "", data: null };

/** The drawer shows a failed fit itself; only a lost session concerns the board. */
const fitFailed = (error: unknown, key: readonly unknown[]) =>
  key.at(-1) === "fit" && !(isApiError(error) && error.status === 401);

/** Whether a loaded card still waits for its score. */
export function hasPendingCard({ client, unit, job }: BoardTarget) {
  return client
    .getQueriesData<{ pages: { items: { fit?: { status: string } | null }[] }[] }>({
      queryKey: [...pipelineKey(unit), "column", job],
      type: "active",
    })
    .some(([, data]) => data?.pages.some((page) => page.items.some((card) => card.fit?.status === "pending")));
}

/** The board a refresh reads. */
export type BoardTarget = { client: QueryClient; unit: string; job: string };

/**
 * The refreshes of the open board, one at a time: what is running, what waits for it, and how long
 * the fallback poll has waited.
 */
export function createBoardRefresh({
  onRead,
  onFailed,
  onDenied,
}: {
  onRead: () => void;
  onFailed: () => void;
  /** The board is gone for this session: its status was 401, 403 or 404. */
  onDenied: (status: number) => void;
}) {
  let running: symbol | null = null;
  let queued = false;
  let waited = 0;

  async function refresh({ client, unit, job }: BoardTarget, event?: LiveEvent) {
    // Coalesce moves, but never wait for an old snapshot when an erasure
    // or a resync could have invalidated personally identifiable data.
    if (running && event && event.kind !== "candidates_changed") {
      queued = true;
      return;
    }
    const generation = Symbol();
    running = generation;
    const prefix = pipelineKey(unit);
    // A targeted reset can supersede an in-flight move, but it cannot
    // consume an unrelated panel invalidation. Include queued work in
    // the replacement snapshot before clearing the flag. A full reset
    // also cancels obsolete drawer reads before they can publish data.
    let change = queued ? undefined : event;
    const read = async (...key: string[]) => {
      const detail = key[0] === "application" || key[0] === "scorecards";
      try {
        const clear = detail && (!change || change.kind === "candidates_changed");
        await refreshActive(client, [...prefix, ...key], clear, fitFailed);
      } catch (error) {
        // A reviewer may read this board without access to its feedback.
        if (key[0] !== "board" && isApiError(error) && [403, 404].includes(error.status)) return;
        throw error;
      }
    };
    // An offer changes with its application, but has its own query. Its failure is shown by the
    // offer section and says nothing about the board, so the pass neither waits for it nor fails.
    const readOffers = (...key: string[]) => {
      void refreshActive(client, [...OFFERS_QUERY_KEY, unit, "application", ...key]).catch(() => undefined);
    };
    try {
      do {
        queued = false;
        waited = 0;
        const reads = [read("board", job)];
        const data = change?.data;
        // Panel and submission events can name an earlier stage. A filtered card
        // may enter a column where the client has never seen it.
        if (!data?.stage_ids.length || change?.kind !== "applications_moved") {
          reads.push(read("column", job));
        } else {
          for (const stage of data.stage_ids) reads.push(read("column", job, stage));
        }
        if (!data || change?.kind === "stages_changed") reads.push(read("stages", job));
        if (data && change?.kind === "candidates_changed") {
          for (const id of data.application_ids) {
            reads.push(read("application", id), read("scorecards", "application", id));
            readOffers(id);
          }
        } else if (change !== CARDS) {
          // The open drawer follows its own pending score.
          reads.push(read("application"), read("scorecards", "application"));
          readOffers();
        }
        await Promise.all(reads);
        if (running !== generation) return;
        // Only a pass that read everything says the board is current again; waiting for the
        // queue to empty would keep a slow board delayed, and polling, for ever.
        if (!change) onRead();
        change = undefined;
      } while (queued);
    } catch (error) {
      if (running !== generation) return;
      if (isApiError(error) && [401, 403, 404].includes(error.status)) onDenied(error.status);
      else onFailed();
    } finally {
      if (running === generation) running = null;
    }
  }

  return {
    refresh,

    /** Reads the cards again. It never restarts a read that is running. */
    cards(target: BoardTarget) {
      const { client, unit, job } = target;
      const reading = ["board", "column"].some((part) =>
        client.isFetching({ queryKey: [...pipelineKey(unit), part, job] }),
      );
      return running || reading ? Promise.resolve() : refresh(target, CARDS);
    },

    /** Forgets the running refresh and what waits for it: their results no longer count. */
    stop() {
      running = null;
      queued = false;
    },

    // A failed subscription retry can coincide with the fallback timer or a
    // focus read. Leave that snapshot in flight, including optimistic moves.
    // A running refresh reads once more instead, so a retry never restarts its slow columns.
    fallback(target: BoardTarget) {
      const { client, unit, job } = target;
      if (running) queued = true;
      else if (!client.isFetching({ queryKey: [...pipelineKey(unit), "board", job] })) void refresh(target);
    },

    /** One fallback poll; `again` repeats it after a board read that was already in flight. */
    poll(target: BoardTarget, again: () => void) {
      // Reading again now would restart a column slower than the poll, for ever. The running
      // refresh reads once more when all of its reads have settled.
      if (running && ++waited < HUNG_REFRESH_POLLS) {
        queued = true;
        return;
      }
      const reading = running
        ? undefined
        : target.client
            .getQueryCache()
            .findAll({ queryKey: [...pipelineKey(target.unit), "board", target.job], type: "active" })
            .find((query) => query.state.fetchStatus !== "idle");
      // The read in flight can be older than what this poll came for.
      if (reading) readAfter(reading, again);
      else void refresh(target);
    },
  };
}
