import { type QueryClient, queryOptions } from "@tanstack/react-query";

import { apiClient, isApiError, isWriteOutcomeUnknown } from "../api-client";
import type { components } from "../api-types.gen";
import { bindToIdentity } from "../session";
import { JOB_STATE_CONFLICT_TYPE, JOBS_QUERY_KEY, jobQueryOptions, refreshJob } from "./api";
import { CAREERS_QUERY_KEY } from "./careers";

export type Approval = components["schemas"]["ApprovalBody"];

export type JobTransition =
  | { action: "submit" | "unpublish" | "close" }
  | { action: "approve" | "withdraw"; approvalId: string }
  | { action: "reject"; approvalId: string; comment: string }
  | { action: "fill" | "cancel" | "reopen"; openingId: string };

export const JOB_NOT_READY_TYPE = "urn:talvoro:problem:job-not-ready";
export const SELF_APPROVAL_TYPE = "urn:talvoro:problem:self-approval-not-allowed";

export function approvalsQueryOptions(businessUnitId: string, jobId: string) {
  return queryOptions({
    queryKey: [...JOBS_QUERY_KEY, businessUnitId, "approvals", jobId],
    queryFn: ({ signal }) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/approvals", {
        params: { path: { business_unit_id: businessUnitId, job_id: jobId } },
        signal,
      }),
  });
}

export async function transitionJob(
  queryClient: QueryClient,
  businessUnitId: string,
  jobId: string,
  transition: JobTransition,
) {
  const sameIdentity = bindToIdentity();
  const path = { business_unit_id: businessUnitId, job_id: jobId };
  const approvalsKey = approvalsQueryOptions(businessUnitId, jobId).queryKey;
  const jobKey = jobQueryOptions(businessUnitId, jobId).queryKey;
  const base = "/v1/business-units/{business_unit_id}/jobs/{job_id}";
  try {
    const job = await (() => {
      if (transition.action === "approve" || transition.action === "withdraw") {
        return apiClient.POST(`${base}/${transition.action}`, {
          params: { path },
          body: { approval_id: transition.approvalId },
        });
      }
      if (transition.action === "reject") {
        return apiClient.POST(`${base}/reject`, {
          params: { path },
          body: { approval_id: transition.approvalId, comment: transition.comment },
        });
      }
      if ("openingId" in transition) {
        return apiClient.POST(`${base}/openings/{opening_id}/${transition.action}`, {
          params: { path: { ...path, opening_id: transition.openingId } },
        });
      }
      return apiClient.POST(`${base}/${transition.action}`, { params: { path } });
    })();
    await sameIdentity(() => queryClient.cancelQueries({ queryKey: jobKey }));
    await Promise.all([
      refreshJob(queryClient, businessUnitId, job, sameIdentity),
      sameIdentity(() => queryClient.invalidateQueries({ queryKey: approvalsKey })),
      sameIdentity(() => queryClient.invalidateQueries({ queryKey: CAREERS_QUERY_KEY })),
    ]);
  } catch (error) {
    if (isApiError(error) && error.type === JOB_NOT_READY_TYPE) {
      await sameIdentity(() => queryClient.invalidateQueries({ queryKey: jobKey }));
    }
    // A conflict or lost response can mean another state is already committed on the server.
    if (isApiError(error) && (error.type === JOB_STATE_CONFLICT_TYPE || isWriteOutcomeUnknown(error))) {
      await sameIdentity(() =>
        Promise.all([
          queryClient.invalidateQueries({ queryKey: jobKey }),
          queryClient.invalidateQueries({ queryKey: approvalsKey }),
          queryClient.invalidateQueries({ queryKey: [...JOBS_QUERY_KEY, businessUnitId, "list"] }),
          queryClient.invalidateQueries({ queryKey: CAREERS_QUERY_KEY }),
        ]),
      );
    }
    throw error;
  }
}
