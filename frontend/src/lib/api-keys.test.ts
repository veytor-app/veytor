import { MutationObserver, QueryClient } from "@tanstack/react-query";

import { describe, expect, it } from "vitest";

import { type ApiClient, ApiError, createApiClient } from "./api-client";
import {
  API_KEYS_QUERY_KEY,
  type ApiKey,
  apiKeyStatus,
  apiKeysQueryOptions,
  type CreateApiKey,
  createApiKey,
  createApiKeyBody,
  isCreateOutcomeUnknown,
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
    inbound_email_relay: false,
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

  it("creates through POST /v1/api-keys, hands the full key to the callback, and resolves without it", async () => {
    const fullKey = "tlv_aaaaaaaaaaaaaaaa_supersecretfullkeyvalue";
    const created = { api_key: storedKey(), key: fullKey };
    const { client, calls } = fakeClient(() => Promise.resolve(created));
    const queryClient = new QueryClient();
    const body: CreateApiKey = { name: "CI", grant: { role: "admin" }, expires_at: null };
    let handedKey: string | undefined;

    await expect(
      createApiKey(
        queryClient,
        body,
        (key) => {
          handedKey = key;
        },
        client,
      ),
    ).resolves.toBeUndefined();
    expect(handedKey).toBe(fullKey);
    expect(calls).toEqual([{ method: "POST", url: "/v1/api-keys", init: { body, signal: expect.any(AbortSignal) } }]);
    // The answer (with the full key) is not cached; only the refetched list may be.
    expect(queryClient.getQueryData(API_KEYS_QUERY_KEY)).toBeUndefined();
    expect(
      JSON.stringify(
        queryClient
          .getQueryCache()
          .getAll()
          .map((query) => query.state.data),
      ),
    ).not.toContain(fullKey);
  });

  it("gives up on a create that does not answer by the deadline and reports an unknown outcome", async () => {
    let seenSignal: AbortSignal | undefined;
    const client = {
      POST: (_url: string, init: { signal: AbortSignal }) => {
        seenSignal = init.signal;
        return new Promise((_resolve, reject) => {
          init.signal.addEventListener("abort", () => reject(init.signal.reason));
        });
      },
    } as unknown as ApiClient;
    const queryClient = new QueryClient();
    const body: CreateApiKey = { name: "CI", grant: { role: "admin" }, expires_at: null };
    let handed = false;

    const failure = await createApiKey(
      queryClient,
      body,
      () => {
        handed = true;
      },
      client,
      5,
    ).catch((error: unknown) => error);

    expect(isCreateOutcomeUnknown(failure)).toBe(true);
    expect(seenSignal?.aborted).toBe(true);
    expect(handed).toBe(false);
  });

  it("keeps a known 503 with its retry hint when the deadline aborts the read of its error body", async () => {
    const client = createApiClient({
      origin: "http://localhost",
      fetch: (request) => {
        const body = new ReadableStream<Uint8Array>({
          start(controller) {
            request.signal.addEventListener("abort", () => controller.error(request.signal.reason));
          },
        });
        return Promise.resolve(
          new Response(body, {
            status: 503,
            headers: { "content-type": "application/problem+json", "retry-after": "7" },
          }),
        );
      },
    });
    const body: CreateApiKey = { name: "CI", grant: { role: "admin" }, expires_at: null };

    const failure = await createApiKey(new QueryClient(), body, () => undefined, client, 5).catch(
      (error: unknown) => error,
    );

    expect(isCreateOutcomeUnknown(failure)).toBe(false);
    expect(failure).toBeInstanceOf(ApiError);
    expect(failure).toMatchObject({ status: 503, retryAfterSeconds: 7 });
  });

  it("reports an unknown outcome, and hands no key over, when the body of a 2xx answer cannot be read", async () => {
    const client = createApiClient({
      origin: "http://localhost",
      fetch: () => {
        const body = new ReadableStream<Uint8Array>({
          start(controller) {
            controller.error(new TypeError("connection reset"));
          },
        });
        return Promise.resolve(new Response(body, { status: 201, headers: { "content-type": "application/json" } }));
      },
    });
    const queryClient = new QueryClient();
    const body: CreateApiKey = { name: "CI", grant: { role: "admin" }, expires_at: null };
    let handed = false;

    const failure = await createApiKey(
      queryClient,
      body,
      () => {
        handed = true;
      },
      client,
    ).catch((error: unknown) => error);

    expect(isCreateOutcomeUnknown(failure)).toBe(true);
    expect(handed).toBe(false);
    expect(
      JSON.stringify(
        queryClient
          .getQueryCache()
          .getAll()
          .map((q) => q.state),
      ),
    ).not.toContain("tlv_");
  });

  const createBody: CreateApiKey = { name: "CI", grant: { role: "admin" }, expires_at: null };

  async function createAgainst(response: () => Response) {
    const client = createApiClient({ origin: "http://localhost", fetch: () => Promise.resolve(response()) });
    const queryClient = new QueryClient();
    queryClient.setQueryData(API_KEYS_QUERY_KEY, []);
    let handed = false;
    const failure = await createApiKey(
      queryClient,
      createBody,
      () => {
        handed = true;
      },
      client,
    ).catch((error: unknown) => error);
    return { failure, handed, queryClient };
  }

  it("reports an unknown outcome when a 2xx answer has an empty body", async () => {
    const { failure, handed, queryClient } = await createAgainst(() => new Response("", { status: 201 }));
    expect(isCreateOutcomeUnknown(failure)).toBe(true);
    expect(handed).toBe(false);
    expect(queryClient.getQueryState(API_KEYS_QUERY_KEY)?.isInvalidated).toBe(true);
  });

  it("reports an unknown outcome when a 2xx answer is not valid JSON", async () => {
    const { failure, handed, queryClient } = await createAgainst(
      () => new Response("{not json", { status: 201, headers: { "content-type": "application/json" } }),
    );
    expect(isCreateOutcomeUnknown(failure)).toBe(true);
    expect(handed).toBe(false);
    expect(queryClient.getQueryState(API_KEYS_QUERY_KEY)?.isInvalidated).toBe(true);
  });

  it("reports an unknown outcome for a 5xx without Retry-After, and keeps a 503 with it as a rejection", async () => {
    const problem = { "content-type": "application/problem+json" };
    for (const status of [500, 502, 503, 504]) {
      const { failure, queryClient } = await createAgainst(() => new Response("{}", { status, headers: problem }));
      expect(isCreateOutcomeUnknown(failure)).toBe(true);
      expect(queryClient.getQueryState(API_KEYS_QUERY_KEY)?.isInvalidated).toBe(true);
    }
    const locked = await createAgainst(
      () => new Response("{}", { status: 503, headers: { ...problem, "retry-after": "7" } }),
    );
    expect(isCreateOutcomeUnknown(locked.failure)).toBe(false);
    expect(locked.failure).toMatchObject({ status: 503, retryAfterSeconds: 7 });
    const refused = await createAgainst(() => new Response("{}", { status: 422, headers: problem }));
    expect(isCreateOutcomeUnknown(refused.failure)).toBe(false);
  });

  it("never puts the full key in the mutation cache, after success or after the observer goes away", async () => {
    const fullKey = "tlv_aaaaaaaaaaaaaaaa_supersecretfullkeyvalue";
    const created = { api_key: storedKey(), key: fullKey };
    const { client } = fakeClient(() => Promise.resolve(created));
    const queryClient = new QueryClient();
    const body: CreateApiKey = { name: "CI", grant: { role: "admin" }, expires_at: null };
    let handedKey: string | undefined;

    // The same mutation the create dialog runs: the key is handed to component state inside
    // `mutationFn`, the mutation resolves with nothing, and its entry has no grace period.
    const observer = new MutationObserver<void, unknown, CreateApiKey>(queryClient, {
      mutationFn: (values: CreateApiKey) =>
        createApiKey(
          queryClient,
          values,
          (key) => {
            handedKey = key;
          },
          client,
        ),
      gcTime: 0,
    });
    const unsubscribe = observer.subscribe(() => undefined);
    await observer.mutate(body);
    expect(handedKey).toBe(fullKey);

    const cacheText = () =>
      JSON.stringify(
        queryClient
          .getMutationCache()
          .getAll()
          .map((mutation) => mutation.state),
      );
    expect(cacheText()).not.toContain(fullKey);
    expect(cacheText()).not.toContain("tlv_");

    // Dismissal: the observer goes away and the entry is collected, as `gcTime: 0` does on unmount.
    unsubscribe();
    queryClient.getMutationCache().clear();
    expect(queryClient.getMutationCache().getAll()).toEqual([]);
    expect(cacheText()).not.toContain(fullKey);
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
