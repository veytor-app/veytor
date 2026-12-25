/**
 * The ranked applications of a job and its match settings (resume parsing and matching spec §7.5,
 * §7.6). The ranking is AI-derived from candidate data, so it is never fresh: a consent withdrawn
 * in the portal must show on the next visit.
 */
import { type Query, type QueryKey, queryOptions } from "@tanstack/react-query";

import { apiClient, isApiError } from "./api-client";
import type { components } from "./api-types.gen";
import { backgroundHeaders, backgroundRefetch, liveReads } from "./background-reads";
import { normalizeWeights, WEIGHT_TOTAL } from "./jobs/weights";
import { WEIGHT_KEYS } from "./matching-fit";
import { assertOnline } from "./not-sent";
import { pipelineKey } from "./pipeline/api";
import { shouldRetryQuery } from "./query-client";

type Schema = components["schemas"];
export type JobRanking = Schema["JobRanking"];
// `version`, `expected_version` and the 409 are part of the published contract (spec §7.5) that the
// generated types do not carry yet.
export type JobMatchSettings = Schema["JobMatchSettings"] & { version: number };
export type MatchSettings = Schema["MatchSettings"];
export type MatchWeights = MatchSettings["weights"];

export const MATCH_SETTINGS_CHANGED = "urn:talvoro:problem:match-settings-changed";

export const RECENCY_WINDOW = { min: 12, max: 60 } as const;

export type RankingView = {
  stage?: string | undefined;
  cursor?: string | undefined;
  unscored?: string | undefined;
};

export const weightsTotal = (weights: MatchWeights) => WEIGHT_KEYS.reduce((sum, key) => sum + weights[key], 0);

export const sameScoring = (a: MatchSettings, b: MatchSettings) =>
  WEIGHT_KEYS.every((key) => a.weights[key] === b.weights[key]) &&
  a.recency_window_months === b.recency_window_months &&
  a.seniority_level === b.seniority_level;

/** The API's `normalize_weights` over the three match weights (spec §6.6). */
export function normalizeMatchWeights(weights: MatchWeights): MatchWeights {
  const [overall_skill = 0, recent_skill = 0, seniority = 0] = normalizeWeights(WEIGHT_KEYS.map((key) => weights[key]));
  return { overall_skill, recent_skill, seniority };
}

/** Seniority counts only with a level, so without one a skill weight must be above 0. */
export const hasActiveComponent = (weights: MatchWeights, level: MatchSettings["seniority_level"]) =>
  weights.overall_skill > 0 || weights.recent_skill > 0 || (weights.seniority > 0 && level !== null);

/** The ranking previews only weights that total 100, so an unfinished edit is previewed normalized. */
export const previewWeights = (weights: MatchWeights) =>
  weightsTotal(weights) === WEIGHT_TOTAL ? weights : normalizeMatchWeights(weights);

/**
 * The weights to preview, or nothing while they score nothing under the saved level, which the
 * API reads, or under the level chosen in the panel. Normalizing gives every component some weight,
 * so the edited weights themselves are judged.
 */
export function activePreview(
  weights: MatchWeights,
  stored: MatchSettings["seniority_level"],
  chosen: MatchSettings["seniority_level"],
): MatchWeights | undefined {
  const active = hasActiveComponent(weights, stored) && hasActiveComponent(weights, chosen);
  return active ? previewWeights(weights) : undefined;
}

const jobPath = (unit: string, job: string) => ({ business_unit_id: unit, job_id: job });

/** Under the pipeline's key, so what changes the board's cards also refreshes these. */
export const rankingKey = (unit: string, job: string) => [...pipelineKey(unit), "ranking", job] as const;
export const matchSettingsKey = (unit: string, job: string) => [...pipelineKey(unit), "match-settings", job] as const;

/**
 * A `503` means the read ran into the API's time limit. Each new try would start the same slow
 * read again, so only the person asks for one.
 */
export const isRankingUnavailable = (error: unknown) => isApiError(error) && error.status === 503;

function readUnlessUnavailable<T, E, D, K extends QueryKey>(query: Query<T, E, D, K>) {
  return !isRankingUnavailable(query.state.error) && backgroundRefetch(query);
}

export function rankingQuery(unit: string, job: string, view: RankingView, preview?: MatchWeights) {
  const weights = preview ? WEIGHT_KEYS.map((key) => preview[key]).join(",") : undefined;
  return queryOptions({
    queryKey: [...rankingKey(unit, job), view, weights ?? null],
    staleTime: 0,
    retry: (failures, error) => !isRankingUnavailable(error) && shouldRetryQuery(failures, error),
    refetchOnWindowFocus: readUnlessUnavailable,
    refetchOnReconnect: readUnlessUnavailable,
    queryFn: async (context) => {
      try {
        return await apiClient.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/ranking", {
          params: {
            path: jobPath(unit, job),
            query: {
              ...(weights ? { weights } : {}),
              ...(view.stage ? { stage_id: view.stage } : {}),
              ...(view.cursor ? { cursor: view.cursor } : {}),
              ...(view.unscored ? { not_scored_cursor: view.unscored } : {}),
            },
          },
          signal: context.signal,
          ...backgroundHeaders(context),
        });
      } catch (error) {
        // A refusal drops every view of this job's ranking, so that neither a later failure nor
        // another page or stage can put names and scores back on screen.
        if (isApiError(error) && [401, 403, 404].includes(error.status)) {
          const queryKey = rankingKey(unit, job);
          // Cleared before the removal: a view that just changed still shows the previous view's
          // query as its placeholder, also once that query has left the cache.
          for (const query of context.client.getQueryCache().findAll({ queryKey })) {
            query.setState({ data: undefined });
          }
          context.client.removeQueries({ queryKey, type: "inactive" });
        }
        throw error;
      }
    },
  });
}

const readMatchSettings = async (unit: string, job: string, init?: { signal?: AbortSignal; headers?: HeadersInit }) =>
  (await apiClient.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings", {
    params: { path: jobPath(unit, job) },
    ...init,
  })) as unknown as JobMatchSettings;

/** A visibility save that was sent and may have been stored: no answer, a timeout, or a `5xx`. */
export class UnconfirmedSaveError extends Error {
  override readonly name = "UnconfirmedSaveError";
}

/**
 * Saves only whether candidates see their criteria. The request replaces the settings, so it reads
 * them first and sends the stored ones back, never an unsaved edit. When a colleague saves between
 * the read and the write, it reads and sends once more.
 */
export async function saveCandidateVisibility(unit: string, job: string, visible: boolean) {
  assertOnline();
  const send = async () => {
    const stored = await readMatchSettings(unit, job);
    try {
      return await saveMatchSettings(unit, job, {
        weights: stored.weights,
        recency_window_months: stored.recency_window_months,
        seniority_level: stored.seniority_level,
        candidate_explanation_visible: visible,
        expected_version: stored.version,
      });
    } catch (error) {
      // A `4xx` other than a timeout is a refusal: nothing was stored.
      if (isApiError(error) && error.status >= 400 && error.status < 500 && error.status !== 408) throw error;
      throw new UnconfirmedSaveError("The visibility save has no known outcome", { cause: error });
    }
  };
  try {
    return await send();
  } catch (error) {
    if (isApiError(error) && error.type === MATCH_SETTINGS_CHANGED) return send();
    throw error;
  }
}

export function matchSettingsQuery(unit: string, job: string) {
  return queryOptions({
    ...liveReads,
    queryKey: matchSettingsKey(unit, job),
    staleTime: 0,
    queryFn: (context) => readMatchSettings(unit, job, { signal: context.signal, ...backgroundHeaders(context) }),
  });
}

/** One scope per job, so that the saves of its settings run one after the other. */
export const matchSettingsScope = (job: string) => ({ id: `match-settings-${job}` });

export async function saveMatchSettings(
  unit: string,
  job: string,
  body: MatchSettings & { expected_version?: number },
) {
  return (await apiClient.PUT("/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings", {
    params: { path: jobPath(unit, job) },
    body,
  })) as unknown as JobMatchSettings;
}
