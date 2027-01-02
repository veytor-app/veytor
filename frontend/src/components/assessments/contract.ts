import type { ReactNode } from "react";

import type { paths as LivePaths, components as Pipeline } from "@/lib/api-types.gen";

import type { components as Preview, paths as PreviewPaths } from "../../../../openapi/assessment-contract.gen";

// Switch as a unit when the staff operations are published in the generated client.
type Published =
  "/v1/business-units/{business_unit_id}/applications/{application_id}/assessments" extends keyof LivePaths
    ? true
    : false;
export type AssessmentPaths = Published extends true ? LivePaths : PreviewPaths;
type Schema = Published extends true ? Pipeline["schemas"] : Preview["schemas"];
export type Submission = Schema["AssessmentSubmission"];
export type Detail = Schema["AssessmentDetail"];
export type Send = Schema["SendAssessment"];
export type VoidReason = Schema["VoidReason"];
export type Conflict = Schema["SendConflict"];
export type Manage = {
  templates: readonly (Schema["AssessmentTemplate"] & { scored: boolean; time_limit_minutes: number | null })[];
  // The application's job stages in board order, with localized display names.
  stages: readonly (Pick<Pipeline["schemas"]["PipelineStage"], "id" | "category" | "archived_at"> & {
    label: string;
  })[];
  currentStageId: string;
  /** Shown while the templates are not there yet; a new send waits for them. */
  sendStatus?: ReactNode;
  send: (input: Send) => Promise<Submission>;
  resend: (id: string, input: Schema["ResendAssessment"]) => Promise<Submission>;
  cancel: (id: string) => Promise<Submission>;
  voidResult: (id: string, input: Schema["VoidAssessment"]) => Promise<Submission>;
  // Call the endpoint directly. Never put this response in a query or mutation cache.
  share: (id: string) => Promise<Schema["SharedAssessment"]>;
};

export type StaffAssessmentsProps = {
  // Mount per application, only with assessments.read. Each read must dispatch a fresh request.
  read: (signal: AbortSignal) => Promise<Schema["AssessmentList"]>;
  readDetail: (id: string, signal: AbortSignal) => Promise<Detail>;
  manage?: Manage;
  history?: (items: readonly Submission[], focus: (id: string) => void) => ReactNode;
};
