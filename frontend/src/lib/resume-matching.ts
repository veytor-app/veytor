/**
 * A candidate's resume: upload, parses, and the stored file (resume parsing and matching spec §7.1).
 * A parse is AI-derived from the candidate's data, so it is never fresh: a consent withdrawn in the
 * portal must show on the next visit.
 */
import { focusManager, mutationOptions, type QueryClient, type QueryKey, queryOptions } from "@tanstack/react-query";

import { isNotSent, onlineWrites, writeFailureKey } from "@/lib/not-sent";

import { ApiError, apiClient, isApiError, isWriteOutcomeUnknown } from "./api-client";
import type { components } from "./api-types.gen";
import { backgroundHeaders, liveReads, refreshActive } from "./background-reads";
import { isCandidateWriteOutcomeUnknown } from "./candidates";
import { candidateDocumentsQueryOptions } from "./fast-apply";
import { shouldRetryQuery } from "./query-client";

type Schema = components["schemas"];
export type ResumeParse = Schema["ResumeParse"];
export type ResumeParseSummary = Schema["ResumeParseSummary"];
export type ResumeWarning = Schema["ResumeWarning"];
/** The file types the upload accepts; the API decides by magic bytes (spec §7.1). */
export const RESUME_ACCEPT = ".pdf,.docx,.jpg,.jpeg,.png";

export const RESUME_MAX_BYTES = 10 * 1024 * 1024;

/** How often a page asks again while a parse or a re-score is running. */
const PENDING_POLL_MS = 3000;

export const resumeKey = (unit: string, candidate: string) => ["resume-parses", unit, candidate] as const;

const candidatePath = (unit: string, candidate: string) => ({ business_unit_id: unit, candidate_id: candidate });

export function resumeParsesQuery(unit: string, candidate: string) {
  return queryOptions({
    queryKey: [...resumeKey(unit, candidate), "list"],
    staleTime: 0,
    ...liveReads,
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses", {
        params: { path: candidatePath(unit, candidate) },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

export function resumeParseQuery(unit: string, candidate: string, parse: string) {
  return queryOptions({
    queryKey: [...resumeKey(unit, candidate), "parse", parse],
    staleTime: 0,
    ...liveReads,
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses/{parse_id}", {
        params: { path: { ...candidatePath(unit, candidate), parse_id: parse } },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

/**
 * Reads a query again while its parse is pending; returns the stop. These are background reads: a
 * parse can stay pending without end, and an open page must still reach the idle timeout.
 */
export function pollPending(client: QueryClient, queryKey: QueryKey) {
  const timer = setInterval(() => {
    if (focusManager.isFocused() && !client.isFetching({ queryKey, exact: true })) {
      void refreshActive(client, queryKey).catch(() => undefined);
    }
  }, PENDING_POLL_MS);
  return () => clearInterval(timer);
}

/**
 * Reads what a mounted resume shows again, as background reads. The photo's image is left out: its
 * URL is an audited `POST`.
 */
export function rereadResume(
  client: QueryClient,
  unit: string,
  candidate: string,
  /** A wider key that holds the document list, when the caller reads it too: the list is read once. */
  documents: QueryKey = candidateDocumentsQueryOptions(unit, candidate).queryKey,
) {
  const resume = resumeKey(unit, candidate);
  const keys = [[...resume, "list"], [...resume, "parse"], documents];
  return Promise.all(keys.map((key) => refreshActive(client, key)));
}

/**
 * Whether what a read already showed stays after it failed: only for an error that may pass. A 401,
 * 403, 404 or 410 removes it. Replacing it for a passing error would mount the photo again and ask
 * for its download URL with nobody acting.
 */
export function keepsContent({ data, error }: { data: unknown; error: unknown }) {
  return data !== undefined && shouldRetryQuery(0, error);
}

/**
 * A signed URL of the stored file, for a photo resume's image. It expires, so it is never cached.
 * Asking for it is an audited `POST` that extends the session, so only a person's action sends it:
 * `always` also turns off the read on reconnect, and a failed request is not sent again by itself.
 */
export function resumeImageQuery(unit: string, candidate: string, document: string) {
  return queryOptions({
    queryKey: [...resumeKey(unit, candidate), "image", document],
    staleTime: 0,
    gcTime: 0,
    refetchOnWindowFocus: false,
    networkMode: "always",
    retry: false,
    queryFn: ({ signal }) =>
      apiClient.POST(
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/download",
        { params: { path: { ...candidatePath(unit, candidate), document_id: document } }, signal },
      ),
  });
}

export function uploadResume(unit: string, candidate: string, file: File, application?: string) {
  // Refused here: the API names a file just over the limit `unsupported-file`, not `413`.
  if (file.size > RESUME_MAX_BYTES) {
    return Promise.reject(new ApiError({ type: "about:blank", title: "Payload Too Large", status: 413 }));
  }
  return apiClient.POST("/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents", {
    params: { path: candidatePath(unit, candidate) },
    // The generated type describes the multipart parts; the serializer sends them as a form.
    body: { resume: file.name },
    bodySerializer: () => {
      const form = new FormData();
      form.set("resume", file);
      if (application) {
        form.set("document", new Blob([JSON.stringify({ application_id: application })], { type: "application/json" }));
      }
      return form;
    },
  });
}

export function parseAgain(unit: string, candidate: string, document: string) {
  return apiClient.POST("/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses", {
    params: { path: candidatePath(unit, candidate) },
    body: { document_id: document },
  });
}

// `always`: a write made offline fails at once. A paused one would be sent on reconnect, maybe after
// the page was left, and start a parse that nobody asked for any more.
export function uploadResumeMutation(
  unit: string,
  candidate: string,
  application?: string,
  // A caller that keeps this keeps a lost upload unknown through a later offline attempt.
  write = onlineWrites(isCandidateWriteOutcomeUnknown),
) {
  return mutationOptions({
    networkMode: "always",
    mutationFn: (file: File) => write(() => uploadResume(unit, candidate, file, application)),
  });
}

export function parseAgainMutation(unit: string, candidate: string) {
  return mutationOptions({
    networkMode: "always",
    mutationFn: (document: string) => parseAgain(unit, candidate, document),
  });
}

export function uploadErrorKey(error: unknown) {
  if (isNotSent(error)) return "errors.notSent";
  if (!isApiError(error)) return "candidates.resume.upload.failed";
  // The file may be stored: a second upload would store and parse it again.
  if (isCandidateWriteOutcomeUnknown(error)) return "candidates.resume.upload.unknownOutcome";
  if (error.status === 413) return "candidates.resume.upload.tooLarge";
  if (error.type.endsWith(":unsupported-file")) return "candidates.resume.upload.unsupported";
  if (error.status === 410) return "candidates.resume.upload.anonymized";
  return "candidates.resume.upload.failed";
}

export type ReviewDecision = components["schemas"]["DocumentReviewDecision"];

/** A staff member's decision on a document that waits for review (spec §7.1). */
export function reviewDocumentMutation(
  unit: string,
  candidate: string,
  document: string,
  write = onlineWrites(isWriteOutcomeUnknown),
) {
  return mutationOptions({
    networkMode: "always",
    mutationFn: async (decision: ReviewDecision) => {
      await write(() =>
        apiClient.POST(
          "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/review",
          { params: { path: { ...candidatePath(unit, candidate), document_id: document } }, body: { decision } },
        ),
      );
      return decision;
    },
  });
}

export function selectResumeDocumentMutation(
  unit: string,
  application: string,
  write = onlineWrites(isWriteOutcomeUnknown),
) {
  return mutationOptions({
    networkMode: "always",
    mutationFn: async (document: string) => {
      return write(() =>
        apiClient.PUT("/v1/business-units/{business_unit_id}/applications/{application_id}/resume-document", {
          params: { path: { business_unit_id: unit, application_id: application } },
          body: { document_id: document },
        }),
      );
    },
  });
}

export function selectResumeErrorKey(error: unknown) {
  if (isApiError(error) && error.status === 422) return "candidates.resume.selectIneligible";
  return writeFailureKey(error, "candidates.resume.selectFailed" as const);
}

export function reviewErrorKey(error: unknown) {
  if (isNotSent(error) || isWriteOutcomeUnknown(error)) {
    return writeFailureKey(error, "candidates.documentReview.failed" as const);
  }
  if (!isApiError(error)) return "candidates.documentReview.failed";
  if (error.type.endsWith(":job-state-conflict")) return "candidates.documentReview.jobClosed";
  if (error.type.endsWith(":pipeline-not-ready")) return "candidates.documentReview.pipelineNotReady";
  if (error.status === 409 || error.status === 404) return "candidates.documentReview.alreadyReviewed";
  if (error.status === 403) return "candidates.documentReview.forbidden";
  return "candidates.documentReview.failed";
}
