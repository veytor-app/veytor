import { useState } from "react";

import { useInfiniteQuery, useMutation, useQueryClient } from "@tanstack/react-query";

import { apiClient, isWriteOutcomeUnknown } from "@/lib/api-client";
import type { components } from "@/lib/api-types.gen";
import { onlineWrites } from "@/lib/not-sent";
import { bindToIdentity } from "@/lib/session";

type Schema = components["schemas"];
export type Prospect = Schema["JobProspect"];
export type Status = Schema["ProspectStatus"];
export type Sequence = Schema["OutreachSequence"];
export type Draft = Schema["CreateSequence"];
export type Step = Schema["Step"];
export type Preview = Schema["PreviewStep"];
export type ImportProfile = Schema["ImportProfile"];
export type Scope = { business_unit_id: string; job_id: string };
export const sourcingKey = (scope: Scope) => ["sourcing", scope.business_unit_id, scope.job_id] as const;
export const sequencesKey = (scope: Scope) => [...sourcingKey(scope), "sequences"] as const;

function prospects(path: Scope, status: Status | undefined, cursor: string | undefined, signal: AbortSignal) {
  return apiClient.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/prospects", {
    params: { path, query: { status, cursor } },
    signal,
  });
}
export function sequences(path: Scope, signal: AbortSignal) {
  return apiClient.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/outreach-sequences", {
    params: { path },
    signal,
  });
}
export function importProfile(scope: Scope, body: ImportProfile) {
  return apiClient.POST("/v1/business-units/{business_unit_id}/crm/import-profile", {
    params: { path: { business_unit_id: scope.business_unit_id } },
    body,
  });
}
export function saveSequence(scope: Scope, id: string | undefined, body: Draft) {
  return id
    ? apiClient.PATCH("/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}", {
        params: { path: { business_unit_id: scope.business_unit_id, sequence_id: id } },
        body,
      })
    : apiClient.POST("/v1/business-units/{business_unit_id}/jobs/{job_id}/outreach-sequences", {
        params: { path: scope },
        body,
      });
}
export function transition(scope: Scope, id: string, action: "activate" | "archive") {
  const params = { path: { business_unit_id: scope.business_unit_id, sequence_id: id } };
  return action === "activate"
    ? apiClient.POST("/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/activate", { params })
    : apiClient.POST("/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/archive", { params });
}
export function preview(scope: Scope, id: string, prospect_id: string, signal: AbortSignal) {
  return apiClient.POST("/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/preview", {
    params: { path: { business_unit_id: scope.business_unit_id, sequence_id: id } },
    body: { prospect_id },
    signal,
  });
}

export function useSourcingWrite<T, R>(scope: Scope, send: (input: T) => Promise<R>, onSaved: (result: R) => void) {
  const client = useQueryClient();
  const [write] = useState(() => onlineWrites(isWriteOutcomeUnknown));
  return useMutation({
    mutationFn: async (input: T) => {
      const current = bindToIdentity();
      try {
        const result = await write(() => send(input));
        current(() => onSaved(result));
      } finally {
        current(() => void client.invalidateQueries({ queryKey: sourcingKey(scope) }));
      }
    },
  });
}

export function useProspects(scope: Scope, status: Status | undefined) {
  return useInfiniteQuery({
    queryKey: [...sourcingKey(scope), "prospects", status],
    queryFn: ({ pageParam, signal }) => prospects(scope, status, pageParam, signal),
    initialPageParam: undefined as string | undefined,
    getNextPageParam: (page) => page.next_cursor,
  });
}
