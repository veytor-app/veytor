/**
 * The person's gate decision proposals (MCP server and webhooks spec §6.3a, §7.3a): what an MCP key
 * or the playground proposed, which the person confirms or cancels with their own session.
 */
import { infiniteQueryOptions, type QueryClient, queryOptions } from "@tanstack/react-query";

import { type ApiClient, apiClient, isApiError } from "./api-client";
import type { components } from "./api-types.gen";
import { backgroundHeaders, liveReads } from "./background-reads";
import { isCandidateWriteOutcomeUnknown } from "./candidates";
import { JOBS_QUERY_KEY, jobQueryOptions } from "./jobs/api";
import { CAREERS_QUERY_KEY } from "./jobs/careers";

export type GateProposal = components["schemas"]["GateProposalBody"];

export const GATE_PROPOSALS_QUERY_KEY = ["gate-proposals"] as const;

/** `GET /v1/me/gate-proposals`: the pending ones, newest first, one page at a time. */
export function gateProposalsQueryOptions(client: ApiClient = apiClient) {
  return infiniteQueryOptions({
    queryKey: [...GATE_PROPOSALS_QUERY_KEY, "pending"],
    ...liveReads,
    queryFn: (context) => {
      const cursor = context.pageParam;
      return client.GET("/v1/me/gate-proposals", {
        params: { query: cursor ? { cursor } : {} },
        signal: context.signal,
        ...backgroundHeaders(context),
      });
    },
    initialPageParam: "",
    getNextPageParam: (page) => page.next_cursor ?? undefined,
  });
}

/**
 * The proposals that the server holds as expired, by its own clock. The first page is enough: it is
 * newest first and every proposal lives equally long. Nobody asks for this read.
 */
export async function expiredGateProposalIds(client: ApiClient = apiClient): Promise<Set<string>> {
  const page = await client.GET("/v1/me/gate-proposals", {
    params: { query: { status: "expired" } },
    headers: { "X-Talvoro-Background": "1" },
  });
  return new Set(page.items.map((item) => item.id));
}

/**
 * The subject of a proposal, by gate: the one place that knows what `subject_id` names. A gate that
 * is not listed shows without a subject name.
 */
export const GATE_SUBJECTS = {
  job_approval: (proposal: GateProposal) =>
    queryOptions({
      ...jobQueryOptions(proposal.business_unit_id, proposal.subject_id),
      select: (job: { title: string }) => job.title,
    }),
};

export function isKnownGate(gate: string): gate is keyof typeof GATE_SUBJECTS {
  return Object.hasOwn(GATE_SUBJECTS, gate);
}

/** Why a confirmation or a cancellation that will never succeed as asked did not. */
export type ProposalRefusal = "stale" | "expired" | "used" | "changed" | "selfApproval" | "forbidden" | "gone";

const PROPOSAL_CODES: Record<string, ProposalRefusal> = {
  "proposal-stale": "stale",
  "proposal-expired": "expired",
  "proposal-used": "used",
};

/**
 * `unknown`: no usable answer, so it may have happened. `retry`: nothing was done and the same
 * request can be sent again. Otherwise the refusal, read from the status, `code` and `type`.
 */
export function proposalFailure(error: unknown): ProposalRefusal | "unknown" | "retry" {
  if (isCandidateWriteOutcomeUnknown(error)) return "unknown";
  if (!isApiError(error)) return "retry";
  if (error.status === 409) return PROPOSAL_CODES[error.code ?? ""] ?? "changed";
  if (error.status === 403) {
    return error.type === "urn:talvoro:problem:self-approval-not-allowed" ? "selfApproval" : "forbidden";
  }
  return error.status === 404 ? "gone" : "retry";
}

/** Reads the list again, and everything a decision on this proposal can have changed. */
export function refreshAfterDecision(queryClient: QueryClient, proposal: GateProposal) {
  return Promise.all([
    queryClient.invalidateQueries({ queryKey: GATE_PROPOSALS_QUERY_KEY }),
    queryClient.invalidateQueries({ queryKey: [...JOBS_QUERY_KEY, proposal.business_unit_id] }),
    queryClient.invalidateQueries({ queryKey: CAREERS_QUERY_KEY }),
  ]);
}

export async function confirmGateProposal(id: string, client: ApiClient = apiClient) {
  await client.POST("/v1/me/gate-proposals/{proposal_id}/confirm", { params: { path: { proposal_id: id } } });
}

export async function cancelGateProposal(id: string, client: ApiClient = apiClient) {
  await client.DELETE("/v1/me/gate-proposals/{proposal_id}", { params: { path: { proposal_id: id } } });
}

/** The longest delay a browser timer takes. */
const MAX_TIMER_MS = 2 ** 31 - 1;
const MAX_OVERDUE_DELAY_MS = 60_000;

/**
 * When to read the list again: at the next expiry. This computer's clock may be ahead of the
 * server's, so a listed proposal can look expired; then the list is read again, less often each
 * time, until the server drops it.
 */
export function nextReadDelay(expiries: number[], now: number, overdueReads: number): number | undefined {
  const delays = expiries.map((at) => (at > now ? at - now : Math.min(1000 * 2 ** overdueReads, MAX_OVERDUE_DELAY_MS)));
  return delays.length > 0 ? Math.min(...delays, MAX_TIMER_MS) : undefined;
}

/**
 * The shown proposals that the list no longer holds. The list is newest first and read a page at a
 * time, so while more pages exist, a new proposal moves the last ones off the loaded pages: those
 * have not left.
 */
export function leftProposals<T extends { id: string }>(shown: T[], current: T[], hasMore: boolean): T[] {
  const ids = new Set(current.map((item) => item.id));
  const known = new Set(shown.map((item) => item.id));
  const lastKept = shown.findLastIndex((item) => ids.has(item.id));
  // Only an unknown row ahead of every known one is new. One after them moved in from the next page.
  const newest = current.at(0);
  const pushed = hasMore && newest !== undefined && !known.has(newest.id);
  return shown.filter((item, index) => !ids.has(item.id) && !(pushed && index > lastKept));
}
