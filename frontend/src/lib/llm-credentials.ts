/**
 * The organization's LLM provider configuration, bring-your-own-key (multi-tenant workspaces spec
 * §7.9, §11 S9b), through the generated client. The API never returns the key, only whether one is
 * stored, and the app never keeps one: the key the user types goes into one `PUT` body and nowhere
 * else (no cache, no storage, no log).
 */
import { type QueryClient, queryOptions } from "@tanstack/react-query";

import { type ApiClient, apiClient, isApiError } from "./api-client";
import type { components } from "./api-types.gen";
import { bindToIdentity } from "./session";

export type LlmCredentials = components["schemas"]["LlmCredentials"];
export type PutLlmCredentials = components["schemas"]["PutLlmCredentials"];
export type LlmProvider = components["schemas"]["LlmProviderName"];

/** Every provider an organization may choose, in the order the page offers them. */
export const LLM_PROVIDERS: readonly LlmProvider[] = ["openai-compatible", "anthropic", "gemini", "ollama"];

/** `503`: the server has no `SECRETS_ENCRYPTION_KEYS`, so it cannot store a key (spec §4). */
export const ENCRYPTION_NOT_CONFIGURED_TYPE = "urn:talvoro:problem:encryption-not-configured";

export const LLM_CREDENTIALS_QUERY_KEY = ["llm-credentials"] as const;

/** The longest values the API accepts, in characters (spec §7.9). */
export const MAX_MODEL_CHARS = 200;
export const MAX_BASE_URL_CHARS = 2048;
export const MAX_API_KEY_CHARS = 4096;

/** The form fields a server validation error can point at. */
export const LLM_CREDENTIALS_FIELDS = ["provider", "base_url", "model", "embedding_model", "api_key"] as const;
export type LlmCredentialsField = (typeof LLM_CREDENTIALS_FIELDS)[number];

/** Whether a configuration for `provider` needs an API key: every provider but `ollama`. */
export function providerNeedsKey(provider: LlmProvider): boolean {
  return provider !== "ollama";
}

/**
 * `GET /v1/llm-credentials`: the configuration without the key, or `null` when the organization
 * has none (the API answers `404`).
 */
export function llmCredentialsQueryOptions(client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: LLM_CREDENTIALS_QUERY_KEY,
    queryFn: async ({ signal }): Promise<LlmCredentials | null> => {
      try {
        return await client.GET("/v1/llm-credentials", { signal });
      } catch (error) {
        if (isApiError(error) && error.status === 404) {
          return null;
        }
        throw error;
      }
    },
  });
}

/** `PUT /v1/llm-credentials`: replaces the configuration; the answer becomes the cached one. */
export async function saveLlmCredentials(
  queryClient: QueryClient,
  body: PutLlmCredentials,
  client: ApiClient = apiClient,
): Promise<LlmCredentials> {
  const sameIdentity = bindToIdentity();
  const saved = await client.PUT("/v1/llm-credentials", { body });
  sameIdentity(() => queryClient.setQueryData(LLM_CREDENTIALS_QUERY_KEY, saved));
  return saved;
}

/** `DELETE /v1/llm-credentials`: the organization has no configuration any more. */
export async function removeLlmCredentials(queryClient: QueryClient, client: ApiClient = apiClient): Promise<void> {
  const sameIdentity = bindToIdentity();
  await client.DELETE("/v1/llm-credentials");
  sameIdentity(() => queryClient.setQueryData(LLM_CREDENTIALS_QUERY_KEY, null));
}

/**
 * A base URL as the API compares it: spaces and trailing slashes do not count, and an empty one
 * means the provider's default endpoint (`null`).
 */
export function normalizeBaseUrl(value: string | null | undefined): string | null {
  const trimmed = (value ?? "").trim().replace(/\/+$/, "");
  return trimmed === "" ? null : trimmed;
}

/** The endpoint a configuration sends its key to: the provider and the base URL. */
export type Endpoint = { provider: LlmProvider; base_url?: string | null | undefined };

/** Whether `next` names another endpoint than `stored`: another provider, or another base URL (added, removed, or changed). */
export function endpointChanges(stored: Endpoint, next: Endpoint): boolean {
  return stored.provider !== next.provider || normalizeBaseUrl(stored.base_url) !== normalizeBaseUrl(next.base_url);
}

/**
 * What the key field means for the form's current values, by the API's rule (spec §7.9): a stored
 * key is only ever sent to the endpoint it was saved for.
 *
 * - `required`: the provider needs a key and no stored key can be used (none stored, or the
 *   endpoint changed); `endpointChanged` says which, so the page can say why.
 * - `optional`: an empty field keeps the stored key (`keep`), removes it because the new endpoint
 *   needs none (`remove`), or there is no key and none is needed (`none`).
 */
export type KeyRule =
  | { kind: "required"; endpointChanged: boolean }
  | { kind: "optional"; whenEmpty: "keep" | "remove" | "none" };

export function keyRule(stored: LlmCredentials | null, next: Endpoint): KeyRule {
  const changed = stored !== null && endpointChanges(stored, next);
  const usableKey = stored !== null && !changed && stored.api_key_set;
  if (providerNeedsKey(next.provider) && !usableKey) {
    return { kind: "required", endpointChanged: changed };
  }
  if (usableKey) {
    return { kind: "optional", whenEmpty: "keep" };
  }
  return { kind: "optional", whenEmpty: changed && stored?.api_key_set ? "remove" : "none" };
}

/** The form's values, as typed. */
export type LlmCredentialsFormValues = {
  provider: LlmProvider;
  base_url: string;
  model: string;
  embedding_model: string;
  api_key: string;
};

/**
 * The `PUT` body for the form's values: empty optional fields become `null`, and an empty key is
 * left out, so the API keeps the stored one where its rule allows.
 */
export function putBody(values: LlmCredentialsFormValues): PutLlmCredentials {
  const apiKey = values.api_key.trim();
  const embeddingModel = values.embedding_model.trim();
  return {
    provider: values.provider,
    base_url: normalizeBaseUrl(values.base_url),
    model: values.model.trim(),
    embedding_model: embeddingModel === "" ? null : embeddingModel,
    ...(apiKey === "" ? {} : { api_key: apiKey }),
  };
}

/** The form's starting values: the stored configuration, never a key, or an empty form. */
export function formValuesOf(stored: LlmCredentials | null): LlmCredentialsFormValues {
  return {
    provider: stored?.provider ?? "openai-compatible",
    base_url: stored?.base_url ?? "",
    model: stored?.model ?? "",
    embedding_model: stored?.embedding_model ?? "",
    api_key: "",
  };
}
