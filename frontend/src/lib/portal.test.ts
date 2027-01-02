import { InfiniteQueryObserver, QueryClient, QueryObserver } from "@tanstack/react-query";

import { describe, expect, it } from "vitest";

import { type ApiClient, ApiError } from "./api-client";
import {
  confirmPortalRequest,
  createReviewRequest,
  currentPortalMe,
  EXPORT_FALLBACK_FILE_NAME,
  endPortalSession,
  eraseMyData,
  exportFileName,
  fetchOlderEvaluations,
  fetchPortalExport,
  fetchPortalRequest,
  isErasureRefused,
  isPortalLinkConsumed,
  isPortalOutcomeUnknown,
  isRecentSignInRequired,
  isRetryablePortalFailure,
  lastPortalMe,
  newIdempotencyKey,
  PORTAL_APPLICATIONS_QUERY_KEY,
  PORTAL_ME_QUERY_KEY,
  PORTAL_SUBMISSIONS_QUERY_KEY,
  type PortalMe,
  PortalSessionReplaced,
  portalEvaluationsQueryKey,
  recordPortalConsent,
  refreshPhoneOverview,
  signOutOfPortal,
} from "./portal";

function problem(type: string, status: number) {
  return new ApiError({ type: `urn:talvoro:problem:${type}`, title: "Problem", status });
}

describe("portal outcomes", () => {
  it("tells a retryable rollback from a spent link and an unknown commit", () => {
    const rollback = problem("service-unavailable", 503);
    const consumed = problem("portal-link-consumed", 503);
    const unknown = problem("outcome-unknown", 503);

    expect(isRetryablePortalFailure(rollback)).toBe(true);
    expect(isRetryablePortalFailure(consumed)).toBe(false);
    expect(isRetryablePortalFailure(unknown)).toBe(false);
    expect(isPortalLinkConsumed(consumed)).toBe(true);
    expect(isPortalLinkConsumed(rollback)).toBe(false);
    expect(isPortalOutcomeUnknown(unknown)).toBe(true);
    expect(isPortalOutcomeUnknown(rollback)).toBe(false);
    expect(isRetryablePortalFailure(new Error("network"))).toBe(false);
  });

  it("makes a new UUID key for every submission", () => {
    const key = newIdempotencyKey();
    expect(key).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/);
    expect(newIdempotencyKey()).not.toBe(key);
  });
});

describe("portal overview and erasure", () => {
  const me = { session_reference: "ref-1" } as PortalMe;

  it("shows an overview only after a read of the current session, and a failed read hides it", () => {
    expect(currentPortalMe({ isError: false, dataUpdatedAt: 99, data: me }, 100)).toBeUndefined();
    expect(currentPortalMe({ isError: false, dataUpdatedAt: 100, data: me }, 100)).toBe(me);
    expect(currentPortalMe({ isError: true, dataUpdatedAt: 200, data: me }, 100)).toBeUndefined();
    expect(currentPortalMe({ isError: false, dataUpdatedAt: 200, data: undefined }, 100)).toBeUndefined();
  });

  it("keeps the overview of this mount through a failed read, never one from before it", () => {
    expect(lastPortalMe({ dataUpdatedAt: 99, data: me }, 100)).toBeUndefined();
    expect(lastPortalMe({ dataUpdatedAt: 100, data: me }, 100)).toBe(me);
    expect(lastPortalMe({ dataUpdatedAt: 200, data: me }, 100)).toBe(me);
    expect(lastPortalMe({ dataUpdatedAt: 200, data: undefined }, 100)).toBeUndefined();
  });

  it("sends the displayed overview's reference with the confirmation", async () => {
    const calls: unknown[] = [];
    const client = {
      POST: async (path: string, init: unknown) => {
        calls.push([path, init]);
        return { request_id: "r", status: "completed" };
      },
    };
    await eraseMyData("ref-1", client as unknown as ApiClient);

    expect(calls).toEqual([["/v1/portal/erasure", { body: { confirm: true, session_reference: "ref-1" } }]]);
  });

  it("tells a definitive refusal from a lost answer", () => {
    expect(isRecentSignInRequired(problem("recent-sign-in-required", 403))).toBe(true);
    expect(isRecentSignInRequired(problem("portal-session-changed", 409))).toBe(false);
    expect(isErasureRefused(problem("recent-sign-in-required", 403))).toBe(true);
    expect(isErasureRefused(problem("internal", 500))).toBe(false);
    expect(isErasureRefused(new Error("network"))).toBe(false);
  });
});

describe("portal request detail", () => {
  const entry = {
    id: "r1",
    business_unit_id: "u1",
    candidate_id: "c1",
    created_at: "2026-01-01T00:00:00Z",
    due_at: "2026-02-01T00:00:00Z",
    kind: "export",
    received_via: "portal",
    status: "open",
    resolution: null,
  };

  it("reads the full entry a link session gets", async () => {
    const client = { GET: async () => entry } as unknown as ApiClient;
    await expect(fetchPortalRequest("r1", undefined, client)).resolves.toEqual(entry);
  });

  it("refuses the status-only projection a phone session reads", async () => {
    const phone = {
      id: "r1",
      created_at: "2026-01-01T00:00:00Z",
      due_at: null,
      kind: "export",
      received_via: "portal",
      status: "open",
    };
    const client = { GET: async () => phone } as unknown as ApiClient;
    await expect(fetchPortalRequest("r1", undefined, client)).rejects.toThrow(
      "This page needs a session opened by an email link.",
    );
  });
});

describe("portal export", () => {
  const document = { format: "talvoro.candidate-export", version: 1 };

  function exportResponse(disposition?: string): Response {
    return new Response(JSON.stringify(document), {
      status: 200,
      headers: { "content-type": "application/json", ...(disposition ? { "content-disposition": disposition } : {}) },
    });
  }

  it("takes a plain file name from the API's Content-Disposition", () => {
    expect(exportFileName('attachment; filename="veytor-candidate-export.json"')).toBe("veytor-candidate-export.json");
    expect(exportFileName("attachment; filename=export_1.json")).toBe("export_1.json");
  });

  it("reduces a path to its last segment, refuses traversal or no name", () => {
    expect(exportFileName('attachment; filename="../../etc/passwd"')).toBe("passwd");
    expect(exportFileName('attachment; filename=".."')).toBeNull();
    expect(exportFileName('attachment; filename=" x.json"')).toBeNull();
    expect(exportFileName("attachment")).toBeNull();
    expect(exportFileName(null)).toBeNull();
  });

  it("sends the displayed session reference as a header and returns the file name from the response", async () => {
    let sent: Request | undefined;
    const file = await fetchPortalExport("ref-shown", undefined, async (request) => {
      sent = request;
      return exportResponse('attachment; filename="named-by-api.json"');
    });
    expect(sent?.headers.get("veytor-portal-session-reference")).toBe("ref-shown");
    expect(new URL(sent?.url ?? "").pathname).toBe("/v1/portal/export");
    expect(file).toEqual({ data: document, fileName: "named-by-api.json" });
  });

  it("falls back to the default name when the response names none", async () => {
    const file = await fetchPortalExport("ref", undefined, async () => exportResponse());
    expect(file.fileName).toBe(EXPORT_FALLBACK_FILE_NAME);
  });
});

it.each(["export", "erasure"] as const)("files %s only as a request for the displayed session", async (kind) => {
  const calls: unknown[] = [];
  const client = {
    POST: async (...args: unknown[]) => {
      calls.push(args);
    },
  } as unknown as ApiClient;
  await createReviewRequest({ kind, session_reference: "displayed" }, "submission", client);
  expect(calls).toEqual([
    [
      "/v1/portal/requests",
      { body: { kind, session_reference: "displayed" }, params: { header: { "Idempotency-Key": "submission" } } },
    ],
  ]);
});

describe("email-link confirmation", () => {
  const id = "c3e14506-00ad-49f9-83eb-8b531730a275";
  const date = "2026-12-20T18:00:00Z";
  const receipt = { request_id: id, status: "scheduled", execute_after: date, notice: "Notice." };
  const data = {
    format: "talvoro.candidate-export",
    version: 1,
    generated_at: date,
    candidate: {
      id,
      business_unit_id: id,
      full_name: "Example",
      locale: "en-US",
      created_at: date,
      last_activity_at: date,
      retention_until: date,
      phone: null,
    },
    controller: { business_unit_name: "Unit", country_code: "US", organization_name: "Example" },
    scorecards: { submissions: [], omitted_stages: [] },
    ai_evaluations: [],
    applications: [],
    consents: [],
    files: [],
    requests: [],
    offers: [],
    offers_status: "complete",
    screenings: [],
    assessments: [],
    application_submissions: [{ reference: "A1B2C3" }],
    import_rows: [{ line: 2 }],
    interviews: [{ job_title: "Engineer", events: [] }],
    recorded_interviews: [],
    spam_clusters: [{ job_title: "Engineer" }],
    resume_parses: [{ status: "awaiting_consent" }],
    inbound_email_receipts: [],
    application_fit_evaluations: [{ score_100: 70 }],
    fit_explanations: [{ downgraded_count: 0 }],
    outreach: {
      sourcing_profile: { headline: "Engineer", skills: ["Rust"] },
      lawful_basis: null,
      privacy_notice_due_at: date,
      privacy_notice_given_at: null,
      privacy_notice_via: null,
      privacy_notice_version: null,
      prospects: [{ job_id: id, job_title: "Engineer", status: "sourced", created_at: date }],
    },
    talent_pool: {
      in_talent_pool: false,
      desired_pay: null,
      desired_contract_types: [],
      rediscovery_suggestions: [],
    },
    status: "partial",
    omitted: [{ section: "application_submissions", count: 1, reason: "confirmed_under_previous_address" }],
  };
  it.each([
    { offers: [], offers_status: "complete", assessments: [] },
    { offers: [], offers_status: "complete", assessments: [{ id, status: "submitted", answers: {} }] },
    { offers: [{ letter: "Offer", terms: {}, sent_at: date }], offers_status: "partial", offers_note: "Some offers." },
  ])("saves an export whose offers are $offers_status", async (offers) => {
    const body = { ...data, ...offers };
    await expect(
      confirmPortalRequest(id, "export", "shown", new AbortController().signal, async () => Response.json(body)),
    ).resolves.toMatchObject({ kind: "export", file: { data: body } });
  });
  it.each(["export", "erasure"] as const)("rejects ambiguous or malformed %s responses", async (kind) => {
    for (const body of [
      null,
      {},
      { ...data, ...receipt },
      { ...data, status: "scheduled" },
      { ...data, assessments: undefined },
      { ...data, assessments: [null] },
      { ...data, requests: [null] },
      { ...data, candidate: {} },
      { ...receipt, execute_after: "invalid" },
      { ...receipt, request_id: "c3e14506-00ad-49f9-83eb-8b531730a276" },
      { ...receipt, erased_at: date },
    ]) {
      await expect(
        confirmPortalRequest(id, kind, "shown", new AbortController().signal, async () => Response.json(body)),
      ).rejects.toThrow("Unexpected portal confirmation");
    }
  });
  it("accepts a completed receipt for this request", async () => {
    const completed = { request_id: id, status: "completed", erased_at: date, notice: "Notice." };
    await expect(
      confirmPortalRequest(id, "erasure", "shown", new AbortController().signal, async () => Response.json(completed)),
    ).resolves.toEqual({ kind: "erasure", receipt: completed });
  });
  it.each(["export", "erasure"] as const)("confirms %s once with the displayed reference", async (kind) => {
    const sent: unknown[] = [];
    const result = await confirmPortalRequest(id, kind, "shown", new AbortController().signal, async (request) => {
      sent.push([request.method, new URL(request.url).pathname, await request.json()]);
      return Response.json(kind === "export" ? data : receipt, {
        headers: { "Content-Disposition": 'attachment; filename="mine.json"' },
      });
    });
    expect(sent).toEqual([
      ["POST", `/v1/portal/requests/${id}/confirm`, { confirm: true, session_reference: "shown" }],
    ]);
    expect(result).toEqual(kind === "export" ? { kind, file: { data, fileName: "mine.json" } } : { kind, receipt });
  });
  it.each(["export", "erasure"] as const)("rejects a mismatched %s outcome", async (kind) => {
    await expect(
      confirmPortalRequest(id, kind, "shown", new AbortController().signal, async () =>
        Response.json(kind === "export" ? receipt : data),
      ),
    ).rejects.toThrow("Unexpected portal confirmation");
  });
  it("discards a successful export after the displayed session ends", async () => {
    const controller = new AbortController();
    await expect(
      confirmPortalRequest(id, "export", "shown", controller.signal, async () => {
        controller.abort();
        return Response.json(data);
      }),
    ).rejects.toMatchObject({ name: "AbortError" });
  });
});

it("replaces an unfinished locale read when a phone write commits", async () => {
  const client = new QueryClient();
  const queryKey = [...PORTAL_ME_QUERY_KEY, "pt-BR"];
  let reads = 0;
  let release!: (value: string) => void;
  const stale = new Promise<string>((resolve) => {
    release = resolve;
  });
  const observer = new QueryObserver(client, {
    queryKey,
    queryFn: () => (++reads === 1 ? stale : Promise.resolve("committed")),
  });
  const unsubscribe = observer.subscribe(() => {});
  try {
    expect(reads).toBe(1);
    await refreshPhoneOverview(client);
    release("stale");
    await stale;
    expect(reads).toBe(2);
    expect(client.getQueryData(queryKey)).toBe("committed");
  } finally {
    unsubscribe();
    client.clear();
  }
});

describe("older AI evaluations", () => {
  const page = { items: [], next_cursor: null };
  const answering = (sessionReference: string) =>
    ({
      GET: async (path: string) =>
        path === "/v1/portal/me" ? { signed_in_with: "phone_code", session_reference: sessionReference } : page,
    }) as unknown as ApiClient;

  it("answers with the page of the session the page shows", async () => {
    await expect(fetchOlderEvaluations("shown", "cursor", undefined, answering("shown"))).resolves.toBe(page);
  });

  it("refuses the page of another session", async () => {
    await expect(fetchOlderEvaluations("shown", "cursor", undefined, answering("other"))).rejects.toBeInstanceOf(
      PortalSessionReplaced,
    );
  });
});

it("drops the applications list at the end of a session, without reading it again", async () => {
  const client = new QueryClient();
  const queryKey = [...PORTAL_APPLICATIONS_QUERY_KEY, "shown"];
  let reads = 0;
  const observer = new QueryObserver(client, { queryKey, queryFn: () => Promise.resolve(++reads) });
  const unsubscribe = observer.subscribe(() => {});
  try {
    await client.refetchQueries({ queryKey });
    const before = reads;
    endPortalSession(client);
    expect(reads).toBe(before);
    expect(client.getQueryData(queryKey)).toBeUndefined();
  } finally {
    unsubscribe();
    client.clear();
  }
});

describe("sign-out with reads in flight", () => {
  /** The older evaluations with one page read and the next one in flight, never answered. */
  async function readingNextPage() {
    const client = new QueryClient();
    const signals: AbortSignal[] = [];
    const observer = new InfiniteQueryObserver(client, {
      queryKey: portalEvaluationsQueryKey("shown", "first"),
      initialPageParam: "first",
      getNextPageParam: (_page: string, pages: string[]) => `after-${pages.length}`,
      queryFn: ({ pageParam, signal }) => {
        signals.push(signal);
        return signals.length === 2 ? new Promise<string>(() => {}) : Promise.resolve(pageParam as string);
      },
      enabled: false,
      retry: false,
    });
    const unsubscribe = observer.subscribe(() => {});
    await observer.fetchNextPage();
    void observer.fetchNextPage();
    const close = () => {
      unsubscribe();
      client.clear();
    };
    return { client, observer, signals, close };
  }

  it("cancels them before it ends the session", async () => {
    const { client, signals, close } = await readingNextPage();
    let cancelled: boolean | undefined;
    const api = {
      DELETE: async () => {
        cancelled = signals[1]?.aborted;
      },
    } as unknown as ApiClient;
    try {
      await signOutOfPortal(client, api);
      expect(cancelled).toBe(true);
      expect(signals).toHaveLength(2);
    } finally {
      close();
    }
  });

  it("reads the next page again when the sign-out fails", async () => {
    const { client, observer, close } = await readingNextPage();
    const api = { DELETE: () => Promise.reject(new Error("offline")) } as unknown as ApiClient;
    try {
      await expect(signOutOfPortal(client, api)).rejects.toThrow("offline");
      await expect.poll(() => observer.getCurrentResult().data?.pages).toEqual(["first", "after-1"]);
    } finally {
      close();
    }
  });
});

it.each([
  ["overview", PORTAL_ME_QUERY_KEY],
  ["applications to confirm", PORTAL_SUBMISSIONS_QUERY_KEY],
])("cancels the %s read before a sign-out, and reads it again when that fails", async (_read, key) => {
  const client = new QueryClient();
  const signals: AbortSignal[] = [];
  const observer = new QueryObserver(client, {
    queryKey: [...key, "shown"],
    queryFn: ({ signal }) => {
      signals.push(signal);
      return signals.length === 1 ? new Promise<string>(() => {}) : Promise.resolve("read again");
    },
    retry: false,
  });
  const unsubscribe = observer.subscribe(() => {});
  let cancelled: boolean | undefined;
  const api = {
    DELETE: () => {
      cancelled = signals[0]?.aborted;
      return Promise.reject(new Error("offline"));
    },
  } as unknown as ApiClient;
  try {
    await expect(signOutOfPortal(client, api)).rejects.toThrow("offline");
    expect(cancelled).toBe(true);
    await expect.poll(() => observer.getCurrentResult().data).toBe("read again");
  } finally {
    unsubscribe();
    client.clear();
  }
});

describe("a consent decision written into the overview", () => {
  const overview = { session_reference: "shown", consents: {} };
  const granted = { status: "active", since: null, expires_at: null, receipt_id: null } as const;
  const loaded = () => {
    const client = new QueryClient();
    client.setQueryData(PORTAL_ME_QUERY_KEY, overview, { updatedAt: 1 });
    return client;
  };

  it("keeps the time of the last read", async () => {
    const client = loaded();
    expect(await recordPortalConsent(client, "shown", "talent_pool", granted)).toBe(true);
    expect(client.getQueryState(PORTAL_ME_QUERY_KEY)).toMatchObject({
      dataUpdatedAt: 1,
      data: { consents: { talent_pool: granted } },
    });
  });

  it("leaves a failed read alone", async () => {
    const client = loaded();
    await client
      .fetchQuery({ queryKey: PORTAL_ME_QUERY_KEY, queryFn: () => Promise.reject(new Error("down")), retry: false })
      .catch(() => {});
    expect(await recordPortalConsent(client, "shown", "talent_pool", granted)).toBe(false);
    expect(client.getQueryState(PORTAL_ME_QUERY_KEY)).toMatchObject({ status: "error", data: overview });
  });

  it("leaves the overview of another session alone", async () => {
    const client = loaded();
    expect(await recordPortalConsent(client, "replaced", "talent_pool", granted)).toBe(false);
    expect(client.getQueryData(PORTAL_ME_QUERY_KEY)).toBe(overview);
  });

  // An overview on screen whose reads are answered by the test, one at a time.
  const observed = () => {
    const client = loaded();
    const answers: ((value: typeof overview) => void)[] = [];
    const observer = new QueryObserver(client, {
      queryKey: PORTAL_ME_QUERY_KEY,
      queryFn: () => new Promise<typeof overview>((resolve) => answers.push(resolve)),
      staleTime: Number.POSITIVE_INFINITY,
    });
    const unsubscribe = observer.subscribe(() => {});
    const close = () => {
      unsubscribe();
      client.clear();
    };
    return { client, answers, close };
  };

  it("is not replaced by a read that was in flight", async () => {
    const { client, answers, close } = observed();
    try {
      void client.refetchQueries({ queryKey: PORTAL_ME_QUERY_KEY });
      expect(await recordPortalConsent(client, "shown", "talent_pool", granted)).toBe(true);
      answers[0]?.(overview);
      // Every microtask of the old answer has run by the next turn of the event loop.
      await new Promise((resolve) => setImmediate(resolve));
      expect(client.getQueryData(PORTAL_ME_QUERY_KEY)).toMatchObject({ consents: { talent_pool: granted } });
    } finally {
      close();
    }
  });

  it("starts the cancelled read again, and only its answer counts as a read", async () => {
    const { client, answers, close } = observed();
    try {
      void client.invalidateQueries({ queryKey: PORTAL_ME_QUERY_KEY });
      await recordPortalConsent(client, "shown", "talent_pool", granted);
      expect(answers).toHaveLength(2);
      expect(client.getQueryState(PORTAL_ME_QUERY_KEY)).toMatchObject({ dataUpdatedAt: 1, fetchStatus: "fetching" });
      answers[1]?.(overview);
      await expect.poll(() => client.getQueryState(PORTAL_ME_QUERY_KEY)?.fetchStatus).toBe("idle");
      expect(client.getQueryState(PORTAL_ME_QUERY_KEY)?.dataUpdatedAt).toBeGreaterThan(1);
    } finally {
      close();
    }
  });

  it("sends no read when none was in flight", async () => {
    const { client, answers, close } = observed();
    try {
      await recordPortalConsent(client, "shown", "talent_pool", granted);
      expect(answers).toHaveLength(0);
    } finally {
      close();
    }
  });
});
