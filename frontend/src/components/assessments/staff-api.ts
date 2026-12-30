import { queryOptions } from "@tanstack/react-query";

import { apiClient, createApiClient, notifyApiError } from "@/lib/api-client";
import { backgroundHeaders, liveReads } from "@/lib/background-reads";

import type { AssessmentPaths, Manage, StaffAssessmentsProps } from "./contract";

const staff = createApiClient<AssessmentPaths>({
  baseUrl: import.meta.env.VITE_API_BASE_URL,
  onError: notifyApiError,
});

export function staffRequests(unit: string, application: string) {
  const path = { business_unit_id: unit, application_id: application };
  const submission = (submission_id: string) => ({ path: { business_unit_id: unit, submission_id } });
  const list = "/v1/business-units/{business_unit_id}/applications/{application_id}/assessments";
  const reads: Pick<StaffAssessmentsProps, "read" | "readDetail"> = {
    read: (signal) =>
      staff.GET(list, { params: { path }, signal, cache: "no-store", headers: { "X-Veytor-Background": "1" } }),
    readDetail: (id, signal) =>
      staff.GET("/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}", {
        params: submission(id),
        signal,
        cache: "no-store",
      }),
  };
  const actions: Omit<Manage, "templates" | "stages" | "currentStageId"> = {
    send: (body) => staff.POST(list, { params: { path }, body }),
    resend: (id, body) =>
      staff.POST("/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/resend", {
        params: submission(id),
        body,
      }),
    cancel: (id) =>
      staff.POST("/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/cancel", {
        params: submission(id),
      }),
    voidResult: (id, body) =>
      staff.POST("/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/void", {
        params: submission(id),
        body,
      }),
    share: (id) =>
      staff.POST("/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/share", {
        params: submission(id),
        cache: "no-store",
      }),
  };
  return { reads, actions };
}

export function activeTemplates(unit: string, viewer: string) {
  return queryOptions({
    ...liveReads,
    queryKey: ["assessment-templates", viewer, unit, "active"],
    staleTime: 0,
    queryFn: async (context) => {
      const templates: Manage["templates"][number][] = [];
      let cursor: string | undefined;
      do {
        const page = await apiClient.GET("/v1/business-units/{business_unit_id}/assessment-templates", {
          params: { path: { business_unit_id: unit }, query: { cursor, include_archived: false, limit: 100 } },
          signal: context.signal,
          ...backgroundHeaders(context),
        });
        for (const { id, title, kind, questions, archived_at, time_limit_minutes } of page.items) {
          if (!archived_at)
            templates.push({ id, title, kind, time_limit_minutes, scored: questions.some(({ points }) => points > 0) });
        }
        cursor = page.next_cursor ?? undefined;
      } while (cursor);
      return templates;
    },
  });
}
