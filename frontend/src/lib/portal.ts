/**
 * The candidate privacy portal's API calls (consent, privacy, and AI audit spec §7.3, §7.4, §9 S4).
 *
 * - The portal session is the `__Host-talvoro_portal` cookie, separate from the staff session. The
 *   portal uses a client of its own, which does not report errors to the staff session watcher
 *   (`watchSessionExpiry`): a portal `401` never ends a staff session open in the same browser.
 * - The magic link's token travels only in a request body (`link-token.ts`).
 * - `POST /v1/portal/links` answers the same `202` whatever the account (decision B1), so the page
 *   shows the same confirmation whatever happens and this call never rejects.
 */
import { type QueryClient, queryOptions } from "@tanstack/react-query";

import { type ApiClient, type ApiError, createApiClient, isApiError } from "./api-client";
import type { components } from "./api-types.gen";
import { bindToIdentity } from "./session";

export type PortalMe = components["schemas"]["PortalMe"];
export type PortalNotice = components["schemas"]["NoticeBody"];
export type ConsentPurpose = components["schemas"]["PurposeBody"];
export type PortalConsentState = components["schemas"]["PortalConsentState"];
export type ConsentStatus = components["schemas"]["ConsentStatusBody"];
export type ConsentDecisionAction = components["schemas"]["ConsentDecisionAction"];
export type ConsentDecisionResult = components["schemas"]["ConsentDecisionResult"];
export type ConsentReceipt = components["schemas"]["ConsentReceipt"];
export type PortalAiEvaluation = components["schemas"]["PortalAiEvaluation"];
export type PortalPrivacyRequest = components["schemas"]["PortalPrivacyRequest"];
export type PortalRequestDetail = components["schemas"]["PortalRequestDetail"];
export type PortalRequestEntry = components["schemas"]["RequestEntry"];
export type ReviewKind = components["schemas"]["ReviewKind"];
export type CreateReviewRequest = components["schemas"]["CreateReviewRequest"];

/** The kinds of request a candidate files in the portal (spec §7.5), in the order the form offers them. */
export const REVIEW_KINDS = ["human_review", "dispute"] as const satisfies readonly ReviewKind[];

/** A review request's message: 1 to 2,000 characters (spec §5.6). */
export const REVIEW_MESSAGE_MAX = 2000;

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

/** The portal's own client: same API base as the app, no staff session watcher. */
export const portalClient = createApiClient({ baseUrl: import.meta.env.VITE_API_BASE_URL });

/** The signed-in candidate's overview. Its key is the same for every organization slug. */
export const PORTAL_ME_QUERY_KEY = ["portal", "me"] as const;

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

/** `POST /v1/portal/sessions`: redeems the link and keeps the overview it answers with. */
export async function openPortalSession(
  queryClient: QueryClient,
  token: string,
  client: ApiClient = portalClient,
): Promise<PortalMe> {
  const sameIdentity = bindToIdentity();
  const me = await client.POST("/v1/portal/sessions", { body: { token } });
  sameIdentity(() => queryClient.setQueryData<PortalMe>(PORTAL_ME_QUERY_KEY, me));
  return me;
}

/** `GET /v1/portal/me`. A `401` means there is no portal session. */
export function fetchPortalMe(signal?: AbortSignal, client: ApiClient = portalClient): Promise<PortalMe> {
  return client.GET("/v1/portal/me", signal ? { signal } : {});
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

export function portalRequestQueryKey(requestId: string) {
  return ["portal", "request", requestId] as const;
}

/** `GET /v1/portal/requests/{id}`: the request with its message and, once resolved, the answer. */
export function fetchPortalRequest(
  requestId: string,
  signal?: AbortSignal,
  client: ApiClient = portalClient,
): Promise<PortalRequestDetail> {
  return client.GET("/v1/portal/requests/{id}", {
    params: { path: { id: requestId } },
    ...(signal ? { signal } : {}),
  });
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

/** `DELETE /v1/portal/sessions/current`, then forgets everything the portal loaded. */
export async function signOutOfPortal(queryClient: QueryClient, client: ApiClient = portalClient): Promise<void> {
  await client.DELETE("/v1/portal/sessions/current");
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
  void queryClient.resetQueries({ queryKey: PORTAL_ME_QUERY_KEY });
}
