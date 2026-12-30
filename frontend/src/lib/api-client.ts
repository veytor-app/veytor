/**
 * Typed client for the Veytor API (spec section 8; shared core spec section 5.8).
 *
 * - Paths, parameters, request bodies, and response bodies are typed by `api-types.gen.ts`, which
 *   `pnpm --dir frontend generate:api` generates from `openapi/openapi.json`. Calling a path or
 *   method the document does not list fails `typecheck`. `openapi-fetch` builds the requests.
 * - Request and response bodies are JSON. A successful call resolves with the response body.
 * - Non-2xx responses become an `ApiError`. RFC 7807 Problem Details (`application/problem+json`)
 *   keep their `type`, `title`, `status`, `detail`, `instance`, and `trace_id`, and a
 *   `validation-failed` problem keeps its field `errors` (pointer, stable `code`, `en-US` message),
 *   so forms can show a message translated from the `code`. Any other error response and any
 *   network failure gets a generic `type`. The raw response body is never kept.
 * - An error response's `Retry-After` header, in seconds or as an HTTP date, becomes
 *   `ApiError.retryAfterSeconds`.
 * - An aborted request rejects with the signal's abort reason, so callers (and React Query) can
 *   tell a cancellation from a failure.
 * - `onError` hears about every error response before the call rejects; the app uses it to notice
 *   an expired session on any call (`session.ts`).
 * - The client never logs request or response bodies, tokens, or personal data.
 */
import createClient, { type FetchResponse, type MaybeOptionalInit } from "openapi-fetch";

import type { components, paths } from "./api-types.gen";

/** RFC 7807: "about:blank" means the problem has no meaning beyond its HTTP status. */
export const HTTP_ERROR_TYPE = "about:blank";
/** The request never got an HTTP response (DNS, TLS, refused connection, CORS). */
export const NETWORK_ERROR_TYPE = "urn:talvoro:problem:network";
/** A 2xx response whose body is not valid JSON. */
export const INVALID_RESPONSE_TYPE = "urn:talvoro:problem:invalid-response";

/** The generated RFC 7807 Problem Details schema (`components.schemas.ProblemDetails`). */
type GeneratedProblemDetails = components["schemas"]["ProblemDetails"];
type SchedulingState = components["schemas"]["SchedulingState"];

/** One invalid field of a `validation-failed` problem (`components.schemas.FieldError`). */
export type FieldError = components["schemas"]["FieldError"];

/**
 * The Problem Details members an `ApiError` keeps, typed by the generated schema. `detail`,
 * `instance`, `trace_id`, and `errors` are optional because a network failure or a response that
 * is not Problem Details has none of them. `status` is the HTTP status, or 0 when no response
 * arrived. Recognized, validated candidate and pipeline conflict members are retained.
 */
export type ProblemDetails = Pick<GeneratedProblemDetails, "type" | "title" | "status"> &
  Partial<Pick<GeneratedProblemDetails, "detail" | "instance" | "trace_id" | "errors" | "conflicts">> & {
    /** The stable reason inside one problem type, such as `password-required` on a `403 forbidden`. */
    code?: string;
  };

type PipelineConflict = Pick<
  components["schemas"]["PipelineMoveConflict"] &
    components["schemas"]["BulkPipelineMoveConflict"] &
    components["schemas"]["PipelineIntakeConflict"],
  "current_stage_id" | "items" | "application_id"
>;

/** One entry of the `interviewers` member of a `calendar-not-connected` problem. */
export type IneligibleInterviewer = { user: { id: string; display_name: string }; eligibility: string };

function ineligibleInterviewers(value: unknown): IneligibleInterviewer[] | undefined {
  if (!Array.isArray(value)) return undefined;
  return value.flatMap((entry) => {
    const { user, eligibility } = (entry ?? {}) as { user?: Record<string, unknown>; eligibility?: unknown };
    return typeof user?.id === "string" && typeof user.display_name === "string" && typeof eligibility === "string"
      ? [{ user: { id: user.id, display_name: user.display_name }, eligibility }]
      : [];
  });
}

type AddPlan = components["schemas"]["AddPlan"];

export class ApiError extends Error implements ProblemDetails {
  override readonly name = "ApiError";
  readonly type: string;
  readonly title: string;
  readonly status: number;
  readonly detail?: string;
  readonly instance?: string;
  /** The API's request ID (`x-request-id`), for support. Only on Problem Details responses. */
  readonly trace_id?: string;
  /** The invalid fields of a `validation-failed` problem, each with its JSON Pointer and `code`. */
  readonly errors?: FieldError[];
  readonly conflicts?: GeneratedProblemDetails["conflicts"];
  readonly code?: string;
  /** The batch that is committing, on `import-in-progress`. */
  readonly importId?: string;
  /** The existing submission on a duplicate assessment invitation. */
  readonly submission_id?: string;
  /** How long to wait before trying again, from the response's `Retry-After` header. */
  readonly retryAfterSeconds?: number;

  readonly pipelineConflict?: PipelineConflict;
  /** The applications a `409 stage-conflict` or `offer-live` refused, however many there are. */
  readonly refusedApplications?: string[];
  /** A stale selection can also contain applications held by live offers. */
  readonly refusalReasons?: { stale: string[]; offers: string[] };

  /** The booking page's current state, on the `409`s that carry it. */
  readonly scheduling?: SchedulingState;

  /** Why nobody can be booked, on a `calendar-not-connected` refusal. */
  readonly interviewers?: IneligibleInterviewer[];

  /** The current plan of a `409 add-plan-changed`, to confirm again. */
  readonly addPlan?: AddPlan;

  constructor(
    problem: ProblemDetails,
    options?: {
      cause?: unknown;
      retryAfterSeconds?: number;
      pipelineConflict?: PipelineConflict;
      refusedApplications?: string[] | undefined;
      refusalReasons?: ApiError["refusalReasons"];
      interviewers?: IneligibleInterviewer[] | undefined;
      scheduling?: SchedulingState;
      addPlan?: AddPlan;
      importId?: string;
      submission_id?: string;
    },
  ) {
    // The message carries the status and title only, never a body or a URL with query data.
    super(problem.status > 0 ? `${problem.status} ${problem.title}` : problem.title, options);
    this.type = problem.type;
    this.title = problem.title;
    this.status = problem.status;
    if (problem.detail !== undefined) {
      this.detail = problem.detail;
    }
    if (problem.instance !== undefined) {
      this.instance = problem.instance;
    }
    if (problem.trace_id !== undefined) {
      this.trace_id = problem.trace_id;
    }
    if (problem.errors !== undefined) {
      this.errors = problem.errors;
    }
    if (problem.conflicts !== undefined) {
      this.conflicts = problem.conflicts;
    }
    if (problem.code !== undefined) {
      this.code = problem.code;
    }
    if (options?.pipelineConflict) this.pipelineConflict = options.pipelineConflict;
    if (options?.submission_id) this.submission_id = options.submission_id;
    if (options?.importId) this.importId = options.importId;
    if (options?.refusedApplications) this.refusedApplications = options.refusedApplications;
    if (options?.refusalReasons) this.refusalReasons = options.refusalReasons;
    if (options?.interviewers) this.interviewers = options.interviewers;
    if (options?.scheduling) this.scheduling = options.scheduling;
    if (options?.addPlan) this.addPlan = options.addPlan;
    if (options?.retryAfterSeconds !== undefined) {
      this.retryAfterSeconds = options.retryAfterSeconds;
    }
  }
}

export function isApiError(error: unknown): error is ApiError {
  return error instanceof ApiError;
}

/**
 * Whether a write may have been stored although it failed here: its answer was lost or unreadable.
 * A `408` can follow a stored write, so it counts too. Another refusal, `503 service-unavailable`
 * included, says that nothing was stored.
 */
export function isWriteOutcomeUnknown(error: unknown): boolean {
  return (
    isApiError(error) &&
    (error.type === INVALID_RESPONSE_TYPE ||
      error.status === 0 ||
      error.status === 408 ||
      (error.status >= 500 && error.type !== "urn:talvoro:problem:service-unavailable"))
  );
}

type HttpMethod = "get" | "put" | "post" | "delete" | "options" | "head" | "patch" | "trace";
type MediaType = `${string}/${string}`;

/** A generated `paths` interface, or a test's stand-in for one. */
type PathsObject = object;

/** The documented endpoints with a successful fetch response for this method. */
type PathsWithMethod<Paths, Method extends HttpMethod> = {
  [Path in keyof Paths]: Paths[Path] extends Record<Method, { responses: infer Responses }>
    ? Extract<`${Extract<keyof Responses, string | number>}`, `2${string}`> extends never
      ? never
      : Path
    : never;
}[keyof Paths];

/** Required when the operation has required parameters or a required body, optional otherwise. */
type InitParam<Init> = undefined extends Init ? [init?: Init] : [init: Init];

/** The body of the operation's documented 2xx responses (`undefined` when it has none). */
type SuccessBody<Operation extends Record<string | number, unknown>, Init> = Extract<
  FetchResponse<Operation, Init, MediaType>,
  { error?: never }
>["data"];

/**
 * One HTTP method of the client: `url` is a documented path template, `init` carries its
 * `params` (`path`, `query`, `header`), its `body`, and optional `headers` and `signal`.
 */
type ApiMethod<Paths extends PathsObject, Method extends HttpMethod> = <
  Path extends PathsWithMethod<Paths, Method>,
  Init extends MaybeOptionalInit<Paths[Path], Method & keyof Paths[Path]>,
>(
  url: Path,
  ...init: InitParam<Init>
) => Promise<
  Paths[Path] extends Record<Method, infer Operation extends Record<string | number, unknown>>
    ? SuccessBody<Operation, Init>
    : never
>;

/** `Paths` defaults to the generated `paths`; tests may pass a document of their own. */
export type ApiClient<Paths extends PathsObject = paths> = {
  GET: ApiMethod<Paths, "get">;
  POST: ApiMethod<Paths, "post">;
  PUT: ApiMethod<Paths, "put">;
  PATCH: ApiMethod<Paths, "patch">;
  DELETE: ApiMethod<Paths, "delete">;
};

type FetchFunction = (request: Request) => Promise<Response>;

export type ApiClientConfig = {
  /** `VITE_API_BASE_URL`: absolute, or a path on the app's origin. Empty or unset means the origin. */
  baseUrl?: string;
  /** The origin relative base URLs resolve against. Defaults to the page's origin. */
  origin?: string;
  fetch?: FetchFunction;
  /** Called with every error response's `ApiError` before the call rejects. Never with network failures or aborts. */
  onError?: (error: ApiError) => void;
};

/**
 * Joins the base URL and a request path with exactly one `/` between them, whether or not the
 * base ends with `/` or the path starts with one, then resolves the result against `origin`.
 */
export function buildUrl(baseUrl: string | undefined, path: string, origin: string): string {
  const base = (baseUrl ?? "").trim().replace(/\/+$/, "");
  const relative = path.replace(/^\/+/, "");
  return new URL(`${base}/${relative}`, origin).toString();
}

const JSON_TYPE = /^application\/(?:[\w.+-]+\+)?json\b/i;
const PROBLEM_TYPE = /^application\/problem\+json\b/i;

function contentType(response: Response): string {
  return response.headers.get("content-type") ?? "";
}

function optionalString(value: unknown): string | undefined {
  return typeof value === "string" ? value : undefined;
}

function statusTitle(response: Response): string {
  return response.statusText.trim() || `HTTP ${response.status}`;
}

/**
 * RFC 9110 section 10.2.3: `Retry-After` is a number of seconds or an HTTP date. A date in the past
 * means 0; anything else unreadable means no hint.
 */
export function parseRetryAfter(value: string | null, now: number = Date.now()): number | undefined {
  const text = value?.trim() ?? "";
  if (/^\d+$/.test(text)) {
    return Number(text);
  }
  // An HTTP date always names its weekday and month; a bare number such as "-5" is not a date.
  const date = /[a-z]/i.test(text) ? Date.parse(text) : Number.NaN;
  return Number.isNaN(date) ? undefined : Math.max(0, Math.ceil((date - now) / 1000));
}

/**
 * The well-formed items of a Problem Details `errors` array: a string `pointer` and `message`, and
 * a string `code` when there is one. The members that locate a refused part of a text (`start`,
 * `end`, `rule_id`, `key_kind`) are kept when well-formed. Anything else in an item is dropped.
 */
function fieldErrors(value: unknown): FieldError[] | undefined {
  if (!Array.isArray(value)) {
    return undefined;
  }
  return value.flatMap((item: unknown): FieldError[] => {
    if (!item || typeof item !== "object") {
      return [];
    }
    const { pointer, message, code, start, end, rule_id, key_kind } = item as Record<string, unknown>;
    if (typeof pointer !== "string" || typeof message !== "string") {
      return [];
    }
    return [
      {
        pointer,
        message,
        ...(typeof code === "string" ? { code } : {}),
        ...(isOffset(start) && isOffset(end) && start <= end ? { start, end } : {}),
        ...(typeof rule_id === "string" ? { rule_id } : {}),
        ...(isKeyKind(key_kind) ? { key_kind } : {}),
      },
    ];
  });
}

function isOffset(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function isKeyKind(value: unknown): value is NonNullable<FieldError["key_kind"]> {
  return value === "email" || value === "phone" || value === "tax_id" || value === "linkedin_url";
}

function conflictId(value: unknown): string | undefined {
  return typeof value === "string" && /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(value) ? value : undefined;
}

function readPipelineConflict(status: number, body: Record<string, unknown>): PipelineConflict | undefined {
  if (status !== 409) return;
  if (body.type === "urn:talvoro:problem:application-exists") {
    const application_id = conflictId(body.application_id);
    return application_id ? { application_id } : undefined;
  }
  if (body.type !== "urn:talvoro:problem:stage-conflict") return;
  const current_stage_id = conflictId(body.current_stage_id);
  if (current_stage_id) return { current_stage_id };
  if (Array.isArray(body.items) && body.items.length <= 100) {
    const items = body.items.flatMap((item: unknown) => {
      if (!item || typeof item !== "object") return [];
      const entry = item as Record<string, unknown>;
      const application_id = conflictId(entry.application_id);
      const current_stage_id = conflictId(entry.current_stage_id);
      const { revision } = entry;
      return application_id && current_stage_id && typeof revision === "number"
        ? [{ application_id, current_stage_id, revision }]
        : [];
    });
    if (items.length) return { items };
  }
}

function refusedIds(refused: unknown): string[] | undefined {
  if (!Array.isArray(refused)) return;
  return refused.flatMap((item: unknown) => {
    const id = conflictId((item as { application_id?: unknown } | null)?.application_id);
    return id ? [id] : [];
  });
}

function readRefusals(status: number, body: Record<string, unknown>) {
  if (status !== 409) return;
  const stageConflict = body.type === "urn:talvoro:problem:stage-conflict";
  if (!stageConflict && body.type !== "urn:talvoro:problem:offer-live") return;
  const stale = stageConflict ? refusedIds(body.items) : undefined;
  const offers = refusedIds(body.offers);
  return {
    // Keep the primary problem's list for callers that handle a single reason.
    refusedApplications: stageConflict ? stale : offers,
    refusalReasons: { stale: stale ?? [], offers: offers ?? [] },
  };
}

const SCHEDULING_STATE_PROBLEMS = [
  "urn:talvoro:problem:booking-changed",
  "urn:talvoro:problem:reminder-destination-changed",
];

function readSchedulingState(status: number, body: Record<string, unknown>): SchedulingState | undefined {
  if (status !== 409 || !SCHEDULING_STATE_PROBLEMS.includes(body.type as string)) return;
  const state = body.scheduling as Partial<SchedulingState> | null | undefined;
  // Enough to tell a state from anything else; a partial one is read again from the API.
  return state && typeof state.status === "string" && state.interview && Array.isArray(state.reminder_channels)
    ? (state as SchedulingState)
    : undefined;
}

function readAddPlan(status: number, body: Record<string, unknown>): AddPlan | undefined {
  if (status !== 409 || body.type !== "urn:talvoro:problem:add-plan-changed") return;
  const plan = body.add_plan as Record<string, unknown> | null | undefined;
  const stage = plan?.stage as Record<string, unknown> | null | undefined;
  const id = conflictId(stage?.id);
  if (!plan || typeof plan.plan_token !== "string" || !id || typeof stage?.name !== "string") return;
  if (!Array.isArray(plan.automations)) return;
  const automations = plan.automations.flatMap((item: unknown): AddPlan["automations"] => {
    const { id, kind, outcome } = (item ?? {}) as Record<string, unknown>;
    return conflictId(id) &&
      (kind === "send_candidate_email" || kind === "notify_users") &&
      (outcome === "runs" || outcome === "unavailable_no_email")
      ? [{ id: id as string, kind, outcome }]
      : [];
  });
  // A plan with an unreadable line would confirm something the user did not see.
  if (automations.length !== plan.automations.length) return;
  return { plan_token: plan.plan_token, stage: { id, name: stage.name }, automations };
}

function candidateConflicts(value: unknown): GeneratedProblemDetails["conflicts"] {
  if (!Array.isArray(value)) {
    return undefined;
  }
  return value.flatMap((item: unknown) => {
    if (!item || typeof item !== "object") {
      return [];
    }
    const { key, candidate_id } = item as Record<string, unknown>;
    return typeof key === "string" && typeof candidate_id === "string" && candidate_id.length > 0
      ? [{ key, candidate_id }]
      : [];
  });
}

/** Reads the documented Problem Details members of an error response. Anything else in the body is ignored. */
async function toApiError(response: Response): Promise<ApiError> {
  const generic: ProblemDetails = { type: HTTP_ERROR_TYPE, title: statusTitle(response), status: response.status };
  const retryAfterSeconds = parseRetryAfter(response.headers.get("retry-after"));
  const options = retryAfterSeconds === undefined ? undefined : { retryAfterSeconds };
  if (!PROBLEM_TYPE.test(contentType(response))) {
    return new ApiError(generic, options);
  }
  let body: unknown;
  try {
    body = await response.json();
  } catch {
    return new ApiError(generic, options);
  }
  if (!body || typeof body !== "object" || Array.isArray(body)) {
    return new ApiError(generic, options);
  }
  const problem = body as Record<string, unknown>;
  const detail = optionalString(problem.detail);
  const instance = optionalString(problem.instance);
  const traceId = optionalString(problem.trace_id);
  const errors = fieldErrors(problem.errors);
  const code = optionalString(problem.code);
  const pipelineConflict = readPipelineConflict(response.status, problem);
  const importId =
    problem.type === "urn:talvoro:problem:import-in-progress" ? conflictId(problem.import_id) : undefined;
  const submissionId =
    response.status === 409 && problem.type === "urn:talvoro:problem:assessment-already-sent"
      ? conflictId(problem.submission_id)
      : undefined;
  const conflicts = candidateConflicts(problem.conflicts);
  const interviewers = ineligibleInterviewers(problem.interviewers);
  const scheduling = readSchedulingState(response.status, problem);
  const addPlan = readAddPlan(response.status, problem);
  const refusals = readRefusals(response.status, problem);
  return new ApiError(
    {
      type: optionalString(problem.type) || HTTP_ERROR_TYPE,
      title: optionalString(problem.title) || generic.title,
      // RFC 7807 section 3.1: the status member is advisory; the HTTP status is authoritative.
      status: response.status,
      ...(detail === undefined ? {} : { detail }),
      ...(instance === undefined ? {} : { instance }),
      ...(traceId === undefined ? {} : { trace_id: traceId }),
      ...(errors === undefined ? {} : { errors }),
      ...(conflicts === undefined ? {} : { conflicts }),
      ...(code === undefined ? {} : { code }),
    },
    {
      ...options,
      interviewers,
      ...(pipelineConflict ? { pipelineConflict } : {}),
      ...refusals,
      ...(scheduling ? { scheduling } : {}),
      ...(addPlan ? { addPlan } : {}),
      ...(submissionId ? { submission_id: submissionId } : {}),
      ...(importId ? { importId } : {}),
    },
  );
}

/** Checks a 2xx body: empty, or valid JSON with a JSON content type. Never keeps a rejected body. */
async function checkedBody(response: Response, signal: AbortSignal): Promise<Response> {
  let text: string;
  try {
    text = await response.text();
  } catch (error) {
    if (isAbort(error, signal)) {
      throw signal.reason ?? error;
    }
    // The connection failed while the body of a started 2xx response was read: the server may
    // have committed the write, so the caller sees the same failure as for a lost request.
    throw new ApiError({ type: NETWORK_ERROR_TYPE, title: "Network request failed", status: 0 }, { cause: error });
  }
  if (text.trim() === "") {
    // `openapi-fetch` resolves a 204 with `undefined`, which is what an empty body means here.
    return new Response(null, { status: 204 });
  }
  if (!JSON_TYPE.test(contentType(response))) {
    throw new ApiError({ type: INVALID_RESPONSE_TYPE, title: "Unexpected response type", status: response.status });
  }
  try {
    JSON.parse(text);
  } catch (cause) {
    throw new ApiError(
      { type: INVALID_RESPONSE_TYPE, title: "Invalid JSON response", status: response.status },
      { cause },
    );
  }
  return new Response(text, { status: response.status, headers: { "content-type": "application/json" } });
}

function isAbort(error: unknown, signal: AbortSignal): boolean {
  return signal.aborted || (error instanceof DOMException && error.name === "AbortError");
}

function defaultOrigin(): string {
  return globalThis.location?.origin ?? "http://localhost";
}

type RawInit = Record<string, unknown> | undefined;
type SendMethod = (url: string, init?: RawInit) => Promise<{ data?: unknown }>;
type DataMethod = (url: string, init?: RawInit) => Promise<unknown>;

export function createApiClient<Paths extends PathsObject = paths>(config: ApiClientConfig = {}): ApiClient<Paths> {
  const doFetch: FetchFunction = config.fetch ?? ((request) => globalThis.fetch(request));

  /** Sends the request and turns every outcome other than a usable 2xx into a rejection. */
  async function transport(request: Request): Promise<Response> {
    let response: Response;
    try {
      response = await doFetch(request);
    } catch (error) {
      if (isAbort(error, request.signal)) {
        throw request.signal.reason ?? error;
      }
      throw new ApiError({ type: NETWORK_ERROR_TYPE, title: "Network request failed", status: 0 }, { cause: error });
    }
    if (!response.ok) {
      const error = await toApiError(response);
      config.onError?.(error);
      throw error;
    }
    return checkedBody(response, request.signal);
  }

  const client = createClient<Record<string, Record<HttpMethod, object>>>({
    fetch: transport,
    headers: { accept: "application/json, application/problem+json" },
  });

  /**
   * `transport` rejects every failure, so `openapi-fetch` only ever resolves with `data`. The base
   * URL is resolved per request, because the page origin is only known in the browser.
   */
  function method(send: SendMethod): DataMethod {
    return async (url, init) => {
      const baseUrl = buildUrl(config.baseUrl, "", config.origin ?? defaultOrigin()).replace(/\/+$/, "");
      const { data } = await send(url, { ...init, baseUrl });
      return data;
    };
  }

  // The typed signatures above describe exactly what `method` does for the paths of `Paths`.
  return {
    GET: method(client.GET as unknown as SendMethod),
    POST: method(client.POST as unknown as SendMethod),
    PUT: method(client.PUT as unknown as SendMethod),
    PATCH: method(client.PATCH as unknown as SendMethod),
    DELETE: method(client.DELETE as unknown as SendMethod),
  } as unknown as ApiClient<Paths>;
}

type ApiErrorListener = (error: ApiError) => void;

const apiErrorListeners = new Set<ApiErrorListener>();

/** Subscribes to every error response of the app's client (`apiClient`). Returns the unsubscribe function. */
export function onApiError(listener: ApiErrorListener): () => void {
  apiErrorListeners.add(listener);
  return () => {
    apiErrorListeners.delete(listener);
  };
}

/** The app's client, pointed at `VITE_API_BASE_URL` or, when it is unset, the app's own origin. */
export const apiClient = createApiClient({
  baseUrl: import.meta.env.VITE_API_BASE_URL,
  onError: notifyApiError,
});

/** Tells the subscribers of `onApiError` about an error answer of a request made outside `apiClient`. */
export function notifyApiError(error: ApiError): void {
  for (const listener of apiErrorListeners) {
    listener(error);
  }
}
