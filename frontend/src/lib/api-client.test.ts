import { describe, expect, expectTypeOf, it, vi } from "vitest";

import {
  type ApiClient,
  ApiError,
  buildUrl,
  createApiClient,
  HTTP_ERROR_TYPE,
  INVALID_RESPONSE_TYPE,
  isApiError,
  NETWORK_ERROR_TYPE,
  type ProblemDetails,
  parseRetryAfter,
} from "./api-client";
import type { components } from "./api-types.gen";

const ORIGIN = "http://app.test";
const SIGN_IN = { organization_slug: "acme", email: "ada@example.com", password: "correct horse battery" };

type Job = { id: string; openings: number };
type JobInput = { title: string; remote?: boolean };
type NoParams = { query?: never; header?: never; path?: never; cookie?: never };
type JsonResponse<T> = { headers: { [name: string]: unknown }; content: { "application/json": T } };
type Problem = {
  headers: { [name: string]: unknown };
  content: { "application/problem+json": components["schemas"]["ProblemDetails"] };
};
type Operation<Params, Responses> = {
  parameters: Params;
  requestBody?: never;
  responses: Responses & { 500: Problem };
};
type WriteOperation<Params, Responses, Body> = {
  parameters: Params;
  requestBody: { content: { "application/json": Body } };
  responses: Responses & { 500: Problem };
};
type JobParams = { query?: never; header?: never; path: { id: string }; cookie?: never };
type Unused = {
  put?: never;
  post?: never;
  delete?: never;
  options?: never;
  head?: never;
  patch?: never;
  trace?: never;
};

/**
 * A stand-in for the generated `paths` with writes and a path parameter, which the real document
 * does not have yet. It is shaped exactly like `openapi-typescript` output, so the client handles
 * it the same way it handles the generated file.
 */
type TestPaths = {
  "/jobs": Omit<Unused, "post"> & {
    parameters: NoParams;
    get: Operation<Omit<NoParams, "query"> & { query?: { page?: number } }, { 200: JsonResponse<Job[]> }>;
    post: WriteOperation<NoParams, { 201: JsonResponse<Job> }, JobInput>;
  };
  "/jobs/{id}": Omit<Unused, "put" | "patch" | "delete"> & {
    parameters: JobParams;
    get: Operation<JobParams, { 200: JsonResponse<Job> }>;
    put: WriteOperation<JobParams, { 200: JsonResponse<Job> }, JobInput>;
    patch: WriteOperation<JobParams, { 200: JsonResponse<Job> }, Partial<JobInput>>;
    delete: Operation<JobParams, { 204: { headers: { [name: string]: unknown }; content?: never } }>;
  };
};

/** A client whose `fetch` records every request and answers with `respond`. */
function clientWith(respond: (request: Request) => Promise<Response> | Response, baseUrl?: string) {
  const requests: Request[] = [];
  const fetch = vi.fn(async (request: Request) => {
    requests.push(request);
    return respond(request);
  });
  const config = { ...(baseUrl === undefined ? {} : { baseUrl }), origin: ORIGIN, fetch };
  return { client: createApiClient(config), jobs: createApiClient<TestPaths>(config), requests };
}

function jsonResponse(body: unknown, init: ResponseInit = {}, type = "application/json"): Response {
  return new Response(JSON.stringify(body), { status: 200, ...init, headers: { "content-type": type } });
}

async function rejection(promise: Promise<unknown>): Promise<unknown> {
  return promise.then(
    () => {
      throw new Error("expected the request to fail");
    },
    (error: unknown) => error,
  );
}

describe("buildUrl", () => {
  it("joins an absolute base URL and a path, with or without a trailing slash", () => {
    for (const base of ["http://api.test/v1", "http://api.test/v1/", "http://api.test/v1//"]) {
      for (const path of ["jobs", "/jobs"]) {
        expect(buildUrl(base, path, ORIGIN), `${base} + ${path}`).toBe("http://api.test/v1/jobs");
      }
    }
  });

  it("joins a host-only base URL", () => {
    expect(buildUrl("http://api.test", "/health", ORIGIN)).toBe("http://api.test/health");
    expect(buildUrl("http://api.test/", "health", ORIGIN)).toBe("http://api.test/health");
  });

  it("resolves a path-only base URL against the app's origin", () => {
    expect(buildUrl("/api", "jobs", ORIGIN)).toBe("http://app.test/api/jobs");
    expect(buildUrl("/api/", "/jobs", ORIGIN)).toBe("http://app.test/api/jobs");
  });

  it("uses the app's own origin when the base URL is unset or empty", () => {
    for (const base of [undefined, "", "  "]) {
      expect(buildUrl(base, "/jobs", ORIGIN), String(base)).toBe("http://app.test/jobs");
    }
  });

  it("keeps the query string of the path", () => {
    expect(buildUrl("http://api.test/v1/", "/jobs?page=2", ORIGIN)).toBe("http://api.test/v1/jobs?page=2");
  });
});

describe("createApiClient", () => {
  it("sends each method to the joined URL, with path and query parameters", async () => {
    const { jobs, requests } = clientWith(() => jsonResponse({}), "http://api.test/v1/");
    const params = { path: { id: "job 1" } };
    await jobs.GET("/jobs", { params: { query: { page: 2 } } });
    await jobs.POST("/jobs", { body: { title: "Engineer" } });
    await jobs.PUT("/jobs/{id}", { params, body: { title: "Engineer" } });
    await jobs.PATCH("/jobs/{id}", { params, body: { remote: true } });
    await jobs.DELETE("/jobs/{id}", { params });
    expect(requests.map(({ method, url }) => `${method} ${url}`)).toEqual([
      "GET http://api.test/v1/jobs?page=2",
      "POST http://api.test/v1/jobs",
      "PUT http://api.test/v1/jobs/job%201",
      "PATCH http://api.test/v1/jobs/job%201",
      "DELETE http://api.test/v1/jobs/job%201",
    ]);
  });

  it("sends requests to the app's own origin, or a path base on it, when no absolute base is set", async () => {
    for (const [base, expected] of [
      [undefined, "http://app.test/readyz"],
      ["", "http://app.test/readyz"],
      ["/api/", "http://app.test/api/readyz"],
    ] as const) {
      const { client, requests } = clientWith(() => jsonResponse({ status: "ready", checks: [] }), base);
      await client.GET("/readyz");
      expect(requests[0]?.url, String(base)).toBe(expected);
    }
  });

  it("falls back to the page origin when no origin is given", async () => {
    const fetch = vi.fn(async (_request: Request) => jsonResponse({ status: "ok" }));
    vi.stubGlobal("location", { origin: "http://page.test" });
    try {
      await createApiClient({ fetch }).GET("/healthz");
    } finally {
      vi.unstubAllGlobals();
    }
    expect(fetch.mock.calls[0]?.[0].url).toBe("http://page.test/healthz");
  });

  it("sends JSON bodies with JSON headers, and no body or content type without one", async () => {
    const { jobs, requests } = clientWith(() => jsonResponse({}));
    await jobs.POST("/jobs", { body: { title: "Engineer", remote: true } });
    await jobs.GET("/jobs", { headers: { "x-request-id": "abc" } });

    const [post, get] = requests as [Request, Request];
    expect(await post.text()).toBe('{"title":"Engineer","remote":true}');
    expect(post.headers.get("content-type")).toBe("application/json");
    expect(post.headers.get("accept")).toBe("application/json, application/problem+json");
    expect(get.body).toBeNull();
    expect(get.headers.has("content-type")).toBe(false);
    expect(get.headers.get("accept")).toBe("application/json, application/problem+json");
    expect(get.headers.get("x-request-id")).toBe("abc");
  });

  it("returns the documented response body", async () => {
    const readiness = { status: "ready", checks: [{ name: "database", status: "pass" }] };
    const { client } = clientWith(() => jsonResponse(readiness));
    const body = await client.GET("/readyz");
    expect(body).toEqual(readiness);
    expect(body.checks[0]?.status).toBe("pass");
  });

  it("returns undefined for an empty response", async () => {
    const { jobs } = clientWith(() => new Response(null, { status: 204 }));
    await expect(jobs.DELETE("/jobs/{id}", { params: { path: { id: "1" } } })).resolves.toBeUndefined();
    const { jobs: emptyOk } = clientWith(() => new Response("", { status: 200 }));
    await expect(emptyOk.GET("/jobs")).resolves.toBeUndefined();
  });

  it("rejects a 2xx body that is not JSON", async () => {
    const { client } = clientWith(
      () => new Response("<html>oops</html>", { status: 200, headers: { "content-type": "text/html" } }),
    );
    const error = await rejection(client.GET("/readyz"));
    expect(error).toBeInstanceOf(ApiError);
    expect(error).toMatchObject({ type: INVALID_RESPONSE_TYPE, status: 200 });
    expect(JSON.stringify({ ...(error as ApiError), message: (error as ApiError).message })).not.toContain("oops");
  });

  it("rejects malformed JSON", async () => {
    const { client } = clientWith(
      () => new Response("{not json", { status: 200, headers: { "content-type": "application/json" } }),
    );
    await expect(client.GET("/readyz")).rejects.toMatchObject({ type: INVALID_RESPONSE_TYPE, status: 200 });
  });

  it("maps a 503 Problem Details from /readyz to a typed ApiError with type, status, and trace_id", async () => {
    const problem: components["schemas"]["ProblemDetails"] = {
      type: "urn:talvoro:problem:not-ready",
      title: "Not Ready",
      status: 503,
      detail: "A dependency is not ready.",
      instance: "/readyz",
      trace_id: "01JZ8Q6W3M4X2Y7V9T5R1N0K8P",
      checks: [
        { name: "database", status: "fail" },
        { name: "migrations", status: "pass" },
      ],
    };
    const { client } = clientWith(() => jsonResponse(problem, { status: 503 }, "application/problem+json"));
    const error = await rejection(client.GET("/readyz"));

    expect(isApiError(error)).toBe(true);
    const apiError = error as ApiError;
    expect(apiError).toMatchObject({
      name: "ApiError",
      type: "urn:talvoro:problem:not-ready",
      title: "Not Ready",
      status: 503,
      detail: problem.detail,
      instance: "/readyz",
      trace_id: problem.trace_id,
      message: "503 Not Ready",
    });
    expect(apiError.message).not.toContain(problem.detail);
  });

  it("drops undocumented members of a Problem Details body", async () => {
    const problem = {
      type: "https://veytor.dev/problems/job-closed",
      title: "Job is closed",
      status: 409,
      detail: "The job stopped accepting applications.",
      internalTrace: "secret stack",
    };
    const { jobs } = clientWith(() => jsonResponse(problem, { status: 409 }, "application/problem+json"));
    const apiError = (await rejection(jobs.POST("/jobs", { body: { title: "Engineer" } }))) as ApiError;
    expect(apiError).toMatchObject({ type: problem.type, title: problem.title, status: 409 });
    expect(Object.values(apiError)).not.toContain(problem.internalTrace);
    expect(apiError.trace_id).toBeUndefined();
  });

  it("exposes the existing submission only on a duplicate assessment conflict with a UUID", async () => {
    const id = "86dd55e9-a7d4-43de-b9f5-efca2b5e884e";
    const type = "urn:talvoro:problem:assessment-already-sent";
    const cases = [
      { status: 409, type, submission_id: id, expected: id },
      { status: 409, type, submission_id: "invalid", expected: undefined },
      { status: 422, type, submission_id: id, expected: undefined },
      { status: 409, type: "urn:talvoro:problem:application-held", submission_id: id, expected: undefined },
    ];
    for (const { status, type, submission_id, expected } of cases) {
      const { jobs } = clientWith(() => jsonResponse({ type, submission_id }, { status }, "application/problem+json"));
      const error = await rejection(jobs.GET("/jobs"));
      expect(isApiError(error) && error.submission_id).toBe(expected);
    }
  });

  it("keeps only validated pipeline conflict IDs for reconciliation", async () => {
    const stage = "10000000-0000-4000-8000-000000000001";
    const application = "10000000-0000-4000-8000-000000000002";
    const problem = {
      type: "urn:talvoro:problem:stage-conflict",
      title: "Stage conflict",
      items: [
        { application_id: application, current_stage_id: stage, revision: 2, name: "Discarded candidate name" },
        { application_id: "Arbitrary text", current_stage_id: stage, revision: 2 },
      ],
    };
    const { jobs } = clientWith(() => jsonResponse(problem, { status: 409 }, "application/problem+json"));
    const error = await rejection(jobs.GET("/jobs"));
    expect(error).toBeInstanceOf(ApiError);
    expect((error as ApiError).pipelineConflict).toEqual({
      items: [{ application_id: application, current_stage_id: stage, revision: 2 }],
    });
  });

  it("keeps the current plan of a changed add, and drops one it cannot read in full", async () => {
    const stage = { id: "0f3e1c9a-1b2c-4d5e-8f90-123456789abc", name: "Applied" };
    const automation = { id: "0f3e1c9a-1b2c-4d5e-8f90-123456789abd", kind: "send_candidate_email", outcome: "runs" };
    const answer = async (automations: unknown[]) => {
      const { jobs } = clientWith(() =>
        jsonResponse(
          {
            type: "urn:talvoro:problem:add-plan-changed",
            title: "Add Plan Changed",
            status: 409,
            add_plan: { plan_token: "next", stage, automations },
          },
          { status: 409 },
          "application/problem+json",
        ),
      );
      return (await rejection(jobs.GET("/jobs"))) as ApiError;
    };
    expect((await answer([automation])).addPlan).toEqual({ plan_token: "next", stage, automations: [automation] });
    expect((await answer([automation, { ...automation, outcome: "later" }])).addPlan).toBeUndefined();
  });

  it("keeps the well-formed field errors of a validation-failed problem, with their codes", async () => {
    const problem = {
      type: "urn:talvoro:problem:validation-failed",
      title: "Validation Failed",
      status: 422,
      detail: "The request has invalid fields.",
      errors: [
        { pointer: "/tax_id", code: "tax_id.invalid_checksum", message: "The check digits do not match." },
        { pointer: "/name", message: "Must not be empty." },
        { pointer: "/currency_code", code: 7, message: "Unknown currency." },
        { pointer: 3, message: "Not a pointer." },
        "not an object",
      ],
    };
    const { jobs } = clientWith(() => jsonResponse(problem, { status: 422 }, "application/problem+json"));
    const apiError = (await rejection(jobs.POST("/jobs", { body: { title: "Engineer" } }))) as ApiError;
    expect(apiError.errors).toEqual([
      { pointer: "/tax_id", code: "tax_id.invalid_checksum", message: "The check digits do not match." },
      { pointer: "/name", message: "Must not be empty." },
      { pointer: "/currency_code", message: "Unknown currency." },
    ]);
  });

  it("has no field errors when the problem has none", async () => {
    const problem = { type: "urn:talvoro:problem:conflict", title: "Conflict", status: 409, detail: "Taken." };
    const { jobs } = clientWith(() => jsonResponse(problem, { status: 409 }, "application/problem+json"));
    const apiError = (await rejection(jobs.POST("/jobs", { body: { title: "Engineer" } }))) as ApiError;
    expect(apiError.errors).toBeUndefined();
  });

  it("accepts a content type with parameters and fills missing Problem Details members", async () => {
    const { client } = clientWith(
      () =>
        new Response(JSON.stringify({ detail: 42, trace_id: 7 }), {
          status: 422,
          statusText: "Unprocessable Content",
          headers: { "content-type": "application/problem+json; charset=utf-8" },
        }),
    );
    const error = (await rejection(client.GET("/readyz"))) as ApiError;
    expect(error).toMatchObject({ type: HTTP_ERROR_TYPE, title: "Unprocessable Content", status: 422 });
    expect(error.detail).toBeUndefined();
    expect(error.instance).toBeUndefined();
    expect(error.trace_id).toBeUndefined();
  });

  it("trusts the HTTP status over the Problem Details status member", async () => {
    const { client } = clientWith(() =>
      jsonResponse(
        { type: "about:blank", title: "Not found", status: 200 },
        { status: 404 },
        "application/problem+json",
      ),
    );
    await expect(client.GET("/readyz")).rejects.toMatchObject({ status: 404, title: "Not found" });
  });

  it("maps a non-JSON error response to a generic ApiError without its body", async () => {
    const { client } = clientWith(
      () =>
        new Response("<h1>Bad Gateway from proxy-17</h1>", {
          status: 502,
          statusText: "Bad Gateway",
          headers: { "content-type": "text/html" },
        }),
    );
    const error = (await rejection(client.GET("/readyz"))) as ApiError;
    expect(error).toBeInstanceOf(ApiError);
    expect(error).toMatchObject({
      type: HTTP_ERROR_TYPE,
      title: "Bad Gateway",
      status: 502,
      message: "502 Bad Gateway",
    });
    expect(error.trace_id).toBeUndefined();
    expect(JSON.stringify({ ...error, message: error.message })).not.toContain("proxy-17");
  });

  it("maps a plain JSON error response (not Problem Details) to a generic ApiError", async () => {
    const { client } = clientWith(() =>
      jsonResponse({ title: "ignored", trace_id: "not-a-problem", secret: "x" }, { status: 500 }),
    );
    const error = (await rejection(client.GET("/readyz"))) as ApiError;
    expect(error).toMatchObject({ type: HTTP_ERROR_TYPE, title: "HTTP 500", status: 500 });
    expect(error.trace_id).toBeUndefined();
  });

  it("maps an unparsable Problem Details body to a generic ApiError", async () => {
    const { client } = clientWith(
      () => new Response("{", { status: 400, headers: { "content-type": "application/problem+json" } }),
    );
    await expect(client.GET("/readyz")).rejects.toMatchObject({ type: HTTP_ERROR_TYPE, status: 400 });
  });

  it("keeps Retry-After in seconds on Problem Details and on other error responses", async () => {
    const problem = { type: "urn:talvoro:problem:rate-limited", title: "Rate Limited", status: 429 };
    const { client } = clientWith(
      () =>
        new Response(JSON.stringify(problem), {
          status: 429,
          headers: { "content-type": "application/problem+json", "retry-after": "120" },
        }),
    );
    expect(await rejection(client.POST("/v1/auth/sessions", { body: SIGN_IN }))).toMatchObject({
      type: problem.type,
      status: 429,
      retryAfterSeconds: 120,
    });

    const plain = clientWith(() => new Response("busy", { status: 503, headers: { "retry-after": "5" } }));
    expect(await rejection(plain.client.GET("/readyz"))).toMatchObject({ status: 503, retryAfterSeconds: 5 });

    const none = clientWith(() => new Response("", { status: 500 }));
    expect(((await rejection(none.client.GET("/readyz"))) as ApiError).retryAfterSeconds).toBeUndefined();
  });

  it("reads Retry-After as seconds or as an HTTP date, and ignores anything else", () => {
    const now = Date.parse("2026-11-30T12:00:00Z");
    expect(parseRetryAfter("0", now)).toBe(0);
    expect(parseRetryAfter(" 900 ", now)).toBe(900);
    expect(parseRetryAfter("Mon, 30 Nov 2026 12:01:30 GMT", now)).toBe(90);
    expect(parseRetryAfter("Mon, 30 Nov 2026 11:00:00 GMT", now)).toBe(0);
    for (const value of [null, "", "-5", "1.5", "soon"]) {
      expect(parseRetryAfter(value, now), String(value)).toBeUndefined();
    }
  });

  it("reports every error response to onError before rejecting, and never a network failure", async () => {
    const seen: ApiError[] = [];
    const problem = { type: "urn:talvoro:problem:unauthenticated", title: "Unauthenticated", status: 401 };
    let respond: () => Promise<Response> = async () =>
      jsonResponse(problem, { status: 401 }, "application/problem+json");
    const client = createApiClient({ origin: ORIGIN, fetch: () => respond(), onError: (error) => seen.push(error) });

    const error = await rejection(client.GET("/v1/me"));
    expect(seen).toEqual([error]);
    expect(seen[0]).toMatchObject({ type: problem.type, status: 401 });

    respond = () => Promise.reject(new TypeError("fetch failed"));
    await rejection(client.GET("/v1/me"));
    respond = async () => jsonResponse({ status: "ok" });
    await client.GET("/healthz");
    expect(seen).toHaveLength(1);
  });

  it("maps a network failure to an ApiError with status 0", async () => {
    const failure = new TypeError("fetch failed");
    const { client } = clientWith(() => Promise.reject(failure));
    const error = (await rejection(client.GET("/readyz"))) as ApiError;
    expect(error).toBeInstanceOf(ApiError);
    expect(error).toMatchObject({ type: NETWORK_ERROR_TYPE, status: 0, message: "Network request failed" });
    expect(error.trace_id).toBeUndefined();
    expect(error.cause).toBe(failure);
  });

  it("passes the abort signal to fetch and rejects with the abort reason, not an ApiError", async () => {
    const controller = new AbortController();
    let sent: () => void = () => undefined;
    const started = new Promise<void>((resolve) => {
      sent = resolve;
    });
    const { client } = clientWith(
      (request) =>
        new Promise<Response>((_resolve, reject) => {
          request.signal.addEventListener("abort", () => reject(request.signal.reason));
          sent();
        }),
    );
    const pending = rejection(client.GET("/readyz", { signal: controller.signal }));
    await started;

    controller.abort();
    const error = await pending;
    expect(error).not.toBeInstanceOf(ApiError);
    expect(error).toBeInstanceOf(DOMException);
    expect((error as DOMException).name).toBe("AbortError");
  });

  it("rejects with a custom abort reason", async () => {
    const controller = new AbortController();
    const reason = new Error("navigated away");
    controller.abort(reason);
    const { client } = clientWith((request) => Promise.reject(request.signal.reason));
    await expect(client.GET("/readyz", { signal: controller.signal })).rejects.toBe(reason);
  });
});

describe("types (AC 3 and AC 4)", () => {
  it("type the client by the generated paths", () => {
    expectTypeOf<Awaited<ReturnType<ApiClient["GET"]>>>().not.toBeAny();
    expectTypeOf<ProblemDetails["trace_id"]>().toEqualTypeOf<components["schemas"]["ProblemDetails"]["trace_id"]>();
    expectTypeOf<ProblemDetails["type"]>().toEqualTypeOf<components["schemas"]["ProblemDetails"]["type"]>();
    expectTypeOf<ApiError["trace_id"]>().toEqualTypeOf<string | undefined>();
  });

  it("reject undocumented paths and methods at compile time (see `typeOnlyChecks`)", () => {
    expect(typeOnlyChecks).toBeTypeOf("function");
  });
});

/**
 * Compiled by `pnpm --dir frontend typecheck`, never called. Each `@ts-expect-error` fails the
 * typecheck if the line below it stops being a type error.
 */
async function typeOnlyChecks(client: ApiClient): Promise<void> {
  const readiness: components["schemas"]["Readiness"] = await client.GET("/readyz");
  const liveness: components["schemas"]["Liveness"] = await client.GET("/healthz", { signal: AbortSignal.abort() });
  void [readiness, liveness];

  // @ts-expect-error An undocumented path is not callable.
  await client.GET("/jobs");
  // @ts-expect-error A documented path with an undocumented method is not callable.
  await client.POST("/readyz");
  // @ts-expect-error The OIDC callback is a browser navigation with redirect responses.
  await client.GET("/v1/auth/sso/callback");
  // @ts-expect-error The body is typed by the document: `/readyz` returns no `uptime`.
  (await client.GET("/readyz")).uptime;
}
