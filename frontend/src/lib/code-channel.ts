import { mutationOptions, type QueryClient, queryOptions } from "@tanstack/react-query";

import { apiClient } from "./api-client";
import type { components } from "./api-types.gen";

export function publicWarning({ sent, allowance }: components["schemas"]["LaneUsage"]) {
  if (sent >= allowance) return "spent";
  if (sent * 5 >= allowance * 4) return "critical";
  return sent * 2 >= allowance ? "half" : null;
}

export const codeChannel = queryOptions({
  queryKey: ["privacy", "code-channel"],
  queryFn: ({ signal }) => apiClient.GET("/v1/privacy/code-channel", { signal }),
  staleTime: 0,
});

export function saveCeiling({ today, value }: { today: boolean; value: number }) {
  return today
    ? apiClient.PUT("/v1/privacy/code-channel/today", { body: { today_ceiling: value } })
    : apiClient.PUT("/v1/privacy/code-channel", { body: { daily_ceiling: value } });
}

export function ceilingMutation(client: QueryClient) {
  return mutationOptions({
    mutationFn: saveCeiling,
    retry: false,
    // The staff session may have changed while the PUT was in flight.
    onSettled: () => client.invalidateQueries({ queryKey: codeChannel.queryKey }),
  });
}
