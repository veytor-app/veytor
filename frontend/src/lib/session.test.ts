import { QueryClient } from "@tanstack/react-query";

import { describe, expect, it, vi } from "vitest";

import { type ApiClient, type ApiError, createApiClient, HTTP_ERROR_TYPE } from "./api-client";
import {
  bindToIdentity,
  endSession,
  getIdentityEpoch,
  INVALID_CREDENTIALS_TYPE,
  loadSession,
  type Me,
  peekSession,
  SESSION_QUERY_KEY,
  type Session,
  sessionQueryOptions,
  signIn,
  signOut,
  subscribeIdentityEpoch,
  UNAUTHENTICATED_TYPE,
  watchSessionExpiry,
  watchSessionIdentity,
} from "./session";

const ORIGIN = "http://app.test";

const ME: Me = {
  edition: "community",
  enterprise_modules: [],
  user: {
    id: "8b0d8d3e-0000-4000-8000-000000000001",
    email: "ada@example.com",
    display_name: "Ada",
    org_role: "owner",
  },
  organization: { id: "8b0d8d3e-0000-4000-8000-000000000002", slug: "acme", name: "Acme" },
  business_units: [],
  permissions: { organization: [], business_units: {} },
};

function problem(status: number, type: string): Response {
  return new Response(JSON.stringify({ type, title: "Problem", status }), {
    status,
    headers: { "content-type": "application/problem+json" },
  });
}

function json(body: unknown): Response {
  return new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
}

/** A client whose answers come from `respond`, with the requests it sent. */
function fakeApi(respond: (request: Request) => Response) {
  const requests: string[] = [];
  const errors: ((error: ApiError) => void)[] = [];
  const client: ApiClient = createApiClient({
    origin: ORIGIN,
    fetch: async (request) => {
      requests.push(`${request.method} ${new URL(request.url).pathname}`);
      return respond(request);
    },
    onError: (error) => {
      for (const listener of errors) {
        listener(error);
      }
    },
  });
  const subscribe = (listener: (error: ApiError) => void) => {
    errors.push(listener);
    return () => errors.splice(errors.indexOf(listener), 1);
  };
  return { client, requests, subscribe };
}

function queryClient(): QueryClient {
  return new QueryClient({ defaultOptions: { queries: { retry: false } } });
}

describe("session query", () => {
  it("resolves to the signed-in user, or to null on 401", async () => {
    let signedIn = true;
    const api = fakeApi(() => (signedIn ? json(ME) : problem(401, UNAUTHENTICATED_TYPE)));
    const client = queryClient();

    expect(await client.fetchQuery(sessionQueryOptions(api.client))).toEqual(ME);
    signedIn = false;
    expect(await client.fetchQuery(sessionQueryOptions(api.client))).toBeNull();
    expect(api.requests).toEqual(["GET /v1/me", "GET /v1/me"]);
  });

  it("fails on any other error, so a guard never mistakes an outage for signing out", async () => {
    const api = fakeApi(() => new Response("", { status: 503 }));
    await expect(queryClient().fetchQuery(sessionQueryOptions(api.client))).rejects.toMatchObject({
      type: HTTP_ERROR_TYPE,
      status: 503,
    });
  });

  it("answers an app guard from the cache and checks again in the background", async () => {
    const api = fakeApi(() => json(ME));
    const client = queryClient();
    expect(await loadSession(client, api.client)).toEqual(ME);
    expect(api.requests).toHaveLength(1);

    expect(await loadSession(client, api.client)).toEqual(ME);
    await vi.waitFor(() => expect(api.requests).toHaveLength(2));
  });

  it("answers the sign-in guard from the cache without asking again", async () => {
    const api = fakeApi(() => json(ME));
    const client = queryClient();
    client.setQueryData<Session>(SESSION_QUERY_KEY, null);
    expect(await peekSession(client, api.client)).toBeNull();
    expect(api.requests).toEqual([]);
  });
});

describe("sign-in and sign-out", () => {
  it("signs in through the generated client and keeps the answer as the session", async () => {
    const bodies: unknown[] = [];
    const client = queryClient();
    client.setQueryData(["jobs"], ["stale job of another user"]);
    const api = createApiClient({
      origin: ORIGIN,
      fetch: async (request) => {
        bodies.push(`${request.method} ${new URL(request.url).pathname} ${await request.text()}`);
        return json(ME);
      },
    });

    const request = { organization_slug: "acme", email: "ada@example.com", password: "correct horse battery" };
    expect(await signIn(client, request, api)).toEqual(ME);
    expect(bodies).toEqual([`POST /v1/auth/sessions ${JSON.stringify(request)}`]);
    expect(client.getQueryData(SESSION_QUERY_KEY)).toEqual(ME);
    expect(client.getQueryData(["jobs"])).toBeUndefined();
  });

  it("keeps the app signed out when sign-in fails", async () => {
    const api = fakeApi(() => problem(401, INVALID_CREDENTIALS_TYPE));
    const client = queryClient();
    await expect(
      signIn(client, { organization_slug: "acme", email: "ada@example.com", password: "wrong" }, api.client),
    ).rejects.toMatchObject({ status: 401, type: INVALID_CREDENTIALS_TYPE });
    expect(client.getQueryData(SESSION_QUERY_KEY)).toBeUndefined();
  });

  it("signs out, forgets every cached answer, and records the session as signed out", async () => {
    const api = fakeApi(() => new Response(null, { status: 204 }));
    const client = queryClient();
    client.setQueryData(SESSION_QUERY_KEY, ME);
    client.setQueryData(["jobs"], ["job"]);

    await signOut(client, api.client);
    expect(api.requests).toEqual(["DELETE /v1/auth/sessions/current"]);
    expect(client.getQueryData(SESSION_QUERY_KEY)).toBeNull();
    expect(client.getQueryData(["jobs"])).toBeUndefined();
  });

  it("stays signed in when sign-out fails", async () => {
    const api = fakeApi(() => problem(403, "urn:talvoro:problem:csrf-rejected"));
    const client = queryClient();
    client.setQueryData(SESSION_QUERY_KEY, ME);
    await expect(signOut(client, api.client)).rejects.toMatchObject({ status: 403 });
    expect(client.getQueryData(SESSION_QUERY_KEY)).toEqual(ME);
  });
});

describe("session expiry (AC 6)", () => {
  it("ends the session and redirects once on a 401 unauthenticated while signed in", async () => {
    const api = fakeApi(() => problem(401, UNAUTHENTICATED_TYPE));
    const client = queryClient();
    client.setQueryData(SESSION_QUERY_KEY, ME);
    client.setQueryData(["jobs"], ["job"]);
    const onExpired = vi.fn();
    const stop = watchSessionExpiry(client, onExpired, api.subscribe);

    // Several calls fail together; only the first one is handled.
    await Promise.allSettled([api.client.GET("/v1/me"), api.client.GET("/v1/me"), api.client.GET("/v1/me")]);
    expect(onExpired).toHaveBeenCalledTimes(1);
    expect(client.getQueryData(SESSION_QUERY_KEY)).toBeNull();
    expect(client.getQueryData(["jobs"])).toBeUndefined();

    // The sign-in page's own check gets a 401 too: still no second redirect.
    await client.fetchQuery(sessionQueryOptions(api.client));
    expect(onExpired).toHaveBeenCalledTimes(1);
    stop();
  });

  it("ignores a 401 while signed out and any error that is not a lost session", async () => {
    let answer = problem(401, UNAUTHENTICATED_TYPE);
    const api = fakeApi(() => answer.clone());
    const client = queryClient();
    const onExpired = vi.fn();
    watchSessionExpiry(client, onExpired, api.subscribe);

    // Signed out, or not known yet: the guard handles it.
    await Promise.allSettled([api.client.GET("/v1/me")]);
    client.setQueryData<Session>(SESSION_QUERY_KEY, null);
    await Promise.allSettled([api.client.GET("/v1/me")]);

    // Signed in: a wrong password elsewhere, a 403, or a 500 is not an expired session.
    client.setQueryData(SESSION_QUERY_KEY, ME);
    for (const next of [
      problem(401, INVALID_CREDENTIALS_TYPE),
      problem(403, "urn:talvoro:problem:forbidden"),
      new Response("", { status: 500 }),
    ]) {
      answer = next;
      await Promise.allSettled([api.client.GET("/v1/me")]);
    }
    expect(onExpired).not.toHaveBeenCalled();
    expect(client.getQueryData(SESSION_QUERY_KEY)).toEqual(ME);
  });

  it("ends the session without touching it twice", () => {
    const client = queryClient();
    endSession(client);
    endSession(client);
    expect(client.getQueryData(SESSION_QUERY_KEY)).toBeNull();
  });

  it("keeps listening only until unsubscribed", async () => {
    const api = fakeApi(() => problem(401, UNAUTHENTICATED_TYPE));
    const client = queryClient();
    client.setQueryData(SESSION_QUERY_KEY, ME);
    const onExpired = vi.fn();
    watchSessionExpiry(client, onExpired, api.subscribe)();
    await Promise.allSettled([api.client.GET("/v1/me")]);
    expect(onExpired).not.toHaveBeenCalled();
  });
});

describe("identity change", () => {
  const OTHER: Me = {
    ...ME,
    user: {
      email: "grace@example.com",
      display_name: "Grace",
      org_role: "owner",
      id: "8b0d8d3e-0000-4000-8000-000000000011",
    },
    organization: { id: "8b0d8d3e-0000-4000-8000-000000000012", slug: "globex", name: "Globex" },
  };

  it("clears user-scoped data and advances the epoch when one signed-in account becomes another", async () => {
    const client = queryClient();
    client.setQueryData(SESSION_QUERY_KEY, ME);
    client.setQueryData(["api-keys"], ["key of Acme"]);
    const stop = watchSessionIdentity(client);
    const listener = vi.fn();
    const unsubscribe = subscribeIdentityEpoch(listener);
    const before = getIdentityEpoch();

    client.setQueryData(SESSION_QUERY_KEY, { ...ME });
    expect(getIdentityEpoch()).toBe(before);
    expect(client.getQueryData(["api-keys"])).toEqual(["key of Acme"]);

    client.setQueryData(SESSION_QUERY_KEY, OTHER);
    await Promise.resolve();
    expect(getIdentityEpoch()).toBe(before + 1);
    expect(listener).toHaveBeenCalledTimes(1);
    expect(client.getQueryData(["api-keys"])).toBeUndefined();
    expect(client.getQueryData(SESSION_QUERY_KEY)).toEqual(OTHER);
    unsubscribe();
    stop();
  });

  it("bindToIdentity runs a write while the identity is the same and skips it after a change", () => {
    const client = queryClient();
    client.setQueryData(SESSION_QUERY_KEY, ME);
    const stop = watchSessionIdentity(client);

    const sameIdentity = bindToIdentity();
    expect(sameIdentity(() => "written")).toBe("written");

    client.setQueryData(SESSION_QUERY_KEY, OTHER);
    const write = vi.fn(() => "written");
    expect(sameIdentity(write)).toBeUndefined();
    expect(write).not.toHaveBeenCalled();
    expect(bindToIdentity()(write)).toBe("written");
    stop();
  });

  it("ignores the first answer, and a sign-in after a signed-out state", () => {
    const client = queryClient();
    const stop = watchSessionIdentity(client);
    const before = getIdentityEpoch();
    client.setQueryData(SESSION_QUERY_KEY, ME);
    expect(getIdentityEpoch()).toBe(before);
    client.setQueryData(SESSION_QUERY_KEY, null);
    expect(getIdentityEpoch()).toBe(before + 1);
    client.setQueryData(SESSION_QUERY_KEY, OTHER);
    expect(getIdentityEpoch()).toBe(before + 1);
    stop();
  });

  it("advances the epoch and clears user-scoped data when a staff session ends", () => {
    const client = queryClient();
    client.setQueryData(SESSION_QUERY_KEY, ME);
    client.setQueryData(["api-keys"], ["key of Acme"]);
    const stop = watchSessionIdentity(client);
    const listener = vi.fn();
    const unsubscribe = subscribeIdentityEpoch(listener);
    const before = getIdentityEpoch();
    const sameIdentity = bindToIdentity();

    client.setQueryData(SESSION_QUERY_KEY, null);

    expect(getIdentityEpoch()).toBe(before + 1);
    expect(listener).toHaveBeenCalledTimes(1);
    expect(client.getQueryData(["api-keys"])).toBeUndefined();
    expect(sameIdentity(() => "written")).toBeUndefined();
    unsubscribe();
    stop();
  });
});
