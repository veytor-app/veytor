import createClient from "openapi-fetch";
import { expect, test } from "vitest";

import { talentPoolFixtureIds as ids, talentPoolFixture } from "../e2e/support/talent-pool";
import type { paths } from "../src/lib/api-types.gen";

const client = () => createClient<paths>({ baseUrl: "https://example.test", fetch: talentPoolFixture() });
const params = { path: { business_unit_id: ids.businessUnit } };
const search = "/v1/business-units/{business_unit_id}/talent-pool/search";

test("a result keeps a candidate without an email and says what is withheld", async () => {
  const result = await client().POST(search, { params, body: { semantic_text: "rust", filter: {} } });
  expect(result.data?.items.map((item) => item.candidate.email)).toEqual([null, null]);
  expect(result.data?.items[1]?.justification.masked_fields).toContain("matched_skills");
});

test("an empty search is refused", async () => {
  const result = await client().POST(search, { params, body: { semantic_text: "", filter: {} } });
  expect(result.response.status).toBe(422);
});

test("a plain-words search returns the filter to show as chips, and a key is looked up", async () => {
  const api = client();
  const natural = await api.POST("/v1/business-units/{business_unit_id}/talent-pool/natural-search", {
    params,
    body: { query: "rust engineers near Austin" },
  });
  expect(natural.data?.interpretation.filter.skills).toEqual([{ name: "Rust" }]);
  const lookup = await api.POST("/v1/business-units/{business_unit_id}/talent-pool/lookup", {
    params,
    body: { key: "+1 512 555 0100" },
  });
  expect(lookup.data?.items.map((item) => item.key)).toEqual(["phone"]);
});
