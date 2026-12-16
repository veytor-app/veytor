/**
 * The list-filter logic behind the Jobs and Candidates filter bars: search text, multi-select
 * groups, and the URL parsing that keeps a filtered view shareable.
 */
import { describe, expect, it } from "vitest";

import type { Candidate } from "./candidates";
import type { Job } from "./jobs/api";
import {
  CONSENT_FILTERS,
  candidateConsentFilter,
  filterCandidates,
  filterJobs,
  hasActiveFilters,
  matchesQuery,
  parseConsent,
  parseQuery,
  parseStatusList,
} from "./list-filters";

function job(title: string, status: Job["status"]): Job {
  return { id: `job-${title}`, title, status } as Job;
}

function candidate(name: string | null, overrides: Partial<Candidate> = {}): Candidate {
  return {
    id: `cand-${name ?? "erased"}`,
    business_unit_id: "unit-1",
    locale: "en-US",
    created_at: "2026-01-01T00:00:00Z",
    last_activity_at: "2026-01-01T00:00:00Z",
    retention_until: "2027-06-01T00:00:00Z",
    masked_fields: [],
    full_name: name,
    consents: {
      ai_scoring: { status: "active" },
      interview_recording: { status: "active" },
      talent_pool: { status: "active" },
    },
    ...overrides,
  } as Candidate;
}

const JOBS = [job("Backend Engineer", "open"), job("Product Designer", "draft"), job("backend intern", "closed")];
const JOANA = candidate("Joana Silva");
const BRUNO = candidate("Bruno Costa", {
  consents: {
    ai_scoring: { status: "none" },
    interview_recording: { status: "active" },
    talent_pool: { status: "active" },
  },
});
const ERASED = candidate(null, { anonymized_at: "2026-02-01T00:00:00Z" });
const CANDIDATES = [JOANA, BRUNO, ERASED];

describe("matchesQuery", () => {
  it("matches case-insensitively and lets an empty query match everything", () => {
    expect(matchesQuery("Backend Engineer", "backend")).toBe(true);
    expect(matchesQuery("Backend Engineer", " BACKEND ")).toBe(true);
    expect(matchesQuery("Backend Engineer", "")).toBe(true);
    expect(matchesQuery("Backend Engineer", "designer")).toBe(false);
    expect(matchesQuery(null, "backend")).toBe(false);
    expect(matchesQuery(undefined, "")).toBe(true);
  });
});

describe("filterJobs", () => {
  it("filters by title and by any of the selected statuses", () => {
    expect(filterJobs(JOBS, { query: "", statuses: [] })).toHaveLength(3);
    expect(filterJobs(JOBS, { query: "backend", statuses: [] }).map((j) => j.title)).toEqual([
      "Backend Engineer",
      "backend intern",
    ]);
    expect(filterJobs(JOBS, { query: "", statuses: ["open", "draft"] }).map((j) => j.title)).toEqual([
      "Backend Engineer",
      "Product Designer",
    ]);
    expect(filterJobs(JOBS, { query: "backend", statuses: ["open"] }).map((j) => j.title)).toEqual([
      "Backend Engineer",
    ]);
    expect(filterJobs(JOBS, { query: "nope", statuses: [] })).toEqual([]);
  });
});

describe("candidateConsentFilter and filterCandidates", () => {
  it("classifies consent state, with anonymized matching neither", () => {
    expect(candidateConsentFilter(JOANA)).toBe("all_granted");
    expect(candidateConsentFilter(BRUNO)).toBe("any_not_granted");
    expect(candidateConsentFilter(ERASED)).toBeNull();
    expect(CONSENT_FILTERS).toContain("any_not_granted");
  });

  it("filters by name and by consent state together", () => {
    expect(filterCandidates(CANDIDATES, { query: "", consent: null })).toHaveLength(3);
    expect(filterCandidates(CANDIDATES, { query: "joana", consent: null }).map((c) => c.full_name)).toEqual([
      "Joana Silva",
    ]);
    expect(filterCandidates(CANDIDATES, { query: "", consent: "any_not_granted" }).map((c) => c.full_name)).toEqual([
      "Bruno Costa",
    ]);
    expect(filterCandidates(CANDIDATES, { query: "", consent: "all_granted" }).map((c) => c.full_name)).toEqual([
      "Joana Silva",
    ]);
    expect(filterCandidates(CANDIDATES, { query: "bruno", consent: "all_granted" })).toEqual([]);
  });
});

describe("URL search parsing", () => {
  it("keeps only valid statuses and consent filters, comma lists included", () => {
    expect(parseStatusList("draft,open")).toEqual(["draft", "open"]);
    expect(parseStatusList(["draft", "bogus", "draft"])).toEqual(["draft"]);
    expect(parseStatusList(undefined)).toEqual([]);
    expect(parseStatusList(42)).toEqual([]);
    expect(parseConsent("any_not_granted")).toEqual("any_not_granted");
    expect(parseConsent(["all_granted"])).toEqual("all_granted");
    expect(parseConsent("all_granted,all_granted")).toEqual("all_granted");
    expect(parseConsent("all_granted,any_not_granted")).toEqual(null);
    expect(parseConsent("everything")).toEqual(null);
    expect(parseConsent(undefined)).toEqual(null);
  });

  it("trims the search text and rejects non-strings", () => {
    expect(parseQuery("  backend ")).toBe("backend");
    expect(parseQuery(["backend"])).toBe("");
    expect(parseQuery(undefined)).toBe("");
  });

  it("reports whether any filter is set", () => {
    expect(hasActiveFilters({ query: "", selected: [] })).toBe(false);
    expect(hasActiveFilters({ query: " x ", selected: [] })).toBe(true);
    expect(hasActiveFilters({ query: "", selected: ["draft"] })).toBe(true);
  });
});
