/**
 * Candidates, their privacy requests, and their AI evaluations through the generated client
 * (consent, privacy, and AI audit spec §7.1, §7.5, §7.7, §9 S9). Candidates belong to one business
 * unit and live under its path; React Query keeps them per unit.
 *
 * - The list follows `next_cursor` until the last page, newest first.
 * - A candidate's privacy requests come from the unit's list (`candidates.manage`), which has no
 *   candidate filter: the page keeps the candidate's own, in the API's order (overdue first).
 * - A candidate's AI evaluations come from the AI audit log (`privacy.read`).
 * - Resolving a review request refreshes the unit's requests and the organization's register.
 * - Consent and privacy requests change on the candidate's side, in the portal, so these queries
 *   are never fresh: every visit to a page asks the API again (`ALWAYS_STALE`), instead of showing
 *   a consent or a request list up to 30 seconds old.
 */
import { onlineManager, type QueryClient, queryOptions } from "@tanstack/react-query";

import { type ApiClient, type ApiError, apiClient, isApiError, isWriteOutcomeUnknown } from "./api-client";
import type { components } from "./api-types.gen";
import { backgroundHeaders, liveReads } from "./background-reads";
import { serverFieldErrors } from "./server-errors";
import { bindToIdentity } from "./session";

export type Candidate = components["schemas"]["CandidateBody"];
export type CandidateLocale = components["schemas"]["CandidateLocale"];
export type CreateCandidate = components["schemas"]["CreateCandidate"];
export type UpdateCandidate = components["schemas"]["UpdateCandidate"];
export type RecordPrivacyNotice = components["schemas"]["RecordPrivacyNotice"];
export const CANDIDATE_KEYS = ["email", "phone", "linkedin_url", "tax_id"] as const;
export type CandidateKey = (typeof CANDIDATE_KEYS)[number];

export type ConsentState = components["schemas"]["ConsentStateBody"];
export type PrivacyRequest = components["schemas"]["RequestEntry"];
export type ReviewResolution = components["schemas"]["ReviewResolution"];
export type AiAuditEntry = components["schemas"]["AiAuditLogEntry"];

export const CANDIDATE_LOCALES: readonly CandidateLocale[] = ["en-US", "pt-BR"];
export const REVIEW_RESOLUTIONS = [
  "confirmed",
  "changed",
  "not_applicable",
] as const satisfies readonly ReviewResolution[];

/** The request kinds (spec §5.6), in the order the pages name them. */
export const PRIVACY_REQUEST_KINDS = ["export", "erasure", "human_review", "dispute"] as const;
export type PrivacyRequestKind = (typeof PRIVACY_REQUEST_KINDS)[number];

/** The request statuses (spec §5.6). */
export const PRIVACY_REQUEST_STATUSES = [
  "awaiting_identity_check",
  "open",
  "scheduled",
  "completed",
  "rejected",
] as const;
export type PrivacyRequestStatus = (typeof PRIVACY_REQUEST_STATUSES)[number];

/** The longest answer to a review request (spec §5.6). */
export const RESPONSE_MAX_LENGTH = 4000;

/**
 * History state of a candidate opened from the list: whether that list showed only the resumes that
 * wait for review, so "Back to candidates" returns to it.
 */
export type CandidateHistoryState = { fromWaitingReview?: boolean };

/** Overrides the app's 30-second freshness: see the module comment. */
const ALWAYS_STALE = { staleTime: 0 } as const;

export const CANDIDATES_QUERY_KEY = ["candidates"] as const;

/** Shared by both write forms, including while a form is closed or the page is revisited. */
export function candidateWriteMutationKey(businessUnitId: string, candidateId: string) {
  return [...CANDIDATES_QUERY_KEY, businessUnitId, "candidate", candidateId, "write"] as const;
}
export const PRIVACY_REQUESTS_QUERY_KEY = ["privacy-requests"] as const;
export const AI_AUDIT_QUERY_KEY = ["ai-audit-logs"] as const;

/** One page of a list: the API's maximum (spec §7.1). */
export const CANDIDATES_PAGE_SIZE = 100;

/** Every page of a cursor-paginated list, following `next_cursor` until the last. */
async function allPages<Item>(
  fetchPage: (cursor: string | undefined) => Promise<{ items: Item[]; next_cursor?: string | null }>,
): Promise<Item[]> {
  const items: Item[] = [];
  let cursor: string | undefined;
  do {
    const page = await fetchPage(cursor);
    items.push(...page.items);
    cursor = page.next_cursor ?? undefined;
  } while (cursor);
  return items;
}

/** `GET /v1/business-units/{bu}/candidates`: every page, newest first. */
export function candidatesQueryOptions(businessUnitId: string, client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: [...CANDIDATES_QUERY_KEY, businessUnitId, "list"],
    ...ALWAYS_STALE,
    queryFn: async ({ signal }) => ({
      items: await allPages((cursor) =>
        client.GET("/v1/business-units/{business_unit_id}/candidates", {
          params: {
            path: { business_unit_id: businessUnitId },
            query: { limit: CANDIDATES_PAGE_SIZE, ...(cursor ? { cursor } : {}) },
          },
          signal,
        }),
      ),
    }),
  });
}

/**
 * The candidates with a resume that waits for a person's review, whatever brought it (email or an
 * API key). The list carries the count, so this needs no request of its own.
 */
export function waitingForResumeReview(candidates: readonly Candidate[]): Candidate[] {
  return candidates.filter((candidate) => (candidate.resume?.pending_review_count ?? 0) > 0);
}

/** `GET /v1/business-units/{bu}/candidates/{candidate_id}`. */
export function candidateQueryOptions(businessUnitId: string, candidateId: string, client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: [...CANDIDATES_QUERY_KEY, businessUnitId, "candidate", candidateId],
    ...ALWAYS_STALE,
    ...liveReads,
    queryFn: (context) =>
      client.GET("/v1/business-units/{business_unit_id}/candidates/{candidate_id}", {
        params: { path: { business_unit_id: businessUnitId, candidate_id: candidateId } },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

/** `POST /v1/business-units/{bu}/candidates`, then the unit's list is loaded again. */
export async function createCandidate(
  queryClient: QueryClient,
  businessUnitId: string,
  body: CreateCandidate,
  client: ApiClient = apiClient,
): Promise<Candidate> {
  const sameIdentity = bindToIdentity();
  const candidate = await client.POST("/v1/business-units/{business_unit_id}/candidates", {
    params: { path: { business_unit_id: businessUnitId } },
    body,
  });
  await sameIdentity(() => refreshCandidate(queryClient, candidate, businessUnitId));
  return candidate;
}

export async function updateCandidate(
  queryClient: QueryClient,
  candidate: Candidate,
  body: UpdateCandidate,
  client: ApiClient = apiClient,
) {
  await writeCandidate(queryClient, candidate, client, () =>
    client.PATCH("/v1/business-units/{business_unit_id}/candidates/{candidate_id}", {
      params: { path: { business_unit_id: candidate.business_unit_id, candidate_id: candidate.id } },
      body,
    }),
  );
}

export async function recordPrivacyNotice(
  queryClient: QueryClient,
  candidate: Candidate,
  body: RecordPrivacyNotice,
  client: ApiClient = apiClient,
) {
  await writeCandidate(
    queryClient,
    candidate,
    client,
    () =>
      client.POST("/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-notice", {
        params: { path: { business_unit_id: candidate.business_unit_id, candidate_id: candidate.id } },
        body,
      }),
    true,
  );
}

export const isCandidateWriteOutcomeUnknown = isWriteOutcomeUnknown;

/** The newest write that took over each candidate's detail query. */
const detailOwners = new WeakMap<object, symbol>();

async function writeCandidate(
  queryClient: QueryClient,
  candidate: Candidate,
  client: ApiClient,
  write: () => Promise<Candidate>,
  reconcileConflict = false,
) {
  const sameIdentity = bindToIdentity();
  const detail = candidateQueryOptions(candidate.business_unit_id, candidate.id, client);
  const listKey = [...CANDIDATES_QUERY_KEY, candidate.business_unit_id, "list"];
  async function refreshList() {
    // Even an initial list fetch with no cached data must be superseded.
    await sameIdentity(() => queryClient.cancelQueries({ queryKey: listKey, exact: true }));
    await sameIdentity(() => queryClient.invalidateQueries({ queryKey: listKey, exact: true }));
  }
  /** Claims the detail query; the answer is `false` once a later write has claimed it. */
  function claimDetail() {
    const query = queryClient.getQueryCache().build(queryClient, { queryKey: detail.queryKey });
    const claim = Symbol();
    detailOwners.set(query, claim);
    return () => detailOwners.get(query) === claim;
  }
  async function readAgain() {
    const isNewest = claimDetail();
    await sameIdentity(() => queryClient.cancelQueries({ queryKey: detail.queryKey }));
    // Mark the pre-write snapshot invalid before fetching. Only a successful read
    // clears this flag, even if cancellation resolves with the reverted cached data.
    await sameIdentity(() => queryClient.invalidateQueries({ queryKey: detail.queryKey, refetchType: "none" }));
    try {
      await sameIdentity(() => queryClient.fetchQuery(detail));
    } catch {
      // A failed read leaves the query in its error state for the page to display.
    } finally {
      await sameIdentity(() => {
        const state = queryClient.getQueryState(detail.queryKey);
        // A later write cancels this read and takes over. Resetting then would blank the page.
        if (isNewest() && state?.status === "success" && state.isInvalidated) {
          // Navigation restored the pre-write snapshot. Returning staff must load
          // current data before either write form becomes available again.
          return queryClient.resetQueries({ queryKey: detail.queryKey, exact: true });
        }
      });
      await refreshList();
    }
  }
  let updated: Candidate;
  try {
    updated = await write();
  } catch (error) {
    if (isCandidateWriteOutcomeUnknown(error) || (reconcileConflict && isApiError(error) && error.status === 409)) {
      const read = readAgain();
      // Offline, the read waits for the reconnect. The error must not wait with it.
      if (onlineManager.isOnline()) await read;
    }
    throw error;
  }
  claimDetail();
  await sameIdentity(() => queryClient.cancelQueries({ queryKey: detail.queryKey }));
  sameIdentity(() => queryClient.setQueryData(detail.queryKey, updated));
  await Promise.all([sameIdentity(() => queryClient.invalidateQueries({ queryKey: detail.queryKey })), refreshList()]);
}

async function refreshCandidate(
  queryClient: QueryClient,
  candidate: Candidate,
  businessUnitId = candidate.business_unit_id,
) {
  queryClient.setQueryData(candidateQueryOptions(businessUnitId, candidate.id).queryKey, candidate);
  await queryClient.invalidateQueries({ queryKey: [...CANDIDATES_QUERY_KEY, businessUnitId, "list"] });
}

/** `GET /v1/business-units/{bu}/privacy-requests`: the unit's requests, overdue first. */
export function unitPrivacyRequestsQueryOptions(businessUnitId: string, client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: [...PRIVACY_REQUESTS_QUERY_KEY, "unit", businessUnitId],
    ...ALWAYS_STALE,
    ...liveReads,
    queryFn: (context) =>
      client.GET("/v1/business-units/{business_unit_id}/privacy-requests", {
        params: { path: { business_unit_id: businessUnitId } },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

/** `GET /v1/privacy-requests`: the organization's register, overdue first (`privacy.read`). */
export function privacyRegisterQueryOptions(client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: [...PRIVACY_REQUESTS_QUERY_KEY, "register"],
    ...ALWAYS_STALE,
    queryFn: ({ signal }) => client.GET("/v1/privacy-requests", { signal }),
  });
}

/** `GET /v1/ai-audit-logs?candidate_id`: every page of one candidate's AI evaluations, newest first. */
export function candidateAiAuditQueryOptions(
  businessUnitId: string,
  candidateId: string,
  client: ApiClient = apiClient,
) {
  return queryOptions({
    queryKey: [...AI_AUDIT_QUERY_KEY, businessUnitId, candidateId],
    ...ALWAYS_STALE,
    ...liveReads,
    queryFn: async (context) => ({
      items: await allPages((cursor) =>
        client.GET("/v1/ai-audit-logs", {
          params: {
            query: {
              candidate_id: candidateId,
              business_unit_id: businessUnitId,
              limit: CANDIDATES_PAGE_SIZE,
              ...(cursor ? { cursor } : {}),
            },
          },
          signal: context.signal,
          ...backgroundHeaders(context),
        }),
      ),
    }),
  });
}

/** Whether staff can resolve this request: an open human review or dispute (spec §7.5). */
export function isResolvable(request: PrivacyRequest): boolean {
  return request.status === "open" && (request.kind === "human_review" || request.kind === "dispute");
}

/**
 * `POST /v1/business-units/{bu}/privacy-requests/{id}/resolve` (`candidates.manage` in the unit),
 * then every list of requests is loaded again.
 */
export async function resolveReview(
  queryClient: QueryClient,
  request: Pick<PrivacyRequest, "id" | "business_unit_id">,
  body: { resolution: ReviewResolution; response: string },
  client: ApiClient = apiClient,
): Promise<PrivacyRequest> {
  const sameIdentity = bindToIdentity();
  const resolved = await client.POST("/v1/business-units/{business_unit_id}/privacy-requests/{id}/resolve", {
    params: { path: { business_unit_id: request.business_unit_id, id: request.id } },
    body,
  });
  await sameIdentity(() => queryClient.invalidateQueries({ queryKey: PRIVACY_REQUESTS_QUERY_KEY }));
  return resolved;
}

const CANDIDATE_FIELDS = ["full_name", ...CANDIDATE_KEYS, "phone_country_code", "postal_code", "locale"] as const;
export type CandidateField = (typeof CANDIDATE_FIELDS)[number];

export function candidateFieldErrors(error: ApiError) {
  return serverFieldErrors(error, CANDIDATE_FIELDS, { "/tax_id/kind": "tax_id", "/tax_id/value": "tax_id" });
}

export function candidateKeyConflicts(error: ApiError) {
  if (error.status !== 409 || error.type !== "urn:talvoro:problem:candidate-key-held") {
    return [];
  }
  return (error.conflicts ?? []).flatMap(({ key, candidate_id }) => {
    const field = CANDIDATE_KEYS.find((name) => name === key);
    return field ? [{ field, candidateId: candidate_id }] : [];
  });
}
