import { InfiniteQueryObserver, QueryClient, QueryObserver } from "@tanstack/react-query";

import { expect, it } from "vitest";

import { backgroundHeaders, backgroundRefetch, loadVisiblePage, refreshActive } from "./background-reads";

it("marks retries of automatic reads without marking an overlapping user search", async () => {
  const client = new QueryClient();
  let release!: () => void;
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  const headers: unknown[] = [];
  const observer = new QueryObserver(client, {
    queryKey: ["board"],
    initialData: "cached",
    staleTime: Infinity,
    retry: 1,
    retryDelay: 0,
    queryFn: async (context) => {
      headers.push(backgroundHeaders(context));
      await gate;
      if (headers.length === 1) throw new Error("retry");
      return "fresh";
    },
  });
  const unsubscribe = observer.subscribe(() => {});
  const pending = refreshActive(client, ["board"]);
  expect(await client.fetchQuery({ queryKey: ["search"], queryFn: (context) => backgroundHeaders(context) })).toEqual(
    {},
  );
  release();
  await pending;
  expect(headers).toEqual(Array(2).fill({ headers: { "X-Talvoro-Background": "1" } }));
  unsubscribe();
  client.clear();
});

it("evicts closed drawers and cached filters before they can reopen with erased notes", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { staleTime: 30_000 } } });
  for (const key of [
    ["application", "a"],
    ["scorecards", "application", "a"],
    ["board", "job", "old filter"],
  ]) {
    client.setQueryData(key, { name: "Drawer Canary", notes: "Private feedback" });
    await refreshActive(client, key.slice(0, 1), true);
    expect(client.getQueryState(key)).toBeUndefined();
  }
});

it("replaces an unfinished first read and never publishes its pre-erasure notes", async () => {
  const client = new QueryClient();
  const key = ["scorecards", "application", "a"];
  let release!: () => void;
  const pending = new Promise<void>((resolve) => {
    release = resolve;
  });
  const seen: string[] = [];
  let calls = 0;
  const observer = new QueryObserver(client, {
    queryKey: key,
    queryFn: async (context) => {
      if (++calls === 1) {
        await pending;
        return { notes: "Private feedback" };
      }
      expect(backgroundHeaders(context)).toEqual({ headers: { "X-Talvoro-Background": "1" } });
      return { notes: "" };
    },
  });
  const stop = observer.subscribe((result) => {
    if (result.data) seen.push(result.data.notes);
  });
  await refreshActive(client, key, true);
  release();
  await pending;
  expect(calls).toBe(2);
  expect(seen).toContain("");
  expect(seen).not.toContain("Private feedback");
  stop();
  client.clear();
});

it("marks focus, reconnect and visible pages but not explicit pagination", async () => {
  const client = new QueryClient();
  const reads: unknown[] = [];
  const key = ["column"];
  const observer = new InfiniteQueryObserver(client, {
    queryKey: key,
    initialPageParam: 0,
    getNextPageParam: (page: number) => page + 1,
    queryFn: async (context) => {
      reads.push(backgroundHeaders(context));
      return context.pageParam;
    },
    refetchOnWindowFocus: backgroundRefetch,
    refetchOnReconnect: backgroundRefetch,
  });
  const stop = observer.subscribe(() => {});
  await observer.refetch();
  const query = client.getQueryCache().find({ queryKey: key });
  if (!query) throw new Error("Missing column");
  query.onFocus();
  await query.promise;
  query.onOnline();
  await query.promise;
  loadVisiblePage(client, key);
  await query.promise;
  await observer.fetchNextPage();
  const marked = { headers: { "X-Talvoro-Background": "1" } };
  expect(reads).toEqual([{}, marked, marked, marked, {}]);
  expect(observer.getCurrentResult().data?.pages).toEqual([0, 1, 2]);
  stop();
  client.clear();
});

it("marks stale panel members on focus and reconnect only", async () => {
  const { businessUnitMembersQueryOptions } = await import("./business-units");
  const client = new QueryClient();
  const reads: unknown[] = [];
  const api = {
    GET: async (_url: string, options: { headers?: unknown }) => {
      reads.push(options.headers);
      return { members: [] };
    },
  } as unknown as import("./api-client").ApiClient;
  const options = businessUnitMembersQueryOptions("unit", api);
  const observer = new QueryObserver(client, { ...options, staleTime: 0 });
  const stop = observer.subscribe(() => {});
  const query = client.getQueryCache().find({ queryKey: options.queryKey });
  if (!query) throw new Error("No panel query");
  await query.promise;
  query.onFocus();
  await query.promise;
  query.onOnline();
  await query.promise;
  await observer.refetch();
  const marked = { "X-Talvoro-Background": "1" };
  expect(reads).toEqual([undefined, marked, marked, undefined]);
  stop();
  client.clear();
});
