import createClient from "openapi-fetch";
import { expect, test } from "vitest";

import { careerSiteDocument, careerSiteFixture, careerSiteFixtureIds as ids } from "../e2e/support/career-site";
import type { paths } from "../src/lib/api-types.gen";

const unit = { business_unit_id: ids.businessUnit };
const organization = { organization_slug: ids.organizationSlug };
const site = { ...organization, career_site_slug: ids.careerSiteSlug };
const settings = "/v1/business-units/{business_unit_id}/career-site";
const revisions = "/v1/business-units/{business_unit_id}/career-site/revisions";
const generate = "/v1/business-units/{business_unit_id}/career-site/revisions/generate";
const publish = "/v1/business-units/{business_unit_id}/career-site/revisions/{revision_id}/publish";
const publicSite = "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}";

function client() {
  return createClient<paths>({ baseUrl: "https://example.test", fetch: careerSiteFixture() });
}

test("the builder can generate, refine, publish and roll back while visitors see the published revision", async () => {
  const api = client();
  const initial = await api.GET(settings, { params: { path: unit } });
  expect(initial.data?.published_revision_id).toBeNull();
  const updated = await api.PATCH(settings, {
    params: { path: unit },
    body: { career_site_slug: ids.careerSiteSlug },
  });
  expect(updated.response.status).toBe(200);
  const first = await api.POST(generate, {
    params: { path: unit },
    body: { language: "en-US", prompt: "Build our careers site" },
  });
  if (!first.data) throw new Error("Expected a generated draft");
  const firstId = first.data.id;
  expect(first.data.document.blocks.at(-1)?.type).toBe("open_roles_board");

  const second = await api.POST(generate, {
    params: { path: unit },
    body: { language: "en-US", parent_revision_id: firstId, prompt: "Move roles after the hero" },
  });
  if (!second.data) throw new Error("Expected a refined draft");
  const secondId = second.data.id;
  expect(second.data.document.blocks[1]?.type).toBe("open_roles_board");
  expect(second.data.prompt_history.map((entry) => entry.kind)).toEqual(["generate", "refine"]);
  expect((await api.GET(publicSite, { params: { path: site } })).response.status).toBe(404);

  const history = await api.GET(revisions, { params: { path: unit, query: { limit: 1 } } });
  expect(history.data?.items[0]).toMatchObject({ id: secondId, prompt: "Move roles after the hero" });
  expect(history.data?.items[0]).not.toHaveProperty("document");
  expect(history.data?.next_cursor).toBeTypeOf("string");

  const firstPublish = await api.POST(publish, {
    params: { path: { ...unit, revision_id: firstId } },
    body: { expected_published_revision_id: null },
  });
  expect(firstPublish.data?.status).toBe("published");
  const stale = await api.POST(publish, {
    params: { path: { ...unit, revision_id: secondId } },
    body: { expected_published_revision_id: null },
  });
  expect(stale.response.status).toBe(409);
  expect(stale.error).toMatchObject({ current_published_revision_id: firstId });

  const republished = await api.POST(publish, {
    params: { path: { ...unit, revision_id: secondId } },
    body: { expected_published_revision_id: firstId },
  });
  expect(republished.response.status).toBe(200);
  const live = await api.GET(publicSite, { params: { path: site } });
  expect(live.data?.blocks).toEqual(second.data.document.blocks);
  expect(live.data).not.toHaveProperty("prompt_history");

  const rollback = await api.POST(publish, {
    params: { path: { ...unit, revision_id: firstId } },
    body: { expected_published_revision_id: secondId },
  });
  expect(rollback.response.status).toBe(200);
  expect((await api.GET(publicSite, { params: { path: site } })).data?.blocks).toEqual(first.data.document.blocks);
});

test("public site and job fixtures follow publication and keep facets stable across filters", async () => {
  const api = createClient<paths>({
    baseUrl: "https://example.test",
    fetch: careerSiteFixture({ published: true }),
  });
  const sites = await api.GET("/v1/public/organizations/{organization_slug}/career-sites", {
    params: { path: organization },
  });
  expect(sites.data?.items).toEqual([{ career_site_slug: ids.careerSiteSlug, display_name: "Northstar" }]);

  const jobs = await api.GET("/v1/public/organizations/{organization_slug}/jobs", {
    params: {
      path: organization,
      query: { career_site: ids.careerSiteSlug, country_code: "BR", department: "Design" },
    },
  });
  expect(jobs.data?.items.map((job) => job.department)).toEqual(["Design"]);
  expect(jobs.data?.facets).toEqual({ countries: ["BR", "US"], departments: ["Design", "Engineering"] });
});

test("a manual save has no prompt and a refinement carries the manual logo forward", async () => {
  const api = client();
  const logo = "https://example.test/logo.png";
  const manual = await api.POST(revisions, {
    params: { path: unit },
    body: {
      language: "en-US",
      document: {
        ...careerSiteDocument,
        theme: { ...careerSiteDocument.theme, logo_url: logo },
        blocks: careerSiteDocument.blocks.map((block) => ({ ...block, id: undefined })),
      },
    },
  });
  if (!manual.data) throw new Error("Expected a manual draft");
  expect(manual.data.prompt_history).toEqual([]);
  expect(manual.data.document.blocks.every(({ id }) => Boolean(id))).toBe(true);
  const read = await api.GET("/v1/business-units/{business_unit_id}/career-site/revisions/{revision_id}", {
    params: { path: { ...unit, revision_id: manual.data.id } },
  });
  expect(read.data).toEqual(manual.data);

  const refine = await api.POST(generate, {
    params: { path: unit },
    body: { language: "en-US", parent_revision_id: manual.data.id, prompt: "Move the roles" },
  });
  expect(refine.data?.document.theme.logo_url).toBe(logo);
  expect(refine.data?.document.blocks.find(({ type }) => type === "hero")?.id).toBe(manual.data.document.blocks[0]?.id);
});
