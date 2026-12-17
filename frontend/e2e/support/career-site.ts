// Synthetic career site HTTP responses for builder and public page tests.

import type { Page } from "@playwright/test";

import type { components } from "../../src/lib/api-types.gen";

type Schema = components["schemas"];
type Document = Schema["CareerSiteDocument"];
type Revision = Schema["CareerSiteRevision"];
type Language = Schema["JobLanguageName"];

function id(number: number): string {
  return `20000000-0000-4000-8000-${String(number).padStart(12, "0")}`;
}

export const careerSiteFixtureIds = {
  businessUnit: id(1),
  author: id(2),
  organizationSlug: "northstar",
  careerSiteSlug: "product",
};

const ids = careerSiteFixtureIds;
const unitPath = `/v1/business-units/${ids.businessUnit}/career-site`;
const publicPath = `/v1/public/organizations/${ids.organizationSlug}`;
const displayName = "Northstar";
const initialTime = Date.UTC(2026, 0, 1);
const surfaces: Schema["CareerSiteSurfaces"] = {
  light: { surface: "#FFFFFF", body_text: "#151B24" },
  dark: { surface: "#151B24", body_text: "#FFFFFF" },
};

export const careerSiteDocument = {
  version: 1,
  theme: {
    theme_mode: "light",
    brand_primary_color: "#244A92",
    font_pair: "veytor",
    logo_url: null,
  },
  blocks: [
    {
      type: "hero",
      id: id(10),
      headline: "Build with us",
      subheadline: "Make work better",
      cta_label: "See open roles",
    },
    {
      type: "stats_strip",
      id: id(11),
      items: [
        { value: "2", label: "Teams" },
        { value: "2", label: "Countries" },
      ],
    },
    {
      type: "culture_values",
      id: id(12),
      title: "How we work",
      items: [
        { title: "Learn together", description: "Share what you learn", icon: "book_open" },
        { title: "Work openly", description: "Write down decisions", icon: "users" },
      ],
    },
    {
      type: "benefits_grid",
      id: id(13),
      title: "Benefits",
      items: [
        { title: "Flexible time", description: "Set your working hours", icon: "clock" },
        { title: "Learning budget", description: "Make time to learn", icon: "graduation_cap" },
      ],
    },
    {
      type: "team_testimonials",
      id: id(14),
      title: "Meet the team",
      items: [
        {
          quote: "We share what we learn.\nWe help each other grow.",
          author_name: "Jordan Lee",
          author_role: "Designer",
        },
      ],
    },
    {
      type: "faq_accordion",
      id: id(15),
      title: "Questions",
      items: [{ question: "Where can I work?", answer: "Check the location on each job." }],
    },
    { type: "cta_banner", id: id(16), headline: "Find your next role", button_label: "See roles" },
    { type: "open_roles_board", id: id(17), title: "Open roles", filters: { country: true, department: true } },
  ],
} satisfies Document;

const jobs: Schema["PublicJobBody"][] = [
  {
    id: id(20),
    title: "Product Designer",
    language: "pt-BR",
    department: "Design",
    business_unit: { display_name: displayName },
    location: { country_code: "BR", city: "Recife" },
    workplace_type: "remote",
    opened_at: "2026-01-01T00:00:00Z",
    description: "Design hiring software with the product team.",
    requirements: [],
  },
  {
    id: id(21),
    title: "Software Engineer",
    language: "en-US",
    department: "Engineering",
    business_unit: { display_name: displayName },
    location: { country_code: "US", city: "Denver" },
    workplace_type: "hybrid",
    opened_at: "2025-12-31T00:00:00Z",
    description: "Build hiring software with the engineering team.",
    requirements: [],
  },
];

function problem(status: number, code: string, fields?: Record<string, unknown>) {
  return Response.json(
    { type: `urn:talvoro:problem:${code}`, title: code, detail: code, status, ...fields },
    { status, headers: { "content-type": "application/problem+json" } },
  );
}

function generatedDocument(parent: Revision | undefined): Document {
  const document: Document = structuredClone(parent?.document ?? careerSiteDocument);
  if (parent) {
    const roles = document.blocks.find((block) => block.type === "open_roles_board");
    if (roles) {
      document.blocks = document.blocks.filter((block) => block.type !== "open_roles_board");
      const heroPosition = document.blocks.findIndex((block) => block.type === "hero");
      document.blocks.splice(heroPosition + 1, 0, roles);
    }
  }
  return document;
}

function fixturePalette(theme: Document["theme"]): Schema["CareerSitePalette"] {
  const { theme_mode: mode, brand_primary_color: brand } = theme;
  const primary = mode === "dark" && brand === careerSiteDocument.theme.brand_primary_color ? "#9AB7FF" : brand;
  return { primary, on_primary: surfaces[mode].surface, adjusted: primary !== brand };
}

function pageOf<T>(items: T[], url: URL, key: (item: T) => string) {
  const limit = Number(url.searchParams.get("limit") ?? 50);
  const cursor = url.searchParams.get("cursor");
  const first = cursor === null ? 0 : items.findIndex((item) => key(item) === cursor) + 1;
  if (cursor !== null && first === 0) return null;
  if (!Number.isInteger(limit) || limit < 1 || limit > 100) return null;
  const page = items.slice(first, first + limit);
  const last = page.at(-1);
  return { items: page, next_cursor: last && first + limit < items.length ? key(last) : null };
}

export function careerSiteFixture({ published = false }: { published?: boolean } = {}) {
  let slug: string | null = null;
  let publication: Revision | undefined;
  const revisions: Revision[] = [];
  let tick = 0;

  const now = () => new Date(initialTime + tick++ * 1000).toISOString();
  const find = (revisionId: string | null | undefined) => revisions.find(({ id }) => id === revisionId);

  function create(document: Document, language: Language, parent: Revision | undefined, prompt?: string): Revision {
    const createdAt = now();
    const revisionId = id(100 + revisions.length);
    const promptHistory = [...(parent?.prompt_history ?? [])];
    if (prompt !== undefined) {
      promptHistory.push({
        kind: parent ? "refine" : "generate",
        prompt,
        author_user_id: ids.author,
        at: createdAt,
      });
    }
    const revision: Revision = {
      id: revisionId,
      status: "draft",
      parent_revision_id: parent?.id ?? null,
      language,
      document: {
        ...document,
        blocks: document.blocks.map((block, index) => ({
          ...block,
          id: block.id ?? id(1000 + revisions.length * 10 + index),
        })),
      },
      palette: fixturePalette(document.theme),
      prompt_history: promptHistory.slice(-50),
      created_by: ids.author,
      created_at: createdAt,
      published_at: null,
    };
    revisions.unshift(revision);
    return revision;
  }

  function publish(revision: Revision) {
    if (publication?.id === revision.id) return;
    if (publication) publication.status = "archived";
    revision.status = "published";
    revision.published_at = now();
    publication = revision;
  }

  if (published) {
    slug = ids.careerSiteSlug;
    publish(create(generatedDocument(undefined), "en-US", undefined));
  }

  const settings = (): Schema["CareerSiteSettings"] => ({
    career_site_slug: slug,
    public_url: slug ? `https://example.test/careers/${ids.organizationSlug}/${slug}` : null,
    published_revision_id: publication?.id ?? null,
    latest_revision_id: revisions[0]?.id ?? null,
    surfaces,
  });

  async function builder(request: Request, url: URL): Promise<Response> {
    const route = url.pathname.slice(unitPath.length);
    const method = request.method;
    if (route === "" && method === "GET") return Response.json(settings());
    if (route === "" && method === "PATCH") {
      if (publication) return problem(409, "career-site-conflict");
      const { career_site_slug }: Schema["UpdateCareerSiteSettings"] = await request.json();
      if (
        typeof career_site_slug !== "string" ||
        !/^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$/.test(career_site_slug) ||
        career_site_slug === "jobs"
      ) {
        return problem(422, "validation-failed");
      }
      slug = career_site_slug;
      return Response.json(settings());
    }
    if (route === "/revisions" && method === "GET") {
      const items: Schema["CareerSiteRevisionListItem"][] = revisions.map(
        ({ document: _, prompt_history: history, ...metadata }) => ({
          ...metadata,
          prompt: history.findLast((entry) => entry.at === metadata.created_at)?.prompt ?? null,
        }),
      );
      const page = pageOf(items, url, ({ id }) => id);
      return page ? Response.json(page satisfies Schema["CareerSiteRevisionPage"]) : problem(400, "malformed-request");
    }
    if (route === "/revisions/generate" && method === "POST") {
      const input: Schema["GenerateCareerSiteRevision"] = await request.json();
      const parent = find(input.parent_revision_id);
      if (input.parent_revision_id && !parent) return problem(404, "not-found");
      return Response.json(create(generatedDocument(parent), input.language, parent, input.prompt), { status: 201 });
    }
    if (route === "/revisions" && method === "POST") {
      const input: Schema["SaveCareerSiteRevision"] = await request.json();
      const parent = find(input.parent_revision_id);
      if (input.parent_revision_id && !parent) return problem(404, "not-found");
      return Response.json(create(input.document, input.language, parent), { status: 201 });
    }

    const [, collection, revisionId, action] = route.split("/");
    const revision = find(revisionId);
    if (collection !== "revisions" || !revision) return problem(404, "not-found");
    if (action === undefined && method === "GET") return Response.json(revision);
    if (action === "publish" && method === "POST") {
      const { expected_published_revision_id }: Schema["PublishCareerSiteRevision"] = await request.json();
      if (!slug) return problem(409, "career-site-conflict");
      const current = publication?.id ?? null;
      if (expected_published_revision_id !== current) {
        return problem(409, "career-site-conflict", {
          current_published_revision_id: current,
        });
      }
      publish(revision);
      return Response.json(revision);
    }
    return problem(404, "not-found");
  }

  function publicRead(url: URL): Response {
    const route = url.pathname.slice(publicPath.length);
    const liveSlug = publication ? slug : null;
    if (route === "/career-sites") {
      const items = liveSlug ? [{ career_site_slug: liveSlug, display_name: displayName }] : [];
      return Response.json({ items } satisfies Schema["PublicCareerSites"]);
    }
    if (liveSlug && publication?.published_at && route === `/career-sites/${liveSlug}`) {
      const { theme, blocks } = publication.document;
      return Response.json({
        career_site_slug: liveSlug,
        display_name: displayName,
        language: publication.language,
        theme: {
          theme_mode: theme.theme_mode,
          font_pair: theme.font_pair,
          logo_url: theme.logo_url,
          palette: publication.palette,
          surfaces,
        },
        blocks,
        published_at: publication.published_at,
      } satisfies Schema["PublicCareerSite"]);
    }
    if (route === "/jobs") {
      const site = url.searchParams.get("career_site");
      if (site !== null && site !== liveSlug) return problem(404, "not-found");
      const country = url.searchParams.get("country_code");
      const department = url.searchParams.get("department");
      const items = jobs
        .filter(
          (job) =>
            (!country || job.location.country_code === country) && (!department || job.department === department),
        )
        .map(({ description: _, requirements: _requirements, ...job }) => ({ ...job, career_site_slug: liveSlug }));
      const page = pageOf(items, url, ({ id }) => id);
      if (!page) return problem(400, "malformed-request");
      return Response.json({
        organization: { name: displayName },
        ...page,
        ...(site ? { facets: { countries: ["BR", "US"], departments: ["Design", "Engineering"] } } : {}),
      } satisfies Schema["PublicJobListBody"]);
    }
    const job = jobs.find(({ id }) => route === `/jobs/${id}`);
    return job ? Response.json({ ...job, career_site_slug: liveSlug }) : problem(404, "not-found");
  }

  return async (request: Request) => {
    const url = new URL(request.url);
    if (url.pathname === unitPath || url.pathname.startsWith(`${unitPath}/`)) {
      return builder(request, url);
    }
    if (url.pathname.startsWith(`${publicPath}/`) && request.method === "GET") return publicRead(url);
    return problem(404, "not-found");
  };
}

/** Intercept the fixture unit's career site and the fixture organization's public reads. */
export async function useCareerSiteFixture(page: Page, options?: { published?: boolean }) {
  const fetchCareerSite = careerSiteFixture(options);
  await page.route(
    ({ pathname }) =>
      pathname === unitPath ||
      pathname.startsWith(`${unitPath}/`) ||
      pathname === `${publicPath}/career-sites` ||
      pathname.startsWith(`${publicPath}/career-sites/`) ||
      pathname === `${publicPath}/jobs` ||
      pathname.startsWith(`${publicPath}/jobs/`),
    async (route) => {
      const request = route.request();
      const response = await fetchCareerSite(
        new Request(request.url(), {
          method: request.method(),
          body: request.postData(),
        }),
      );
      await route.fulfill({
        status: response.status,
        headers: Object.fromEntries(response.headers),
        body: await response.text(),
      });
    },
  );
}
