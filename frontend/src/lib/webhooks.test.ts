import { InfiniteQueryObserver, QueryClient } from "@tanstack/react-query";

import { describe, expect, it, vi } from "vitest";

import type { ApiClient } from "./api-client";
import {
  createWebhookEndpoint,
  deleteWebhookEndpoint,
  known,
  redeliverWebhook,
  sendWebhookTest,
  URL_RULES,
  updateWebhookEndpoint,
  webhookDeliveriesQueryOptions,
} from "./webhooks";

describe("webhooks", () => {
  it("hands the secret to the caller and keeps it out of the caches", async () => {
    const queryClient = new QueryClient();
    const client = { POST: vi.fn().mockResolvedValue({ id: "e1", secret: "whsec_once" }) } as unknown as ApiClient;
    const onSecret = vi.fn();

    await createWebhookEndpoint(queryClient, { url: "https://a.example", events: [] }, onSecret, client);

    expect(onSecret).toHaveBeenCalledWith("whsec_once");
    expect(JSON.stringify(queryClient.getQueryCache().getAll())).not.toContain("whsec_once");
  });

  it("reads the list again after a save that got no answer", async () => {
    const queryClient = new QueryClient();
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    const client = { PATCH: vi.fn().mockRejectedValue(new Error("lost")) } as unknown as ApiClient;

    await expect(updateWebhookEndpoint(queryClient, "e1", { enabled: true }, client)).rejects.toThrow("lost");

    expect(invalidate).toHaveBeenCalledWith({ queryKey: ["webhook-endpoints"] });
  });

  it.each([
    ["delete", deleteWebhookEndpoint, "DELETE", ["webhook-endpoints", "list"]],
    ["test", sendWebhookTest, "POST", ["webhook-endpoints"]],
    [
      "redelivery",
      (queryClient: QueryClient, id: string, client: ApiClient) => redeliverWebhook(queryClient, id, "d1", client),
      "POST",
      ["webhook-endpoints"],
    ],
  ])("reads again after a %s that got no answer", async (_, write, method, queryKey) => {
    const queryClient = new QueryClient();
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    const client = { [method]: vi.fn().mockRejectedValue(new Error("lost")) } as unknown as ApiClient;

    await expect(write(queryClient, "e1", client)).rejects.toThrow("lost");

    expect(invalidate).toHaveBeenCalledWith({ queryKey });
  });

  it("does not read the delivery log of a deleted endpoint again", async () => {
    const queryClient = new QueryClient();
    const GET = vi.fn().mockResolvedValue({ items: [], next_cursor: null });
    const client = { GET, DELETE: vi.fn().mockResolvedValue(undefined) } as unknown as ApiClient;
    const observer = new InfiniteQueryObserver(queryClient, webhookDeliveriesQueryOptions("e1", undefined, client));
    const unsubscribe = observer.subscribe(() => undefined);
    await vi.waitFor(() => expect(observer.getCurrentResult().isSuccess).toBe(true));

    await deleteWebhookEndpoint(queryClient, "e1", client);

    expect(GET).toHaveBeenCalledTimes(1);
    unsubscribe();
  });

  it("asks for the next page with the cursor and the status filter", async () => {
    const GET = vi.fn().mockResolvedValue({ items: [], next_cursor: null });
    const options = webhookDeliveriesQueryOptions("e1", "failed", { GET } as unknown as ApiClient);

    await new QueryClient().fetchInfiniteQuery(options);

    expect(GET.mock.calls[0]?.[1].params).toEqual({ path: { endpoint_id: "e1" }, query: { status: "failed" } });
    expect(options.getNextPageParam({ items: [], next_cursor: "c2" }, [], "", [])).toBe("c2");
  });

  it("knows only the codes it can translate", () => {
    expect(known(URL_RULES, "own_origin")).toBe("own_origin");
    expect(known(URL_RULES, "other")).toBeUndefined();
  });
});
