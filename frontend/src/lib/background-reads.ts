import {
  type FetchQueryOptions,
  isCancelledError,
  type Query,
  type QueryClient,
  type QueryKey,
} from "@tanstack/react-query";

// TanStack stores this object by identity for one fetch, including its retries
// and every page of an infinite refetch. A user fetch gets its own metadata.
const automatic = Object.freeze({});
const nextPage = { fetchMore: { direction: "forward" as const } };

export const liveReads = { refetchOnWindowFocus: backgroundRefetch, refetchOnReconnect: backgroundRefetch };

/**
 * Starts a marked read ahead of an observer that the app itself mounts again; the observer joins
 * the read in flight instead of starting an unmarked one.
 */
export function startBackgroundRead<T, E, D, K extends QueryKey>(
  client: QueryClient,
  options: FetchQueryOptions<T, E, D, K>,
) {
  const query = client.getQueryCache().build(client, client.defaultQueryOptions(options));
  void query.fetch(undefined, { meta: automatic }).catch(() => undefined);
}

export function loadVisiblePage(client: QueryClient, queryKey: QueryKey) {
  const query = client.getQueryCache().find({ queryKey, exact: true });
  if (query?.isActive() && query.state.fetchStatus === "idle") {
    void query.fetch(undefined, { meta: nextPage }).catch(() => undefined);
  }
}

export function backgroundHeaders({ client, queryKey }: { client: QueryClient; queryKey: QueryKey }) {
  const meta = client.getQueryState(queryKey)?.fetchMeta;
  return meta === automatic || meta === nextPage ? { headers: { "X-Talvoro-Background": "1" } } : {};
}

export function refreshActive(
  client: QueryClient,
  queryKey: QueryKey,
  clear = false,
  /** A failure it accepts stays with its own query, which shows it, and does not fail the refresh. */
  ignore?: (error: unknown, key: QueryKey) => boolean,
) {
  client.removeQueries({ type: "inactive", queryKey });
  return Promise.all(
    client
      .getQueryCache()
      .findAll({ type: "active", queryKey })
      .filter((query) => !query.isDisabled() && !query.isStatic())
      .map((query) => {
        // cancelRefetch alone joins a pending first GET with no cached data.
        if (clear) query.reset();
        else if (query.state.data === undefined) void query.cancel({ silent: true });
        return query.fetch(undefined, { meta: automatic, cancelRefetch: true }).catch((error: unknown) => {
          if (!ignore?.(error, query.queryKey)) throw error;
        });
      }),
  );
}

/**
 * Starts the first read of a view that nobody asked for, such as the one the app moves to when
 * access to the shown one is lost. The view's observer joins this read instead of sending its own.
 */
export function readInBackground<T, E, D, K extends QueryKey>(
  client: QueryClient,
  options: FetchQueryOptions<T, E, D, K>,
) {
  const query = client.getQueryCache().build(client, options);
  void query.fetch(undefined, { meta: automatic }).catch(() => undefined);
}

// Keyed by the fetch in flight, so a read that replaces it can still be followed up.
const awaited = new WeakSet<Promise<unknown>>();

// A read already in flight may have been answered before this refresh was asked for, so read
// once more after it. Cancelling it instead would starve a board on a slow connection. A read
// that is replaced or cancelled meanwhile gets no follow-up.
export function readAfter<T, E, D, K extends QueryKey>(query: Query<T, E, D, K>, read: () => void) {
  void query.fetch(undefined, { cancelRefetch: false }).catch(() => undefined);
  // The fetch's own promise rejects as soon as it is cancelled or replaced. The one `fetch`
  // returns then settles with the replacement, or with the data from before the cancel.
  const flight = query.promise;
  if (!flight || awaited.has(flight)) return;
  awaited.add(flight);
  void flight
    .then(
      () => true,
      (error: unknown) => !isCancelledError(error),
    )
    .then((settled) => {
      if (settled && query.isActive() && query.state.fetchStatus === "idle") read();
    });
}

// Every observer of a query hears the same focus or reconnect.
const heard = new WeakSet<object>();

// Start stale focus/reconnect reads with the marker and suppress the
// observer's unmarked refetch. Multiple observers share one in-flight read.
export function backgroundRefetch<T, E, D, K extends QueryKey>(query: Query<T, E, D, K>) {
  if (!query.isStale() || heard.has(query)) return false;
  heard.add(query);
  queueMicrotask(() => heard.delete(query));
  const read = () => void query.fetch(undefined, { meta: automatic }).catch(() => undefined);
  if (query.state.fetchStatus === "idle") read();
  else readAfter(query, read);
  return false;
}
