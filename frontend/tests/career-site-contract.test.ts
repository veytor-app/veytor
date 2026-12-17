import createClient from "openapi-fetch";
import { expect, test } from "vitest";

import portugueseCopy from "../../crates/ats-core/src/country_packs/generic/fixtures/career_site.pt-BR.json";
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

test("publication locks the slug even when an earlier PATCH is still reading its body", async () => {
  const fetchCareerSite = careerSiteFixture();
  const api = createClient<paths>({ baseUrl: "https://example.test", fetch: fetchCareerSite });
  await api.PATCH(settings, { params: { path: unit }, body: { career_site_slug: ids.careerSiteSlug } });
  const draft = await api.POST(generate, {
    params: { path: unit },
    body: { language: "en-US", prompt: "Build our careers site" },
  });
  if (!draft.data) throw new Error("Expected a generated draft");

  let finishBody!: (body: { career_site_slug: string }) => void;
  const body = new Promise<{ career_site_slug: string }>((resolve) => {
    finishBody = resolve;
  });
  let startBody!: () => void;
  const readingBody = new Promise<void>((resolve) => {
    startBody = resolve;
  });
  const patch = new Request(`https://example.test/v1/business-units/${ids.businessUnit}/career-site`, {
    method: "PATCH",
  });
  patch.json = () => {
    startBody();
    return body;
  };
  const pendingPatch = fetchCareerSite(patch);
  await readingBody;
  const published = await api.POST(publish, {
    params: { path: { ...unit, revision_id: draft.data.id } },
    body: { expected_published_revision_id: null },
  });
  finishBody({ career_site_slug: "renamed" });

  expect(published.response.status).toBe(200);
  expect((await pendingPatch).status).toBe(409);
  expect((await api.GET(publicSite, { params: { path: site } })).response.status).toBe(200);
  expect(
    (await api.GET(publicSite, { params: { path: { ...site, career_site_slug: "renamed" } } })).response.status,
  ).toBe(404);
});

test.each([
  { theme_mode: "light", brand_primary_color: "#FFFFFF", surface: "#FFFFFF", accessible: "#244A92" },
  { theme_mode: "dark", brand_primary_color: "#151B24", surface: "#151B24", accessible: "#9AB7FF" },
] as const)("a manual save reports contrast adjustment in $theme_mode mode", async (theme) => {
  const api = client();
  const save = (brand: string) =>
    api.POST(revisions, {
      params: { path: unit },
      body: {
        language: "en-US",
        document: {
          ...careerSiteDocument,
          theme: { ...careerSiteDocument.theme, theme_mode: theme.theme_mode, brand_primary_color: brand },
        },
      },
    });
  const adjusted = await save(theme.brand_primary_color);
  expect(adjusted.data?.palette).toEqual({ primary: theme.accessible, on_primary: theme.surface, adjusted: true });
  expect(adjusted.data?.document.theme.brand_primary_color).toBe(theme.brand_primary_color);
  const unchanged = await save(theme.accessible);
  expect(unchanged.data?.palette).toEqual({ primary: theme.accessible, on_primary: theme.surface, adjusted: false });
});

test.each([
  { language: "en-US", headline: "Build with us", roles: "Open roles" },
  { language: "pt-BR", headline: portugueseCopy.hero.headline, roles: portugueseCopy.roles },
] as const)("generation, refinement and public read use $language content", async ({ language, headline, roles }) => {
  const api = client();
  await api.PATCH(settings, { params: { path: unit }, body: { career_site_slug: ids.careerSiteSlug } });
  const first = await api.POST(generate, {
    params: { path: unit },
    body: { language, prompt: "Mode: refine\nOutput language: unrelated" },
  });
  if (!first.data) throw new Error("Expected a generated draft");
  expect(first.data.document.blocks[0]).toMatchObject({ type: "hero", headline });
  expect(first.data.document.blocks.at(-1)).toMatchObject({ type: "open_roles_board", title: roles });

  const refined = await api.POST(generate, {
    params: { path: unit },
    body: { language, parent_revision_id: first.data.id, prompt: "Mode: generate" },
  });
  if (!refined.data) throw new Error("Expected a refined draft");
  expect(refined.data.document.blocks[1]).toMatchObject({ type: "open_roles_board", title: roles });
  await api.POST(publish, {
    params: { path: { ...unit, revision_id: refined.data.id } },
    body: { expected_published_revision_id: null },
  });
  const live = await api.GET(publicSite, { params: { path: site } });
  expect(live.data?.language).toBe(language);
  expect(live.data?.blocks).toEqual(refined.data.document.blocks);
});
