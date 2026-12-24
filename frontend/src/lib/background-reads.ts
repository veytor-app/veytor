import { isCancelledError, type Query, type QueryClient, type QueryKey } from "@tanstack/react-query";

// TanStack stores this object by identity for one fetch, including its retries
// and every page of an infinite refetch. A user fetch gets its own metadata.
const automatic = Object.freeze({});
const nextPage = { fetchMore: { direction: "forward" as const } };

export const liveReads = { refetchOnWindowFocus: backgroundRefetch, refetchOnReconnect: backgroundRefetch };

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

export function refreshActive(client: QueryClient, queryKey: QueryKey, clear = false) {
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
        return query.fetch(undefined, { meta: automatic, cancelRefetch: true });
      }),
  );
}

const awaited = new WeakSet<object>();

// A read already in flight may have been answered before this refresh was asked for, so read
// once more after it. Cancelling it instead would starve a board on a slow connection. A read
// that is cancelled meanwhile was replaced by a newer one, which needs no follow-up.
export function readAfter<T, E, D, K extends QueryKey>(query: Query<T, E, D, K>, read: () => void) {
  if (awaited.has(query)) return;
  awaited.add(query);
  void query
    .fetch(undefined, { cancelRefetch: false })
    .then(
      () => true,
      (error: unknown) => !isCancelledError(error),
    )
    .then((settled) => {
      awaited.delete(query);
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
