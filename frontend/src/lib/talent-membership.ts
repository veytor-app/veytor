/**
 * What the candidate page reads and writes for the talent pool (talent pool search and rediscovery
 * spec §7.4, §9 S4 item 6).
 */
import { type QueryClient, queryOptions } from "@tanstack/react-query";

import { type ApiClient, apiClient, isApiError } from "./api-client";
import type { components } from "./api-types.gen";
import { type Candidate, type UpdateCandidate, updateCandidate } from "./candidates";
import { bindToIdentity } from "./session";

export type JobPreferences = components["schemas"]["JobPreferences"];

/**
 * What to save when a colleague may have saved since the form was loaded: the newest value of each
 * part the user did not change. Pay is one part; each contract type is its own.
 */
export function mergeJobPreferences(
  loaded: JobPreferences,
  edited: JobPreferences,
  newest: JobPreferences,
): JobPreferences {
  const before = loaded.desired_pay;
  const after = edited.desired_pay;
  const samePay =
    before?.min_cents === after?.min_cents && before?.currency === after?.currency && before?.period === after?.period;
  const removed = loaded.contract_types.filter((id) => !edited.contract_types.includes(id));
  const kept = newest.contract_types.filter((id) => !removed.includes(id));
  const added = edited.contract_types.filter((id) => !loaded.contract_types.includes(id) && !kept.includes(id));
  return { desired_pay: samePay ? newest.desired_pay : after, contract_types: [...kept, ...added] };
}

/** The save was refused: the stored preferences are no longer the ones it was merged over. */
export function isJobPreferencesChanged(error: unknown): boolean {
  return isApiError(error) && error.status === 409 && error.type === "urn:talvoro:problem:job-preferences-changed";
}

/**
 * Saves the user's changes over the candidate as it is now, and returns what was sent. The API
 * replaces the whole object, so it is read again first; a failed read saves nothing. The write
 * names what was read: when a colleague saved in between, it is read, merged, and sent once more.
 */
export async function saveJobPreferences(
  queryClient: QueryClient,
  candidate: Candidate,
  loaded: JobPreferences,
  edited: JobPreferences,
  client: ApiClient = apiClient,
): Promise<JobPreferences> {
  const sameIdentity = bindToIdentity();
  const save = async () => {
    const newest = await client.GET("/v1/business-units/{business_unit_id}/candidates/{candidate_id}", {
      params: { path: { business_unit_id: candidate.business_unit_id, candidate_id: candidate.id } },
    });
    // Masked since the form was loaded, or another account signed in: nothing is saved.
    if (!newest.job_preferences || !sameIdentity(() => true)) {
      throw new Error("job preferences cannot be saved");
    }
    const preferences = mergeJobPreferences(loaded, edited, newest.job_preferences);
    const body: UpdateCandidate = { job_preferences: preferences, expected_job_preferences: newest.job_preferences };
    await updateCandidate(queryClient, candidate, body, client);
    return preferences;
  };
  try {
    return await save();
  } catch (error) {
    if (!isJobPreferencesChanged(error)) {
      throw error;
    }
    return save();
  }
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
