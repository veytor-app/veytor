/**
 * Webhook endpoints and their delivery log (MCP server and webhooks spec §5.2 to §5.4, §7.5),
 * through the generated client. A signing secret is returned only by create and rotate: it is
 * handed to the caller's callback and never enters the query or mutation cache.
 */
import { infiniteQueryOptions, type QueryClient, queryOptions } from "@tanstack/react-query";

import { type ApiClient, apiClient } from "./api-client";
import type { components } from "./api-types.gen";

export type WebhookEndpoint = components["schemas"]["WebhookEndpoint"];
export type WebhookDelivery = components["schemas"]["WebhookDelivery"];
export type CreateWebhookEndpoint = components["schemas"]["CreateWebhookEndpoint"];
export type UpdateWebhookEndpoint = components["schemas"]["UpdateWebhookEndpoint"];

export const WEBHOOKS_QUERY_KEY = ["webhook-endpoints"] as const;

export const WEBHOOK_EVENTS = [
  "job.approval_requested",
  "shortlist.ready_for_review",
  "offer.approval_requested",
] as const;

export const DELIVERY_STATUSES = ["pending", "succeeded", "failed", "cancelled"] as const;
export type DeliveryStatus = (typeof DELIVERY_STATUSES)[number];

export const DELIVERY_ERRORS = [
  "timeout",
  "connect",
  "dns",
  "blocked_address",
  "tls",
  "redirect",
  "http_status",
] as const;

/** The rules a refused URL names in the problem's `code` (spec §6.6). */
export const URL_RULES = ["scheme", "userinfo", "length", "blocked_address", "own_origin", "unresolvable"] as const;

export const WEBHOOK_URL_REJECTED_TYPE = "urn:talvoro:problem:webhook-url-rejected";
export const ENCRYPTION_NOT_CONFIGURED_TYPE = "urn:talvoro:problem:encryption-not-configured";

/** `value` when it is one of `known`, so only codes the bundles name are translated. */
export function known<T extends string>(values: readonly T[], value: string | null | undefined): T | undefined {
  return values.find((candidate) => candidate === value);
}

export function webhookEndpointsQueryOptions(client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: [...WEBHOOKS_QUERY_KEY, "list"],
    queryFn: async ({ signal }): Promise<WebhookEndpoint[]> =>
      (await client.GET("/v1/webhook-endpoints", { signal })).items,
  });
}

export function webhookDeliveriesQueryOptions(
  endpointId: string,
  status: DeliveryStatus | undefined,
  client: ApiClient = apiClient,
) {
  return infiniteQueryOptions({
    queryKey: [...WEBHOOKS_QUERY_KEY, "deliveries", endpointId, status ?? "all"],
    queryFn: ({ signal, pageParam }) =>
      client.GET("/v1/webhook-endpoints/{endpoint_id}/deliveries", {
        params: {
          path: { endpoint_id: endpointId },
          query: { ...(status ? { status } : {}), ...(pageParam ? { cursor: pageParam } : {}) },
        },
        signal,
      }),
    initialPageParam: "",
    getNextPageParam: (page) => page.next_cursor ?? undefined,
  });
}

const refresh = (queryClient: QueryClient) =>
  queryClient.invalidateQueries({ queryKey: WEBHOOKS_QUERY_KEY }).catch(() => undefined);

export async function createWebhookEndpoint(
  queryClient: QueryClient,
  body: CreateWebhookEndpoint,
  onSecret: (secret: string) => void,
  client: ApiClient = apiClient,
): Promise<void> {
  try {
    onSecret((await client.POST("/v1/webhook-endpoints", { body })).secret);
  } finally {
    // Also after a failure: an unanswered create may still have stored the endpoint.
    void refresh(queryClient);
  }
}

export async function rotateWebhookSecret(
  queryClient: QueryClient,
  id: string,
  onSecret: (secret: string) => void,
  client: ApiClient = apiClient,
): Promise<void> {
  try {
    const path = { endpoint_id: id };
    onSecret((await client.POST("/v1/webhook-endpoints/{endpoint_id}/rotate-secret", { params: { path } })).secret);
  } finally {
    void refresh(queryClient);
  }
}

export async function updateWebhookEndpoint(
  queryClient: QueryClient,
  id: string,
  body: UpdateWebhookEndpoint,
  client: ApiClient = apiClient,
): Promise<void> {
  try {
    await client.PATCH("/v1/webhook-endpoints/{endpoint_id}", { params: { path: { endpoint_id: id } }, body });
  } catch (error) {
    // An unanswered save may still have been stored. Not awaited: the failure shows at once.
    void refresh(queryClient);
    throw error;
  }
  await refresh(queryClient);
}

export async function deleteWebhookEndpoint(queryClient: QueryClient, id: string, client: ApiClient = apiClient) {
  // Only the list: an open delivery log of this endpoint would answer 404 if it were read again.
  const refreshList = () =>
    queryClient.invalidateQueries({ queryKey: [...WEBHOOKS_QUERY_KEY, "list"] }).catch(() => undefined);
  try {
    await client.DELETE("/v1/webhook-endpoints/{endpoint_id}", { params: { path: { endpoint_id: id } } });
  } catch (error) {
    // An unanswered delete may still have been stored. Not awaited: the failure shows at once.
    void refreshList();
    throw error;
  }
  await refreshList();
  queryClient.removeQueries({ queryKey: [...WEBHOOKS_QUERY_KEY, "deliveries", id] });
}

export async function sendWebhookTest(queryClient: QueryClient, id: string, client: ApiClient = apiClient) {
  try {
    await client.POST("/v1/webhook-endpoints/{endpoint_id}/test", { params: { path: { endpoint_id: id } } });
  } catch (error) {
    // An unanswered test may still have been queued.
    void refresh(queryClient);
    throw error;
  }
  await refresh(queryClient);
}

export async function redeliverWebhook(
  queryClient: QueryClient,
  endpointId: string,
  deliveryId: string,
  client: ApiClient = apiClient,
) {
  try {
    await client.POST("/v1/webhook-endpoints/{endpoint_id}/deliveries/{delivery_id}/redeliver", {
      params: { path: { endpoint_id: endpointId, delivery_id: deliveryId } },
    });
  } catch (error) {
    // An unanswered redelivery may still have been queued.
    void refresh(queryClient);
    throw error;
  }
  await refresh(queryClient);
}
