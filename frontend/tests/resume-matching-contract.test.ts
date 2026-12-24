import createClient from "openapi-fetch";
import { expect, test } from "vitest";

import { resumeMatchingFixtureIds as ids, resumeMatchingFixture } from "../e2e/support/resume-matching";
import type { paths } from "../src/lib/api-types.gen";

const client = () => createClient<paths>({ baseUrl: "https://example.test", fetch: resumeMatchingFixture() });

const unit = { business_unit_id: ids.businessUnit };
const job = { ...unit, job_id: ids.job };

test("the resume viewer reads the latest parse with its warnings", async () => {
  const api = client();
  const candidate = { ...unit, candidate_id: ids.candidate };
  const list = await api.GET("/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses", {
    params: { path: candidate },
  });
  const parse = await api.GET(
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses/{parse_id}",
    { params: { path: { ...candidate, parse_id: list.data?.latest_parse_id ?? "" } } },
  );
  expect(parse.data?.authenticity.warnings.map((warning) => warning.code)).toEqual(["hidden_text"]);
});

test("a preview is marked and unscored applications are listed apart", async () => {
  const ranking = await client().GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/ranking", {
    params: { path: job, query: { weights: "20,60,20" } },
  });
  expect(ranking.data?.preview).toBe(true);
  expect(ranking.data?.not_scored.map((entry) => entry.reason)).toEqual(["no_consent"]);
});

test("match settings keep a weight sum of 100", async () => {
  const api = client();
  const path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings";
  const body = { recency_window_months: 24, seniority_level: null };
  const bad = await api.PUT(path, {
    params: { path: job },
    body: { ...body, weights: { overall_skill: 50, recent_skill: 50, seniority: 50 } },
  });
  expect(bad.response.status).toBe(422);
  const saved = await api.PUT(path, {
    params: { path: job },
    body: { ...body, weights: { overall_skill: 20, recent_skill: 60, seniority: 20 } },
  });
  expect(saved.data?.recency_window_months).toBe(24);
});
