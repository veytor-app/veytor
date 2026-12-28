import { QueryClient, QueryObserver } from "@tanstack/react-query";

import { afterEach, describe, expect, it, vi } from "vitest";

import { apiClient } from "./api-client";
import { importHistoryQueryOptions, importQueryOptions, pollImports, WORKING_POLL_MS } from "./imports";

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("pollImports", () => {
  it.each([
    ["a batch", importQueryOptions("unit", "batch")],
    ["the history", importHistoryQueryOptions("unit")],
  ])("marks each poll of %s as a background read, so it keeps no session alive", async (_name, options) => {
    vi.useFakeTimers();
    const get = vi.spyOn(apiClient, "GET").mockResolvedValue({ status: "committing", items: [] } as never);
    const client = new QueryClient();
    const stopReading = new QueryObserver(client, options as never).subscribe(() => {});
    await vi.advanceTimersByTimeAsync(0);
    const stopPolling = pollImports(client, options.queryKey);
    await vi.advanceTimersByTimeAsync(2 * WORKING_POLL_MS);
    const headers = get.mock.calls.map((call) => (call[1] as { headers?: unknown }).headers);
    const marked = { "X-Veytor-Background": "1" };
    // The first read is the person opening the page.
    expect(headers).toEqual([undefined, marked, marked]);
    stopPolling();
    await vi.advanceTimersByTimeAsync(2 * WORKING_POLL_MS);
    expect(get).toHaveBeenCalledTimes(3);
    stopReading();
    client.clear();
  });
});
