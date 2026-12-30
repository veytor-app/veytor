import { useState } from "react";

import { type QueryClient, useInfiniteQuery, useMutation, useQueryClient } from "@tanstack/react-query";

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
export function sequenceChanges(saved: Sequence, draft: Draft): Schema["UpdateSequence"] {
  return {
    ...(saved.name !== draft.name && { name: draft.name }),
    ...(saved.locale !== draft.locale && { locale: draft.locale }),
    ...(JSON.stringify(saved.steps) !== JSON.stringify(draft.steps) && { steps: draft.steps }),
  };
}

export function findSavedSequence(rows: Sequence[], saved: Sequence | null, draft: Draft) {
  if (saved) return rows.find((row) => row.id === saved.id);
  // A name alone can match another recruiter's draft. Use the client-generated step IDs.
  const matches = rows.filter(
    (row) =>
      row.steps.length === draft.steps.length &&
      row.steps.every((step, index) => step.id && step.id === draft.steps[index]?.id),
  );
  return matches.length === 1 ? matches[0] : undefined;
}

export function saveSequence(scope: Scope, saved: Sequence | null, body: Draft) {
  return saved
    ? apiClient.PATCH("/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}", {
        params: { path: { business_unit_id: scope.business_unit_id, sequence_id: saved.id } },
        body: sequenceChanges(saved, body),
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
export function readSequence(scope: Scope, sequence_id: string, signal: AbortSignal) {
  return apiClient.GET("/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}", {
    params: { path: { business_unit_id: scope.business_unit_id, sequence_id } },
    signal,
  });
}
export function preview(scope: Scope, id: string, prospect_id: string, signal: AbortSignal) {
  return apiClient.POST("/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/preview", {
    params: { path: { business_unit_id: scope.business_unit_id, sequence_id: id } },
    body: { prospect_id },
    signal,
  });
}

export async function refreshLibrary(client: QueryClient, scope: Scope) {
  const current = bindToIdentity();
  const key = sequencesKey(scope);
  await current(() => client.cancelQueries({ queryKey: key }));
  return current(() =>
    client.fetchQuery({
      queryKey: key,
      queryFn: ({ signal }) => sequences(scope, signal),
      staleTime: 0,
      networkMode: "always",
      retry: false,
    }),
  );
}

export function useSourcingWrite<T, R>(
  scope: Scope,
  send: (input: T) => Promise<R>,
  onSaved: (result: R) => void,
  onUnknown?: (rows: Sequence[]) => void,
) {
  const client = useQueryClient();
  const [write] = useState(() => onlineWrites(isWriteOutcomeUnknown));
  return useMutation({
    mutationFn: async (input: T) => {
      const current = bindToIdentity();
      try {
        const result = await write(() => send(input));
        current(() => onSaved(result));
      } catch (error) {
        if (onUnknown && isWriteOutcomeUnknown(error)) {
          const library = await current(() => refreshLibrary(client, scope).catch(() => undefined));
          if (library) current(() => onUnknown(library.items));
        } else {
          current(() => void client.invalidateQueries({ queryKey: sourcingKey(scope) }));
        }
        throw error;
      }
      current(() => void client.invalidateQueries({ queryKey: sourcingKey(scope) }));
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
