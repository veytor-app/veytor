import { onlineManager } from "@tanstack/react-query";

import { describe, expect, it, vi } from "vitest";

import { ApiError, HTTP_ERROR_TYPE, NETWORK_ERROR_TYPE } from "./api-client";
import { createQueryClient, QUERY_MAX_RETRIES, QUERY_STALE_TIME_MS, shouldRetryQuery } from "./query-client";

function httpError(status: number): ApiError {
  return new ApiError({ type: HTTP_ERROR_TYPE, title: "Error", status });
}

describe("query client defaults", () => {
  it("sets the documented stale time and retry policy", () => {
    const defaults = createQueryClient().getDefaultOptions();
    expect(defaults.queries?.staleTime).toBe(QUERY_STALE_TIME_MS);
    expect(defaults.queries?.retry).toBe(shouldRetryQuery);
    expect(defaults.mutations?.retry).toBe(false);
  });

  it("fails an offline mutation at once and does not send it on reconnect", async () => {
    const client = createQueryClient();
    client.mount();
    const send = vi.fn(() => Promise.reject(new Error("offline")));
    onlineManager.setOnline(false);
    try {
      const mutation = client.getMutationCache().build(client, { mutationFn: send });
      const outcome = mutation.execute(undefined).catch((error: unknown) => error);
      await expect.poll(() => mutation.state.status).toBe("error");
      expect(mutation.state.isPaused).toBe(false);
      expect(send).toHaveBeenCalledTimes(1);

      onlineManager.setOnline(true);
      await client.resumePausedMutations();
      await outcome;
      expect(send).toHaveBeenCalledTimes(1);
    } finally {
      onlineManager.setOnline(true);
      client.unmount();
      client.clear();
    }
  });

  it("retries network errors, 408, 429, and 5xx responses", () => {
    const retried = [
      new ApiError({ type: NETWORK_ERROR_TYPE, title: "Network", status: 0 }),
      ...[408, 429, 500, 503].map(httpError),
    ];
    for (const error of retried) {
      expect(shouldRetryQuery(0, error), String(error.status)).toBe(true);
    }
    expect(shouldRetryQuery(0, new Error("unexpected"))).toBe(true);
  });

  it("never retries other client errors", () => {
    for (const status of [400, 401, 403, 404, 409, 422]) {
      expect(shouldRetryQuery(0, httpError(status)), String(status)).toBe(false);
    }
  });

  it("stops after the maximum number of retries", () => {
    expect(shouldRetryQuery(QUERY_MAX_RETRIES - 1, httpError(503))).toBe(true);
    expect(shouldRetryQuery(QUERY_MAX_RETRIES, httpError(503))).toBe(false);
  });
});
