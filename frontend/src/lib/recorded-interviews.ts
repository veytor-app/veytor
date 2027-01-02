import { type QueryClient, queryOptions } from "@tanstack/react-query";

import type { TFunction } from "i18next";

import { apiClient, buildUrl, isApiError, isWriteOutcomeUnknown } from "./api-client";
import type { components, paths } from "./api-types.gen";
import { backgroundHeaders, liveReads } from "./background-reads";
import type { ApplicationScorecards, RatingDraft, StageScorecards } from "./pipeline/scorecards";

type Schema = components["schemas"];
export type Interview = Schema["Interview"];
export type SpeakerRole = Schema["SpeakerRole"];
const list = "/v1/business-units/{business_unit_id}/applications/{application_id}/recorded-interviews";
const detail = "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}";
const recording = `${detail}/recording` satisfies keyof paths;
const path = (unit: string, id: string) => ({ business_unit_id: unit, interview_id: id });
export const interviewKey = (unit: string, id: string) => ["recorded-interviews", unit, "detail", id] as const;
export const listKey = (unit: string, application: string) =>
  ["recorded-interviews", unit, "list", application] as const;

// A cached success may predate panel removal or consent withdrawal.
export function currentRead<T>(query: { isFetchedAfterMount: boolean; isSuccess: boolean; data: T | undefined }) {
  return query.isFetchedAfterMount && query.isSuccess ? query.data : undefined;
}

export function isPanelInterviewer(
  interview: Pick<Interview, "application_id" | "stage_id" | "interviewer">,
  userId: string | undefined,
  scorecards: ApplicationScorecards | undefined,
) {
  return (
    !!userId &&
    interview.interviewer?.id === userId &&
    scorecards?.application_id === interview.application_id &&
    scorecards.stages.some(
      (stage) => stage.stage_id === interview.stage_id && stage.panel.some((member) => member.user.id === userId),
    )
  );
}

export function synthesisAccess(
  interview: Pick<Interview, "application_id" | "stage_id" | "interviewer">,
  userId: string | undefined,
  scorecards: ApplicationScorecards | undefined,
) {
  const stage =
    scorecards?.application_id === interview.application_id
      ? scorecards.stages.find((row) => row.stage_id === interview.stage_id)
      : undefined;
  const own = stage?.panel.find(({ user }) => user.id === userId);
  return {
    key: JSON.stringify([userId, interview.interviewer?.id, own?.status]),
    locked: own?.status === "requested" && interview.interviewer?.id !== userId,
  };
}

export function interviewsQuery(unit: string, application: string) {
  return queryOptions({
    ...liveReads,
    refetchOnMount: "always",
    queryKey: listKey(unit, application),
    queryFn: (context) =>
      apiClient.GET(list, {
        params: { path: { business_unit_id: unit, application_id: application } },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

export function interviewQuery(unit: string, id: string) {
  return queryOptions({
    ...liveReads,
    refetchOnMount: "always",
    queryKey: interviewKey(unit, id),
    queryFn: (context) =>
      apiClient.GET(detail, {
        params: { path: path(unit, id) },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

export function transcriptQuery(unit: string, id: string, q?: string) {
  return queryOptions({
    ...liveReads,
    refetchOnMount: "always",
    staleTime: 0,
    queryKey: [...interviewKey(unit, id), "transcript", q],
    queryFn: (context) =>
      apiClient.GET(`${detail}/transcript`, {
        ...backgroundHeaders(context),
        params: { path: path(unit, id), query: { q } },
        signal: context.signal,
      }),
  });
}

export const synthesisKey = (unit: string, id: string) => [...interviewKey(unit, id), "synthesis"] as const;

export function synthesisQuery(unit: string, id: string) {
  return queryOptions({
    ...liveReads,
    refetchOnMount: "always",
    retry: false,
    staleTime: 0,
    queryKey: synthesisKey(unit, id),
    queryFn: (context) =>
      apiClient.GET(`${detail}/synthesis`, {
        params: { path: path(unit, id) },
        ...backgroundHeaders(context),
        signal: context.signal,
      }),
  });
}

// Reset the detail alone to unmount the review before rechecking access. Its children
// refetch on mount only after the new detail read succeeds.
export function recheckInterview(client: QueryClient, unit: string, id: string) {
  return client.resetQueries({ queryKey: interviewKey(unit, id), exact: true });
}

export function requestSynthesis(unit: string, id: string) {
  return apiClient.POST(`${detail}/synthesis`, { params: { path: path(unit, id) } });
}

export function scorecardDraft(
  synthesis: Schema["InterviewSynthesis"],
  stage: StageScorecards | undefined,
  userId: string | undefined,
): Record<string, RatingDraft> | undefined {
  if (
    synthesis.status !== "completed" ||
    !stage?.template ||
    !synthesis.items ||
    !stage.panel.some(({ user, status }) => user.id === userId && status === "requested")
  )
    return;
  if (stage.template.attributes.length !== synthesis.items.length) return;
  const draft: Record<string, RatingDraft> = {};
  for (const { id, name } of stage.template.attributes) {
    const item = synthesis.items.find(({ attribute_id }) => attribute_id === id);
    if (!item || !synthesis.template.some((attribute) => attribute.id === id && attribute.name === name)) return;
    draft[id] = {
      name,
      rating: item.suggested_rating ?? undefined,
      note: item.evidence.map(({ statement }) => statement).join(" "),
    };
  }
  return draft;
}

export function createInterview(
  unit: string,
  application: string,
  stage: string,
  interviewer: string,
  transcript: File,
) {
  return apiClient.POST(`${list}/copilot`, {
    params: { path: { business_unit_id: unit, application_id: application } },
    body: { stage_id: stage, interviewer_user_id: interviewer, transcript: transcript.name },
    bodySerializer: ({ stage_id, interviewer_user_id }) => {
      const parts = new FormData();
      parts.set("stage_id", stage_id);
      parts.set("interviewer_user_id", interviewer_user_id);
      parts.set("transcript", new Blob([transcript], { type: "text/vtt" }), transcript.name);
      return parts;
    },
  });
}

export function attachRecording(unit: string, id: string, file: File) {
  // Some systems give no type for a video file. The extension then names its container.
  const container = /\.(mp4|webm)$/i.exec(file.name)?.[1]?.toLowerCase();
  return apiClient.PUT(recording, {
    params: { path: path(unit, id) },
    headers: { "Content-Type": file.type || (container ? `video/${container}` : "") },
    body: file.name,
    bodySerializer: () => file,
  });
}

export function recordingUrl(unit: string, id: string) {
  const url = recording
    .replace("{business_unit_id}", encodeURIComponent(unit))
    .replace("{interview_id}", encodeURIComponent(id));
  return buildUrl(import.meta.env.VITE_API_BASE_URL, url, window.location.origin);
}

export function saveSpeakers(unit: string, id: string, roles: Schema["SpeakerAssignment"][]) {
  return apiClient.PUT(`${detail}/speakers`, { params: { path: path(unit, id) }, body: { roles } });
}

// Creating an interview twice duplicates it. Sending its recording again cannot: the server takes only one.
export function isResubmitUnsafe(error: unknown, created: string | undefined) {
  return !created && isWriteOutcomeUnknown(error);
}

// These refusals can mean that the reader lost access to the transcript.
export function deniesTranscript(error: unknown) {
  return isApiError(error) && [401, 403, 404, 410].includes(error.status);
}

export function interviewError(t: TFunction, error: unknown, upload?: "transcript" | "recording") {
  if (upload && isWriteOutcomeUnknown(error))
    return t(
      upload === "recording" ? "interviews.recorded.errors.unknownRecording" : "interviews.recorded.errors.unknown",
    );
  if (isApiError(error)) {
    if (error.type === "urn:talvoro:problem:consent-required") return t("interviews.recorded.errors.consent");
    if (error.type === "urn:talvoro:problem:synthesis-unavailable")
      return t("interviews.recorded.synthesis.unavailable");
    if (error.status === 422) {
      const code = error.errors?.[0]?.code;
      if (code)
        return t(`interviews.recorded.errors.${code}`, { defaultValue: t("interviews.recorded.errors.invalid") });
    }
    if (error.status === 413) return t("interviews.recorded.errors.size");
    if (error.status === 415)
      return t(
        upload === "transcript" ? "interviews.recorded.errors.transcriptFormat" : "interviews.recorded.errors.format",
      );
    if (error.status === 403) return t("interviews.recorded.errors.denied");
    if (error.status === 404 || error.status === 410) return t("interviews.recorded.errors.unavailable");
    // A retried recording is refused when an earlier attempt did attach it, or the interview moved on.
    if (upload === "recording" && error.type === "urn:talvoro:problem:interview-state-conflict")
      return t("interviews.recorded.errors.checkInterview");
    if (error.status === 409) return t("interviews.recorded.errors.changed");
  }
  return t("interviews.recorded.errors.failed");
}

export function inviteAiInterview(unit: string, application: string, body: Schema["Invitation"], signal: AbortSignal) {
  return apiClient.POST(`${list}/ai`, {
    params: { path: { business_unit_id: unit, application_id: application } },
    body,
    signal,
  });
}

export function resendAiInterview(unit: string, id: string, signal: AbortSignal) {
  return apiClient.POST(`${detail}/resend`, { params: { path: path(unit, id) }, signal });
}

export function cancelAiInterview(unit: string, id: string, signal: AbortSignal) {
  return apiClient.POST(`${detail}/cancel`, { params: { path: path(unit, id) }, signal });
}

export function aiInterviewAttempts(unit: string, id: string, signal: AbortSignal) {
  return apiClient.GET(`${detail}/attempts`, { params: { path: path(unit, id) }, signal });
}

/** Reads the list and each AI interview's detail again. Rejects when one of them fails. */
export async function refreshAiInterviews(client: QueryClient, unit: string, application: string) {
  // A read already under way may predate the write: cancel it, so it is not reused.
  await client.cancelQueries({ queryKey: listKey(unit, application), exact: true });
  const { items } = await client.fetchQuery({ ...interviewsQuery(unit, application), staleTime: 0, retry: false });
  await Promise.all(
    items
      .filter((item) => item.kind === "ai_autonomous_voice")
      .map(async ({ id }) => {
        await client.cancelQueries({ queryKey: interviewKey(unit, id), exact: true });
        await client.fetchQuery({ ...interviewQuery(unit, id), staleTime: 0, retry: false });
      }),
  );
}
