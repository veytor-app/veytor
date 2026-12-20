import type { Query, QueryClient, QueryKey } from "@tanstack/react-query";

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

// Start stale focus/reconnect reads with the marker and suppress the
// observer's unmarked refetch. Multiple observers share one in-flight read.
export function backgroundRefetch<T, E, D, K extends QueryKey>(query: Query<T, E, D, K>) {
  if (query.isStale() && query.state.fetchStatus === "idle")
    void query.fetch(undefined, { meta: automatic }).catch(() => undefined);
  return false;
}
