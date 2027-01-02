import { infiniteQueryOptions, queryOptions } from "@tanstack/react-query";

import { apiClient } from "@/lib/api-client";
import type { components } from "@/lib/api-types.gen";
import { backgroundHeaders, liveReads } from "@/lib/background-reads";

type Schema = components["schemas"];
export type SpamCluster = Schema["SpamCluster"];
export type SpamMember = Schema["SpamClusterMember"];
export type SpamSelection = Schema["SpamSelection"];
export type SpamReview = Schema["ReviewSpamCluster"];

/** A merged cluster holds no members, so the list does not offer that status. */
export const SPAM_STATUSES = ["open", "confirmed_spam", "dismissed"] as const;
export type SpamStatus = (typeof SPAM_STATUSES)[number];

/** How often the board's banner is read again (spec §9 S5). */
export const SPAM_SUMMARY_INTERVAL_MS = 60_000;

export const spamKey = (unit: string) => ["spam", unit] as const;
export const spamSummaryKey = (unit: string, job: string) => [...spamKey(unit), "summary", job] as const;

export function spamSummaryQuery(unit: string, job: string) {
  return queryOptions({
    ...liveReads,
    queryKey: spamSummaryKey(unit, job),
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/spam-summary", {
        params: { path: { business_unit_id: unit, job_id: job } },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

export function spamClustersQuery(unit: string, status: SpamStatus, job: string | undefined) {
  return infiniteQueryOptions({
    ...liveReads,
    queryKey: [...spamKey(unit), "list", status, job ?? "all"],
    initialPageParam: null as string | null,
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/spam-clusters", {
        params: {
          path: { business_unit_id: unit },
          query: {
            status,
            ...(job ? { job_id: job } : {}),
            ...(context.pageParam ? { cursor: context.pageParam } : {}),
          },
        },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
    getNextPageParam: (page) => page.next_cursor ?? undefined,
  });
}

export function spamClusterQuery(unit: string, cluster: string) {
  return infiniteQueryOptions({
    ...liveReads,
    queryKey: [...spamKey(unit), "cluster", cluster],
    initialPageParam: null as string | null,
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/spam-clusters/{cluster_id}", {
        params: {
          path: { business_unit_id: unit, cluster_id: cluster },
          query: context.pageParam ? { cursor: context.pageParam } : {},
        },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
    getNextPageParam: (page) => page.next_cursor ?? undefined,
  });
}

export function reviewSpamCluster(unit: string, cluster: string, review: SpamReview) {
  return apiClient.POST("/v1/business-units/{business_unit_id}/spam-clusters/{cluster_id}/review", {
    params: { path: { business_unit_id: unit, cluster_id: cluster } },
    body: review,
  });
}

/** The similarity of a near duplicate is the count of equal bits of its 64-bit fingerprint. */
export function similarityShare(similarity: number): number {
  return Math.floor((similarity * 100) / 64) / 100;
}
