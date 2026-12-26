/**
 * The fit of an application (resume parsing and matching spec §7.6). It is AI-derived from the
 * candidate's data, so it is never fresh: a consent withdrawn in the portal must show on the next
 * visit.
 */
import { queryOptions } from "@tanstack/react-query";

import { apiClient } from "./api-client";
import type { components } from "./api-types.gen";
import { backgroundHeaders, liveReads } from "./background-reads";
import { pipelineKey } from "./pipeline/api";

type Schema = components["schemas"];
export type FitSummary = Schema["FitSummary"];
export type FitEvaluation = Schema["FitEvaluation"];

/** The three weighted components, in the order the pages show them. */
export const WEIGHT_KEYS = ["overall_skill", "recent_skill", "seniority"] as const;

/** How often the drawer asks again while an evaluation is running or was just requested. */
export const FIT_POLL_MS = 3000;

/** Under the application's key, so the board's live reads refresh it with the drawer. */
export const fitKey = (unit: string, application: string) =>
  [...pipelineKey(unit), "application", application, "fit"] as const;

const applicationPath = (unit: string, application: string) => ({
  business_unit_id: unit,
  application_id: application,
});

export function fitQuery(unit: string, application: string) {
  return queryOptions({
    ...liveReads,
    queryKey: fitKey(unit, application),
    staleTime: 0,
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/applications/{application_id}/fit", {
        params: { path: applicationPath(unit, application) },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

export function evaluateFit(unit: string, application: string) {
  return apiClient.POST("/v1/business-units/{business_unit_id}/applications/{application_id}/fit/evaluate", {
    params: { path: applicationPath(unit, application) },
  });
}
