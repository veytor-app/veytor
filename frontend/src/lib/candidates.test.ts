import { onlineManager, QueryClient, QueryObserver } from "@tanstack/react-query";

import { describe, expect, it, vi } from "vitest";

import { type ApiClient, ApiError, apiClient, createApiClient } from "./api-client";
import { CONFLICT_TYPE, VALIDATION_FAILED_TYPE } from "./business-units";
import {
  type Candidate,
  candidateAiAuditQueryOptions,
  candidateFieldErrors,
  candidateQueryOptions,
  candidatesQueryOptions,
  isResolvable,
  type PrivacyRequest,
  recordPrivacyNotice,
  resolveReview,
  unitPrivacyRequestsQueryOptions,
  updateCandidate,
  waitingForResumeReview,
} from "./candidates";
import { codeChannel } from "./code-channel";
import { jobsQueryOptions } from "./jobs/api";
import { candidateApplicationsQuery } from "./pipeline/api";

const UNIT = "11111111-1111-4111-8111-111111111111";
const CANDIDATE = "22222222-2222-4222-8222-222222222222";

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });
}

function deferred() {
  let resolve!: () => void;
  const promise = new Promise<void>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

/** A client whose `fetch` answers each request with `answer` and records it. */
function recordingClient(answer: (request: Request) => Response | Promise<Response>) {
  const requests: Request[] = [];
  const client = createApiClient({
    origin: "https://app.example.com",
    fetch: async (request) => {
      requests.push(request.clone());
      return answer(request);
    },
  });
  return { client, requests };
}

function request(overrides: Partial<PrivacyRequest>): PrivacyRequest {
  return {
    id: "r1",
    candidate_id: CANDIDATE,
    business_unit_id: UNIT,
    kind: "human_review",
    status: "open",
    requested_by: "candidate",
    created_at: "2026-12-01T00:00:00Z",
    due_at: "2026-12-31T00:00:00Z",
    overdue: false,
    ...overrides,
  };
}

describe("candidatesQueryOptions", () => {
  it("follows next_cursor until the last page, newest first", async () => {
    const pages: Record<string, { items: Candidate[]; next_cursor: string | null }> = {
      "": { items: [{ id: "c3" } as Candidate, { id: "c2" } as Candidate], next_cursor: "n1" },
      n1: { items: [{ id: "c1" } as Candidate], next_cursor: null },
    };
    const { client, requests } = recordingClient((req) =>
      json(pages[new URL(req.url).searchParams.get("cursor") ?? ""]),
    );

    const list = await new QueryClient().fetchQuery(candidatesQueryOptions(UNIT, client));

    expect(list.items.map(({ id }) => id)).toEqual(["c3", "c2", "c1"]);
    expect(requests.map((req) => new URL(req.url).pathname + new URL(req.url).search)).toEqual([
      `/v1/business-units/${UNIT}/candidates?limit=100`,
      `/v1/business-units/${UNIT}/candidates?limit=100&cursor=n1`,
    ]);
  });
});

describe("candidateAiAuditQueryOptions", () => {
  it("asks the AI audit log for one candidate of one unit, every page", async () => {
    const { client, requests } = recordingClient((req) =>
      json(
        new URL(req.url).searchParams.get("cursor")
          ? { items: [{ id: "e1" }], next_cursor: null }
          : { items: [{ id: "e2" }], next_cursor: "n1" },
      ),
    );

    const entries = await new QueryClient().fetchQuery(candidateAiAuditQueryOptions(UNIT, CANDIDATE, client));

    expect(entries.items.map(({ id }) => id)).toEqual(["e2", "e1"]);
    const first = new URL(requests[0]?.url ?? "");
    expect(first.pathname).toBe("/v1/ai-audit-logs");
    expect(Object.fromEntries(first.searchParams)).toEqual({
      candidate_id: CANDIDATE,
      business_unit_id: UNIT,
      limit: "100",
    });
  });
});

describe("resolveReview", () => {
  it("posts the outcome and the answer to the request's unit, then reloads every request list", async () => {
    const { client, requests } = recordingClient(() => json(request({ status: "completed", resolution: "changed" })));
    const queryClient = new QueryClient();
    queryClient.setQueryData(["privacy-requests", "register"], { items: [] });
    queryClient.setQueryData(["privacy-requests", "unit", UNIT], { items: [] });

    const resolved = await resolveReview(
      queryClient,
      request({}),
      { resolution: "changed", response: "We looked again." },
      client,
    );

    expect(resolved.status).toBe("completed");
    const [sent] = requests;
    expect(sent?.method).toBe("POST");
    expect(new URL(sent?.url ?? "").pathname).toBe(`/v1/business-units/${UNIT}/privacy-requests/r1/resolve`);
    expect(await sent?.json()).toEqual({ resolution: "changed", response: "We looked again." });
    expect(queryClient.getQueryState(["privacy-requests", "register"])?.isInvalidated).toBe(true);
    expect(queryClient.getQueryState(["privacy-requests", "unit", UNIT])?.isInvalidated).toBe(true);
  });
});

describe("isResolvable", () => {
  it("is true only for an open human review or dispute", () => {
    expect(isResolvable(request({ kind: "human_review" }))).toBe(true);
    expect(isResolvable(request({ kind: "dispute" }))).toBe(true);
    expect(isResolvable(request({ kind: "export" }))).toBe(false);
    expect(isResolvable(request({ kind: "erasure" }))).toBe(false);
    expect(isResolvable(request({ status: "completed" }))).toBe(false);
    expect(isResolvable(request({ status: "rejected" }))).toBe(false);
  });
});

describe("candidateFieldErrors", () => {
  it("keeps each error's code at its form field and leaves the others", () => {
    const error = new ApiError({
      type: VALIDATION_FAILED_TYPE,
      title: "Validation failed",
      status: 422,
      errors: [
        { pointer: "/full_name", code: "full_name.invalid_length", message: "Invalid." },
        { pointer: "/phone", code: "phone.invalid_format", message: "Invalid." },
        { pointer: "/country_code", code: "country_code.unknown", message: "Invalid." },
      ],
    });
    expect(candidateFieldErrors(error)).toEqual([
      { field: "full_name", code: "full_name.invalid_length" },
      { field: "phone", code: "phone.invalid_format" },
    ]);
  });

  it("returns nothing for other problems", () => {
    expect(candidateFieldErrors(new ApiError({ type: CONFLICT_TYPE, title: "Conflict", status: 409 }))).toEqual([]);
  });
});

describe("candidate writes", () => {
  const original: Candidate = {
    id: CANDIDATE,
    business_unit_id: UNIT,
    full_name: "Candidate",
    phone: "+12025550123",
    email: null,
    locale: "en-US",
    phone_revision: 0,
    job_preferences: null,
    masked_fields: [],
    created_at: "2026-01-01T00:00:00Z",
    last_activity_at: "2026-01-01T00:00:00Z",
    retention_until: "2027-01-01T00:00:00Z",
    resume: null,
    consents: {
      ai_scoring: { status: "none" },
      interview_recording: { status: "none" },
      talent_pool: { status: "none" },
    },
    privacy_notice: {
      status: "undelivered",
      outcome: "channel_unavailable",
      overdue: true,
      due_at: "2026-01-31T00:00:00Z",
    },
  };
  const edited = { ...original, email: "candidate@example.com" };
  const recorded = { ...original, privacy_notice: { status: "recorded", outcome: "in_person", overdue: false } };
  const writes = [
    {
      name: "identity update",
      result: edited,
      method: "PATCH",
      run: (cache: QueryClient, client: ApiClient) => updateCandidate(cache, original, { email: edited.email }, client),
    },
    {
      name: "notice recording",
      result: recorded,
      method: "POST",
      run: (cache: QueryClient, client: ApiClient) =>
        recordPrivacyNotice(cache, original, { received_via: "in_person", given_on: "2026-02-01" }, client),
    },
  ] as const;

  it.each(writes)("keeps the $name response when a pre-write GET finishes late", async ({ result, method, run }) => {
    const cache = new QueryClient();
    let release!: () => void;
    let started!: () => void;
    const waiting = new Promise<void>((resolve) => {
      started = resolve;
    });
    const delayed = new Promise<void>((resolve) => {
      release = resolve;
    });
    const { client, requests } = recordingClient(async (request) => {
      if (request.method === "GET") {
        started();
        await delayed;
        return json(original);
      }
      return json(result);
    });
    const options = candidateQueryOptions(UNIT, CANDIDATE, client);
    cache.setQueryData(options.queryKey, original);
    const refetch = cache.fetchQuery(options).catch(() => undefined);

    await waiting;
    await run(cache, client);
    release();
    await refetch;
    expect(requests.map((request) => request.method)).toEqual(["GET", method]);
    expect(cache.getQueryData(options.queryKey)).toEqual(result);
  });

  it.each(writes.flatMap((write) => [false, true].map((unknown) => ({ ...write, unknown }))))(
    "refreshes a cold active list after $name (unknown outcome: $unknown)",
    async ({ result, method, run, unknown }) => {
      const cache = new QueryClient();
      const firstList = deferred();
      const releaseList = deferred();
      let listReads = 0;
      const { client } = recordingClient(async (request) => {
        if (request.method === method) {
          return unknown
            ? json({ type: "urn:talvoro:problem:outcome-unknown", status: 503, title: "Outcome unknown" }, 503)
            : json(result);
        }
        if (new URL(request.url).pathname.endsWith(CANDIDATE)) return json(result);
        if (++listReads === 1) {
          firstList.resolve();
          await releaseList.promise;
          return json({ items: [original] });
        }
        return json({ items: [result] });
      });
      const list = candidatesQueryOptions(UNIT, client);
      const observer = new QueryObserver(cache, list);
      const unsubscribe = observer.subscribe(() => {});
      try {
        await firstList.promise;
        expect(observer.getCurrentResult().data).toBeUndefined();
        const write = run(cache, client).catch((error: unknown) => error);
        // The old list read stays in flight until the write has requested a fresh list.
        await expect.poll(() => listReads).toBe(2);
        releaseList.resolve();
        const outcome = await write;
        if (unknown) expect(outcome).toMatchObject({ status: 503 });
        else expect(outcome).toBeUndefined();
        expect(observer.getCurrentResult().data?.items).toEqual([result]);
      } finally {
        releaseList.resolve();
        unsubscribe();
        cache.clear();
      }
    },
  );

  it.each(writes)(
    "requires a fresh detail after navigation cancels $name recovery",
    async ({ result, method, run }) => {
      const cache = new QueryClient({ defaultOptions: { queries: { retry: false } } });
      cache.mount();
      const recoveryStarted = deferred();
      const releaseRecovery = deferred();
      const returnStarted = deferred();
      const releaseReturn = deferred();
      let reads = 0;
      const { client } = recordingClient(async (request) => {
        if (request.method === method) {
          return json({ type: "urn:talvoro:problem:outcome-unknown", title: "Outcome unknown", status: 503 }, 503);
        }
        if (++reads === 1) {
          recoveryStarted.resolve();
          await releaseRecovery.promise;
        } else if (reads <= 3) {
          // The reconnect reads once more after the read that was paused: both fail.
          returnStarted.resolve();
          await releaseReturn.promise;
          return json({ type: "urn:talvoro:problem:service-unavailable", title: "Unavailable", status: 503 }, 503);
        }
        return json(result);
      });
      const options = candidateQueryOptions(UNIT, CANDIDATE, client);
      cache.setQueryData(options.queryKey, original);
      const observer = new QueryObserver(cache, { ...options, staleTime: Infinity });
      const leave = observer.subscribe(() => {});
      const write = run(cache, client).catch((error: unknown) => error);
      let leaveAgain: (() => void) | undefined;
      try {
        await recoveryStarted.promise;
        leave();
        expect(await write).toMatchObject({ status: 503 });
        releaseRecovery.resolve();

        onlineManager.setOnline(false);
        const returning = new QueryObserver(cache, options);
        leaveAgain = returning.subscribe(() => {});
        expect(returning.getCurrentResult()).toMatchObject({
          status: "pending",
          fetchStatus: "paused",
          data: undefined,
        });
        onlineManager.setOnline(true);
        await returnStarted.promise;
        expect(returning.getCurrentResult()).toMatchObject({ status: "pending", data: undefined });

        releaseReturn.resolve();
        await expect.poll(() => [reads, returning.getCurrentResult().fetchStatus]).toEqual([3, "idle"]);
        expect(returning.getCurrentResult().status).toBe("error");
        expect(returning.getCurrentResult().data).toBeUndefined();
        await returning.refetch();
        expect(returning.getCurrentResult().data).toEqual(result);
      } finally {
        releaseRecovery.resolve();
        releaseReturn.resolve();
        leave();
        leaveAgain?.();
        onlineManager.setOnline(true);
        cache.unmount();
        cache.clear();
      }
    },
  );

  it.each(writes)("fails an offline $name at once and reads the candidate after reconnect", async (write) => {
    const cache = new QueryClient();
    cache.mount();
    const { client, requests } = recordingClient((request) => {
      if (request.method !== "GET") throw new TypeError("Failed to fetch");
      return json(write.result);
    });
    const options = candidateQueryOptions(UNIT, CANDIDATE, client);
    cache.setQueryData(options.queryKey, original);
    const reads = () => requests.filter(({ method }) => method === "GET").length;
    onlineManager.setOnline(false);
    try {
      await expect(write.run(cache, client)).rejects.toMatchObject({ status: 0 });
      expect(reads()).toBe(0);

      onlineManager.setOnline(true);
      await expect.poll(() => cache.getQueryData(options.queryKey)).toEqual(write.result);
      expect(reads()).toBe(1);
      expect(requests.filter(({ method }) => method === write.method)).toHaveLength(1);
    } finally {
      onlineManager.setOnline(true);
      cache.unmount();
      cache.clear();
    }
  });

  it.each(writes)("keeps the candidate on screen through a second offline $name", async (write) => {
    const cache = new QueryClient();
    cache.mount();
    const { client, requests } = recordingClient((request) => {
      if (request.method !== "GET") throw new TypeError("Failed to fetch");
      return json(write.result);
    });
    const options = candidateQueryOptions(UNIT, CANDIDATE, client);
    cache.setQueryData(options.queryKey, original);
    const observer = new QueryObserver(cache, { ...options, staleTime: Infinity });
    const leave = observer.subscribe(() => {});
    const reads = () => requests.filter(({ method }) => method === "GET").length;
    onlineManager.setOnline(false);
    try {
      await expect(write.run(cache, client)).rejects.toMatchObject({ status: 0 });
      await expect(write.run(cache, client)).rejects.toMatchObject({ status: 0 });
      // Let the superseded recovery finish before looking at the page's query.
      await new Promise((resolve) => setImmediate(resolve));
      expect(observer.getCurrentResult()).toMatchObject({ status: "success", data: original });

      onlineManager.setOnline(true);
      await expect.poll(() => observer.getCurrentResult().data).toEqual(write.result);
      // The reconnect reads once more after the read that was paused.
      await expect.poll(() => [reads(), observer.getCurrentResult().fetchStatus]).toEqual([2, "idle"]);
    } finally {
      onlineManager.setOnline(true);
      leave();
      cache.unmount();
      cache.clear();
    }
  });

  it.each(writes)("reconciles an unknown $name outcome from a fresh GET", async ({ result, method, run }) => {
    const cache = new QueryClient();
    const error = { type: "urn:talvoro:problem:outcome-unknown", status: 503, title: "Outcome unknown" };
    const { client, requests } = recordingClient((request) =>
      request.method === "GET"
        ? json(result)
        : new Response(JSON.stringify(error), { status: 503, headers: { "Content-Type": "application/problem+json" } }),
    );
    const options = candidateQueryOptions(UNIT, CANDIDATE, client);
    cache.setQueryData(options.queryKey, original);

    await expect(run(cache, client)).rejects.toMatchObject(error);
    expect(requests.map((request) => request.method)).toEqual([method, "GET"]);
    expect(cache.getQueryData(options.queryKey)).toEqual(result);
  });
});

describe("the candidate page's reads", () => {
  it.each([
    ["the candidate", candidateQueryOptions("unit", "candidate")],
    ["the privacy requests", unitPrivacyRequestsQueryOptions("unit")],
    ["the AI evaluations", candidateAiAuditQueryOptions("unit", "candidate")],
    ["the applications", candidateApplicationsQuery("unit", "candidate")],
    ["the jobs", jobsQueryOptions("unit", undefined)],
    ["the code channel", codeChannel],
  ])("marks %s read on reconnect as background, so it keeps no session alive", async (_name, options) => {
    const get = vi.spyOn(apiClient, "GET").mockResolvedValue({ items: [] } as never);
    const client = new QueryClient();
    client.mount();
    const stop = new QueryObserver(client, { ...options, staleTime: 0 } as never).subscribe(() => {});
    await vi.waitFor(() => expect(client.isFetching()).toBe(0));
    onlineManager.setOnline(false);
    onlineManager.setOnline(true);
    await vi.waitFor(() => expect(get).toHaveBeenCalledTimes(2));
    const headers = get.mock.calls.map((call) => (call[1] as { headers?: unknown }).headers);
    expect(headers).toEqual([undefined, { "X-Talvoro-Background": "1" }]);
    stop();
    client.unmount();
    client.clear();
    get.mockRestore();
    onlineManager.setOnline(true);
  });
});

it("a candidate waits for review exactly when a resume of theirs is pending, whatever brought it", () => {
  const candidate = (id: string, pending: number) => ({ id, resume: { pending_review_count: pending } }) as Candidate;
  const waiting = waitingForResumeReview([candidate("a", 0), candidate("b", 1), candidate("c", 3)]);
  expect(waiting.map((item) => item.id)).toEqual(["b", "c"]);
});
