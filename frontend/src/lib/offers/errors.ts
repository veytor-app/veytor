import type { ParseKeys } from "i18next";

import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";

const PREFIX = "urn:talvoro:problem:";

const PROBLEMS: Readonly<Record<string, ParseKeys>> = {
  "offer-state-conflict": "offers.errors.stateConflict",
  "offer-recipient-changed": "offers.errors.recipientChanged",
  "recipient-change-needs-user": "offers.errors.recipientChangeNeedsUser",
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

/**
 * `rejectedStage` is for a call that a state conflict can only refuse because the application sits
 * in a rejected stage: a create, a submit of an offer that is still a draft, and a send of one
 * that is still approved. `unanswered` is for a send, resend or share: without a readable answer
 * the server may still have done it.
 */
export function offerErrorKey(error: unknown, { rejectedStage = false, unanswered = false } = {}): ParseKeys {
  if (rejectedStage && problemName(error) === "offer-state-conflict") return "offers.errors.applicationRejected";
  // A `503` for a lost commit: the change may be saved, so it must not read as safe to repeat.
  if (problemName(error) === "outcome-unknown" || (unanswered && isWriteOutcomeUnknown(error)))
    return "offers.errors.outcomeUnknown";
  if (isApiError(error) && error.status === 429) return "offers.errors.rateLimited";
  if (isApiError(error) && error.status === 503) return "offers.errors.busy";
  return PROBLEMS[problemName(error) ?? ""] ?? "offers.errors.generic";
}

/** The wait that the rate-limit and busy messages name. */
export function offerErrorWait(error: unknown) {
  return { count: (isApiError(error) ? error.retryAfterSeconds : undefined) ?? 60 };
}
