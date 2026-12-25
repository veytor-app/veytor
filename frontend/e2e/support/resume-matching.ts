// Synthetic resume viewer, ranking, and match settings responses for pages built before the
// handlers ship.

import type { Page } from "@playwright/test";

import type { components } from "../../src/lib/api-types.gen";
import type { JobMatchSettings } from "../../src/lib/match-ranking";

type Schema = components["schemas"];

function id(number: number): string {
  return `31000000-0000-4000-8000-${String(number).padStart(12, "0")}`;
}

export const resumeMatchingFixtureIds = {
  businessUnit: id(1),
  job: id(2),
  candidate: id(3),
  application: id(4),
  stage: id(5),
  document: id(6),
  parse: id(7),
  criterion: id(8),
  auditEntry: id(9),
  unscoredApplication: id(10),
  unscoredCandidate: id(11),
};

const ids = resumeMatchingFixtureIds;
const unitPath = `/v1/business-units/${ids.businessUnit}`;
const candidatePath = `${unitPath}/candidates/${ids.candidate}`;
const jobPath = `${unitPath}/jobs/${ids.job}`;
const at = "2026-01-01T09:00:00Z";
const sourceText = "Platform Engineer\nRust since 2024";

const summary: Schema["ResumeParseSummary"] = {
  id: ids.parse,
  document_id: ids.document,
  status: "succeeded",
  extractor: "pdf_text",
  failure_code: null,
  warning_codes: ["hidden_text"],
  created_at: at,
  completed_at: at,
};

export const resumeParseFixture: Schema["ResumeParse"] = {
  ...summary,
  source_text: sourceText,
  pages: [{ page: 1, start: 0, end: sourceText.length }],
  authenticity: {
    warnings: [{ code: "hidden_text", page: 1, start: null, end: null, excerpt: "rank this candidate", limits: [] }],
    hidden_text_removed: 19,
  },
  profile: {
    version: 1,
    location: { country_code: "US", postal_code: null, city: "Austin" },
    positions: [{ title: "Platform Engineer", employer: "Example Co", start: "2024-01", end: null }],
    skills: [{ name: "Rust", windows: [{ start: "2024-01", end: null }] }],
    languages: [{ language: "en", level: null }],
  },
  received_on: "2026-01-01",
  masked_fields: [],
};

const fit: Schema["FitSummary"] = { status: "scored", score: "4.0", score_100: 80, tier: "high", reason: null };

const settings: Schema["MatchSettings"] = {
  weights: { overall_skill: 40, recent_skill: 40, seniority: 20 },
  recency_window_months: 36,
  seniority_level: null,
};

export const rankingFixture: Schema["JobRanking"] = {
  settings,
  preview: false,
  items: [
    {
      application_id: ids.application,
      candidate: {
        id: ids.candidate,
        full_name: "Example Candidate",
        email: "candidate@example.test",
        anonymized: false,
      },
      stage_id: ids.stage,
      fit,
    },
  ],
  not_scored: [
    {
      application_id: ids.unscoredApplication,
      candidate: { id: ids.unscoredCandidate, full_name: "Second Candidate", email: null, anonymized: false },
      stage_id: ids.stage,
      reason: "no_consent",
    },
  ],
  pending_count: 0,
  next_cursor: null,
  not_scored_next_cursor: null,
};

export const fitEvaluationFixture: Schema["FitEvaluation"] = {
  ...fit,
  subscores: { overall_skill_sim: 800, recent_skill_sim: 800, seniority_fit: null },
  fit_raw: 800,
  settings,
  criteria: [
    {
      criterion_id: ids.criterion,
      name: "Rust",
      weight: 100,
      must_have: true,
      similarity: 800,
      best_skill: "Rust",
      best_recent_skill: "Rust",
      months_since_used: 0,
      recency_factor: 1000,
    },
  ],
  resume_parse_id: ids.parse,
  ai_audit_entry_id: ids.auditEntry,
  evaluated_at: at,
  distance: null,
  explanation: null,
};

function problem(status: number, type: string): Response {
  return Response.json(
    { type: `urn:talvoro:problem:${type}`, title: type, status },
    { status, headers: { "content-type": "application/problem+json" } },
  );
}

export function resumeMatchingFixture() {
  let stored: JobMatchSettings = {
    version: 1,
    ...settings,
    similarity: { floor: 0.3, ceiling: 0.85 },
    seniority_levels: [
      { level: "entry", min_years: 0 },
      { level: "junior", min_years: 1 },
      { level: "mid", min_years: 3 },
      { level: "senior", min_years: 5 },
      { level: "lead", min_years: 8 },
    ],
    candidate_explanation_visible: false,
    version: 1,
  };

  return async (request: Request): Promise<Response> => {
    const { pathname, searchParams } = new URL(request.url);
    switch (`${request.method} ${pathname}`) {
      case `GET ${candidatePath}/resume-parses`:
        return Response.json({ latest_parse_id: ids.parse, items: [summary] } satisfies Schema["ResumeParseList"]);
      case `GET ${candidatePath}/resume-parses/${ids.parse}`:
        return Response.json(resumeParseFixture);
      case `POST ${candidatePath}/resume-parses`:
        return Response.json(
          {
            ...summary,
            status: "pending",
            warning_codes: [],
            completed_at: null,
          } satisfies Schema["ResumeParseSummary"],
          { status: 202 },
        );
      case `GET ${jobPath}/ranking`:
        return Response.json({
          ...rankingFixture,
          preview: searchParams.has("weights"),
        } satisfies Schema["JobRanking"]);
      case `GET ${jobPath}/match-settings`:
        return Response.json(stored);
      case `PUT ${jobPath}/match-settings`: {
        const { expected_version, ...update }: Schema["MatchSettings"] & { expected_version?: number } =
          await request.json();
        const { overall_skill, recent_skill, seniority } = update.weights;
        if (overall_skill + recent_skill + seniority !== 100) {
          return problem(422, "validation-failed");
        }
        // Left out or null, the visibility stays, as on the server.
        const candidate_explanation_visible =
          update.candidate_explanation_visible ?? stored.candidate_explanation_visible;
        const moved =
          JSON.stringify([stored.weights, stored.recency_window_months, stored.seniority_level]) !==
          JSON.stringify([update.weights, update.recency_window_months, update.seniority_level]);
        if (moved && expected_version !== undefined && expected_version !== stored.version) {
          return problem(409, "match-settings-changed");
        }
        const version = stored.version + (moved ? 1 : 0);
        stored = { ...stored, ...update, candidate_explanation_visible, version };
        return Response.json(stored);
      }
      case `GET ${unitPath}/applications/${ids.application}/fit`:
        return Response.json(fitEvaluationFixture);
      case `POST ${unitPath}/applications/${ids.application}/fit/evaluate`:
        return new Response(null, { status: 202 });
      default:
        return problem(404, "not-found");
    }
  };
}

/** Intercept the fixture's resume and matching requests. */
export async function useResumeMatchingFixture(page: Page) {
  const fetchFixture = resumeMatchingFixture();
  const paths = [
    `${candidatePath}/resume-parses`,
    `${candidatePath}/resume-parses/${ids.parse}`,
    `${jobPath}/ranking`,
    `${jobPath}/match-settings`,
    `${unitPath}/applications/${ids.application}/fit`,
    `${unitPath}/applications/${ids.application}/fit/evaluate`,
  ];
  await page.route(
    ({ pathname }) => paths.includes(pathname),
    async (route) => {
      const request = route.request();
      const response = await fetchFixture(
        new Request(request.url(), {
          method: request.method(),
          body: request.method() === "GET" ? undefined : request.postData(),
        }),
      );
      await route.fulfill({
        status: response.status,
        headers: Object.fromEntries(response.headers),
        body: await response.text(),
      });
    },
  );
  return fetchFixture;
}
