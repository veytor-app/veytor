import { QueryClient } from "@tanstack/react-query";

import { describe, expect, it } from "vitest";

import type { ApiClient } from "./api-client";
import {
  API_KEYS_QUERY_KEY,
  type ApiKey,
  apiKeyStatus,
  apiKeysQueryOptions,
  createApiKey,
  createApiKeyBody,
  isUnitApiKeyRole,
  revokeApiKey,
} from "./api-keys";

const UNIT_ID = "00000000-0000-0000-0000-0000000000aa";

function storedKey(overrides: Partial<ApiKey> = {}): ApiKey {
  return {
    id: "00000000-0000-0000-0000-0000000000bb",
    name: "CI",
    display_prefix: "tlv_aaaaaaaaaaaaaaaa",
    grant: { role: "admin" },
    created_by: "00000000-0000-0000-0000-000000000001",
    created_at: "2026-12-01T10:00:00Z",
    last_used_at: null,
    expires_at: null,
    revoked_at: null,
    ...overrides,
  };
}

/** A client whose every call answers with `answer`; it records the calls it got. */
function fakeClient(answer: () => Promise<unknown>) {
  const calls: { method: string; url: string; init: unknown }[] = [];
  const method =
    (name: string) =>
    (url: string, init?: unknown): Promise<unknown> => {
      calls.push({ method: name, url, init });
      return answer();
    };
  const client = {
    GET: method("GET"),
    POST: method("POST"),
    PUT: method("PUT"),
    PATCH: method("PATCH"),
    DELETE: method("DELETE"),
  } as unknown as ApiClient;
  return { client, calls };
}

describe("createApiKeyBody", () => {
  it("trims the name and sends an organization-wide admin grant without a unit or expiry", () => {
    expect(createApiKeyBody({ name: "  CI  ", role: "admin", business_unit_id: UNIT_ID, expires_at: "" })).toEqual({
      name: "CI",
      grant: { role: "admin" },
      expires_at: null,
    });
  });

  it("sends a unit role with its business unit", () => {
    expect(createApiKeyBody({ name: "Sync", role: "recruiter", business_unit_id: UNIT_ID, expires_at: "" })).toEqual({
      name: "Sync",
      grant: { role: "recruiter", business_unit_id: UNIT_ID },
      expires_at: null,
    });
  });

  it("sends the expiry as a UTC timestamp", () => {
    expect(
      createApiKeyBody({
        name: "Sync",
        role: "interviewer",
        business_unit_id: UNIT_ID,
        expires_at: "2027-01-31T09:30",
      }).expires_at,
    ).toBe(new Date("2027-01-31T09:30").toISOString());
  });
});

describe("isUnitApiKeyRole", () => {
  it("holds for the unit roles only", () => {
    expect(isUnitApiKeyRole("admin")).toBe(false);
    expect(isUnitApiKeyRole("recruiter")).toBe(true);
    expect(isUnitApiKeyRole("hiring_manager")).toBe(true);
    expect(isUnitApiKeyRole("interviewer")).toBe(true);
  });
});

describe("apiKeyStatus", () => {
  const now = new Date("2026-12-12T12:00:00Z");

  it("is active without an expiry, and with a future expiry", () => {
    expect(apiKeyStatus(storedKey(), now)).toBe("active");
    expect(apiKeyStatus(storedKey({ expires_at: "2026-12-13T00:00:00Z" }), now)).toBe("active");
  });

  it("is expired at and after its expiry", () => {
    expect(apiKeyStatus(storedKey({ expires_at: "2026-12-12T12:00:00Z" }), now)).toBe("expired");
    expect(apiKeyStatus(storedKey({ expires_at: "2026-12-01T00:00:00Z" }), now)).toBe("expired");
  });

  it("stays revoked even when it also expired", () => {
    expect(
      apiKeyStatus(storedKey({ expires_at: "2026-12-01T00:00:00Z", revoked_at: "2026-12-02T00:00:00Z" }), now),
    ).toBe("revoked");
  });
});

describe("api keys queries and writes", () => {
  const signal = new AbortController().signal;

  function runList(client: ApiClient) {
    const options = apiKeysQueryOptions(client);
    return (options.queryFn as (context: { signal: AbortSignal }) => Promise<ApiKey[]>)({ signal });
  }

  it("reads the list from GET /v1/api-keys", async () => {
    const key = storedKey();
    const { client, calls } = fakeClient(() => Promise.resolve({ api_keys: [key] }));

    await expect(runList(client)).resolves.toEqual([key]);
    expect(calls).toEqual([{ method: "GET", url: "/v1/api-keys", init: { signal } }]);
  });

  it("creates through POST /v1/api-keys and never caches the full key", async () => {
    const created = { api_key: storedKey(), key: "tlv_example" };
    const { client, calls } = fakeClient(() => Promise.resolve(created));
    const queryClient = new QueryClient();
    const body = { name: "CI", grant: { role: "admin" as const }, expires_at: null };

    await expect(createApiKey(queryClient, body, client)).resolves.toEqual(created);
    expect(calls).toEqual([{ method: "POST", url: "/v1/api-keys", init: { body } }]);
    // The answer (with the full key) is not cached; only the refetched list may be.
    expect(queryClient.getQueryData(API_KEYS_QUERY_KEY)).toBeUndefined();
  });

  it("revokes through DELETE /v1/api-keys/{id}", async () => {
    const { client, calls } = fakeClient(() => Promise.resolve(undefined));
    const queryClient = new QueryClient();

    await revokeApiKey(queryClient, storedKey().id, client);

    expect(calls).toEqual([
      {
        method: "DELETE",
        url: "/v1/api-keys/{api_key_id}",
        init: { params: { path: { api_key_id: storedKey().id } } },
      },
    ]);
  });
});
