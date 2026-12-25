// The explanation panel and its citations in the application drawer, against typed fixtures.

import { expect, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { chooseLocale } from "./support/locale";
import { translate } from "./support/locale-bundles";
import { pipelineFixtureIds as ids, installPipelineFixture } from "./support/pipeline";
import { fitEvaluationFixture, resumeMatchingFixtureIds, resumeParseFixture } from "./support/resume-matching";

type Schema = components["schemas"];

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});

// Characters outside the BMP come before each span, so an offset read as code points would miss it.
const filler = "Delivered many internal tools for the platform team. ".repeat(60);
const first = "Built a billing service in Rust for 3 years.";
const second = "Led a team of five engineers in Lisbon.";
const third = "Mentored new hires on PostgreSQL tuning.";
const pageOne = `Ana Souza \u{1F680}\u{1F9EA} \u{1D507}\u{1D522}\u{1D533}\n${filler}\n${first}\n${filler}\n${second}\n${filler}`;
const pageTwo = `\u{1F393} Education and more \u{1F680}\n${filler}\n<b>${third}</b>\n${filler}`;
const sourceText = pageOne + pageTwo;

const cite = (quote: string, page: number): Schema["Citation"] => {
  const start = sourceText.indexOf(quote);
  return { source_type: "resume", page, start, end: start + quote.length, quote };
};

const parse: Schema["ResumeParse"] = {
  ...resumeParseFixture,
  source_text: sourceText,
  pages: [
    { page: 1, start: 0, end: pageOne.length },
    { page: 2, start: pageOne.length, end: sourceText.length },
  ],
  authenticity: {
    hidden_text_removed: 0,
    // A warning that starts inside the first quote, so the two marks overlap.
    warnings: [
      {
        code: "prompt_injection",
        page: 1,
        start: sourceText.indexOf("Rust for"),
        end: sourceText.indexOf("Rust for") + 30,
        excerpt: "Rust for",
        limits: [],
      },
    ],
  },
};

const criterion = (index: number) => `20000000-0000-4000-8000-00000000000${index}`;
const item = (
  index: number,
  dimension: Schema["ExplanationDimension"],
  rest: Pick<Schema["ExplanationItem"], "polarity" | "evidence" | "citation"> & { statement?: string | null },
): Schema["ExplanationItem"] => ({
  criterion_id: criterion(index),
  dimension,
  statement: `Statement <i>${index}</i>`,
  ...rest,
});

const explanation: Schema["FitExplanation"] = {
  status: "succeeded",
  downgraded_count: 1,
  generated_at: "2026-12-20T10:00:00Z",
  provider: "openai",
  model: "example-model",
  items: [
    item(1, "skill_relevance", { polarity: "supporting", evidence: "verified", citation: cite(first, 1) }),
    item(2, "experience_relevance", { polarity: "contradicting", evidence: "relocated", citation: cite(second, 1) }),
    item(3, "skill_relevance", { polarity: "supporting", evidence: "verified", citation: cite(third, 2) }),
    item(4, "skill_relevance", { polarity: "unverified", evidence: "unverified", citation: null }),
    item(5, "experience_relevance", {
      polarity: "supporting",
      evidence: "verified",
      citation: { source_type: "transcript", start_ms: 0, end_ms: 900, quote: "I ran the on-call rota." },
    }),
    item(6, "experience_relevance", { polarity: "missing", evidence: "none", citation: null, statement: null }),
  ],
};

const names = ["Rust", "Team leadership", "PostgreSQL", "Kubernetes", "On-call", "Mentoring"];

const fitWith = (value: Schema["FitExplanation"] | null): Schema["FitEvaluation"] => ({
  ...fitEvaluationFixture,
  resume_parse_id: resumeMatchingFixtureIds.parse,
  explanation: value,
  criteria: names.map((name, index) => ({
    // biome-ignore lint/style/noNonNullAssertion: the fixture has one criterion to copy.
    ...fitEvaluationFixture.criteria[0]!,
    criterion_id: criterion(index + 1),
    name,
  })),
});

const allPermissions = ["applications.read", "candidates.read", "jobs.read"];
const withoutCandidates = ["applications.read", "jobs.read"];

/** The window gets the focus again, which reads the stale queries without a reset. */
const refocus = (page: Page) => page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));

/** Opens the application drawer; `answer` answers each read of the fit, numbered from 1. */
async function openDrawer(
  page: Page,
  locale: AppOptions["appLocale"],
  answer: (read: number) => Schema["FitEvaluation"],
  unitPermissions: () => string[] = () => allPermissions,
) {
  const me: Schema["Me"] = {
    business_units: [
      {
        id: ids.businessUnit,
        name: "Engineering",
        archived: false,
        country_code: "US",
        currency_code: "USD",
        distance_unit: "mi",
        is_external_client: false,
      },
    ],
    organization: { id: ids.businessUnit, name: "Example", slug: "example" },
    edition: "community",
    enterprise_modules: [],
    permissions: {
      organization: ["organization.read"],
      business_units: { [ids.businessUnit]: unitPermissions() },
    },
    user: { id: ids.candidate, org_role: "owner", display_name: "Example Recruiter", email: "recruiter@example.test" },
  };
  await page.route("**/v1/me", (route) =>
    route.fulfill({
      json: { ...me, permissions: { ...me.permissions, business_units: { [ids.businessUnit]: unitPermissions() } } },
    }),
  );
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
  await installPipelineFixture(page);
  // Registered last, so these answer before the pipeline fixture.
  let reads = 0;
  await page.route(
    (url) => url.pathname.endsWith(`/applications/${ids.application}/fit`),
    (route) => {
      reads += 1;
      return route.fulfill({ json: answer(reads) });
    },
  );
  await page.route(
    (url) => url.pathname.endsWith(`/resume-parses/${resumeMatchingFixtureIds.parse}`),
    (route) => route.fulfill({ json: parse }),
  );
  await page.route(
    (url) => /\/candidates\/[^/]+\/documents$/.test(url.pathname),
    (route) => route.fulfill({ json: { items: [] } }),
  );
  // Records how each scroll was asked for.
  await page.addInitScript(() => {
    const scroll = Element.prototype.scrollIntoView;
    Element.prototype.scrollIntoView = function (options) {
      if (typeof options === "object" && options.behavior) document.body.dataset.scrolled = options.behavior;
      scroll.call(this, options);
    };
  });
  await page.goto(`/jobs/${ids.job}/pipeline`);
  await expect(page.getByTestId("pipeline-board")).toBeVisible();
  if (locale !== "en-US") {
    await chooseLocale(page, locale);
    await expect(page.locator("html")).toHaveAttribute("lang", locale);
  }
  await page.getByTestId(`application-open-${ids.application}`).click();
  await expect(page.getByTestId("application-fit-score")).toBeVisible();
}

const skill = (index: number) => `skill_relevance-${criterion(index)}`;
const experience = (index: number) => `experience_relevance-${criterion(index)}`;

async function expectCited(page: Page, quote: string) {
  const mark = page.getByTestId("resume-viewer-citation");
  await expect(mark).toHaveCount(1);
  await expect(mark).toHaveText(quote, { useInnerText: false });
  await expect(mark).toBeFocused();
  await expect(mark).toBeInViewport({ ratio: 1 });
}

scenario("groups the criteria and tags only the quotes found in the resume", async ({ page, appLocale }, testInfo) => {
  await openDrawer(page, appLocale, () => fitWith(explanation));
  const skills = page.getByTestId("fit-explanation-skill_relevance");
  await expect(skills).toContainText(translate(appLocale, "jobs.matching.explanation.dimensions.skill_relevance"));
  await expect(skills.getByTestId(/^fit-explanation-item-/)).toHaveCount(3);
  await expect(
    page.getByTestId("fit-explanation-experience_relevance").getByTestId(/^fit-explanation-item-/),
  ).toHaveCount(3);
  await expect(page.getByTestId(`fit-explanation-item-${skill(1)}`)).toContainText("Rust");
  // Statements show as text, markup included.
  await expect(page.getByTestId(`fit-explanation-item-${skill(1)}`)).toContainText("Statement <i>1</i>");
  await expect(page.getByTestId(`fit-explanation-item-${experience(6)}`)).toContainText(
    translate(appLocale, "jobs.matching.explanation.masked"),
  );
  await expect(page.getByTestId(`fit-explanation-not-found-${skill(4)}`)).toHaveText(
    translate(appLocale, "jobs.matching.explanation.notFound"),
  );
  for (const key of [skill(4), experience(5), experience(6)]) {
    await expect(page.getByTestId(`fit-explanation-cite-${key}`)).toHaveCount(0);
  }
  await expect(page.getByTestId(/^fit-explanation-cite-/)).toHaveCount(3);
  await expect(page.getByTestId("fit-explanation-source")).toContainText("openai · example-model");
  await page.getByTestId("fit-explanation").screenshot({ path: testInfo.outputPath("explanation.png") });

  for (const width of [1024, 768, 390]) {
    await page.setViewportSize({ width, height: 900 });
    await expect(page.getByTestId("fit-explanation")).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
    await page.screenshot({ path: testInfo.outputPath(`explanation-${width}.png`), animations: "disabled" });
  }
});

scenario("opens the resume on the cited span and moves the highlight", async ({ page, appLocale }, testInfo) => {
  // The offsets are UTF-16 code units, which differ from code points here.
  expect([...sourceText.slice(0, sourceText.indexOf(first))].length).not.toBe(sourceText.indexOf(first));
  await openDrawer(page, appLocale, () => fitWith(explanation));

  for (const [key, quote, pageNumber] of [
    [skill(1), first, 1],
    [experience(2), second, 1],
    [skill(3), third, 2],
  ] as const) {
    const tag = page.getByTestId(`fit-explanation-cite-${key}`);
    await tag.click();
    await expectCited(page, quote);
    await expect(
      page.getByTestId(`resume-viewer-page-${pageNumber}`).getByTestId("resume-viewer-citation"),
    ).toBeVisible();
    await expect(page.locator("body")).toHaveAttribute("data-scrolled", "smooth");
    await page.screenshot({ path: testInfo.outputPath(`citation-page-${pageNumber}.png`), animations: "disabled" });
    await page.getByTestId("resume-viewer-close").click();
    await expect(page.getByTestId("resume-viewer")).toHaveCount(0);
    await expect(tag).toBeFocused();
  }
});

scenario("marks every warning, also one inside an earlier one or before a citation", async ({ page, appLocale }) => {
  await openDrawer(page, appLocale, () => fitWith(explanation));
  const quote = sourceText.indexOf(first);
  // Each later span lies inside the first one or starts inside it, and all start before the quote.
  // The last three overlap one another: the third's own piece starts where the first one ends.
  const spans = [
    [quote - 20, quote + 5, quote - 20, quote],
    [quote - 18, quote - 15, quote - 18, quote - 15],
    [quote - 10, quote + 10, quote - 10, quote],
    [quote - 60, quote - 50, quote - 60, quote - 50],
    [quote - 55, quote - 45, quote - 50, quote - 45],
    [quote - 52, quote - 48, quote - 50, quote - 48],
  ] as const;
  await page.route(
    (url) => url.pathname.endsWith(`/resume-parses/${resumeMatchingFixtureIds.parse}`),
    (route) =>
      route.fulfill({
        json: {
          ...parse,
          authenticity: {
            hidden_text_removed: 0,
            warnings: spans.map(([start, end]) => ({
              code: "prompt_injection",
              page: 1,
              start,
              end,
              excerpt: sourceText.slice(start, end),
              limits: [],
            })),
          },
        } satisfies Schema["ResumeParse"],
      }),
  );
  await page.getByTestId(`fit-explanation-cite-${skill(1)}`).click();
  await expectCited(page, first);
  for (const [index, [, , from, to]] of spans.entries()) {
    await page.getByTestId(`resume-viewer-warning-go-${index}`).click();
    const mark = page.getByTestId(`resume-viewer-span-${index}`);
    await expect(mark).toBeFocused();
    // A span that the citation cuts is found at its first piece.
    await expect(mark).toHaveText(sourceText.slice(from, to), { useInnerText: false });
  }
});

scenario("does not scroll smoothly with reduced motion", async ({ page, appLocale }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await openDrawer(page, appLocale, () => fitWith(explanation));
  await page.getByTestId(`fit-explanation-cite-${skill(3)}`).press("Enter");
  await expectCited(page, third);
  await expect(page.locator("body")).toHaveAttribute("data-scrolled", "instant");
});

scenario("follows a pending explanation until it is written", async ({ page, appLocale }) => {
  const pending: Schema["FitExplanation"] = {
    status: "pending",
    items: [],
    downgraded_count: 0,
    generated_at: null,
    provider: null,
    model: null,
  };
  await openDrawer(page, appLocale, (read) => fitWith(read < 2 ? pending : explanation));
  await expect(page.getByTestId("fit-explanation-pending")).toHaveText(
    translate(appLocale, "jobs.matching.explanation.pending"),
  );
  await expect(page.getByTestId("fit-explanation-skill_relevance")).toBeVisible({ timeout: 15_000 });
});

scenario("leaves the drawer unchanged without an explanation", async ({ page, appLocale }) => {
  await openDrawer(page, appLocale, () => fitWith(null));
  await expect(page.getByTestId("fit-explanation")).toHaveCount(0);
});

scenario("keeps a cited resume open while the board reads the application again", async ({ page, appLocale }) => {
  await page.clock.install();
  let reads = 0;
  await openDrawer(page, appLocale, () => {
    reads += 1;
    return fitWith(explanation);
  });
  let held: Promise<void> | undefined;
  let release = () => {};
  await page.route(
    (url) => url.pathname.endsWith(`/applications/${ids.application}`),
    async (route) => {
      await held;
      await route.fallback();
    },
  );
  await page.getByTestId(`fit-explanation-cite-${skill(1)}`).click();
  await expectCited(page, first);

  // The fixture ends the event stream, so the board polls.
  held = new Promise((resolve) => {
    release = resolve;
  });
  const before = reads;
  await expect
    .poll(async () => {
      await page.clock.runFor(5_000);
      return reads;
    })
    .toBeGreaterThan(before);
  // The open viewer hides the drawer behind it from the accessibility tree, not from the DOM.
  await expect(page.getByTestId("pipeline-application-loading")).toBeAttached();
  await expectCited(page, first);
  release();
  await expect(page.getByTestId("pipeline-application-loading")).toHaveCount(0);
  await expectCited(page, first);
});

const newParse = "30000000-0000-4000-8000-000000000001";

for (const [change, parseId] of [
  ["another parse", newParse],
  ["no parse", null],
] as const) {
  scenario(`keeps the mark on the cited text when the fit moves to ${change}`, async ({ page, appLocale }) => {
    await page.clock.install();
    let moved = false;
    await openDrawer(page, appLocale, () =>
      moved
        ? { ...fitWith({ ...explanation, status: "pending", items: [] }), resume_parse_id: parseId }
        : fitWith(explanation),
    );
    // Other text at the same offsets.
    await page.route(
      (url) => url.pathname.endsWith(`/resume-parses/${newParse}`),
      (route) =>
        route.fulfill({ json: { ...parse, id: newParse, source_text: sourceText.replaceAll("Rust", "Java") } }),
    );
    await page.getByTestId(`fit-explanation-cite-${skill(1)}`).click();
    await expectCited(page, first);

    moved = true;
    await expect
      .poll(async () => {
        await page.clock.runFor(5_000);
        return page.getByTestId("fit-explanation-pending").count();
      })
      .toBe(1);
    await expectCited(page, first);
  });
}

for (const status of [403, 404, 500]) {
  scenario(
    `takes the explanation off the screen when a read of the fit answers ${status}`,
    async ({ page, appLocale }) => {
      await openDrawer(page, appLocale, () => fitWith(explanation));
      await page.getByTestId(`fit-explanation-cite-${skill(1)}`).click();
      await expectCited(page, first);

      await page.route(
        (url) => url.pathname.endsWith(`/applications/${ids.application}/fit`),
        (route) => route.fulfill({ status, contentType: "application/problem+json", json: { status } }),
      );
      await refocus(page);

      // The assertions on the explanation wait for the error first, and then only briefly: a later
      // board poll resets the fit, which would take the old answer off the screen by itself.
      const soon = { timeout: 1_000 };
      const error = status === 403 ? "forbidden-page" : "application-fit-error";
      await expect(page.getByTestId(error)).toBeAttached({ timeout: 15_000 });
      if (status === 500) {
        await expect(page.getByTestId("fit-explanation")).toBeHidden(soon);
        await expectCited(page, first);
      } else {
        await expect(page.getByTestId("fit-explanation")).toHaveCount(0, soon);
        await expect(page.getByTestId("resume-viewer")).toHaveCount(0, soon);
      }
    },
  );
}

scenario("shows the page of a quote without a button to who may not read candidates", async ({ page, appLocale }) => {
  await openDrawer(
    page,
    appLocale,
    () => fitWith(explanation),
    () => withoutCandidates,
  );
  await expect(page.getByTestId(`fit-explanation-page-${skill(3)}`)).toHaveText(
    translate(appLocale, "candidates.resume.viewer.page").replace("{{page}}", "2"),
  );
  await expect(page.getByTestId(/^fit-explanation-cite-/)).toHaveCount(0);
});

scenario("closes the resume when the permission to read candidates is lost", async ({ page, appLocale }) => {
  let permissions = allPermissions;
  await openDrawer(
    page,
    appLocale,
    () => fitWith(explanation),
    () => permissions,
  );
  await page.getByTestId(`fit-explanation-cite-${skill(1)}`).click();
  await expectCited(page, first);

  permissions = withoutCandidates;
  await refocus(page);

  await expect(page.getByTestId("resume-viewer")).toHaveCount(0);
  await expect(page.getByTestId(/^fit-explanation-cite-/)).toHaveCount(0);
  await expect(page.getByTestId(`fit-explanation-page-${skill(1)}`)).toBeVisible();
});
