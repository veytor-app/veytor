// Synthetic career site HTTP responses for builder and public page tests.

import type { Page } from "@playwright/test";

import portugueseCopy from "../../../crates/ats-core/src/country_packs/generic/fixtures/career_site.pt-BR.json" with {
  type: "json",
};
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

const englishCopy: typeof portugueseCopy = {
  hero: { headline: "Build with us", subheadline: "Make work better", cta_label: "See open roles" },
  stats: ["Teams", "Countries"],
  culture: {
    title: "How we work",
    learn_title: "Learn together",
    learn_description: "Share what you learn",
    open_title: "Work openly",
    open_description: "Write down decisions",
  },
  benefits: {
    title: "Benefits",
    flexible_title: "Flexible time",
    flexible_description: "Set your working hours",
    budget_title: "Learning budget",
    budget_description: "Make time to learn",
  },
  team: {
    title: "Meet the team",
    quote: "We share what we learn.\nWe help each other grow.",
    author_role: "Designer",
  },
  faq: {
    title: "Questions",
    question: "Where can I work?",
    answer: "Check the location on each job.",
  },
  cta: { headline: "Find your next role", button_label: "See roles" },
  roles: "Open roles",
};

const copyByLanguage = { "en-US": englishCopy, "pt-BR": portugueseCopy } satisfies Record<Language, typeof englishCopy>;

function localizedDocument(language: Language): Document {
  const copy = copyByLanguage[language];
  return {
    version: 1,
    theme: {
      theme_mode: "light",
      brand_primary_color: "#244A92",
      font_pair: "veytor",
      logo_url: null,
      archetype: "editorial_minimal",
      surface_style: "bordered",
      corner_radius: "medium",
      density: "balanced",
      hero_variant: "editorial_centered",
    },
    blocks: [
      { type: "hero", id: id(10), ...copy.hero },
      { type: "stats_strip", id: id(11), items: copy.stats.map((label) => ({ value: "2", label })) },
      {
        type: "culture_values",
        id: id(12),
        title: copy.culture.title,
        items: [
          { title: copy.culture.learn_title, description: copy.culture.learn_description, icon: "book_open" },
          { title: copy.culture.open_title, description: copy.culture.open_description, icon: "users" },
        ],
      },
      {
        type: "benefits_grid",
        id: id(13),
        title: copy.benefits.title,
        items: [
          { title: copy.benefits.flexible_title, description: copy.benefits.flexible_description, icon: "clock" },
          { title: copy.benefits.budget_title, description: copy.benefits.budget_description, icon: "graduation_cap" },
        ],
      },
      {
        type: "team_testimonials",
        id: id(14),
        title: copy.team.title,
        items: [{ quote: copy.team.quote, author_name: "Jordan Lee", author_role: copy.team.author_role }],
      },
      {
        type: "faq_accordion",
        id: id(15),
        title: copy.faq.title,
        items: [{ question: copy.faq.question, answer: copy.faq.answer }],
      },
      { type: "cta_banner", id: id(16), ...copy.cta },
      { type: "open_roles_board", id: id(17), title: copy.roles, filters: { country: true, department: true } },
    ],
  };
}

export const careerSiteDocument = localizedDocument("en-US");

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
    posting_json_ld: null,
    postal_code: null,
    valid_through: null,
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
    postal_code: null,
    valid_through: null,
    posting_json_ld: {
      "@context": "https://schema.org/",
      "@type": "JobPosting",
      title: "Software Engineer",
      description: "<p>Build hiring software with the engineering team.</p>",
      datePosted: "2025-12-31T00:00:00Z",
      hiringOrganization: { "@type": "Organization", name: displayName },
      identifier: { "@type": "PropertyValue", name: displayName, value: id(21) },
      directApply: true,
      jobLocation: {
        "@type": "Place",
        address: { "@type": "PostalAddress", addressCountry: "US", addressLocality: "Denver" },
      },
    },
  },
];

function problem(status: number, code: string, fields?: Record<string, unknown>) {
  return Response.json(
    { type: `urn:talvoro:problem:${code}`, title: code, detail: code, status, ...fields },
    { status, headers: { "content-type": "application/problem+json" } },
  );
}

function generatedDocument(language: Language, parent?: Revision): Document {
  const document = localizedDocument(language);
  if (!parent) return document;

  if (parent.language === language) {
    document.blocks = structuredClone(parent.document.blocks);
  } else {
    document.blocks = document.blocks.map((block) => ({
      ...block,
      id: parent.document.blocks.find(({ type }) => type === block.type)?.id,
    }));
  }
  document.theme = structuredClone(parent.document.theme);
  const roles = document.blocks.find(({ type }) => type === "open_roles_board");
  if (roles) {
    document.blocks.splice(document.blocks.indexOf(roles), 1);
    const heroPosition = document.blocks.findIndex(({ type }) => type === "hero");
    document.blocks.splice(heroPosition + 1, 0, roles);
  }
  return document;
}

function luminance(hex: string): number {
  const linearChannel = (offset: number) => {
    const channel = Number.parseInt(hex.slice(offset, offset + 2), 16) / 255;
    return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * linearChannel(1) + 0.7152 * linearChannel(3) + 0.0722 * linearChannel(5);
}

function fixturePalette(theme: Document["theme"]): Schema["CareerSitePalette"] {
  const { theme_mode: mode, brand_primary_color: brand } = theme;
  const surface = surfaces[mode].surface;
  const brandLuminance = luminance(brand);
  const surfaceLuminance = luminance(surface);
  const ratio =
    (Math.max(brandLuminance, surfaceLuminance) + 0.05) / (Math.min(brandLuminance, surfaceLuminance) + 0.05);
  // Fixtures use known accessible fallbacks to exercise the adjustment feedback.
  const primary = ratio >= 4.5 ? brand : mode === "light" ? "#244A92" : "#9AB7FF";
  return { primary, on_primary: surface, adjusted: primary !== brand };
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

type FixtureOptions = { published?: boolean; themeMode?: Document["theme"]["theme_mode"] };

export function careerSiteFixture({ published = false, themeMode }: FixtureOptions = {}) {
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
    const document = generatedDocument("en-US");
    if (themeMode) document.theme.theme_mode = themeMode;
    publish(create(document, "en-US", undefined));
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
      const { career_site_slug }: Schema["UpdateCareerSiteSettings"] = await request.json();
      if (publication) return problem(409, "career-site-conflict");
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
      return Response.json(create(generatedDocument(input.language, parent), input.language, parent, input.prompt), {
        status: 201,
      });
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
          archetype: theme.archetype,
          surface_style: theme.surface_style,
          corner_radius: theme.corner_radius,
          density: theme.density,
          hero_variant: theme.hero_variant,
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

/**
 * Answers every careers page document with the app's plain shell. A spec with a mocked organization
 * needs it: the API renders `/careers/*` from its database and answers 404 for that organization.
 */
export async function serveAppShell(page: Page) {
  await page.route(
    ({ pathname }) => pathname.startsWith("/careers/"),
    async (route) => {
      const request = route.request();
      if (request.resourceType() !== "document") return route.fallback();
      await route.fulfill({ response: await route.fetch({ url: new URL("/", request.url()).href }) });
    },
  );
}

/** Intercept the fixture unit's career site and the fixture organization's public reads. */
export async function useCareerSiteFixture(page: Page, options?: FixtureOptions) {
  await serveAppShell(page);
  const fetchCareerSite = careerSiteFixture(options);
  // The builder's first screen asks for these; unmocked, the real API would refuse the mocked session.
  await page.route(
    ({ pathname }) => pathname === "/v1/career-site/inspirations",
    (route) => route.fulfill({ json: { items: [] } }),
  );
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
