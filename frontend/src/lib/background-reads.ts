import type { QueryClient, QueryKey } from "@tanstack/react-query";

// TanStack stores this object by identity for one fetch, including its retries
// and every page of an infinite refetch. A user fetch gets its own metadata.
const automatic = Object.freeze({});

export function backgroundHeaders({ client, queryKey }: { client: QueryClient; queryKey: QueryKey }) {
  return client.getQueryState(queryKey)?.fetchMeta === automatic ? { headers: { "X-Talvoro-Background": "1" } } : {};
}

export function refreshActive(client: QueryClient, queryKey: QueryKey) {
  return Promise.all(
    client
      .getQueryCache()
      .findAll({ type: "active", queryKey })
      .filter((query) => !query.isDisabled() && !query.isStatic())
      .map((query) => query.fetch(undefined, { meta: automatic, cancelRefetch: true })),
  );
}
