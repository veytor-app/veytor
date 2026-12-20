import { QueryClient, QueryObserver } from "@tanstack/react-query";

import { expect, it } from "vitest";

import { backgroundHeaders, refreshActive } from "./background-reads";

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
