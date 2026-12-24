/**
 * What the candidate page reads and writes for the talent pool (talent pool search and rediscovery
 * spec §7.4, §9 S4 item 6).
 */
import { type QueryClient, queryOptions } from "@tanstack/react-query";

import { type ApiClient, apiClient } from "./api-client";
import type { components } from "./api-types.gen";
import { type Candidate, type UpdateCandidate, updateCandidate } from "./candidates";

export type JobPreferences = components["schemas"]["JobPreferences"];

/**
 * The candidate's job preferences, or `undefined` when the API does not send the member yet: the
 * natural-language search slice adds it to the candidate (spec §9 S2).
 */
export function jobPreferencesOf(candidate: Candidate & { job_preferences?: JobPreferences }) {
  return candidate.job_preferences;
}

export function saveJobPreferences(
  queryClient: QueryClient,
  candidate: Candidate,
  preferences: JobPreferences,
  client: ApiClient = apiClient,
) {
  const body: UpdateCandidate & { job_preferences: JobPreferences } = { job_preferences: preferences };
  return updateCandidate(queryClient, candidate, body, client);
}

/** The two purposes that put a candidate in the pool (spec §4, "Two consents, one rule"). */
export function missingTalentConsents(candidate: Candidate) {
  return (["talent_pool", "ai_scoring"] as const).filter((purpose) => candidate.consents[purpose].status !== "active");
}

export function resumeParsesQueryOptions(businessUnitId: string, candidateId: string, client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: ["resume-parses", businessUnitId, candidateId],
    queryFn: ({ signal }) =>
      client.GET("/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses", {
        params: { path: { business_unit_id: businessUnitId, candidate_id: candidateId } },
        signal,
      }),
  });
}
