import { infiniteQueryOptions, queryOptions } from "@tanstack/react-query";

import { apiClient } from "@/lib/api-client";
import type { components } from "@/lib/api-types.gen";
import { backgroundHeaders, liveReads } from "@/lib/background-reads";

type Schema = components["schemas"];
export type Stage = Schema["PipelineStage"];
export type Card = Schema["PipelineApplicationCard"];
export type Board = Schema["PipelineBoard"];
export type Column = Schema["PipelineBoardColumn"];
export type Automation = Schema["StageEntryAutomationInput"];
export type StageUpdate = Schema["UpdatePipelineStage"];
export type BoardFilters = {
  q?: string;
  entered_after?: string;
  entered_before?: string;
  scorecards?: Schema["PipelineScorecardFilter"];
};
export type Move = { cards: Card[]; target: string; bulk: boolean };

export const pipelineKey = (unit: string) => ["pipeline", unit] as const;
const jobPath = (unit: string, job: string) => ({ business_unit_id: unit, job_id: job });
const appPath = (unit: string, app: string) => ({ business_unit_id: unit, application_id: app });

export function boardQuery(unit: string, job: string, limit = 50, filters: BoardFilters = {}) {
  return queryOptions({
    ...liveReads,
    queryKey: [...pipelineKey(unit), "board", job, limit, filters],
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline", {
        params: { path: jobPath(unit, job), query: { limit_per_stage: limit, ...filters } },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

export function columnQuery(unit: string, job: string, column: Column, filters: BoardFilters = {}) {
  return infiniteQueryOptions({
    ...liveReads,
    queryKey: [...pipelineKey(unit), "column", job, column.stage.id, filters],
    initialPageParam: null as string | null,
    initialData: { pages: [{ items: column.items, next_cursor: column.next_cursor }], pageParams: [null] },
    initialDataUpdatedAt: Date.now(),
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/applications", {
        params: {
          path: jobPath(unit, job),
          query: { stage_id: column.stage.id, cursor: context.pageParam ?? undefined, ...filters },
        },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
    getNextPageParam: (page) => page.next_cursor ?? undefined,
  });
}

export function stagesQuery(unit: string, job: string) {
  return queryOptions({
    ...liveReads,
    queryKey: [...pipelineKey(unit), "stages", job],
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/stages", {
        params: { path: jobPath(unit, job), query: { include_archived: true } },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

export function applicationQuery(unit: string, app: string) {
  return queryOptions({
    ...liveReads,
    queryKey: [...pipelineKey(unit), "application", app],
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/applications/{application_id}", {
        params: { path: appPath(unit, app) },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

export function candidateApplicationsQuery(unit: string, candidate: string) {
  return queryOptions({
    queryKey: [...pipelineKey(unit), "candidate", candidate],
    ...liveReads,
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/candidates/{candidate_id}/applications", {
        params: { path: { business_unit_id: unit, candidate_id: candidate } },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

export function addApplication(unit: string, job: string, candidate: string) {
  return apiClient.POST("/v1/business-units/{business_unit_id}/jobs/{job_id}/applications", {
    params: { path: jobPath(unit, job) },
    body: { candidate_id: candidate },
  });
}

export async function moveApplications(unit: string, job: string, { cards, target, bulk }: Move) {
  const body = { to_stage_id: target };
  if (bulk) {
    const result = await apiClient.POST("/v1/business-units/{business_unit_id}/jobs/{job_id}/applications/move-stage", {
      params: { path: jobPath(unit, job) },
      body: {
        ...body,
        items: cards.map((card) => ({
          application_id: card.id,
          from_stage_id: card.stage_id,
          expected_revision: card.revision,
        })),
      },
    });
    return result.items;
  }
  const [card] = cards;
  if (!card) return [];
  return [
    await apiClient.POST("/v1/business-units/{business_unit_id}/applications/{application_id}/move-stage", {
      params: { path: appPath(unit, card.id) },
      body: { ...body, from_stage_id: card.stage_id, expected_revision: card.revision },
    }),
  ];
}

export function createStage(unit: string, job: string, name: string, after: string | null, requestKey: string) {
  return apiClient.POST("/v1/business-units/{business_unit_id}/jobs/{job_id}/stages", {
    params: { path: jobPath(unit, job) },
    body: { name, after_stage_id: after, request_key: requestKey },
  });
}

export function updateStage(unit: string, job: string, stage: string, body: StageUpdate) {
  return apiClient.PATCH("/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}", {
    params: { path: { ...jobPath(unit, job), stage_id: stage } },
    body,
  });
}

export function archiveStage(unit: string, job: string, stage: string) {
  return apiClient.POST("/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/archive", {
    params: { path: { ...jobPath(unit, job), stage_id: stage } },
  });
}
