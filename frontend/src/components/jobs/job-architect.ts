/**
 * Applying an AI Job Architect proposal to the editor's form (job requisitions spec §9 S7 AC 1).
 * The person picks which parts to apply; the form changes, nothing is saved until the usual save.
 */
import type { ComplianceFinding, JobProposal } from "@/lib/jobs/api";

import type { JobFormValues } from "./job-form";

export const PROPOSAL_PARTS = ["title", "description", "criteria", "knockout", "scorecard"] as const;
export type ProposalPart = (typeof PROPOSAL_PARTS)[number];

/** The part of the proposal a finding's JSON pointer is in, or `null` for one outside every part. */
export function findingPart(pointer: string): ProposalPart | null {
  if (pointer === "/title") {
    return "title";
  }
  if (pointer === "/description") {
    return "description";
  }
  if (pointer.startsWith("/requirements_json/criteria")) {
    return "criteria";
  }
  if (pointer.startsWith("/knockout_questions")) {
    return "knockout";
  }
  if (pointer.startsWith("/scorecard_template")) {
    return "scorecard";
  }
  return null;
}

/** The findings of one part, in the report's order. */
export function findingsOf(findings: readonly ComplianceFinding[], part: ProposalPart): ComplianceFinding[] {
  return findings.filter((finding) => findingPart(finding.pointer) === part);
}

/** The findings that belong to no part of the proposal (pay, location), in the report's order. */
export function unassignedFindings(findings: readonly ComplianceFinding[]): ComplianceFinding[] {
  return findings.filter((finding) => findingPart(finding.pointer) === null);
}

/**
 * The form's values with the chosen parts of `proposal` in place. Criteria keep the proposal's IDs
 * so its scorecard attributes still point at them; attributes whose criteria were not applied rate
 * none. Knockout questions and attributes get no ID: the API assigns them on save.
 */
export function applyProposal(
  values: JobFormValues,
  proposal: JobProposal,
  parts: ReadonlySet<ProposalPart>,
): JobFormValues {
  const next: JobFormValues = { ...values };
  if (parts.has("title")) {
    next.title = proposal.title;
  }
  if (parts.has("description")) {
    next.description = proposal.description;
  }
  if (parts.has("criteria")) {
    next.criteria = proposal.criteria.map((criterion) => ({
      key: criterion.id,
      name: criterion.name,
      description: criterion.description,
      weight: String(criterion.weight),
      must_have: criterion.must_have,
    }));
  }
  if (parts.has("knockout")) {
    next.knockout_questions = proposal.knockout_questions.map((question) => ({
      id: null,
      question: question.question,
      disqualifying_answer: question.disqualifying_answer,
    }));
  }
  if (parts.has("scorecard")) {
    const known = new Set(next.criteria.map((criterion) => criterion.key));
    next.attributes = proposal.scorecard_template.attributes.map((attribute) => ({
      id: null,
      name: attribute.name,
      description: attribute.description,
      criterion_key: attribute.criterion_id && known.has(attribute.criterion_id) ? attribute.criterion_id : "",
    }));
  }
  return next;
}

/**
 * When a spent AI budget renews: `now` plus the `Retry-After` seconds, as a date and time in the
 * UI locale. A budget window ends at the start of the next month, so the wait is too long to read as seconds.
 */
export function formatBudgetRenewal(retryAfterSeconds: number, now: Date, locale: string): string {
  const renewal = new Date(now.getTime() + retryAfterSeconds * 1000);
  return new Intl.DateTimeFormat(locale, { dateStyle: "long", timeStyle: "short" }).format(renewal);
}
