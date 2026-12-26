import { queryOptions } from "@tanstack/react-query";

import { apiClient } from "@/lib/api-client";
import type { components } from "@/lib/api-types.gen";
import { backgroundHeaders, liveReads } from "@/lib/background-reads";

import { pipelineKey } from "./api";

type Schema = components["schemas"];
export type ApplicationScorecards = Schema["ApplicationScorecards"];
export type StageScorecards = Schema["StageScorecards"];
export type PanelMember = Schema["PanelMember"];
export type VisibleSubmission = Schema["VisibleSubmission"];
export type ScorecardAttribute = Schema["ScorecardAttribute"];
export type ScorecardRequest = Schema["ScorecardRequest"];
export type ScorecardStatus = Schema["ScorecardStatus"];
export type Recommendation = Schema["ScorecardRecommendation"];
export type SubmissionInput = Schema["SubmissionInput"];
export type TemplateAttributeInput = Schema["ScorecardAttributeRequest"];

export const RECOMMENDATIONS: Recommendation[] = ["strong_no", "no", "yes", "strong_yes"];

const scope = (unit: string) => [...pipelineKey(unit), "scorecards"] as const;
export const scorecardsKey = (unit: string, application: string) => [...scope(unit), "application", application];
export const scorecardRequestsKey = (unit: string) => [...scope(unit), "requests"];

export function scorecardsQuery(unit: string, application: string) {
  return queryOptions({
    ...liveReads,
    queryKey: scorecardsKey(unit, application),
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/applications/{application_id}/scorecards", {
        params: { path: { business_unit_id: unit, application_id: application } },
        ...backgroundHeaders(context),
        signal: context.signal,
      }),
  });
}

export function scorecardRequestsQuery(unit: string, status: ScorecardStatus) {
  return queryOptions({
    queryKey: [...scorecardRequestsKey(unit), status],
    queryFn: ({ signal }) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/scorecard-requests", {
        params: { path: { business_unit_id: unit }, query: { status, limit: 100 } },
        signal,
      }),
  });
}

export function templateQuery(unit: string, job: string, stage: string) {
  return queryOptions({
    queryKey: [...scope(unit), "template", job, stage],
    queryFn: ({ signal }) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/scorecard-template", {
        params: { path: { business_unit_id: unit, job_id: job, stage_id: stage } },
        signal,
      }),
  });
}

export function jobTemplateQuery(unit: string, job: string, enabled: boolean) {
  return queryOptions({
    queryKey: [...scope(unit), "job-template", job],
    enabled,
    queryFn: async ({ signal }) =>
      (
        await apiClient.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}", {
          params: { path: { business_unit_id: unit, job_id: job } },
          signal,
        })
      ).scorecard_template,
  });
}

export function putTemplate(unit: string, job: string, stage: string, attributes: TemplateAttributeInput[]) {
  return apiClient.PUT("/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/scorecard-template", {
    params: { path: { business_unit_id: unit, job_id: job, stage_id: stage } },
    body: { attributes },
  });
}

export function setPanel(unit: string, application: string, stage: string, userIds: string[]) {
  return apiClient.PUT("/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/panel", {
    params: { path: { business_unit_id: unit, application_id: application, stage_id: stage } },
    body: { user_ids: userIds },
  });
}

export function submitScorecard(unit: string, application: string, stage: string, body: SubmissionInput) {
  return apiClient.POST(
    "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/scorecard",
    {
      params: { path: { business_unit_id: unit, application_id: application, stage_id: stage } },
      body,
    },
  );
}

/** Replaces the stages the `201` body carries in the cached view, so the unlock needs no reload. */
export function mergeStages(previous: ApplicationScorecards | undefined, next: ApplicationScorecards) {
  if (!previous) return next;
  const incoming = new Map(next.stages.map((stage) => [stage.stage_id, stage]));
  const kept = previous.stages.map((stage) => incoming.get(stage.stage_id) ?? stage);
  const added = next.stages.filter(({ stage_id }) => !previous.stages.some((stage) => stage.stage_id === stage_id));
  return { ...previous, stages: [...kept, ...added] };
}

export const NOT_ASSESSED = "not_assessed";
export type RatingChoice = Recommendation | typeof NOT_ASSESSED;
/** One attribute as typed. `name` is kept: a stored scorecard's template may no longer have it. */
export type RatingDraft = { rating: RatingChoice | undefined; note: string; name: string };

const chosen = (rating: RatingChoice | undefined) => (rating && rating !== NOT_ASSESSED ? rating : null);

/** Whether something was typed that the stored scorecard does not hold. */
export function differs(
  draft: { recommendation?: Recommendation; notes: string; drafts: Record<string, RatingDraft> },
  stored: Pick<VisibleSubmission, "recommendation" | "notes" | "ratings">,
): boolean {
  if (draft.recommendation && draft.recommendation !== stored.recommendation) return true;
  if (draft.notes.trim() && draft.notes.trim() !== stored.notes) return true;
  return Object.entries(draft.drafts).some(([id, { rating, note }]) => {
    const saved = stored.ratings.find(({ attribute_id }) => attribute_id === id);
    // "Not assessed" is a choice too: it differs from a stored rating.
    return (
      (rating !== undefined && chosen(rating) !== (saved?.rating ?? null)) ||
      (note.trim() !== "" && note.trim() !== saved?.note)
    );
  });
}

/** The stored template's attributes, then those that were typed and it does not have. */
export function typedAttributes(
  snapshot: readonly Pick<ScorecardAttribute, "id" | "name">[],
  drafts: Record<string, RatingDraft>,
): Pick<ScorecardAttribute, "id" | "name">[] {
  const known = new Set(snapshot.map(({ id }) => id));
  const typedOnly = Object.entries(drafts).filter(([id]) => !known.has(id));
  return [...snapshot, ...typedOnly.map(([id, { name }]) => ({ id, name }))];
}
