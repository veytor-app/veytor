import createClient from "openapi-fetch";
import { expect, test } from "vitest";

import { referralFixtureIds as ids, type ReferralFixtureOptions, referralFixture } from "../e2e/support/referrals";
import type { paths } from "../src/lib/api-types.gen";

const path = { business_unit_id: ids.businessUnit };

function client(options?: ReferralFixtureOptions) {
  return createClient<paths>({ baseUrl: "https://example.test", fetch: referralFixture(options) });
}

test("the first request for a link creates it and the next returns it", async () => {
  const api = client();
  const list = () => api.GET("/v1/business-units/{business_unit_id}/referral-links", { params: { path } });
  const create = () =>
    api.POST("/v1/business-units/{business_unit_id}/jobs/{job_id}/referral-links", {
      params: { path: { ...path, job_id: ids.openJob } },
    });
  expect((await list()).data?.items.map((link) => link.job.id)).toEqual([ids.closedJob]);

  const created = await create();
  expect(created.response.status).toBe(201);
  const again = await create();
  expect(again.response.status).toBe(200);
  expect(again.data).toEqual(created.data);
  expect((await list()).data?.items.map((link) => link.url)).toContain(created.data?.url);
});

test("a job that is not open gives no link", async () => {
  const refused = await client().POST("/v1/business-units/{business_unit_id}/jobs/{job_id}/referral-links", {
    params: { path: { ...path, job_id: ids.closedJob } },
  });
  expect(refused.response.status).toBe(409);
});
