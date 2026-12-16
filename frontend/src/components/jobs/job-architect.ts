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

const sameName = (a: string, b: string) => a.trim().toLowerCase() === b.trim().toLowerCase();

/** The attributes the form would hold after the apply, and the names of those whose criterion link is lost. */
export type AppliedScorecard = { attributes: JobFormValues["attributes"]; cleared: string[] };

/**
 * What the scorecard becomes under `parts`. With both Criteria and Scorecard, attributes point at
 * the proposal's criterion IDs. With one of them, links are kept by criterion name: Criteria alone
 * re-points the existing attributes at the proposal criterion of the same name, Scorecard alone
 * re-points the proposal's attributes at the existing criterion of the same name. A link with no
 * counterpart is cleared, and its attribute is named in `cleared` so the panel can say so.
 */
export function appliedScorecard(
  values: JobFormValues,
  proposal: JobProposal,
  parts: ReadonlySet<ProposalPart>,
): AppliedScorecard {
  const cleared: string[] = [];
  if (parts.has("scorecard")) {
    const criteriaApplied = parts.has("criteria");
    const attributes = proposal.scorecard_template.attributes.map((attribute) => {
      let key = "";
      if (attribute.criterion_id) {
        const proposed = proposal.criteria.find((criterion) => criterion.id === attribute.criterion_id);
        if (criteriaApplied) {
          key = proposed ? proposed.id : "";
        } else {
          key = (proposed && values.criteria.find((c) => sameName(c.name, proposed.name))?.key) || "";
        }
        if (key === "") {
          cleared.push(attribute.name);
        }
      }
      return { id: null, name: attribute.name, description: attribute.description, criterion_key: key };
    });
    return { attributes, cleared };
  }
  if (parts.has("criteria")) {
    const attributes = values.attributes.map((attribute) => {
      if (attribute.criterion_key === "") {
        return attribute;
      }
      const old = values.criteria.find((criterion) => criterion.key === attribute.criterion_key);
      const key = (old && proposal.criteria.find((c) => sameName(c.name, old.name))?.id) || "";
      if (key === "") {
        cleared.push(attribute.name);
      }
      return { ...attribute, criterion_key: key };
    });
    return { attributes, cleared };
  }
  return { attributes: values.attributes, cleared };
}

/**
 * The form's values with the chosen parts of `proposal` in place. Criteria keep the proposal's IDs
 * so its scorecard attributes still point at them (see `appliedScorecard` for the links when only
 * one of the two is applied). Knockout questions and attributes get no ID: the API assigns them on save.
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
  if (parts.has("knockout")) {
    next.knockout_questions = proposal.knockout_questions.map((question) => ({
      id: null,
      question: question.question,
      disqualifying_answer: question.disqualifying_answer,
    }));
  }
  next.attributes = appliedScorecard(values, proposal, parts).attributes;
  if (parts.has("criteria")) {
    next.criteria = proposal.criteria.map((criterion) => ({
      key: criterion.id,
      name: criterion.name,
      description: criterion.description,
      weight: String(criterion.weight),
      must_have: criterion.must_have,
    }));
  }
  return next;
}

/** The form fields the API reads from the saved draft when it drafts and checks a proposal. */
export const CONTEXT_FIELDS = [
  "language",
  "location_country_code",
  "location_subdivision_code",
  "location_city",
  "salary_min",
  "salary_max",
  "currency",
  "salary_period",
] as const satisfies readonly (keyof JobFormValues)[];

/** The context fields of the form as one comparable string. */
export function contextKey(values: Pick<JobFormValues, (typeof CONTEXT_FIELDS)[number]>): string {
  return JSON.stringify(CONTEXT_FIELDS.map((field) => values[field]));
}

/**
 * When a spent AI budget renews: `now` plus the `Retry-After` seconds, as a date and time in the
 * UI locale. A budget window ends at the start of the next month, so the wait is too long to read as seconds.
 */
export function formatBudgetRenewal(retryAfterSeconds: number, now: Date, locale: string): string {
  const renewal = new Date(now.getTime() + retryAfterSeconds * 1000);
  return new Intl.DateTimeFormat(locale, { dateStyle: "long", timeStyle: "short" }).format(renewal);
}
