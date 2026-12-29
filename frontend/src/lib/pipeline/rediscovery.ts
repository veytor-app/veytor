import { queryOptions } from "@tanstack/react-query";

import { apiClient, isApiError } from "@/lib/api-client";
import type { components } from "@/lib/api-types.gen";
import { backgroundHeaders, liveReads } from "@/lib/background-reads";

import { pipelineKey } from "./api";

type Schema = components["schemas"];
export type Suggestion = Schema["RediscoverySuggestion"];
export type AddPlan = Schema["AddPlan"];

/** How often the column reads again while the job's run is `pending`. */
export const PENDING_RUN_MS = 3000;

/** A viewer the API refuses has a board without the column. */
export const isRefusedViewer = (error: unknown) => isApiError(error) && [401, 403, 404].includes(error.status);

/** Whether the column reads again: a refused viewer keeps the cached `pending`, which never ends. */
export const awaitsRun = (status: string | undefined, error: unknown) =>
  status === "pending" && !isRefusedViewer(error);

/** The refusals after which the column no longer lists the suggestion (spec §7.5). */
const UNLISTING = ["conflict", "consent-required", "candidate-anonymized"].map((type) => `urn:talvoro:problem:${type}`);

/** A refusal that leaves nothing to do with the suggestion: it is gone or already decided. */
export const isDecidedOrGone = (error: unknown) =>
  isApiError(error) && (error.status === 404 || UNLISTING.includes(error.type));

/** A plan read that no retry can pass: the suggestion is gone, or the job cannot take it now. */
export const endsAdd = (error: unknown) => isDecidedOrGone(error) || (isApiError(error) && error.status === 409);

export const rediscoveryKey = (unit: string, job: string) => [...pipelineKey(unit), "rediscovery", job] as const;

const suggestionPath = (unit: string, suggestion: string) => ({
  business_unit_id: unit,
  suggestion_id: suggestion,
});

export function rediscoveryQuery(unit: string, job: string) {
  return queryOptions({
    ...liveReads,
    queryKey: rediscoveryKey(unit, job),
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/rediscovery", {
        params: { path: { business_unit_id: unit, job_id: job } },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

/** Read afresh each time the dialog opens: its token stands for what the user is about to confirm. */
export function addPlanQuery(unit: string, suggestion: string) {
  return queryOptions({
    queryKey: [...pipelineKey(unit), "add-plan", suggestion],
    gcTime: 0,
    staleTime: Number.POSITIVE_INFINITY,
    retry: false,
    queryFn: ({ signal }) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/add-plan", {
        params: { path: suggestionPath(unit, suggestion) },
        signal,
      }),
  });
}

export function addSuggestion(unit: string, suggestion: string, planToken: string) {
  return apiClient.POST("/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/add", {
    params: { path: suggestionPath(unit, suggestion) },
    body: { plan_token: planToken },
  });
}

export function dismissSuggestion(unit: string, suggestion: string) {
  return apiClient.POST("/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/dismiss", {
    params: { path: suggestionPath(unit, suggestion) },
  });
}
