// The matches page and match settings, against the typed fixtures.

import { expect, type Page, type Request, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { chooseLocale } from "./support/locale";
import { type AppLocale, translate } from "./support/locale-bundles";
import { resumeMatchingFixtureIds as ids, rankingFixture, useResumeMatchingFixture } from "./support/resume-matching";

type Schema = components["schemas"];

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});

const screening: Schema["PipelineStage"] = {
  id: ids.stage,
  job_id: ids.job,
  name: "Screening",
  default_key: "screening",
  category: "active",
  position: "2",
  entry_automations: [],
  has_scorecard_template: false,
  archived_at: null,
  created_at: "2026-01-01T09:00:00Z",
  updated_at: "2026-01-01T09:00:00Z",
};

const rankingPath = `/jobs/${ids.job}/ranking`;
// A failed read is tried this many times again (`QUERY_MAX_RETRIES`).
const RETRIES = 2;

async function openMatches(page: Page, appLocale: AppLocale, manage = true) {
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
      business_units: {
        [ids.businessUnit]: ["applications.read", "jobs.read", ...(manage ? ["jobs.manage" as const] : [])],
      },
    },
    user: { id: ids.candidate, org_role: "owner", display_name: "Example Recruiter", email: "recruiter@example.test" },
  };
  await page.route("**/v1/me", (route) => route.fulfill({ json: me }));
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
  await page.route(
    ({ pathname }) => pathname.endsWith(`/jobs/${ids.job}/stages`),
    (route) => route.fulfill({ json: { items: [screening] } }),
  );
  await page.route(
    ({ pathname }) => pathname.endsWith(`/jobs/${ids.job}`) && pathname.startsWith("/v1/"),
    (route) => route.fulfill({ status: 404, json: {} }),
  );
  // biome-ignore lint/correctness/useHookAtTopLevel: This is a Playwright HTTP fixture, not a React hook.
  const fixture = await useResumeMatchingFixture(page);
  await page.goto(`/jobs/${ids.job}/matches`);
  await expect(page.getByTestId("matches-table")).toBeVisible();
  if (appLocale !== "en-US") {
    await chooseLocale(page, appLocale);
    await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
  }
  return fixture;
}

scenario("ranks, lists the not scored apart, and previews new weights", async ({ page, appLocale }, testInfo) => {
  const previews: (string | null)[] = [];
  page.on("request", (request) => {
    const url = new URL(request.url());
    if (url.pathname.endsWith(rankingPath)) previews.push(url.searchParams.get("weights"));
  });
  await openMatches(page, appLocale);
  await expect(page.getByTestId("matches-row")).toHaveCount(1);
  await expect(page.getByTestId(`matches-score-${ids.application}`)).toContainText(
    appLocale === "pt-BR" ? "4,0" : "4.0",
  );
  await expect(page.getByTestId(`matches-consent-${ids.application}`)).toContainText(
    translate(appLocale, "privacy.consents.status.active"),
  );
  await expect(page.getByTestId(`matches-reason-${ids.unscoredApplication}`)).toHaveText(
    translate(appLocale, "jobs.matching.reasons.no_consent"),
  );
  await page.screenshot({ path: testInfo.outputPath("matches.png"), animations: "disabled", fullPage: true });

  await page.getByTestId("match-weight-recent_skill").fill("70");
  await expect(page.getByTestId("match-weight-total")).toHaveText("130");
  await expect(page.getByTestId("match-preview-normalized")).toBeVisible();
  await expect(page.getByTestId("matches-preview")).toBeVisible();
  await expect(page.getByTestId("match-settings-save")).toBeDisabled();
  expect(previews.at(-1)).toBe("31,54,15");

  await page.getByTestId("match-weight-normalize").click();
  await expect(page.getByTestId("match-weight-total")).toHaveText("100");
  await page.getByTestId("match-settings-save").click();
  await expect(page.getByTestId("match-settings-saved")).toBeVisible();
  await expect(page.getByTestId("matches-preview")).toHaveCount(0);
  await page.getByTestId("match-score-help-toggle").click();
  await expect(page.getByTestId("match-seniority-table")).toBeVisible();

  for (const width of [1440, 1024, 768, 390]) {
    await page.setViewportSize({ width, height: 900 });
    await expect(page.getByTestId("match-settings")).toBeVisible();
    await expect(page.getByTestId(`matches-consent-${ids.application}`)).toBeInViewport({ ratio: 1 });
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
    await page.screenshot({
      path: testInfo.outputPath(`matches-${width}.png`),
      animations: "disabled",
      fullPage: true,
    });
  }
});

scenario("keeps the stage filter and the page in the URL", async ({ page, appLocale }) => {
  await openMatches(page, appLocale);
  const queries: URLSearchParams[] = [];
  await page.route(
    ({ pathname }) => pathname.endsWith(rankingPath),
    (route) => {
      queries.push(new URL(route.request().url()).searchParams);
      return route.fulfill({ json: { ...rankingFixture, next_cursor: "next-page" } });
    },
  );
  await page.getByTestId("matches-stage").click();
  await page.getByTestId(`matches-stage-${ids.stage}`).click();
  await expect(page).toHaveURL(new RegExp(`stage=${ids.stage}`));
  await page.getByTestId("matches-next-page").click();
  await expect(page).toHaveURL(/cursor=next-page/);
  await expect.poll(() => queries.at(-1)?.get("cursor")).toBe("next-page");
  expect(queries.at(-1)?.get("stage_id")).toBe(ids.stage);

  // A cursor belongs to one order, so new weights start at the first page.
  await page.getByTestId("match-weight-recent_skill").fill("70");
  await expect(page).not.toHaveURL(/cursor=/);
  await expect(page).toHaveURL(new RegExp(`stage=${ids.stage}`));
});

scenario("keeps the pages of a preview out of the URL", async ({ page, appLocale }) => {
  await openMatches(page, appLocale);
  const queries: URLSearchParams[] = [];
  await page.route(
    ({ pathname }) => pathname.endsWith(rankingPath),
    (route) => {
      queries.push(new URL(route.request().url()).searchParams);
      return route.fulfill({ json: { ...rankingFixture, next_cursor: "next-page" } });
    },
  );
  await page.getByTestId("match-weight-recent_skill").fill("70");
  await expect.poll(() => queries.at(-1)?.get("weights")).toBe("31,54,15");
  await page.getByTestId("matches-next-page").click();
  await expect.poll(() => queries.at(-1)?.get("cursor")).toBe("next-page");
  expect(queries.at(-1)?.get("weights")).toBe("31,54,15");
  await expect(page.getByTestId("matches-first-page")).toBeVisible();
  expect(page.url()).not.toContain("cursor=");

  await page.getByTestId("matches-first-page").click();
  await expect(page.getByTestId("matches-first-page")).toHaveCount(0);
});

scenario("says why weights with no active component cannot rank", async ({ page, appLocale }) => {
  await openMatches(page, appLocale);
  const previews: string[] = [];
  page.on("request", (request) => {
    const weights = new URL(request.url()).searchParams.get("weights");
    if (weights) previews.push(weights);
  });
  await page.getByTestId("match-weight-overall_skill").fill("0");
  await expect(page.getByTestId("matches-preview")).toBeVisible();
  await page.getByTestId("match-weight-recent_skill").fill("0");
  // A total other than 100 is normalized, which gives the skills some weight again.
  await page.getByTestId("match-weight-seniority").fill("30");
  await expect(page.getByTestId("matches-preview")).toHaveCount(0);
  await page.getByTestId("match-weight-seniority").fill("100");
  await expect(page.getByTestId("match-no-active-component")).toHaveText(
    translate(appLocale, "jobs.matching.settings.noActiveComponent"),
  );
  await expect(page.getByTestId("match-settings-save")).toBeDisabled();
  await expect(page.getByTestId("matches-table")).toBeVisible();

  await page.getByTestId("match-seniority").click();
  await page.getByTestId("match-seniority-senior").click();
  await expect(page.getByTestId("match-no-active-component")).toHaveCount(0);
  await expect(page.getByTestId("match-preview-needs-level")).toBeVisible();
  await expect(page.getByTestId("match-settings-save")).toBeEnabled();
  expect(previews).not.toContain("0,0,100");
});

scenario("previews nothing once the saved level is taken away from seniority alone", async ({ page, appLocale }) => {
  await openMatches(page, appLocale);
  await page.getByTestId("match-seniority").click();
  await page.getByTestId("match-seniority-senior").click();
  await page.getByTestId("match-settings-save").click();
  await expect(page.getByTestId("match-settings-saved")).toBeVisible();
  await page.getByTestId("match-weight-overall_skill").fill("0");
  await page.getByTestId("match-weight-recent_skill").fill("0");
  await page.getByTestId("match-weight-seniority").fill("100");
  await expect(page.getByTestId("matches-preview")).toBeVisible();

  await page.getByTestId("match-seniority").click();
  await page.getByTestId("match-seniority-none").click();
  await expect(page.getByTestId("match-no-active-component")).toBeVisible();
  await expect(page.getByTestId("matches-preview")).toHaveCount(0);
});

scenario("says that the list could not be read again after a save", async ({ page, appLocale }) => {
  await openMatches(page, appLocale);
  let failing = true;
  await page.route(
    ({ pathname }) => pathname.endsWith(rankingPath),
    (route) => (failing ? route.fulfill({ status: 400, json: {} }) : route.fulfill({ json: rankingFixture })),
  );
  await page.getByTestId("match-recency").fill("24");
  await page.getByTestId("match-settings-save").click();
  await expect(page.getByTestId("match-settings-saved")).toBeVisible();
  await expect(page.getByTestId("matches-error")).toBeVisible();
  await expect(page.getByTestId("matches-table")).toBeVisible();

  failing = false;
  await page.getByTestId("matches-error-retry").click();
  await expect(page.getByTestId("matches-error")).toHaveCount(0);
});

scenario("says nothing of an earlier failure while the read after a save runs", async ({ page, appLocale }) => {
  await openMatches(page, appLocale);
  let reads = 0;
  let failed = 0;
  let hold = false;
  let waiting = 0;
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route(
    ({ pathname }) => pathname.endsWith(rankingPath),
    async (route) => {
      // The preview of the edited weights is a query of its own, and it always answers.
      if (new URL(route.request().url()).searchParams.has("weights")) {
        return route.fulfill({ json: { ...rankingFixture, preview: true } });
      }
      reads += 1;
      if (reads === 1) return route.fulfill({ json: { ...rankingFixture, pending_count: 1 } });
      if (hold) {
        waiting += 1;
        await held;
      }
      failed += 1;
      return route.fulfill({ status: 400, json: {} });
    },
  );
  await page.getByTestId("matches-stage").click();
  await page.getByTestId(`matches-stage-${screening.id}`).click();
  // A second read starts only after the failure of the first one has been taken in.
  await expect.poll(() => failed, { timeout: 25_000 }).toBeGreaterThanOrEqual(2);
  await page.getByTestId("match-weight-recent_skill").fill("70");
  await page.getByTestId("match-weight-normalize").click();
  await expect(page.getByTestId("matches-preview")).toBeVisible();

  hold = true;
  await page.getByTestId("match-settings-save").click();
  await expect(page.getByTestId("match-settings-saved")).toBeVisible();
  await expect.poll(() => waiting).toBeGreaterThanOrEqual(1);
  await expect(page.getByTestId("matches-preview")).toHaveCount(0);
  await expect(page.getByTestId("matches-error")).toHaveCount(0);
  release();
  await expect(page.getByTestId("matches-error")).toBeVisible();
});

scenario("keeps the table when a background read fails", async ({ page, appLocale }) => {
  let reads = 0;
  await openMatches(page, appLocale);
  await page.route(
    ({ pathname }) => pathname.endsWith(rankingPath),
    (route) => {
      reads += 1;
      return reads === 1
        ? route.fulfill({ json: { ...rankingFixture, pending_count: 1 } })
        : route.fulfill({ status: 400, json: {} });
    },
  );
  await page.getByTestId("match-weight-recent_skill").fill("70");
  // A third read starts only after the failure of the second one has been taken in.
  await expect.poll(() => reads, { timeout: 15_000 }).toBeGreaterThanOrEqual(3);
  await expect(page.getByTestId("matches-table")).toBeVisible();
  await expect(page.getByTestId("matches-error")).toHaveCount(0);
});

for (const status of [403, 404]) {
  scenario(`drops the table when a background read is refused with ${status}`, async ({ page, appLocale }) => {
    let reads = 0;
    await openMatches(page, appLocale);
    await page.route(
      ({ pathname }) => pathname.endsWith(rankingPath),
      (route) => {
        reads += 1;
        return reads === 1
          ? route.fulfill({ json: { ...rankingFixture, pending_count: 1 } })
          : route.fulfill({ status, json: {} });
      },
    );
    await page.getByTestId("match-weight-recent_skill").fill("70");
    const refusal = status === 403 ? "forbidden-page" : "matches-error";
    await expect(page.getByTestId(refusal)).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId("matches-table")).toHaveCount(0);
  });
}

scenario("stops reading after a 503 until Retry", async ({ page, appLocale }) => {
  let reads = 0;
  await openMatches(page, appLocale);
  await page.route(
    ({ pathname }) => pathname.endsWith(rankingPath),
    (route) => {
      reads += 1;
      return reads === 2
        ? route.fulfill({ status: 503, json: {} })
        : route.fulfill({ json: { ...rankingFixture, pending_count: reads === 1 ? 1 : 0 } });
    },
  );
  await page.getByTestId("match-weight-recent_skill").fill("70");
  await expect(page.getByTestId("matches-error")).toBeVisible({ timeout: 15_000 });
  await expect(page.getByTestId("matches-table")).toBeVisible();
  // Nor does the repeated read.
  await page.clock.runFor(61_000);
  expect(reads).toBe(2);
  await page.getByTestId("matches-error-retry").click();
  await expect(page.getByTestId("matches-error")).toHaveCount(0);
  expect(reads).toBe(3);
});

scenario("shows the settings read only without jobs.manage", async ({ page, appLocale }) => {
  await openMatches(page, appLocale, false);
  await expect(page.getByTestId("match-settings-read-only")).toBeVisible();
  await expect(page.getByTestId("match-weight-recent_skill")).toBeDisabled();
  await expect(page.getByTestId("match-recency")).toBeDisabled();
  await expect(page.getByTestId("match-settings-save")).toHaveCount(0);
  await expect(page.getByTestId("match-candidate-visibility")).toBeDisabled();
});

scenario("reads a pending ranking again without extending the session", async ({ page, appLocale }) => {
  const marks: (string | undefined)[] = [];
  await openMatches(page, appLocale);
  await page.route(
    ({ pathname }) => pathname.endsWith(rankingPath),
    (route) => {
      marks.push(route.request().headers()["x-talvoro-background"]);
      return route.fulfill({ json: { ...rankingFixture, pending_count: marks.length < 3 ? 1 : 0 } });
    },
  );
  await page.getByTestId("match-weight-recent_skill").fill("70");
  await expect(page.getByTestId("matches-pending")).toBeVisible();
  await expect(page.getByTestId("matches-pending")).toHaveCount(0, { timeout: 15_000 });
  expect(marks).toEqual([undefined, "1", "1"]);
});

scenario("fails a save while offline and reads nothing unmarked on focus", async ({ page, context, appLocale }) => {
  await openMatches(page, appLocale);
  const reads: { path: string; mark: string | undefined }[] = [];
  page.on("request", (request) => {
    const { pathname } = new URL(request.url());
    if (request.method() === "GET" && pathname.startsWith("/v1/"))
      reads.push({ path: pathname, mark: request.headers()["x-talvoro-background"] });
  });
  const ranked = page.waitForRequest((request) => new URL(request.url()).pathname.endsWith(rankingPath));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await ranked;
  expect(reads.filter((read) => read.path.endsWith(`/jobs/${ids.job}`))).toEqual([]);
  expect(reads.find((read) => read.path.endsWith(rankingPath))?.mark).toBe("1");

  await page.route(
    ({ pathname }) => pathname.endsWith(`/jobs/${ids.job}/match-settings`),
    (route) => (route.request().method() === "PUT" ? route.abort() : route.fallback()),
  );
  await page.getByTestId("match-recency").fill("24");
  await context.setOffline(true);
  await page.getByTestId("match-settings-save").click();
  await expect(page.getByTestId("match-settings-error")).toHaveText(translate(appLocale, "errors.notSent"));
});

scenario("keeps every unsaved setting when an automatic read fails", async ({ page, appLocale }) => {
  await openMatches(page, appLocale);
  let failed = 0;
  await page.route(
    ({ pathname }) => pathname.endsWith(`/jobs/${ids.job}/match-settings`),
    (route) => {
      failed += 1;
      return route.fulfill({ status: 500, json: {} });
    },
  );
  await page.getByTestId("match-weight-recent_skill").fill("70");
  await page.getByTestId("match-recency").fill("24");
  await page.getByTestId("match-seniority").click();
  await page.getByTestId("match-seniority-senior").click();
  // A visibility change that still waits for its confirmation is unsaved too.
  await page.getByTestId("match-candidate-visibility").click();
  // A read that starts after the last try of the first one proves that its failure was taken in.
  await expect
    .poll(
      async () => {
        await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
        return failed;
      },
      { timeout: 30_000 },
    )
    .toBeGreaterThan(RETRIES + 1);
  await expect(page.getByTestId("match-candidate-visibility-dialog")).toBeVisible();
  await page.getByTestId("match-candidate-visibility-cancel").click();
  await expect(page.getByTestId("match-weight-recent_skill")).toHaveValue("70");
  await expect(page.getByTestId("match-recency")).toHaveValue("24");
  await expect(page.getByTestId("match-seniority")).toContainText(translate(appLocale, "jobs.matching.levels.senior"));
  await expect(page.getByTestId("match-settings-load-error")).toHaveCount(0);
});

scenario("offers the first page when a cursor is refused", async ({ page, appLocale }) => {
  await openMatches(page, appLocale);
  await page.route(
    ({ pathname }) => pathname.endsWith(rankingPath),
    (route) =>
      new URL(route.request().url()).searchParams.has("cursor")
        ? route.fulfill({ status: 400, json: {} })
        : route.fulfill({ json: rankingFixture }),
  );
  await page.goto(`/jobs/${ids.job}/matches?cursor=stale`);
  await page.getByTestId("matches-error-first-page").click();
  await expect(page.getByTestId("matches-table")).toBeVisible();
  await expect(page.getByTestId("matches-error")).toHaveCount(0);
  expect(page.url()).not.toContain("cursor=");
});

scenario("reads no pending ranking while the page is hidden", async ({ page, appLocale }) => {
  await page.clock.install();
  await openMatches(page, appLocale);
  let reads = 0;
  await page.route(
    ({ pathname }) => pathname.endsWith(rankingPath),
    (route) => {
      reads += 1;
      return route.fulfill({ json: { ...rankingFixture, pending_count: 1 } });
    },
  );
  await page.getByTestId("match-weight-recent_skill").fill("70");
  await page.clock.runFor(500);
  await expect(page.getByTestId("matches-pending")).toBeVisible();
  const visibility = (state: "hidden" | "visible") =>
    page.evaluate((value) => {
      Object.defineProperty(document, "visibilityState", { configurable: true, get: () => value });
      window.dispatchEvent(new Event("visibilitychange"));
    }, state);
  await visibility("hidden");
  const before = reads;
  await page.clock.runFor(10_000);
  expect(reads).toBe(before);
  await visibility("visible");
  await expect.poll(() => reads).toBeGreaterThan(before);
});

const settingsPath = `/jobs/${ids.job}/match-settings`;
type Fixture = Awaited<ReturnType<typeof openMatches>>;
const isSettings = ({ pathname }: URL) => pathname.endsWith(settingsPath);
const settingsUrl = `https://fixture.test/v1/business-units/${ids.businessUnit}${settingsPath}`;

const storedSettings = async (fixture: Fixture) =>
  (await (await fixture(new Request(settingsUrl))).json()) as Schema["JobMatchSettings"];

/** A colleague's save, which this page has not read. */
async function colleagueSaves(fixture: Fixture, change: Partial<Schema["MatchSettings"]>) {
  const { weights, recency_window_months, seniority_level } = await storedSettings(fixture);
  const body = JSON.stringify({ weights, recency_window_months, seniority_level, ...change });
  expect((await fixture(new Request(settingsUrl, { method: "PUT", body }))).status).toBe(200);
}

function sentVersions(page: Page) {
  const versions: unknown[] = [];
  page.on("request", (request) => {
    if (request.method() === "PUT" && isSettings(new URL(request.url())))
      versions.push((request.postDataJSON() as { expected_version?: number }).expected_version);
  });
  return versions;
}

scenario("keeps a colleague's save when a stale form is saved", async ({ page, appLocale }, testInfo) => {
  const fixture = await openMatches(page, appLocale);
  const versions = sentVersions(page);
  await page.getByTestId("match-weight-overall_skill").fill("50");
  await page.getByTestId("match-weight-recent_skill").fill("30");
  await colleagueSaves(fixture, { recency_window_months: 24 });

  await page.getByTestId("match-settings-save").click();
  await expect(page.getByTestId("match-settings-moved")).toContainText(
    translate(appLocale, "jobs.matching.settings.movedOn"),
  );
  await expect(page.getByTestId("match-moved-recency")).toHaveText("24");
  await expect(page.getByTestId("match-recency")).toHaveValue("24");
  await expect(page.getByTestId("match-weight-overall_skill")).toHaveValue("50");
  await expect(page.getByTestId("match-settings-saved")).toHaveCount(0);
  await expect(page.getByTestId("match-settings-error")).toHaveCount(0);
  expect(versions).toEqual([1]);
  await page.screenshot({
    path: testInfo.outputPath("match-settings-moved.png"),
    animations: "disabled",
    fullPage: true,
  });

  await page.getByTestId("match-settings-save").click();
  await expect(page.getByTestId("match-settings-saved")).toBeVisible();
  await expect(page.getByTestId("match-settings-moved")).toHaveCount(0);
  expect(versions).toEqual([1, 2]);
  expect(await storedSettings(fixture)).toMatchObject({
    weights: { overall_skill: 50, recent_skill: 30, seniority: 20 },
    recency_window_months: 24,
  });
});

scenario("shows the notice when a background read brings a newer version", async ({ page, appLocale }) => {
  const fixture = await openMatches(page, appLocale);
  const versions = sentVersions(page);
  const readAgain = () => page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await page.getByTestId("match-recency").fill("24");
  await colleagueSaves(fixture, { weights: { overall_skill: 60, recent_skill: 30, seniority: 10 } });
  await readAgain();

  await expect(page.getByTestId("match-settings-moved")).toBeVisible();
  await expect(page.getByTestId("match-weight-overall_skill")).toHaveValue("60");
  await expect(page.getByTestId("match-recency")).toHaveValue("24");
  await page.getByTestId("match-settings-save").click();
  await expect(page.getByTestId("match-settings-saved")).toBeVisible();
  expect(versions).toEqual([2]);

  // With no open edit, a newer version only replaces the values.
  await colleagueSaves(fixture, { recency_window_months: 48 });
  await readAgain();
  await expect(page.getByTestId("match-recency")).toHaveValue("48");
  await expect(page.getByTestId("match-settings-moved")).toHaveCount(0);
});

scenario("shows a stored save as saved although its answer was lost", async ({ page, appLocale }) => {
  const fixture = await openMatches(page, appLocale);
  await page.route(isSettings, async (route) => {
    const request = route.request();
    if (request.method() !== "PUT") return route.fallback();
    await fixture(new Request(settingsUrl, { method: "PUT", body: request.postData() }));
    return route.abort();
  });
  await page.getByTestId("match-recency").fill("24");
  await page.getByTestId("match-settings-save").click();

  await expect(page.getByTestId("match-settings-saved")).toBeVisible();
  await expect(page.getByTestId("match-settings-error")).toHaveCount(0);
  await expect(page.getByTestId("match-settings-moved")).toHaveCount(0);
  await expect(page.getByTestId("match-settings-save")).toBeDisabled();
});

scenario("knows its own save after a refusal that follows a lost answer", async ({ page, appLocale }) => {
  const fixture = await openMatches(page, appLocale);
  let lost = false;
  await page.route(isSettings, async (route) => {
    const request = route.request();
    if (request.method() !== "PUT") return lost ? route.abort() : route.fallback();
    lost = true;
    await fixture(new Request(settingsUrl, { method: "PUT", body: request.postData() }));
    return route.abort();
  });
  await page.getByTestId("match-recency").fill("24");
  await page.getByTestId("match-settings-save").click();
  // The save stays pending while the read after it is retried.
  await expect(page.getByTestId("match-settings-save")).toBeEnabled({ timeout: 30_000 });
  await page.getByTestId("match-recency").fill("36");
  await page.unroute(isSettings);
  // Only a recency was edited, so nothing but the stored save can ask for the ranking.
  const ranked = page.waitForRequest((request) => new URL(request.url()).pathname.endsWith("/ranking"));
  await page.getByTestId("match-settings-save").click();
  await ranked;

  await expect(page.getByTestId("match-settings-error")).toHaveCount(0);
  await expect(page.getByTestId("match-settings-moved")).toHaveCount(0);
  await expect(page.getByTestId("match-recency")).toHaveValue("36");
  await page.getByTestId("match-settings-save").click();
  await expect(page.getByTestId("match-settings-saved")).toBeVisible();
  expect(await storedSettings(fixture)).toMatchObject({ recency_window_months: 36 });
});

for (const status of [403, 422, 429]) {
  scenario(`keeps a lost save through a ${status} refusal until a read settles it`, async ({ page, appLocale }) => {
    const fixture = await openMatches(page, appLocale);
    let saves = 0;
    let readable = true;
    await page.route(isSettings, async (route) => {
      const request = route.request();
      if (request.method() !== "PUT") return readable ? route.fallback() : route.abort();
      if (++saves > 1) {
        readable = true;
        return route.fulfill({ status, json: {} });
      }
      // The save is stored, its answer is lost, and so is every read until the next save.
      await fixture(new Request(settingsUrl, { method: "PUT", body: request.postData() }));
      readable = false;
      return route.abort();
    });
    const save = page.getByTestId("match-settings-save");
    await page.getByTestId("match-recency").fill("24");
    await save.click();
    // A save stays pending while the read after it is retried.
    await expect(save).toBeEnabled({ timeout: 30_000 });
    await page.getByTestId("match-recency").fill("36");
    await save.click();

    await expect.poll(() => saves).toBe(2);
    // The read confirms the first save, so what is left to say is that the second one failed.
    await expect(page.getByTestId("match-settings-error")).toHaveText(
      translate(appLocale, "jobs.matching.settings.saveFailed"),
      { timeout: 30_000 },
    );
    await expect(save).toBeEnabled({ timeout: 30_000 });
    await expect(page.getByTestId("match-settings-moved")).toHaveCount(0);
    await expect(page.getByTestId("match-recency")).toHaveValue("36");
    await expect(save).toBeEnabled();
  });
}

scenario("takes a save answered with a timeout as unconfirmed", async ({ page, appLocale }) => {
  await openMatches(page, appLocale);
  await page.route(isSettings, (route) =>
    route.request().method() === "PUT" ? route.fulfill({ status: 408, json: {} }) : route.fallback(),
  );
  await page.getByTestId("match-recency").fill("24");
  await page.getByTestId("match-settings-save").click();

  await expect(page.getByTestId("match-settings-error")).toHaveText(
    translate(appLocale, "jobs.matching.settings.saveUnconfirmed"),
  );
});

// Both saves name the same version, so at most one of them can be stored.
for (const storedSave of [1, 2]) {
  scenario(`settles two lost saves when save ${storedSave} was stored`, async ({ page, appLocale }) => {
    const fixture = await openMatches(page, appLocale);
    let saves = 0;
    let readable = true;
    await page.route(isSettings, async (route) => {
      const request = route.request();
      if (request.method() !== "PUT") return readable ? route.fallback() : route.abort();
      // Both answers are lost, and so is every read for now.
      if (++saves === storedSave)
        await fixture(new Request(settingsUrl, { method: "PUT", body: request.postData() }));
      readable = false;
      return route.abort();
    });
    const save = page.getByTestId("match-settings-save");
    await page.getByTestId("match-recency").fill("24");
    await save.click();
    // A save stays pending while the read after it is retried.
    await expect(save).toBeEnabled({ timeout: 30_000 });
    await page.getByTestId("match-recency").fill("48");
    await save.click();
    await expect.poll(() => saves).toBe(2);
    await expect(save).toBeEnabled({ timeout: 30_000 });
    readable = true;
    await page.context().setOffline(true);
    await page.context().setOffline(false);

    if (storedSave === 1) {
      // The last save can no longer be accepted: its edit stays, and the person is told.
      await expect(page.getByTestId("match-settings-error")).toHaveText(
        translate(appLocale, "jobs.matching.settings.saveFailed"),
        { timeout: 30_000 },
      );
      await expect(save).toBeEnabled();
    } else {
      await expect(page.getByTestId("match-settings-saved")).toBeVisible({ timeout: 30_000 });
      await expect(page.getByTestId("match-settings-error")).toHaveCount(0);
    }
    await expect(page.getByTestId("match-settings-moved")).toHaveCount(0);
    await expect(page.getByTestId("match-recency")).toHaveValue("48");
  });
}

scenario("keeps the edit when a lost save was not stored", async ({ page, appLocale }) => {
  await openMatches(page, appLocale);
  await page.route(isSettings, (route) => (route.request().method() === "PUT" ? route.abort() : route.fallback()));
  await page.getByTestId("match-recency").fill("24");
  await page.getByTestId("match-settings-save").click();

  await expect(page.getByTestId("match-settings-error")).toHaveText(
    translate(appLocale, "jobs.matching.settings.saveUnconfirmed"),
  );
  await expect(page.getByTestId("match-recency")).toHaveValue("24");
  await expect(page.getByTestId("match-settings-save")).toBeEnabled();
});

scenario("sends the settings stored now with a visibility save", async ({ page }) => {
  const fixture = await openMatches(page, "en-US");
  await colleagueSaves(fixture, { weights: { overall_skill: 60, recent_skill: 30, seniority: 10 } });
  await page.getByTestId("match-candidate-visibility").click();
  const sent = page.waitForRequest((request) => request.method() === "PUT" && isSettings(new URL(request.url())));
  await page.getByTestId("match-candidate-visibility-confirm").click();
  expect((await sent).postDataJSON()).toMatchObject({
    weights: { overall_skill: 60, recent_skill: 30, seniority: 10 },
    expected_version: 2,
  });
});

scenario("drops the failure of a refused save on reset", async ({ page }) => {
  const fixture = await openMatches(page, "en-US");
  await page.getByTestId("match-recency").fill("24");
  await colleagueSaves(fixture, { recency_window_months: 48 });
  await page.getByTestId("match-settings-save").click();
  await expect(page.getByTestId("match-settings-moved")).toBeVisible();
  await page.getByTestId("match-settings-reset").click();
  await expect(page.getByTestId("match-recency")).toHaveValue("48");
  await expect(page.getByTestId("match-settings-error")).toHaveCount(0);
});

scenario("drops the failure of a lost save on reset", async ({ page }) => {
  await openMatches(page, "en-US");
  await page.route(isSettings, (route) => (route.request().method() === "PUT" ? route.abort() : route.fallback()));
  await page.getByTestId("match-recency").fill("24");
  await page.getByTestId("match-settings-save").click();
  await expect(page.getByTestId("match-settings-error")).toBeVisible();
  await page.getByTestId("match-settings-reset").click();
  await expect(page.getByTestId("match-settings-error")).toHaveCount(0);
});

scenario("remembers a lost save through an offline attempt", async ({ page, context }) => {
  const fixture = await openMatches(page, "en-US");
  let lost = false;
  await page.route(isSettings, async (route) => {
    const request = route.request();
    if (request.method() !== "PUT") return lost ? route.abort() : route.fallback();
    lost = true;
    await fixture(new Request(settingsUrl, { method: "PUT", body: request.postData() }));
    return route.abort();
  });
  await page.getByTestId("match-recency").fill("24");
  await page.getByTestId("match-settings-save").click();
  // The save stays pending while the read after it is retried.
  await expect(page.getByTestId("match-settings-save")).toBeEnabled({ timeout: 30_000 });
  await page.getByTestId("match-weight-overall_skill").fill("50");
  await page.getByTestId("match-weight-recent_skill").fill("30");
  await context.setOffline(true);
  await page.getByTestId("match-settings-save").click();
  await expect(page.getByTestId("match-settings-save")).toBeEnabled();
  await page.unroute(isSettings);
  await context.setOffline(false);
  // The read shows the first save as stored: its failure goes, and it was nobody else's change.
  await expect(page.getByTestId("match-settings-error")).toHaveCount(0, { timeout: 30_000 });
  await expect(page.getByTestId("match-settings-moved")).toHaveCount(0);
  await expect(page.getByTestId("match-weight-overall_skill")).toHaveValue("50");
});

scenario(
  "shows candidates their criteria only after a confirmation, with the stored settings",
  async ({ page, appLocale }, testInfo) => {
    await openMatches(page, appLocale);
    const sent: unknown[] = [];
    page.on("request", (request) => {
      if (request.method() === "PUT" && new URL(request.url()).pathname.endsWith("/match-settings"))
        sent.push(request.postDataJSON());
    });
    const toggle = page.getByTestId("match-candidate-visibility");
    await expect(toggle).not.toBeChecked();
    await page.getByTestId("match-weight-recent_skill").fill("70");

    await toggle.click();
    const dialog = page.getByTestId("match-candidate-visibility-dialog");
    await expect(dialog).toContainText(translate(appLocale, "jobs.matching.visibility.confirmWhat"));
    await expect(dialog).toContainText(translate(appLocale, "jobs.matching.visibility.confirmWhen"));
    await page.screenshot({ path: testInfo.outputPath("visibility-confirm.png"), animations: "disabled" });
    await page.getByTestId("match-candidate-visibility-cancel").click();
    await expect(dialog).toHaveCount(0);
    await expect(toggle).toBeFocused();
    await expect(toggle).not.toBeChecked();
    expect(sent).toEqual([]);

    // By keyboard: the focus stays on the switch through each save.
    await toggle.press("Space");
    await page.getByTestId("match-candidate-visibility-confirm").press("Enter");
    await expect(toggle).toBeChecked();
    await expect(toggle).toBeFocused();
    // Off needs no confirmation.
    await toggle.press("Space");
    await expect(toggle).not.toBeChecked();
    await expect(toggle).toBeFocused();
    await expect(dialog).toHaveCount(0);

    // Each save names the version it has just read; the visibility alone does not move it.
    const stored = {
      ...rankingFixture.settings,
      expected_version: (sent[0] as { expected_version: number }).expected_version,
    };
    expect(stored.expected_version).toEqual(expect.any(Number));
    expect(sent).toEqual([
      { ...stored, candidate_explanation_visible: true },
      { ...stored, candidate_explanation_visible: false },
    ]);
    // The unsaved weights are still being previewed.
    await expect(page.getByTestId("match-weight-recent_skill")).toHaveValue("70");
    await expect(page.getByTestId("matches-preview")).toBeVisible();

    // A save of the scoring settings leaves the visibility out, so it stays as stored.
    await page.getByTestId("match-weight-normalize").click();
    await page.getByTestId("match-settings-save").click();
    await expect.poll(() => sent.length).toBe(3);
    expect(sent[2]).not.toHaveProperty("candidate_explanation_visible");
  },
);

for (const failure of ["offline", "refused", "unread", "aborted", "failed"] as const) {
  scenario(`keeps the stored visibility when the save is ${failure}`, async ({ page, context, appLocale }) => {
    await openMatches(page, appLocale);
    await page.route(
      ({ pathname }) => pathname.endsWith(`/jobs/${ids.job}/match-settings`),
      (route) => {
        const put = route.request().method() === "PUT";
        // The read before the write fails: nothing was sent.
        if (failure === "offline" || (failure === "unread" && !put)) return route.abort();
        if (!put) return route.fallback();
        if (failure === "aborted") return route.abort();
        return route.fulfill({ status: failure === "refused" ? 422 : 500, json: {} });
      },
    );
    const toggle = page.getByTestId("match-candidate-visibility");
    await toggle.click();
    if (failure === "offline") await context.setOffline(true);
    await page.getByTestId("match-candidate-visibility-confirm").click();
    await expect(page.getByTestId("match-candidate-visibility-error")).toHaveText(
      translate(
        appLocale,
        failure === "offline"
          ? "errors.notSent"
          : failure === "aborted" || failure === "failed"
            ? "jobs.matching.visibility.unconfirmed"
            : "jobs.matching.visibility.failed",
      ),
    );
    await expect(toggle).not.toBeChecked();
    await expect(toggle).toBeEnabled();
  });
}

scenario("keeps the saved visibility when an older read answers late", async ({ page, appLocale }) => {
  await openMatches(page, appLocale);
  let saved: Record<string, unknown> | undefined;
  let held: { request: Request; answer: () => Promise<void> } | undefined;
  let holding = true;
  const stored: Schema["JobMatchSettings"] = {
    ...rankingFixture.settings,
    similarity: { floor: 0.3, ceiling: 0.85 },
    seniority_levels: [],
    candidate_explanation_visible: false,
    version: 1,
  };
  await page.route(
    ({ pathname }) => pathname.endsWith(`/jobs/${ids.job}/match-settings`),
    async (route) => {
      if (route.request().method() === "PUT") {
        saved = route.request().postDataJSON() as Record<string, unknown>;
        return route.fulfill({ json: { ...stored, ...saved } });
      }
      if (!holding) return route.fallback();
      holding = false;
      // The page may have cancelled this read by the time it is answered.
      held = { request: route.request(), answer: () => route.fulfill({ json: stored }).catch(() => undefined) };
    },
  );
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect.poll(() => held).toBeDefined();
  const cancelled = page.waitForEvent("requestfailed", (request) => request === held?.request);
  const toggle = page.getByTestId("match-candidate-visibility");
  await toggle.click();
  await page.getByTestId("match-candidate-visibility-confirm").click();
  await expect.poll(() => saved).toBeDefined();
  // The save cancels the older read, so its answer is never applied.
  await cancelled;
  await held?.answer();
  await expect(toggle).toBeChecked();
});

for (const conflicts of [1, 2]) {
  scenario(`saves the visibility after ${conflicts} conflicting save(s)`, async ({ page, appLocale }) => {
    const fixture = await openMatches(page, appLocale);
    const versions = sentVersions(page);
    let left = conflicts;
    // A colleague saves between the page's read and its write.
    await page.route(isSettings, async (route) => {
      if (route.request().method() === "PUT" && left > 0) {
        left -= 1;
        const { recency_window_months } = await storedSettings(fixture);
        await colleagueSaves(fixture, { recency_window_months: recency_window_months + 1 });
      }
      await route.fallback();
    });
    const toggle = page.getByTestId("match-candidate-visibility");
    await toggle.click();
    await page.getByTestId("match-candidate-visibility-confirm").click();

    if (conflicts === 1) await expect(toggle).toBeChecked();
    else {
      await expect(page.getByTestId("match-candidate-visibility-error")).toHaveText(
        translate(appLocale, "jobs.matching.visibility.failed"),
      );
      await expect(toggle).not.toBeChecked();
    }
    const [first] = versions as number[];
    expect(versions).toEqual([first, (first as number) + 1]);
  });
}

scenario("drops a candidate erased while the ranking is open", async ({ page, appLocale }) => {
  await page.clock.install();
  await openMatches(page, appLocale);
  await expect(page.getByTestId("matches-row")).toHaveCount(1);
  const marks: (string | undefined)[] = [];
  await page.route(
    ({ pathname }) => pathname.endsWith(rankingPath),
    (route) => {
      marks.push(route.request().headers()["x-talvoro-background"]);
      return route.fulfill({ json: { ...rankingFixture, items: [], preview: false } });
    },
  );

  await page.clock.runFor(61_000);

  await expect(page.getByTestId("matches-row")).toHaveCount(0);
  expect(marks).toEqual(["1"]);
});
