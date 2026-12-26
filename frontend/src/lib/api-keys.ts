/**
 * The organization's API keys (multi-tenant workspaces spec §5.5, §7.7, §11 S8b), through the
 * generated client. A key is returned in full exactly once, in the creation response: this module
 * never caches that answer (no query cache, no storage), so the full key exists only in the
 * create dialog's one-time panel. Lists carry the public `display_prefix` only.
 */
import { type QueryClient, queryOptions } from "@tanstack/react-query";

import { type ApiClient, apiClient, INVALID_RESPONSE_TYPE, isApiError, NETWORK_ERROR_TYPE } from "./api-client";
import type { components } from "./api-types.gen";

export type ApiKey = components["schemas"]["ApiKeyBody"];
export type CreatedApiKey = components["schemas"]["CreatedApiKey"];
export type CreateApiKey = components["schemas"]["CreateApiKey"];
export type ApiKeyGrant = components["schemas"]["ApiKeyGrantBody"];
export type StoredApiKeyRole = components["schemas"]["ApiKeyRoleName"];
export type CreateApiKeyRole = components["schemas"]["CreateApiKeyRole"];

/** Every role a key may be issued with, in the order the create form offers them (spec §5.5). */
export const CREATE_API_KEY_ROLES: readonly CreateApiKeyRole[] = [
  "admin",
  "recruiter",
  "hiring_manager",
  "interviewer",
];

/** The roles that act in one business unit; `admin` acts in the whole organization. */
export type UnitApiKeyRole = Exclude<CreateApiKeyRole, "admin">;

export function isUnitApiKeyRole(role: CreateApiKeyRole): role is UnitApiKeyRole {
  return role !== "admin";
}

/** The longest name the API accepts, in characters (spec §5.5). */
export const MAX_NAME_CHARS = 80;

export const API_KEYS_QUERY_KEY = ["api-keys"] as const;

/** What the list shows for one key: still usable, revoked, or past its expiry. */
export type ApiKeyStatus = "active" | "revoked" | "expired";

/** The status of a key at `now`: a revoked key stays revoked, an unrevoked one expires at its `expires_at`. */
export function apiKeyStatus(key: Pick<ApiKey, "revoked_at" | "expires_at">, now: Date): ApiKeyStatus {
  if (key.revoked_at != null) {
    return "revoked";
  }
  if (key.expires_at != null && new Date(key.expires_at).getTime() <= now.getTime()) {
    return "expired";
  }
  return "active";
}

/** The create form's values, as typed: the expiry is the `datetime-local` text, or empty. */
export type ApiKeyFormValues = {
  name: string;
  role: CreateApiKeyRole;
  business_unit_id: string;
  expires_at: string;
};

/**
 * The `POST /v1/api-keys` body for the form's values: the name trimmed, an organization-wide
 * `admin` grant without a unit, a unit role with its unit, and the expiry as an RFC 3339
 * timestamp (or `null` for a key that does not expire).
 */
export function createApiKeyBody(values: ApiKeyFormValues): CreateApiKey {
  const expiresAt = values.expires_at.trim();
  return {
    name: values.name.trim(),
    grant: isUnitApiKeyRole(values.role)
      ? { role: values.role, business_unit_id: values.business_unit_id }
      : { role: values.role },
    expires_at: expiresAt === "" ? null : new Date(expiresAt).toISOString(),
  };
}

/** The form fields a server validation error can point at. */
export const API_KEY_FIELDS = ["name", "role", "business_unit_id", "expires_at"] as const;
export type ApiKeyField = (typeof API_KEY_FIELDS)[number];

/**
 * Where a server validation error's pointer lands on the form: the API points inside the grant
 * (`/grant/role`, `/grant/business_unit_id`, `/grant` for an archived unit).
 */
export const API_KEY_FIELD_ALIASES: Readonly<Record<string, ApiKeyField>> = {
  "/grant/role": "role",
  "/grant/business_unit_id": "business_unit_id",
  "/grant": "business_unit_id",
};

/** `GET /v1/api-keys`: every key of the organization, newest first, revoked and expired included. */
export function apiKeysQueryOptions(client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: API_KEYS_QUERY_KEY,
    queryFn: async ({ signal }): Promise<ApiKey[]> => {
      const list = await client.GET("/v1/api-keys", { signal });
      return list.api_keys;
    },
  });
}

/** How long the create request may take before the client gives up on it, in milliseconds. */
export const CREATE_API_KEY_DEADLINE_MS = 15_000;

/**
 * The create request got no answer (the client deadline passed, or the network failed after the
 * request left), so the server may or may not have created the key. The list is refreshed and
 * the caller points the user to revoke any key they did not expect before they try again.
 */
export class ApiKeyCreateOutcomeUnknownError extends Error {
  override readonly name = "ApiKeyCreateOutcomeUnknownError";
}

export function isCreateOutcomeUnknown(error: unknown): error is ApiKeyCreateOutcomeUnknownError {
  return error instanceof ApiKeyCreateOutcomeUnknownError;
}

/**
 * Whether the server refused the write for certain: a 4xx other than `408`, or a 503 that carries `Retry-After`
 * (the documented lock timeout before anything commits; the header survives a cut body). Any
 * other 5xx may follow a commit whose acknowledgment was lost, so it is not a rejection.
 */
function isKnownRejection(error: unknown): boolean {
  if (!isApiError(error)) {
    return false;
  }
  if (error.status >= 400 && error.status < 500 && error.status !== 408) {
    return true;
  }
  return error.status === 503 && error.retryAfterSeconds !== undefined;
}

/** A 2xx answer whose body is not valid JSON of the expected type: the key may exist, unseen. */
function isUnusableSuccess(error: unknown): boolean {
  return isApiError(error) && error.type === INVALID_RESPONSE_TYPE && error.status >= 200 && error.status < 300;
}

/**
 * `POST /v1/api-keys`: creates a key, shown this once. The full key is handed to
 * `onCreatedKey` exactly once and is never returned: a caller that lets the key travel
 * through a mutation's resolved value would leave it in the mutation cache until garbage
 * collection, after the reveal closes and after sign-out. This resolves with nothing; the
 * list is invalidated in the background, not awaited, so the caller can reveal the key as
 * soon as the POST succeeds. A failed background refresh is recorded on the list query's
 * own state and retried by its next fetch, so its promise is not left unhandled.
 *
 * The request has a client deadline. When it passes, or the network fails without an HTTP
 * answer, the outcome is unknown: the list is refreshed and the call rejects with
 * `ApiKeyCreateOutcomeUnknownError`.
 */
export async function createApiKey(
  queryClient: QueryClient,
  body: CreateApiKey,
  onCreatedKey: (key: string) => void,
  client: ApiClient = apiClient,
  deadlineMs: number = CREATE_API_KEY_DEADLINE_MS,
): Promise<void> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(new Error("API key create deadline")), deadlineMs);
  let created: CreatedApiKey;
  try {
    created = await client.POST("/v1/api-keys", { body, signal: controller.signal });
  } catch (error) {
    // A non-2xx answer is a known rejection: the server refused the write. Keep it as it is (its
    // status, field errors and retry hint), even when the deadline aborted the read of its body.
    if (isKnownRejection(error)) {
      throw error;
    }
    if (
      controller.signal.aborted ||
      isUnusableSuccess(error) ||
      (isApiError(error) && (error.type === NETWORK_ERROR_TYPE || error.status === 408 || error.status >= 500))
    ) {
      void queryClient.invalidateQueries({ queryKey: API_KEYS_QUERY_KEY }).catch(() => undefined);
      throw new ApiKeyCreateOutcomeUnknownError("API key create outcome unknown", { cause: error });
    }
    throw error;
  } finally {
    clearTimeout(timer);
  }
  if (typeof created?.key !== "string" || created.key === "") {
    // A 2xx with an empty body: the server created the key, but no one saw its value.
    void queryClient.invalidateQueries({ queryKey: API_KEYS_QUERY_KEY }).catch(() => undefined);
    throw new ApiKeyCreateOutcomeUnknownError("API key create outcome unknown");
  }
  onCreatedKey(created.key);
  void queryClient.invalidateQueries({ queryKey: API_KEYS_QUERY_KEY }).catch(() => undefined);
}

/** `DELETE /v1/api-keys/{id}`: revokes a key at once (idempotent; the list is refetched). */
export async function revokeApiKey(
  queryClient: QueryClient,
  apiKeyId: string,
  client: ApiClient = apiClient,
): Promise<void> {
  await client.DELETE("/v1/api-keys/{api_key_id}", { params: { path: { api_key_id: apiKeyId } } });
  await queryClient.invalidateQueries({ queryKey: API_KEYS_QUERY_KEY });
}
