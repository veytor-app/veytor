/** Interviewer pools of a business unit (interview scheduling spec §7.3), through the generated client. */
import { queryOptions } from "@tanstack/react-query";

import { apiClient, isApiError } from "@/lib/api-client";
import type { components } from "@/lib/api-types.gen";
import { backgroundHeaders, liveReads } from "@/lib/background-reads";

import { offline, SCHEDULING_QUERY_KEY } from "./preferences";

type Schema = components["schemas"];
export type InterviewerPool = Schema["InterviewerPool"];
export type PoolMember = Schema["PoolMember"];
export type PoolAllocation = Schema["PoolAllocation"];
export type CreateInterviewerPool = Schema["CreateInterviewerPool"];
export type UpdateInterviewerPool = Schema["UpdateInterviewerPool"];

export const ALLOCATIONS: readonly PoolAllocation[] = ["round_robin", "least_busy"];
export const MAX_MEMBERS = 20;

export function poolsKey(unit: string) {
  return [...SCHEDULING_QUERY_KEY, unit, "pools"] as const;
}

export function poolsQuery(unit: string, includeArchived: boolean) {
  return queryOptions({
    ...liveReads,
    queryKey: [...poolsKey(unit), includeArchived],
    queryFn: async (context) =>
      (
        await apiClient.GET("/v1/business-units/{business_unit_id}/interviewer-pools", {
          params: { path: { business_unit_id: unit }, query: { include_archived: includeArchived } },
          signal: context.signal,
          ...backgroundHeaders(context),
        })
      ).items,
  });
}

/** The unit's users who hold `interviews.feedback.write`: every access but `client_reviewer`. */
export function poolCandidatesQuery(unit: string) {
  return queryOptions({
    queryKey: [...SCHEDULING_QUERY_KEY, unit, "pool-candidates"],
    queryFn: async ({ signal }) => {
      const { members } = await apiClient.GET("/v1/business-units/{business_unit_id}/members", {
        params: { path: { business_unit_id: unit } },
        signal,
      });
      return members.filter((member) => member.access !== "client_reviewer");
    },
  });
}

export type PoolDraft = { name: string; allocation: PoolAllocation; members: string[] };

export function poolDraft(pool: InterviewerPool | null): PoolDraft {
  return {
    name: pool?.name ?? "",
    allocation: pool?.allocation ?? "round_robin",
    members: [...(pool?.members ?? [])].sort((a, b) => a.position - b.position).map(({ user }) => user.id),
  };
}

export function moveMember(members: readonly string[], from: number, by: -1 | 1): string[] {
  const to = from + by;
  const next = [...members];
  const moved = next[from];
  const other = next[to];
  if (moved === undefined || other === undefined) return next;
  next[from] = other;
  next[to] = moved;
  return next;
}

/**
 * Only what changed, so that renaming a pool does not judge its members again. All of it once an
 * earlier save is `unconfirmed`: `pool` may no longer be what the server holds.
 */
export function poolChanges(pool: InterviewerPool, draft: PoolDraft, unconfirmed = false): UpdateInterviewerPool {
  if (unconfirmed) return { name: draft.name, allocation: draft.allocation, member_user_ids: draft.members };
  const before = poolDraft(pool);
  return {
    ...(draft.name !== before.name ? { name: draft.name } : {}),
    ...(draft.allocation !== before.allocation ? { allocation: draft.allocation } : {}),
    ...(draft.members.join() !== before.members.join() ? { member_user_ids: draft.members } : {}),
  };
}

export type PoolErrors = { name?: string; members?: string; member: Record<string, string> };

/** The server's refusals: the name, the member list, or the member at the pointer's position. */
export function poolErrors(error: unknown, sent: readonly string[]): PoolErrors {
  const errors: PoolErrors = { member: {} };
  if (!isApiError(error)) return errors;
  for (const { pointer, code = "" } of error.errors ?? []) {
    if (pointer === "/name") errors.name = code;
    const match = /^\/member_user_ids(?:\/(\d+))?$/.exec(pointer);
    if (!match) continue;
    const id = match[1] === undefined ? undefined : sent[Number(match[1])];
    if (id === undefined) errors.members = code;
    else errors.member[id] = code;
  }
  return errors;
}

export function createPool(unit: string, body: CreateInterviewerPool) {
  return (
    offline() ??
    apiClient.POST("/v1/business-units/{business_unit_id}/interviewer-pools", {
      params: { path: { business_unit_id: unit } },
      body,
    })
  );
}

export function updatePool(unit: string, pool: string, body: UpdateInterviewerPool) {
  return (
    offline() ??
    apiClient.PATCH("/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}", {
      params: { path: { business_unit_id: unit, pool_id: pool } },
      body,
    })
  );
}

export function archivePool(unit: string, pool: string) {
  return (
    offline() ??
    apiClient.POST("/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}/archive", {
      params: { path: { business_unit_id: unit, pool_id: pool } },
    })
  );
}
