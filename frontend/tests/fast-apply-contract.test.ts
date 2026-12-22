import createClient from "openapi-fetch";
import { expect, test } from "vitest";

import { type FastApplyFixtureOptions, fastApplyFixture, fastApplyFixtureIds as ids } from "../e2e/support/fast-apply";
import type { paths } from "../src/lib/api-types.gen";

const job = { organization_slug: ids.organizationSlug, job_id: ids.job };

function client(options?: FastApplyFixtureOptions) {
  return createClient<paths>({ baseUrl: "https://example.test", fetch: fastApplyFixture(options) });
}

test("only a phone applicant gets the tokens that ask for and enter a code", async () => {
  const path = "/v1/public/organizations/{organization_slug}/jobs/{job_id}/applications";
  // The fixture ignores the body; the generated type of a multipart body is checked by tsc.
  const body = {
    application: {
      full_name: "Example Candidate",
      locale: "en-US" as const,
      form_revision: "fixture-revision",
      knockout_answers: [{ question_id: ids.question, answer: "yes" as const }],
      consents: [],
      privacy_notice: { version: 1, sha256: "a".repeat(64) },
      website: "",
    },
    resume: "%PDF",
  };
  const byEmail = await client().POST(path, { params: { path: job }, body });
  expect(byEmail.data).toMatchObject({ confirmation_token: null, challenge_token: null });

  const byPhone = await client({ contact: "phone" }).POST(path, { params: { path: job }, body });
  expect(byPhone.data?.confirmation_token).not.toBeNull();
  expect(byPhone.data?.challenge_token).not.toBeNull();
});

test("a submission is listed only in a confirmation session and confirms explicitly", async () => {
  const api = client();
  const before = await api.GET("/v1/portal/application-submissions");
  expect(before.response.status).toBe(401);

  await api.POST("/v1/portal/application-confirmations", { body: { token: "fixture-link" }, parseAs: "stream" });
  const listed = await api.GET("/v1/portal/application-submissions");
  expect(listed.data?.items.map((item) => item.id)).toEqual([ids.submission]);

  const confirmation = await api.POST("/v1/portal/application-submissions/{submission_id}/confirmation", {
    params: { path: { submission_id: ids.submission } },
  });
  expect(confirmation.data?.granted).toEqual(["ai_scoring"]);
  expect((await api.GET("/v1/portal/application-submissions")).data?.items).toEqual([]);
});

test("the confirmation email ceiling keeps its bounds", async () => {
  const api = client();
  const low = await api.PUT("/v1/privacy/confirmation-emails", { body: { daily_ceiling: 99 } });
  expect(low.response.status).toBe(422);
  const set = await api.PUT("/v1/privacy/confirmation-emails", { body: { daily_ceiling: 500 } });
  expect(set.data?.daily_ceiling).toBe(500);
});
