import { InfiniteQueryObserver, QueryClient, QueryObserver } from "@tanstack/react-query";

import { expect, it, vi } from "vitest";

import {
  backgroundHeaders,
  backgroundRefetch,
  loadVisiblePage,
  readInBackground,
  refreshActive,
} from "./background-reads";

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

it("reads once more after a focus or reconnect that found an older read in flight", async () => {
  const client = new QueryClient();
  const releases: (() => void)[] = [];
  const reads: unknown[] = [];
  const queryFn = async (context: Parameters<typeof backgroundHeaders>[0]) => {
    reads.push(backgroundHeaders(context));
    const answer = reads.length;
    await new Promise<void>((resolve) => releases.push(resolve));
    return answer;
  };
  const options = { queryKey: ["board"], queryFn, staleTime: 0, refetchOnWindowFocus: backgroundRefetch };
  // Two observers of one query must still make one follow-up read.
  const observers = [new QueryObserver(client, options), new QueryObserver(client, options)];
  const stops = observers.map((observer) => observer.subscribe(() => {}));
  const query = client.getQueryCache().find({ queryKey: options.queryKey });
  if (!query) throw new Error("No board query");
  query.onFocus();
  query.onFocus();
  expect(reads).toHaveLength(1);
  releases[0]?.();
  await vi.waitFor(() => expect(reads).toHaveLength(2));
  expect(reads[1]).toEqual({ headers: { "X-Talvoro-Background": "1" } });
  releases[1]?.();
  await query.promise;
  expect(observers[0]?.getCurrentResult().data).toBe(2);
  expect(reads).toHaveLength(2);
  for (const stop of stops) stop();
  client.clear();
});

it("adds no read after a focus of its own, or after a read that is replaced or cancelled", async () => {
  const client = new QueryClient();
  const releases: (() => void)[] = [];
  let reads = 0;
  const options = {
    queryKey: ["board"],
    initialData: 0,
    staleTime: 0,
    refetchOnMount: false,
    queryFn: async () => {
      const answer = ++reads;
      await new Promise<void>((resolve) => releases.push(resolve));
      return answer;
    },
    refetchOnWindowFocus: backgroundRefetch,
  };
  const observers = [new QueryObserver(client, options), new QueryObserver(client, options)];
  const stops = observers.map((observer) => observer.subscribe(() => {}));
  const query = client.getQueryCache().find({ queryKey: options.queryKey });
  if (!query) throw new Error("No board query");
  // Both observers hear the same focus.
  query.onFocus();
  releases[0]?.();
  await query.promise;
  expect(reads).toBe(1);
  // A focus during a read that a live event then replaces: the replacement is already newer.
  query.onFocus();
  await Promise.resolve();
  query.onFocus();
  const replaced = refreshActive(client, options.queryKey);
  releases.at(-1)?.();
  await replaced;
  // A follow-up would start a few tasks after the read it joined has settled.
  await new Promise((resolve) => setTimeout(resolve));
  expect(reads).toBe(3);
  // A focus during a read that is then cancelled: the cancel stands.
  query.onFocus();
  await client.cancelQueries({ queryKey: options.queryKey });
  await new Promise((resolve) => setTimeout(resolve));
  expect(reads).toBe(4);
  expect(query.state.fetchStatus).toBe("idle");
  // A focus during a replacement is older than that focus too, so it still gets its follow-up.
  query.onFocus();
  await Promise.resolve();
  query.onFocus();
  const again = refreshActive(client, options.queryKey);
  await Promise.resolve();
  query.onFocus();
  releases.at(-1)?.();
  await again;
  await vi.waitFor(() => expect(reads).toBe(7));
  releases.at(-1)?.();
  await query.promise;
  for (const stop of stops) stop();
  client.clear();
});

it("starts a marked first read that the view's observer joins", async () => {
  const client = new QueryClient();
  const reads: unknown[] = [];
  const options = {
    queryKey: ["next tab"],
    staleTime: 0,
    queryFn: async (context: Parameters<typeof backgroundHeaders>[0]) => {
      reads.push(backgroundHeaders(context));
      return "numbers";
    },
  };
  readInBackground(client, options);
  const observer = new QueryObserver(client, options);
  const stop = observer.subscribe(() => {});
  await vi.waitFor(() => expect(observer.getCurrentResult().data).toBe("numbers"));
  expect(reads).toEqual([{ headers: { "X-Talvoro-Background": "1" } }]);
  stop();
  client.clear();
});
