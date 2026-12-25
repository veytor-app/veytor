import { focusManager, keepPreviousData, onlineManager, QueryClient, QueryObserver } from "@tanstack/react-query";

import { afterEach, describe, expect, it, vi } from "vitest";

import { refreshActive } from "./background-reads";
import { activePreview, normalizeMatchWeights, previewWeights, rankingKey, rankingQuery } from "./match-ranking";
import { createQueryClient } from "./query-client";

afterEach(() => vi.unstubAllGlobals());

describe("preview weights", () => {
  it("brings the three weights to 100 in their order", () => {
    expect(normalizeMatchWeights({ overall_skill: 40, recent_skill: 60, seniority: 20 })).toEqual({
      overall_skill: 33,
      recent_skill: 50,
      seniority: 17,
    });
  });

  it("keeps weights that already total 100", () => {
    const weights = { overall_skill: 0, recent_skill: 100, seniority: 0 };
    expect(previewWeights(weights)).toBe(weights);
  });
});

describe("activePreview", () => {
  const weights = (overall_skill: number, recent_skill: number, seniority: number) => ({
    overall_skill,
    recent_skill,
    seniority,
  });

  it("previews nothing for all-zero weights", () => {
    expect(activePreview(weights(0, 0, 0), "senior", "senior")).toBeUndefined();
  });

  it("previews seniority alone only with both the saved and the chosen level", () => {
    expect(activePreview(weights(0, 0, 100), null, null)).toBeUndefined();
    expect(activePreview(weights(0, 0, 30), null, "senior")).toBeUndefined();
    expect(activePreview(weights(0, 0, 100), "senior", null)).toBeUndefined();
    expect(activePreview(weights(0, 0, 100), "senior", "mid")).toEqual(weights(0, 0, 100));
  });
});

describe("rankingQuery", () => {
  it("sends the preview and the page, and marks only the reads it starts itself", async () => {
    const requests: Request[] = [];
    vi.stubGlobal("location", new URL("http://localhost/"));
    vi.stubGlobal("fetch", async (request: Request) => {
      requests.push(request);
      return Response.json({ items: [], not_scored: [], pending_count: 1 });
    });
    const client = new QueryClient();
    const weights = { overall_skill: 20, recent_skill: 70, seniority: 10 };
    const observer = new QueryObserver(client, rankingQuery("unit", "job", { stage: "s", cursor: "c" }, weights));
    const unsubscribe = observer.subscribe(() => undefined);
    await vi.waitFor(() => expect(observer.getCurrentResult().isSuccess).toBe(true));
    await refreshActive(client, rankingKey("unit", "job"));
    unsubscribe();

    const url = new URL(requests[0]?.url ?? "");
    expect(Object.fromEntries(url.searchParams)).toEqual({ weights: "20,70,10", stage_id: "s", cursor: "c" });
    expect(requests.map((request) => request.headers.get("X-Talvoro-Background"))).toEqual([null, "1"]);
  });

  it.each([401, 403, 404])("drops every view of the job's ranking when a read answers %i", async (status) => {
    let refused = false;
    vi.stubGlobal("location", new URL("http://localhost/"));
    vi.stubGlobal("fetch", async () =>
      refused ? Response.json({}, { status }) : Response.json({ items: [], not_scored: [], pending_count: 0 }),
    );
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const other = rankingQuery("unit", "job", { stage: "s" });
    await client.fetchQuery(other);
    const observer = new QueryObserver(client, rankingQuery("unit", "job", {}));
    const unsubscribe = observer.subscribe(() => undefined);
    await vi.waitFor(() => expect(observer.getCurrentResult().isSuccess).toBe(true));
    refused = true;
    await observer.refetch();
    unsubscribe();

    expect(observer.getCurrentResult().isError).toBe(true);
    expect(observer.getCurrentResult().data).toBeUndefined();
    expect(client.getQueryData(other.queryKey)).toBeUndefined();
  });

  it("leaves no earlier view to stand in after a later view is refused", async () => {
    let refused = false;
    vi.stubGlobal("location", new URL("http://localhost/"));
    vi.stubGlobal("fetch", async () => {
      if (refused) return Response.json({}, { status: 403 });
      return Response.json({ items: [], not_scored: [], pending_count: 0 });
    });
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const view = (stage: string) => ({
      ...rankingQuery("unit", "job", { stage }),
      placeholderData: keepPreviousData,
    });
    const observer = new QueryObserver(client, view("first"));
    const unsubscribe = observer.subscribe(() => undefined);
    await vi.waitFor(() => expect(observer.getCurrentResult().isSuccess).toBe(true));
    refused = true;
    observer.setOptions(view("second"));
    await vi.waitFor(() => expect(observer.getCurrentResult().isError).toBe(true));
    observer.setOptions(view("third"));
    const shown = observer.getCurrentResult().data;
    unsubscribe();

    expect(shown).toBeUndefined();
  });

  it("sends one request for a 503, and none on focus or reconnect", async () => {
    let requests = 0;
    vi.stubGlobal("location", new URL("http://localhost/"));
    vi.stubGlobal("fetch", async () => {
      requests += 1;
      return Response.json({}, { status: 503 });
    });
    const client = createQueryClient();
    client.mount();
    const options = rankingQuery("unit", "job", {});
    const observer = new QueryObserver(client, { ...options, retryDelay: 0 });
    const unsubscribe = observer.subscribe(() => undefined);
    await vi.waitFor(() => expect(observer.getCurrentResult().isError).toBe(true));
    focusManager.setFocused(false);
    focusManager.setFocused(true);
    onlineManager.setOnline(false);
    onlineManager.setOnline(true);
    await vi.waitFor(() => expect(client.isFetching()).toBe(0));
    unsubscribe();
    client.unmount();
    focusManager.setFocused(undefined);

    expect(requests).toBe(1);
  });
});
