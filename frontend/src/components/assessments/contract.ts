import type { components as Pipeline } from "@/lib/api-types.gen";

import type { components } from "../../../../openapi/assessment-contract.gen";

type Schema = components["schemas"];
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
};
