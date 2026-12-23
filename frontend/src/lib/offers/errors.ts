import type { ParseKeys } from "i18next";

import { isApiError } from "@/lib/api-client";

const PREFIX = "urn:talvoro:problem:";

const PROBLEMS: Readonly<Record<string, ParseKeys>> = {
  "offer-state-conflict": "offers.errors.stateConflict",
  "offer-recipient-changed": "offers.errors.recipientChanged",
  "offer-exists": "offers.errors.exists",
  "offer-not-ready": "offers.errors.notReady",
  "not-an-approver": "offers.errors.notAnApprover",
  "self-approval-not-allowed": "offers.errors.selfApproval",
  "job-state-conflict": "offers.errors.jobState",
  "candidate-anonymized": "offers.errors.anonymized",
  "validation-failed": "offers.errors.validation",
};

export function problemName(error: unknown): string | undefined {
  return isApiError(error) && error.type.startsWith(PREFIX) ? error.type.slice(PREFIX.length) : undefined;
}

export function offerErrorKey(error: unknown): ParseKeys {
  return PROBLEMS[problemName(error) ?? ""] ?? "offers.errors.generic";
}
