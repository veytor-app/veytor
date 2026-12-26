/**
 * MCP keys (MCP server and webhooks spec §5.1, §7.3), through the generated client. A key is
 * returned in full exactly once, in the creation response: it is handed to the caller's callback
 * and never enters the query cache, the mutation cache, or browser storage.
 */
import { type QueryClient, queryOptions } from "@tanstack/react-query";

import { type ApiClient, apiClient, isApiError } from "./api-client";
import type { components } from "./api-types.gen";
import { GATE_PROPOSALS_QUERY_KEY } from "./gate-proposals";

export type McpKey = components["schemas"]["McpKeyBody"];
export type OrganizationMcpKey = components["schemas"]["OrganizationMcpKeyBody"];
export type CreateMcpKey = components["schemas"]["CreateMcpKey"];

export const MCP_KEYS_QUERY_KEY = ["mcp-keys"] as const;

export const MAX_MCP_KEY_NAME_CHARS = 80;

/** The lifetimes the create form offers, in days (spec §9 S5); the last is the default. */
export const MCP_KEY_LIFETIMES = [30, 60, 90] as const;

/**
 * Subtracted from the chosen lifetime, so a browser clock slightly ahead of the server's never
 * asks for more than the 90 days the API accepts.
 */
const CLOCK_MARGIN_MS = 5 * 60 * 1000;

export function mcpKeyExpiresAt(days: number, now: Date): string {
  return new Date(now.getTime() + days * 86_400_000 - CLOCK_MARGIN_MS).toISOString();
}

export function myMcpKeysQueryOptions(client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: [...MCP_KEYS_QUERY_KEY, "mine"],
    queryFn: async ({ signal }): Promise<McpKey[]> => (await client.GET("/v1/me/mcp-keys", { signal })).items,
  });
}

/** Every MCP key of the organization, all pages (`api_keys.manage`). */
export function organizationMcpKeysQueryOptions(client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: [...MCP_KEYS_QUERY_KEY, "organization"],
    queryFn: async ({ signal }): Promise<OrganizationMcpKey[]> => {
      const keys: OrganizationMcpKey[] = [];
      let cursor: string | undefined;
      do {
        const page = await client.GET("/v1/mcp-keys", { params: { query: cursor ? { cursor } : {} }, signal });
        keys.push(...page.items);
        cursor = page.next_cursor ?? undefined;
      } while (cursor !== undefined);
      return keys;
    },
  });
}

/** The create request got no usable answer, so the key may or may not exist. */
export class McpKeyCreateOutcomeUnknownError extends Error {
  override readonly name = "McpKeyCreateOutcomeUnknownError";
}

/**
 * `POST /v1/me/mcp-keys`. Hands the full key to `onCreatedKey` and resolves with nothing. A 4xx other than `408`,
 * or a `503` with `Retry-After`, is a refusal; any other failure leaves the outcome unknown.
 */
export async function createMcpKey(
  queryClient: QueryClient,
  body: CreateMcpKey,
  onCreatedKey: (key: string) => void,
  client: ApiClient = apiClient,
): Promise<void> {
  const refresh = () => void queryClient.invalidateQueries({ queryKey: MCP_KEYS_QUERY_KEY }).catch(() => undefined);
  let key: string | undefined;
  try {
    key = (await client.POST("/v1/me/mcp-keys", { body }))?.key;
  } catch (error) {
    const refused =
      isApiError(error) &&
      ((error.status >= 400 && error.status < 500 && error.status !== 408) ||
        (error.status === 503 && error.retryAfterSeconds !== undefined));
    if (refused) {
      throw error;
    }
    refresh();
    throw new McpKeyCreateOutcomeUnknownError("MCP key create outcome unknown", { cause: error });
  }
  refresh();
  if (!key) {
    throw new McpKeyCreateOutcomeUnknownError("MCP key create outcome unknown");
  }
  onCreatedKey(key);
}

export async function revokeMyMcpKey(queryClient: QueryClient, id: string, client: ApiClient = apiClient) {
  await client.DELETE("/v1/me/mcp-keys/{mcp_key_id}", { params: { path: { mcp_key_id: id } } });
  // Revoking a key cancels the proposals it carried.
  void queryClient.invalidateQueries({ queryKey: GATE_PROPOSALS_QUERY_KEY });
  await queryClient.invalidateQueries({ queryKey: MCP_KEYS_QUERY_KEY });
}

export async function revokeOrganizationMcpKey(queryClient: QueryClient, id: string, client: ApiClient = apiClient) {
  await client.DELETE("/v1/mcp-keys/{mcp_key_id}", { params: { path: { mcp_key_id: id } } });
  // Revoking a key cancels the proposals it carried.
  void queryClient.invalidateQueries({ queryKey: GATE_PROPOSALS_QUERY_KEY });
  await queryClient.invalidateQueries({ queryKey: MCP_KEYS_QUERY_KEY });
}
