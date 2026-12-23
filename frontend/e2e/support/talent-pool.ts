// Synthetic talent pool responses for pages built before the handlers ship.

import type { Page } from "@playwright/test";

import type { components } from "../../src/lib/api-types.gen";

type Schema = components["schemas"];

function id(number: number): string {
  return `32000000-0000-4000-8000-${String(number).padStart(12, "0")}`;
}

export const talentPoolFixtureIds = {
  businessUnit: id(1),
  job: id(2),
  candidate: id(3),
  maskedCandidate: id(4),
  run: id(5),
  suggestion: id(6),
};

const ids = talentPoolFixtureIds;
const poolPath = `/v1/business-units/${ids.businessUnit}/talent-pool`;

/** A candidate without an email, who still has a phone. */
const candidate: Schema["CandidateContact"] = {
  id: ids.candidate,
  full_name: "Example Candidate",
  email: null,
  phone: "+15125550100",
  linkedin_url: null,
  country_code: "US",
  anonymized: false,
  masked_fields: [],
};

const justification: Schema["MatchJustification"] = {
  semantic: { rank: 1, similarity: 812 },
  text: { rank: 1 },
  matched_skills: [{ chip: "Rust", skill: "Rust", last_used: "2026-01" }],
  experience_years: 6,
  distance: { value: 12.4, unit: "mi" },
  preferences: { pay: "match", contract_type: "not_stated" },
  masked_fields: [],
};

export const talentSearchFixture: Schema["TalentSearchResult"] = {
  semantic: "used",
  findings: [],
  total: 2,
  items: [
    {
      rank: 1,
      candidate,
      latest_position: { title: "Platform Engineer", start: "2023-02", end: null },
      rrf: 32786884,
      justification,
    },
    {
      rank: 2,
      candidate: {
        ...candidate,
        id: ids.maskedCandidate,
        full_name: "Second Candidate",
        phone: null,
        masked_fields: ["email", "phone"],
      },
      latest_position: null,
      rrf: 16129032,
      justification: {
        ...justification,
        semantic: { rank: 2, similarity: 640 },
        text: null,
        matched_skills: null,
        distance: null,
        preferences: null,
        masked_fields: ["matched_skills", "distance", "preferences"],
      },
    },
  ],
  next_cursor: null,
};

export const naturalSearchFixture: Schema["NaturalSearchResult"] = {
  interpretation: {
    semantic_text: "senior engineer with payments experience",
    filter: {
      skills: [{ name: "Rust" }],
      experience: { min_years: 5, max_years: null },
      location: { country_code: "US", postal_code: "78701", radius: 30 },
      compensation: { max_cents: 18000000, currency: "USD", period: "year" },
      contract_types: [],
    },
    unparsed: ["who like mentoring"],
    notes: [{ code: "radius_clamped", pointer: "/filter/location/radius" }],
  },
  result: {
    ...talentSearchFixture,
    findings: [
      {
        rule_id: "talent_search.country_without_place",
        severity: "warn",
        category: "national_origin_or_citizenship",
        code: "compliance.talent_search.country_without_place",
        pointer: "/filter/location/country_code",
        source_text: "American",
      },
    ],
  },
};

export const talentLookupFixture: Schema["TalentKeyLookupResult"] = {
  key_kinds: ["phone"],
  items: [{ key: "phone", candidate }],
};

export const rediscoveryFixture: {
  run: Schema["TalentRediscoveryRun"];
  items: Schema["RediscoverySuggestion"][];
} = {
  run: {
    id: ids.run,
    trigger: "job_opened",
    status: "succeeded",
    semantic: "used",
    failure_code: null,
    created_at: "2026-01-01T09:00:00Z",
    completed_at: "2026-01-01T09:00:05Z",
  },
  items: [
    {
      id: ids.suggestion,
      job_id: ids.job,
      candidate,
      source_channel: "talent_rediscovery",
      rank: 1,
      status: "suggested",
      justification,
      created_at: "2026-01-01T09:00:05Z",
    },
  ],
};

export const jobPreferencesFixture: Schema["JobPreferences"] = {
  desired_pay: { min_cents: 16000000, currency: "USD", period: "year" },
  contract_types: [],
};

/** A query that holds a phone number: where it is, never what it says. */
export const talentKeyInQueryFixture: Schema["ProblemDetails"] = {
  type: "https://example.test/problems/validation-failed",
  title: "validation-failed",
  status: 422,
  detail: "One or more fields are not valid.",
  errors: [
    {
      pointer: "/semantic_text",
      message: "Remove the contact detail from the search, or look it up.",
      code: "talent_search.query_holds_identity_key",
      key_kind: "phone",
      start: 5,
      end: 20,
    },
  ],
};

function problem(status: number, type: string, body: object = {}): Response {
  return Response.json(
    { type: `https://example.test/problems/${type}`, title: type, status, ...body },
    { status, headers: { "content-type": "application/problem+json" } },
  );
}

export function talentPoolFixture() {
  return async (request: Request): Promise<Response> => {
    const { pathname } = new URL(request.url);
    switch (`${request.method} ${pathname}`) {
      case `POST ${poolPath}/search`: {
        const search: Schema["TalentSearchRequest"] = await request.json();
        const empty = search.semantic_text === "" && Object.values(search.filter).every((value) => !value?.toString());
        if (search.semantic_text.includes("+1")) {
          return problem(422, "validation-failed", talentKeyInQueryFixture);
        }
        return empty ? problem(422, "validation-failed") : Response.json(talentSearchFixture);
      }
      case `POST ${poolPath}/natural-search`:
        return Response.json(naturalSearchFixture);
      case `POST ${poolPath}/lookup`:
        return Response.json(talentLookupFixture);
      default:
        return problem(404, "not-found");
    }
  };
}

/** Intercept the fixture's talent pool requests. */
export async function useTalentPoolFixture(page: Page) {
  const fetchFixture = talentPoolFixture();
  await page.route(
    ({ pathname }) => pathname.startsWith(`${poolPath}/`),
    async (route) => {
      const request = route.request();
      const response = await fetchFixture(
        new Request(request.url(), { method: request.method(), body: request.postData() }),
      );
      await route.fulfill({
        status: response.status,
        headers: Object.fromEntries(response.headers),
        body: await response.text(),
      });
    },
  );
}
