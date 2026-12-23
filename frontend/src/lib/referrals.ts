import { infiniteQueryOptions, type QueryClient } from "@tanstack/react-query";

import { apiClient } from "./api-client";
import type { components } from "./api-types.gen";

export type ReferralLinkItem = components["schemas"]["ReferralLinkItem"];

const referralLinksKey = (unit: string) => ["referral-links", unit] as const;

/** The caller's own referral links in one business unit (career site spec §7.10). */
export const referralLinksQueryOptions = (unit: string) =>
  infiniteQueryOptions({
    queryKey: referralLinksKey(unit),
    queryFn: ({ pageParam, signal }) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/referral-links", {
        params: { path: { business_unit_id: unit }, query: { cursor: pageParam } },
        signal,
      }),
    initialPageParam: undefined as string | undefined,
    getNextPageParam: (page) => page.next_cursor ?? undefined,
  });

/** The caller's link to an open job: created once, then the same one is returned. */
export async function getReferralLink(queryClient: QueryClient, unit: string, jobId: string) {
  const link = await apiClient.POST("/v1/business-units/{business_unit_id}/jobs/{job_id}/referral-links", {
    params: { path: { business_unit_id: unit, job_id: jobId } },
  });
  void queryClient.invalidateQueries({ queryKey: referralLinksKey(unit) });
  return link;
}
