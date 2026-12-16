/**
 * List filtering for the Jobs and Candidates pages (Deel "Filtering People" pattern): a search
 * text and a filter group (multi-select statuses on Jobs, single-choice consent on Candidates),
 * held in the URL so a filtered view is shareable and
 * survives a reload. The API lists take no search parameter — jobs take a single `status`,
 * candidates take none — so both pages fetch the unit's full list (following cursors) and
 * filter it here; this module is the pure logic they share.
 */
import type { Candidate } from "./candidates";
import { JOB_STATUSES, type Job, type JobStatus } from "./jobs/api";
import { CONSENT_PURPOSES } from "./portal";

/** Consent-state filter values for the Candidates page. */
export const CONSENT_FILTERS = ["any_not_granted", "all_granted"] as const;
export type ConsentFilter = (typeof CONSENT_FILTERS)[number];

/** Splits a search-param value (repeated or comma-joined) into its listed values. */
function listValues(raw: unknown): string[] {
  if (Array.isArray(raw)) {
    return raw.flatMap((value) => listValues(value));
  }
  if (typeof raw !== "string") {
    return [];
  }
  return raw
    .split(",")
    .map((value) => value.trim())
    .filter(Boolean);
}

/** The valid job statuses named by a search value, in URL order, without repeats. */
export function parseStatusList(raw: unknown): JobStatus[] {
  const valid = new Set<string>(JOB_STATUSES);
  return [...new Set(listValues(raw).filter((value) => valid.has(value)))] as JobStatus[];
}

/**
 * The single consent filter named by a search value, or `null` for "any" (no filter).
 * A legacy URL naming both states meant everyone, so it still parses to `null`.
 */
export function parseConsent(raw: unknown): ConsentFilter | null {
  const valid = new Set<string>(CONSENT_FILTERS);
  const named = [...new Set(listValues(raw).filter((value) => valid.has(value)))] as ConsentFilter[];
  return named.length === 1 ? (named[0] ?? null) : null;
}

/** The search text of a search value: a trimmed string, or "" for anything else. */
export function parseQuery(raw: unknown): string {
  return typeof raw === "string" ? raw.trim() : "";
}

/** Whether `text` contains the search query, case-insensitively; an empty query matches all. */
export function matchesQuery(text: string | null | undefined, query: string): boolean {
  const needle = query.trim().toLowerCase();
  if (!needle) {
    return true;
  }
  return text?.toLowerCase().includes(needle) ?? false;
}

export type JobFilters = { query: string; statuses: readonly JobStatus[] };

/** Jobs whose title matches the search and whose status is selected (every status when none). */
export function filterJobs(jobs: readonly Job[], filters: JobFilters): Job[] {
  return jobs.filter((job) => {
    if (filters.statuses.length > 0 && !filters.statuses.includes(job.status)) {
      return false;
    }
    return matchesQuery(job.title, filters.query);
  });
}

/**
 * A candidate's consent filter: `all_granted` when every purpose is active, `any_not_granted`
 * when any purpose is not. Anonymized candidates match neither: their data is erased.
 */
export function candidateConsentFilter(candidate: Pick<Candidate, "consents" | "anonymized_at">): ConsentFilter | null {
  if (candidate.anonymized_at != null) {
    return null;
  }
  return CONSENT_PURPOSES.every((purpose) => candidate.consents[purpose].status === "active")
    ? "all_granted"
    : "any_not_granted";
}

export type CandidateFilters = { query: string; consent: ConsentFilter | null };

/** Candidates whose name matches the search and whose consent state is selected (any when none). */
export function filterCandidates(candidates: readonly Candidate[], filters: CandidateFilters): Candidate[] {
  return candidates.filter((candidate) => {
    if (filters.consent != null) {
      const state = candidateConsentFilter(candidate);
      if (state == null || state !== filters.consent) {
        return false;
      }
    }
    return matchesQuery(candidate.full_name, filters.query);
  });
}

/** Whether any filter is set, so the page can tell "no data" from "no matches". */
export function hasActiveFilters(filters: { query: string; selected: readonly unknown[] }): boolean {
  return filters.query.trim() !== "" || filters.selected.length > 0;
}
