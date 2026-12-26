import { QueryClient } from "@tanstack/react-query";

import { describe, expect, it } from "vitest";

import { type ApiClient, ApiError } from "./api-client";
import {
  endpointChanges,
  formValuesOf,
  keyRule,
  LLM_CREDENTIALS_QUERY_KEY,
  type LlmCredentials,
  llmCredentialsQueryOptions,
  normalizeBaseUrl,
  providerNeedsKey,
  putBody,
  removeLlmCredentials,
  saveLlmCredentials,
} from "./llm-credentials";
import { SESSION_QUERY_KEY, type Session, watchSessionIdentity } from "./session";

function stored(overrides: Partial<LlmCredentials> = {}): LlmCredentials {
  return {
    provider: "openai-compatible",
    base_url: "https://llm.example.com/v1",
    model: "model-a",
    embedding_model: null,
    api_key_set: true,
    updated_at: "2026-12-01T10:00:00Z",
    updated_by: "00000000-0000-0000-0000-000000000001",
    version: "0".repeat(64),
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

function problem(status: number): ApiError {
  return new ApiError({ type: "about:blank", title: "Problem", status });
}

describe("providerNeedsKey", () => {
  it("is true for every provider but ollama", () => {
    expect(providerNeedsKey("openai-compatible")).toBe(true);
    expect(providerNeedsKey("anthropic")).toBe(true);
    expect(providerNeedsKey("gemini")).toBe(true);
    expect(providerNeedsKey("ollama")).toBe(false);
  });
});

describe("normalizeBaseUrl", () => {
  it("ignores surrounding spaces and trailing slashes, and makes an empty URL the default endpoint", () => {
    expect(normalizeBaseUrl("  https://llm.example.com/v1/ ")).toBe("https://llm.example.com/v1");
    expect(normalizeBaseUrl("https://llm.example.com//")).toBe("https://llm.example.com");
    expect(normalizeBaseUrl("   ")).toBeNull();
    expect(normalizeBaseUrl(null)).toBeNull();
    expect(normalizeBaseUrl(undefined)).toBeNull();
  });
});

describe("endpointChanges", () => {
  const before = { provider: "openai-compatible" as const, base_url: "https://llm.example.com/v1" };

  it("counts another provider, and an added, removed, or changed base URL", () => {
    expect(endpointChanges(before, { ...before, provider: "anthropic" })).toBe(true);
    expect(endpointChanges(before, { ...before, base_url: "https://other.example.com/v1" })).toBe(true);
    expect(endpointChanges(before, { ...before, base_url: "" })).toBe(true);
    expect(endpointChanges({ ...before, base_url: null }, before)).toBe(true);
  });

  it("does not count a difference the API normalizes away", () => {
    expect(endpointChanges(before, { ...before, base_url: " https://llm.example.com/v1/ " })).toBe(false);
    expect(endpointChanges({ ...before, base_url: null }, { ...before, base_url: "  " })).toBe(false);
  });
});

describe("keyRule", () => {
  const endpoint = { provider: "openai-compatible" as const, base_url: "https://llm.example.com/v1" };

  it("requires a key on the first save for a provider that needs one", () => {
    expect(keyRule(null, endpoint)).toEqual({ kind: "required", endpointChanged: false });
  });

  it("needs no key on the first save for ollama", () => {
    expect(keyRule(null, { provider: "ollama", base_url: "" })).toEqual({ kind: "optional", whenEmpty: "none" });
  });

  it("keeps the stored key while the endpoint stays the same, a model change included", () => {
    expect(keyRule(stored(), endpoint)).toEqual({ kind: "optional", whenEmpty: "keep" });
    expect(keyRule(stored(), { ...endpoint, base_url: "https://llm.example.com/v1/" })).toEqual({
      kind: "optional",
      whenEmpty: "keep",
    });
  });

  it("requires the key again when the provider or the base URL changes", () => {
    expect(keyRule(stored(), { ...endpoint, base_url: "https://other.example.com/v1" })).toEqual({
      kind: "required",
      endpointChanged: true,
    });
    expect(keyRule(stored(), { ...endpoint, provider: "anthropic" })).toEqual({
      kind: "required",
      endpointChanged: true,
    });
    expect(keyRule(stored(), { ...endpoint, base_url: "" })).toEqual({ kind: "required", endpointChanged: true });
  });

  it("requires a key when none is stored, even for the same endpoint", () => {
    expect(keyRule(stored({ api_key_set: false }), endpoint)).toEqual({ kind: "required", endpointChanged: false });
  });

  it("removes the stored key when the endpoint changes to ollama", () => {
    expect(keyRule(stored(), { provider: "ollama", base_url: "http://127.0.0.1:11434" })).toEqual({
      kind: "optional",
      whenEmpty: "remove",
    });
    expect(keyRule(stored({ provider: "ollama", api_key_set: false }), { provider: "ollama", base_url: "" })).toEqual({
      kind: "optional",
      whenEmpty: "none",
    });
  });
});

describe("putBody", () => {
  it("trims the values, sends empty optional fields as null, and leaves an empty key out", () => {
    expect(
      putBody({
        provider: "anthropic",
        base_url: "  ",
        model: " model-a ",
        embedding_model: " ",
        api_key: "   ",
      }),
    ).toEqual({ provider: "anthropic", base_url: null, model: "model-a", embedding_model: null });
  });

  it("sends a typed key, the normalized base URL, and the embedding model", () => {
    expect(
      putBody({
        provider: "openai-compatible",
        base_url: "https://llm.example.com/v1/",
        model: "model-a",
        embedding_model: "embed-a",
        api_key: " sk-test ",
      }),
    ).toEqual({
      provider: "openai-compatible",
      base_url: "https://llm.example.com/v1",
      model: "model-a",
      embedding_model: "embed-a",
      api_key: "sk-test",
    });
  });
});

describe("formValuesOf", () => {
  it("starts from the stored configuration and never from a key", () => {
    expect(formValuesOf(stored({ embedding_model: "embed-a" }))).toEqual({
      provider: "openai-compatible",
      base_url: "https://llm.example.com/v1",
      model: "model-a",
      embedding_model: "embed-a",
      api_key: "",
    });
  });

  it("starts empty without a configuration", () => {
    expect(formValuesOf(null)).toEqual({
      provider: "openai-compatible",
      base_url: "",
      model: "",
      embedding_model: "",
      api_key: "",
    });
  });
});

describe("the LLM credentials calls", () => {
  const signal = new AbortController().signal;

  function run(client: ApiClient) {
    const options = llmCredentialsQueryOptions(client);
    return (options.queryFn as (context: { signal: AbortSignal }) => Promise<LlmCredentials | null>)({ signal });
  }

  it("reads the configuration", async () => {
    const { client, calls } = fakeClient(() => Promise.resolve(stored()));
    await expect(run(client)).resolves.toEqual(stored());
    expect(calls).toEqual([{ method: "GET", url: "/v1/llm-credentials", init: { signal } }]);
  });

  it("reads a 404 as no configuration", async () => {
    const { client } = fakeClient(() => Promise.reject(problem(404)));
    await expect(run(client)).resolves.toBeNull();
  });

  it("keeps every other failure", async () => {
    const { client } = fakeClient(() => Promise.reject(problem(403)));
    await expect(run(client)).rejects.toMatchObject({ status: 403 });
  });

  it("caches what a save answers, and no configuration after a removal", async () => {
    const queryClient = new QueryClient();
    const saved = stored();
    const { client, calls } = fakeClient(() => Promise.resolve(saved));
    const body = { provider: "openai-compatible" as const, model: "model-a", api_key: "sk-test" };
    await expect(saveLlmCredentials(queryClient, body, client)).resolves.toEqual(saved);
    expect(calls[0]).toEqual({ method: "PUT", url: "/v1/llm-credentials", init: { body } });
    expect(queryClient.getQueryData(LLM_CREDENTIALS_QUERY_KEY)).toEqual(saved);
    // The cached answer never carries the key.
    expect(JSON.stringify(queryClient.getQueryData(LLM_CREDENTIALS_QUERY_KEY))).not.toContain("sk-test");

    await removeLlmCredentials(queryClient, client);
    expect(calls[1]).toEqual({ method: "DELETE", url: "/v1/llm-credentials", init: undefined });
    expect(queryClient.getQueryData(LLM_CREDENTIALS_QUERY_KEY)).toBeNull();
  });

  it("discards a save that resolves after the signed-in identity changed", async () => {
    const queryClient = new QueryClient();
    const session = (organizationId: string): Session =>
      ({ organization: { id: organizationId }, user: { id: "user" } }) as Session;
    queryClient.setQueryData(SESSION_QUERY_KEY, session("org-a"));
    const stop = watchSessionIdentity(queryClient);
    let release: (value: LlmCredentials) => void = () => undefined;
    const { client } = fakeClient(() => new Promise<LlmCredentials>((resolve) => (release = resolve)));

    const pending = saveLlmCredentials(queryClient, { provider: "openai-compatible", model: "model-a" }, client);
    queryClient.setQueryData(SESSION_QUERY_KEY, session("org-b"));
    const organizationB = stored({ model: "model-b" });
    queryClient.setQueryData(LLM_CREDENTIALS_QUERY_KEY, organizationB);
    release(stored({ model: "model-a" }));

    await expect(pending).resolves.toMatchObject({ model: "model-a" });
    expect(queryClient.getQueryData(LLM_CREDENTIALS_QUERY_KEY)).toEqual(organizationB);
    stop();
  });

  it("discards a save that resolves after the identity changed through the signed-out state", async () => {
    const queryClient = new QueryClient();
    const session = (organizationId: string): Session =>
      ({ organization: { id: organizationId }, user: { id: "user" } }) as Session;
    queryClient.setQueryData(SESSION_QUERY_KEY, session("org-a"));
    const stop = watchSessionIdentity(queryClient);
    let release: (value: LlmCredentials) => void = () => undefined;
    const { client } = fakeClient(() => new Promise<LlmCredentials>((resolve) => (release = resolve)));

    const pending = saveLlmCredentials(queryClient, { provider: "openai-compatible", model: "model-a" }, client);
    queryClient.setQueryData(SESSION_QUERY_KEY, null);
    queryClient.setQueryData(SESSION_QUERY_KEY, session("org-b"));
    const organizationB = stored({ model: "model-b" });
    queryClient.setQueryData(LLM_CREDENTIALS_QUERY_KEY, organizationB);
    release(stored({ model: "model-a" }));

    await expect(pending).resolves.toMatchObject({ model: "model-a" });
    expect(queryClient.getQueryData(LLM_CREDENTIALS_QUERY_KEY)).toEqual(organizationB);
    stop();
  });
});
