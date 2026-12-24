/**
 * A candidate's resume: upload, parses, and the stored file (resume parsing and matching spec §7.1).
 * A parse is AI-derived from the candidate's data, so it is never fresh: a consent withdrawn in the
 * portal must show on the next visit.
 */
import { queryOptions } from "@tanstack/react-query";

import { ApiError, apiClient, isApiError } from "./api-client";
import type { components } from "./api-types.gen";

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
    queryFn: ({ signal }) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses", {
        params: { path: candidatePath(unit, candidate) },
        signal,
      }),
    refetchInterval: ({ state }) =>
      state.data?.items.some(({ status }) => status === "pending") ? PENDING_POLL_MS : false,
  });
}

export function resumeParseQuery(unit: string, candidate: string, parse: string) {
  return queryOptions({
    queryKey: [...resumeKey(unit, candidate), "parse", parse],
    staleTime: 0,
    queryFn: ({ signal }) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses/{parse_id}", {
        params: { path: { ...candidatePath(unit, candidate), parse_id: parse } },
        signal,
      }),
    refetchInterval: ({ state }) => (state.data?.status === "pending" ? PENDING_POLL_MS : false),
  });
}

/** A signed URL of the stored file, for a photo resume's image. It expires, so it is never cached. */
export function resumeImageQuery(unit: string, candidate: string, document: string) {
  return queryOptions({
    queryKey: [...resumeKey(unit, candidate), "image", document],
    staleTime: 0,
    gcTime: 0,
    refetchOnWindowFocus: false,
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

export function uploadErrorKey(error: unknown) {
  if (!isApiError(error)) return "candidates.resume.upload.failed";
  if (error.status === 413) return "candidates.resume.upload.tooLarge";
  if (error.type.endsWith(":unsupported-file")) return "candidates.resume.upload.unsupported";
  if (error.status === 410) return "candidates.resume.upload.anonymized";
  return "candidates.resume.upload.failed";
}
