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
  await useResumeMatchingFixture(page);
  await page.goto(`/jobs/${ids.job}/matches`);
  await expect(page.getByTestId("matches-table")).toBeVisible();
  if (appLocale !== "en-US") {
    await chooseLocale(page, appLocale);
    await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
  }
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
  await page.getByTestId("match-weight-recent_skill").fill("0");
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

    const stored = rankingFixture.settings;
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
