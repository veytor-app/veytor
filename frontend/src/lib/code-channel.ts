import { mutationOptions, type QueryClient, type QueryFunctionContext, queryOptions } from "@tanstack/react-query";

import { apiClient } from "./api-client";
import type { components } from "./api-types.gen";
import { backgroundHeaders, liveReads } from "./background-reads";

export function publicWarning({ sent, allowance }: components["schemas"]["LaneUsage"]) {
  if (sent >= allowance) return "spent";
  if (sent * 5 >= allowance * 4) return "critical";
  return sent * 2 >= allowance ? "half" : null;
}

export const codeChannel = queryOptions({
  queryKey: ["privacy", "code-channel"],
  queryFn: (context: QueryFunctionContext<string[]>) =>
    apiClient.GET("/v1/privacy/code-channel", { signal: context.signal, ...backgroundHeaders(context) }),
  staleTime: 0,
  ...liveReads,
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
