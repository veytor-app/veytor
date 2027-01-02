/**
 * The candidate privacy portal's API calls (consent, privacy, and AI audit spec §7.3, §7.4, §9 S4).
 *
 * - The portal session is the `__Host-veytor_portal` cookie, separate from the staff session. The
 *   portal uses a client of its own, which does not report errors to the staff session watcher
 *   (`watchSessionExpiry`): a portal `401` never ends a staff session open in the same browser.
 * - The magic link's token travels only in a request body (`link-token.ts`).
 * - `POST /v1/portal/links` answers the same `202` whatever the account (decision B1), so the page
 *   shows the same confirmation whatever happens and this call never rejects.
 */
import { type QueryClient, queryOptions } from "@tanstack/react-query";

import { z } from "zod";

import { type ApiClient, type ApiError, createApiClient, isApiError } from "./api-client";
import type { components } from "./api-types.gen";
import { clearPortalSessionRecord, recordPortalSession } from "./portal-session";
import { bindToIdentity } from "./session";

export type ApiPortalMe = components["schemas"]["PortalMe"];
type ApiPortalPrivacyRequest = components["schemas"]["PortalPrivacyRequest"];
/** A privacy request as an email-link session reads it: it always carries its deadline. */
export type PortalPrivacyRequest = Omit<ApiPortalPrivacyRequest, "due_at"> & { due_at: string };
/**
 * The overview of an email-link session. A phone session reads less (no candidate on an
 * unenrolled phone, no AI evaluations, no retention date, no deadlines); the email-only
 * pages require the narrower shape returned by `linkSession`.
 */
export type PortalMe = Omit<ApiPortalMe, "candidate" | "ai_evaluations" | "profile" | "requests"> & {
  candidate: NonNullable<ApiPortalMe["candidate"]>;
  ai_evaluations: NonNullable<ApiPortalMe["ai_evaluations"]>;
  profile: Omit<ApiPortalMe["profile"], "retention_until"> & { retention_until: string };
  requests: PortalPrivacyRequest[];
};

/** Narrows an overview to an email-link session, for email-only pages. */
export function linkSession(me: ApiPortalMe): PortalMe {
  const { candidate, ai_evaluations: evaluations, profile } = me;
  if (me.signed_in_with !== "email_link" || !candidate || !evaluations || !profile.retention_until) {
    throw new Error("This page needs a session opened by an email link.");
  }
  return {
    ...me,
    candidate,
    ai_evaluations: evaluations,
    profile: { ...profile, retention_until: profile.retention_until },
    requests: me.requests.map((request) => {
      if (request.due_at == null) {
        throw new Error("This page needs a session opened by an email link.");
      }
      return { ...request, due_at: request.due_at };
    }),
  };
}
export type PortalNotice = components["schemas"]["NoticeBody"];
export type ConsentPurpose = components["schemas"]["PurposeBody"];
export type PortalConsentState = components["schemas"]["PortalConsentState"];
export type ConsentStatus = components["schemas"]["ConsentStatusBody"];
export type ConsentDecisionAction = components["schemas"]["ConsentDecisionAction"];
export type ConsentDecisionResult = components["schemas"]["ConsentDecisionResult"];
export type ConsentReceipt = components["schemas"]["ConsentReceipt"];
export type PortalAiEvaluation = components["schemas"]["PortalAiEvaluation"];
export type ErasureReceipt = components["schemas"]["ErasureBody"];
type ApiPortalRequestDetail = components["schemas"]["PortalRequestDetail"];
type ApiRequestEntry = components["schemas"]["RequestEntry"];
/**
 * A request as an email-link session reads it: the full entry with its deadline, its message and
 * the staff answer. A phone session reads its status only; its pages come with the phone sign-in
 * screens, so this portal shows only link sessions (`linkRequest`).
 */
export type PortalRequestDetail = ApiRequestEntry & { response?: string | null };

/** Narrows a request detail to an email-link session, for email-only pages. */
export function linkRequest(detail: ApiPortalRequestDetail): PortalRequestDetail {
  if (!("business_unit_id" in detail)) {
    throw new Error("This page needs a session opened by an email link.");
  }
  return detail;
}
export type PortalRequestEntry = components["schemas"]["RequestEntry"];
export type ReviewKind = components["schemas"]["ReviewKind"];
export type CreateReviewRequest = components["schemas"]["CreateReviewRequest"];

/** The kinds of request a candidate files in the portal (spec §7.5), in the order the form offers them. */
export const REVIEW_KINDS = ["human_review", "dispute"] as const satisfies readonly ReviewKind[];

/** A review request's message: 1 to 2,000 characters (spec §5.6). */
export const REVIEW_MESSAGE_MAX = 2000;
export type CandidateExport = components["schemas"]["CandidateExport"];

/** The consent purposes, in the order the portal shows them (spec §6.1). */
export const CONSENT_PURPOSES = [
  "ai_scoring",
  "interview_recording",
  "talent_pool",
] as const satisfies readonly ConsentPurpose[];

/** A magic link that is unknown, expired, or already used: one type for all three (spec §4). */
export const INVALID_TOKEN_TYPE = "urn:talvoro:problem:invalid-token";
/** A sign-in for a candidate whose data was erased (spec §4). */
export const CANDIDATE_ANONYMIZED_TYPE = "urn:talvoro:problem:candidate-anonymized";
/**
 * The link was spent, but sign-in could not finish (a `503`). The link will not work again: the
 * candidate asks for a new one.
 */
export const PORTAL_LINK_CONSUMED_TYPE = "urn:talvoro:problem:portal-link-consumed";
/** A known rollback (a `503`): nothing was done and the same request can be sent again. */
export const SERVICE_UNAVAILABLE_TYPE = "urn:talvoro:problem:service-unavailable";
/**
 * A privacy write lost its connection while saving (a `503`): it may have been made. The same
 * submission is sent again only with its `Idempotency-Key`, which stores it once.
 */
export const OUTCOME_UNKNOWN_TYPE = "urn:talvoro:problem:outcome-unknown";
/** A protected action names a different session from the authenticated one (spec §7.3). */
export const PORTAL_SESSION_CHANGED_TYPE = "urn:talvoro:problem:portal-session-changed";
/** A grant that names a notice version or hash that is no longer current (spec §4). */
export const NOTICE_CHANGED_TYPE = "urn:talvoro:problem:notice-changed";
/** A grant while the candidate's erasure waits for the end of a legal hold (spec §4, §7.6). */
export const ERASURE_SCHEDULED_TYPE = "urn:talvoro:problem:erasure-scheduled";

/** An erasure in a portal session opened more than 15 minutes ago (spec §7.6). */
export const RECENT_SIGN_IN_REQUIRED_TYPE = "urn:talvoro:problem:recent-sign-in-required";

/** The name a saved export gets when the API's `Content-Disposition` names none. */
export const EXPORT_FALLBACK_FILE_NAME = "veytor-candidate-export.json";

/** The portal's own client: same API base as the app, no staff session watcher. */
export const portalClient = createApiClient({ baseUrl: import.meta.env.VITE_API_BASE_URL });

/** The signed-in candidate's overview. Its key is the same for every organization slug. */
export const PORTAL_ME_QUERY_KEY = ["portal", "me"] as const;
/** The applications that wait for the candidate's confirmation, one query per session. */
export const PORTAL_SUBMISSIONS_QUERY_KEY = ["portal", "application-submissions"] as const;
/** The evaluations older than the overview's, one query per session and cursor. */
export const PORTAL_EVALUATIONS_QUERY_KEY = ["portal", "evaluations"] as const;

/**
 * Under the overview's key, so invalidating or resetting the overview reaches the applications too.
 * Writing the overview's data does not: whoever does that after a change that can withdraw an
 * evaluation resets this prefix.
 */
export const PORTAL_APPLICATIONS_QUERY_KEY = [...PORTAL_ME_QUERY_KEY, "applications"] as const;

// A locale switch may have started its first read before the write committed.
// Invalidation alone would reuse that in-flight read when it has no data yet.
export async function refreshPhoneOverview(client: QueryClient) {
  const filters = { queryKey: PORTAL_ME_QUERY_KEY };
  await client.cancelQueries(filters);
  await client.invalidateQueries(filters);
}

/**
 * Writes a decision's result into the email-link overview on screen. It is not a read of the
 * server, so the overview keeps the time of its last read, which a card with a lost answer waits
 * to pass. A failed read is left alone: the page shows it, and only a new read replaces it.
 * A read in flight may have been answered before the decision was saved, so it is cancelled
 * first, and read again after the write.
 * Returns whether the overview of that session took the write.
 */
export async function recordPortalConsent(
  client: QueryClient,
  sessionReference: string,
  purpose: ConsentPurpose,
  consent: PortalConsentState,
): Promise<boolean> {
  // Exact: the applications under this key have a reset of their own.
  const filters = { queryKey: PORTAL_ME_QUERY_KEY, exact: true };
  const reading = client.isFetching(filters) > 0;
  if (reading) {
    await client.cancelQueries(filters);
  }
  const read = client.getQueryState<ApiPortalMe>(PORTAL_ME_QUERY_KEY);
  const taken = read?.status === "success" && read.data?.session_reference === sessionReference;
  if (taken) {
    client.setQueryData<ApiPortalMe>(
      PORTAL_ME_QUERY_KEY,
      (me) => (me ? { ...me, consents: { ...me.consents, [purpose]: consent } } : me),
      { updatedAt: read.dataUpdatedAt },
    );
  }
  if (reading) {
    // Not awaited: the decision is done, and the card shows it while the overview is read.
    void client.invalidateQueries(filters);
  }
  return taken;
}

export function portalRequestQueryKey(requestId: string) {
  return ["portal", "request", requestId] as const;
}

export function portalReceiptQueryKey(consentId: string) {
  return ["portal", "receipt", consentId] as const;
}

/** Whether the API refused the link itself (unknown, expired, used, or an erased candidate). */
export function isInvalidPortalLink(error: unknown): error is ApiError {
  return isApiError(error) && (error.type === INVALID_TOKEN_TYPE || error.type === CANDIDATE_ANONYMIZED_TYPE);
}

/** Whether sign-in spent the link and failed afterwards: only a new link signs in. */
export function isPortalLinkConsumed(error: unknown): error is ApiError {
  return isApiError(error) && error.type === PORTAL_LINK_CONSUMED_TYPE;
}

/** Whether the API rolled the request back and did nothing, so the same request may be retried. */
export function isRetryablePortalFailure(error: unknown): error is ApiError {
  return isApiError(error) && error.status === 503 && error.type === SERVICE_UNAVAILABLE_TYPE;
}

/** Whether a privacy write may or may not have been made: retry it with its own key only. */
export function isPortalOutcomeUnknown(error: unknown): error is ApiError {
  return isApiError(error) && error.type === OUTCOME_UNKNOWN_TYPE;
}

/** A new `Idempotency-Key`: one per submission of a privacy write, reused on each retry of it. */
export function newIdempotencyKey(): string {
  return crypto.randomUUID();
}

/**
 * Whether a failed review or dispute submission may have been saved: the connection was lost, the
 * API answered `outcome-unknown`, or it failed with a status that says nothing about the write.
 * A refusal (`4xx`) or a known rollback (`service-unavailable`) certainly saved nothing.
 */
export function isReviewOutcomeUncertain(error: unknown): boolean {
  if (!isApiError(error)) {
    return true;
  }
  if (error.type === OUTCOME_UNKNOWN_TYPE) {
    return true;
  }
  if (error.type === SERVICE_UNAVAILABLE_TYPE) {
    return false;
  }
  return error.status < 400 || error.status === 408 || error.status >= 500;
}

/** Whether the displayed overview belongs to another session. */
export function isPortalSessionChanged(error: unknown): error is ApiError {
  return isApiError(error) && error.type === PORTAL_SESSION_CHANGED_TYPE;
}

/** Whether the API refused an erasure because the portal session is older than 15 minutes. */
export function isRecentSignInRequired(error: unknown): error is ApiError {
  return isApiError(error) && error.type === RECENT_SIGN_IN_REQUIRED_TYPE;
}

/**
 * Whether a failed erasure certainly erased nothing: the API refused it with a `4xx`. A lost or
 * unreadable answer, a timeout, or a `5xx` leaves the result unknown.
 */
export function isErasureRefused(error: unknown): boolean {
  return isApiError(error) && error.status >= 400 && error.status < 500 && error.status !== 408;
}

/** Whether the browser holds no portal session, or one that ended. */
export function isSignedOutOfPortal(error: unknown): error is ApiError {
  return isApiError(error) && error.status === 401;
}

/** Whether a grant named a notice that changed since the page loaded it. */
export function isNoticeChanged(error: unknown): error is ApiError {
  return isApiError(error) && error.type === NOTICE_CHANGED_TYPE;
}

/** Whether the API refused a grant because the candidate's erasure is scheduled. */
export function isErasureScheduled(error: unknown): error is ApiError {
  return isApiError(error) && error.type === ERASURE_SCHEDULED_TYPE;
}

/** `POST /v1/portal/links`. Never rejects: see the module comment. */
export async function requestPortalLink(
  body: { organization_slug: string; email: string },
  client: ApiClient = portalClient,
): Promise<void> {
  try {
    await client.POST("/v1/portal/links", { body });
  } catch {
    // Deliberately ignored: the page shows the same confirmation in every case.
  }
}

/**
 * `POST /v1/portal/sessions`: redeems the link and keeps the overview it answers with. The
 * organization of the portal address the link opened is recorded with the session
 * (`portal-session.ts`), so the pages that follow can check the overview against their own address.
 */
export async function openPortalSession(
  queryClient: QueryClient,
  token: string,
  organizationSlug: string,
  client: ApiClient = portalClient,
): Promise<PortalMe> {
  const sameIdentity = bindToIdentity();
  const me = linkSession(await client.POST("/v1/portal/sessions", { body: { token } }));
  sameIdentity(() => queryClient.setQueryData<PortalMe>(PORTAL_ME_QUERY_KEY, me));
  recordPortalSession({
    organizationSlug,
    organizationName: me.controller.organization_name,
    businessUnitName: me.controller.business_unit_name,
  });
  return me;
}

/** `GET /v1/portal/me`. A `401` means there is no portal session, and its record goes with it. */
export async function fetchPortalMe(signal?: AbortSignal, client: ApiClient = portalClient): Promise<PortalMe> {
  return linkSession(await fetchPortalOverview(signal, client));
}

export async function fetchPortalOverview(
  signal?: AbortSignal,
  client: ApiClient = portalClient,
  locale?: string,
): Promise<ApiPortalMe> {
  try {
    const me = await client.GET("/v1/portal/me", {
      ...(signal ? { signal } : {}),
      ...(locale ? { params: { query: { locale } } } : {}),
    });
    return me.signed_in_with === "email_link" ? linkSession(me) : me;
  } catch (error) {
    if (isSignedOutOfPortal(error)) {
      clearPortalSessionRecord();
    }
    throw error;
  }
}

/**
 * The overview a page may show: only what a read of the current session answered after the page
 * opened (`mountedAt`). Data cached from before (an earlier visit, another session) never shows,
 * and a failed read hides it: the error is checked before the data.
 */
export function currentPortalMe(
  query: { isError: boolean; dataUpdatedAt: number; data: ApiPortalMe | undefined },
  mountedAt: number,
): ApiPortalMe | undefined {
  return !query.isError && query.dataUpdatedAt >= mountedAt ? query.data : undefined;
}

/**
 * The overview of this page's mount even when the latest read failed: data read after the page
 * opened (`mountedAt`) only. A page that holds a form keeps it, and the idempotency key of its
 * submission, through a failed refetch; data from before the mount still never shows.
 */
export function lastPortalMe(
  query: { dataUpdatedAt: number; data: ApiPortalMe | undefined },
  mountedAt: number,
): ApiPortalMe | undefined {
  return query.dataUpdatedAt >= mountedAt ? query.data : undefined;
}

/** The sign-in of the browser is no longer the one of the overview that the page shows. */
export class PortalSessionReplaced extends Error {}

export function portalEvaluationsQueryKey(sessionReference: string, cursor: string | null) {
  return [...PORTAL_EVALUATIONS_QUERY_KEY, sessionReference, cursor] as const;
}

/**
 * `GET /v1/portal/ai-evaluations`: one page of the evaluations older than the ones the overview
 * holds. The route names no session, and another sign-in in this browser replaces the cookie. So the
 * overview is read again after the page: a page of another session is never shown.
 */
export async function fetchOlderEvaluations(
  sessionReference: string,
  cursor: string,
  signal?: AbortSignal,
  client: ApiClient = portalClient,
): Promise<components["schemas"]["PortalAiEvaluationList"]> {
  const page = await client.GET("/v1/portal/ai-evaluations", {
    params: { query: { cursor } },
    ...(signal ? { signal } : {}),
  });
  const me = await fetchPortalOverview(signal, client);
  if (me.session_reference !== sessionReference) {
    throw new PortalSessionReplaced();
  }
  return page;
}

/** `GET /v1/portal/requests/{id}`: the request itself, the one source of its `execute_after` date. */
export async function fetchPortalRequest(
  requestId: string,
  signal?: AbortSignal,
  client: ApiClient = portalClient,
): Promise<PortalRequestDetail> {
  const detail = await client.GET("/v1/portal/requests/{id}", {
    params: { path: { id: requestId } },
    ...(signal ? { signal } : {}),
  });
  return linkRequest(detail);
}

/**
 * `POST /v1/portal/erasure` with the confirmation and the reference of the overview the candidate
 * saw (spec §7.6). The API answers `409 portal-session-changed` when another session is current.
 */
export function eraseMyData(sessionReference: string, client: ApiClient = portalClient): Promise<ErasureReceipt> {
  return client.POST("/v1/portal/erasure", { body: { confirm: true, session_reference: sessionReference } });
}

/**
 * `PUT /v1/portal/consents/{purpose}` with the notice the candidate saw: its version and hash. A
 * withdrawal names the notice too; the API accepts any for a withdrawal. Both decisions carry
 * the session reference of the overview rendered by the card.
 */
export function decideConsent(
  purpose: ConsentPurpose,
  action: ConsentDecisionAction,
  notice: Pick<PortalNotice, "version" | "sha256">,
  sessionReference: string,
  client: ApiClient = portalClient,
): Promise<ConsentDecisionResult> {
  return client.PUT("/v1/portal/consents/{purpose}", {
    params: { path: { purpose } },
    body: { action, notice_version: notice.version, notice_sha256: notice.sha256, session_reference: sessionReference },
  });
}

/** `GET /v1/portal/consents/receipts/{consent_id}`. */
export function fetchConsentReceipt(
  consentId: string,
  signal?: AbortSignal,
  client: ApiClient = portalClient,
): Promise<ConsentReceipt> {
  return client.GET("/v1/portal/consents/receipts/{consent_id}", {
    params: { path: { consent_id: consentId } },
    ...(signal ? { signal } : {}),
  });
}

/**
 * `POST /v1/portal/requests`: a human review or a dispute (spec §7.5). The body carries the session
 * reference of the overview the form was opened from, and `idempotencyKey` is the submission's own:
 * the API stores one request per key, so sending the same submission again cannot make a second.
 */
export function createReviewRequest(
  body: CreateReviewRequest,
  idempotencyKey: string,
  client: ApiClient = portalClient,
): Promise<PortalRequestEntry> {
  return client.POST("/v1/portal/requests", { body, params: { header: { "Idempotency-Key": idempotencyKey } } });
}

/**
 * A privacy request, read again each time its page opens or the tab regains focus: an answer can
 * arrive at any time and who may read it can change. It leaves the cache as soon as no page shows it.
 */
export function portalRequestQuery(requestId: string, client: ApiClient = portalClient) {
  return queryOptions({
    queryKey: portalRequestQueryKey(requestId),
    queryFn: ({ signal }) => fetchPortalRequest(requestId, signal, client),
    staleTime: 0,
    gcTime: 0,
    refetchOnWindowFocus: true,
    retry: false,
  });
}

/** The export document with the file name the API gave it. */
export type PortalExportFile = { data: CandidateExport; fileName: string };

/**
 * The file name in a `Content-Disposition` header, reduced to a plain name: a path, control
 * characters, or anything outside letters, digits, `.`, `_`, and `-` never reaches the file system.
 * `null` when the header names none that is usable.
 */
export function exportFileName(disposition: string | null): string | null {
  const quoted = /filename\s*=\s*"([^"]*)"/i.exec(disposition ?? "");
  const bare = /filename\s*=\s*([^;\s"]+)/i.exec(disposition ?? "");
  const raw = quoted?.[1] ?? bare?.[1] ?? "";
  const name = raw.split(/[\\/]/).pop() ?? "";
  return /^[\w][\w.-]{0,127}$/.test(name) && !name.includes("..") ? name : null;
}

/**
 * `GET /v1/portal/export` with the session reference of the displayed overview in the
 * `Veytor-Portal-Session-Reference` header (spec §7.5). Resolves with the document and the file
 * name the API's `Content-Disposition` gives it. The generic client keeps no response headers, so
 * this call reads that one from the response itself.
 */
export function fetchPortalExport(
  sessionReference: string,
  signal?: AbortSignal,
  fetchImpl: (request: Request) => Promise<Response> = (request) => globalThis.fetch(request),
): Promise<PortalExportFile> {
  let disposition: string | null = null;
  const client = createApiClient({
    baseUrl: import.meta.env.VITE_API_BASE_URL,
    fetch: async (request) => {
      const response = await fetchImpl(request);
      disposition = response.headers.get("content-disposition");
      return response;
    },
  });
  return client
    .GET("/v1/portal/export", {
      params: { header: { "Veytor-Portal-Session-Reference": sessionReference } },
      ...(signal ? { signal } : {}),
    })
    .then((data) => ({ data, fileName: exportFileName(disposition) ?? EXPORT_FALLBACK_FILE_NAME }));
}

/**
 * The keys of the reads the portal home starts. The applications are under the overview's key;
 * the two others are the applications to confirm and the older evaluations.
 */
const PORTAL_HOME_READ_KEYS = [PORTAL_ME_QUERY_KEY, PORTAL_SUBMISSIONS_QUERY_KEY, PORTAL_EVALUATIONS_QUERY_KEY];

/**
 * Cancels the portal home's reads in flight. Returns how to run them again: each with its own
 * options, and a next page of a list as a next page.
 */
async function cancelPortalHomeReads(queryClient: QueryClient): Promise<() => void> {
  const reading = PORTAL_HOME_READ_KEYS.flatMap((queryKey) =>
    queryClient.getQueryCache().findAll({ queryKey, predicate: (query) => query.state.fetchStatus !== "idle" }),
  ).map((query) => ({ query, meta: query.state.fetchMeta }));
  await Promise.all(PORTAL_HOME_READ_KEYS.map((queryKey) => queryClient.cancelQueries({ queryKey })));
  return () => {
    for (const { query, meta } of reading) {
      // A failure is kept in the query, where its section shows it.
      query.fetch(undefined, { meta: meta ?? undefined }).catch(() => {});
    }
  };
}

/**
 * `DELETE /v1/portal/sessions/current`, then forgets everything the portal loaded. The reads in
 * flight are cancelled first: one still running when the session ends answers `401`. They run
 * again when the sign-out fails.
 */
export async function signOutOfPortal(queryClient: QueryClient, client: ApiClient = portalClient): Promise<void> {
  const readAgain = await cancelPortalHomeReads(queryClient);
  try {
    await client.DELETE("/v1/portal/sessions/current");
  } catch (error) {
    readAgain();
    throw error;
  }
  clearPortalSessionRecord();
  endPortalSession(queryClient);
}

/**
 * Drops the portal's cached data, so nothing of the candidate stays in memory. The overview is
 * reset rather than removed: a page that shows it asks the API again, gets `401`, and shows the
 * request form.
 */
export function endPortalSession(queryClient: QueryClient): void {
  queryClient.removeQueries({ queryKey: ["portal", "receipt"] });
  queryClient.removeQueries({ queryKey: ["portal", "request"] });
  queryClient.removeQueries({ queryKey: PORTAL_EVALUATIONS_QUERY_KEY });
  // Removed, not reset with the overview: a reset reads an applications list that is still on
  // screen again, with the session that just ended.
  queryClient.removeQueries({ queryKey: PORTAL_APPLICATIONS_QUERY_KEY });
  void queryClient.resetQueries({ queryKey: PORTAL_ME_QUERY_KEY });
}

type Confirmation = { kind: "export"; file: PortalExportFile } | { kind: "erasure"; receipt: ErasureReceipt };

const timestamp = z.iso.datetime({ offset: true });
const rows = z.array(z.record(z.string(), z.unknown()));
// Validate the envelope without stripping fields from the downloaded document. The typecheck fails
// when these keys differ from the members of the generated `CandidateExport`.
const exportMembers = {
  format: z.literal("talvoro.candidate-export"),
  version: z.literal(1),
  generated_at: timestamp,
  candidate: z.object({
    id: z.uuid(),
    business_unit_id: z.uuid(),
    full_name: z.string(),
    locale: z.string(),
    created_at: timestamp,
    last_activity_at: timestamp,
    retention_until: timestamp,
  }),
  controller: z.object({ business_unit_name: z.string(), country_code: z.string(), organization_name: z.string() }),
  scorecards: z.object({ submissions: rows, omitted_stages: rows }),
  ai_evaluations: rows,
  applications: rows,
  consents: rows,
  files: rows,
  requests: rows,
  offers: rows,
  offers_status: z.enum(["complete", "partial"]),
  offers_note: z.string().optional(),
  screenings: rows,
  assessments: rows,
  application_submissions: rows,
  import_rows: rows,
  interviews: rows,
  recorded_interviews: rows,
  spam_clusters: rows,
  resume_parses: rows,
  inbound_email_receipts: rows,
  application_fit_evaluations: rows,
  fit_explanations: rows,
  outreach: z.object({
    sourcing_profile: z.record(z.string(), z.unknown()).nullable(),
    lawful_basis: z.record(z.string(), z.unknown()).nullable(),
    privacy_notice_due_at: timestamp.nullable(),
    privacy_notice_given_at: timestamp.nullable(),
    privacy_notice_via: z.string().nullable(),
    privacy_notice_version: z.number().int().nullable(),
    prospects: rows,
  }),
  talent_pool: z.object({
    in_talent_pool: z.boolean(),
    desired_pay: z.record(z.string(), z.unknown()).nullable(),
    desired_contract_types: z.array(z.string()),
    rediscovery_suggestions: rows,
  }),
  status: z.enum(["complete", "partial"]),
  omitted: rows,
} satisfies Record<keyof CandidateExport, z.ZodType>;
const exportEnvelope = z.strictObject(exportMembers);
const receiptEnvelope = z.discriminatedUnion("status", [
  z.strictObject({
    request_id: z.uuid(),
    status: z.literal("completed"),
    erased_at: timestamp,
    execute_after: z.null().optional(),
    notice: z.string(),
  }),
  z.strictObject({
    request_id: z.uuid(),
    status: z.literal("scheduled"),
    execute_after: timestamp,
    erased_at: z.null().optional(),
    notice: z.string(),
  }),
]);

function confirmationResult(
  id: string,
  kind: Confirmation["kind"],
  data: components["schemas"]["PortalConfirmation"],
  disposition: string | null,
): Confirmation {
  if (kind === "export") {
    if (exportEnvelope.safeParse(data).success && "format" in data) {
      return { kind, file: { data, fileName: exportFileName(disposition) ?? EXPORT_FALLBACK_FILE_NAME } };
    }
  } else {
    const receipt = receiptEnvelope.safeParse(data);
    if (receipt.success && receipt.data.request_id === id) return { kind, receipt: receipt.data };
  }
  throw new Error("Unexpected portal confirmation response");
}

export async function confirmPortalRequest(
  id: string,
  kind: Confirmation["kind"],
  sessionReference: string,
  signal: AbortSignal,
  fetchImpl: (request: Request) => Promise<Response> = (request) => globalThis.fetch(request),
): Promise<Confirmation> {
  let disposition: string | null = null;
  const client = createApiClient({
    baseUrl: import.meta.env.VITE_API_BASE_URL,
    fetch: async (request) => {
      const response = await fetchImpl(request);
      disposition = response.headers.get("content-disposition");
      return response;
    },
  });
  const data = await client.POST("/v1/portal/requests/{id}/confirm", {
    params: { path: { id } },
    body: { confirm: true, session_reference: sessionReference },
    signal,
  });
  signal.throwIfAborted();
  return confirmationResult(id, kind, data, disposition);
}
