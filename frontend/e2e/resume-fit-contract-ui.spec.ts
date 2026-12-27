// The fit on board cards and in the application drawer, against the typed fixtures.

import { expect, type Page, type Request as PageRequest, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { chooseLocale } from "./support/locale";
import { translate } from "./support/locale-bundles";
import { pipelineFixtureIds as ids, installPipelineFixture, pipelineFixture } from "./support/pipeline";
import { fitEvaluationFixture, resumeMatchingFixtureIds } from "./support/resume-matching";

type Schema = components["schemas"];

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});

const scored: Schema["FitSummary"] = { status: "scored", score: "4.0", score_100: 80, tier: "high", reason: null };
const evaluation: Schema["FitEvaluation"] = {
  ...fitEvaluationFixture,
  distance: { value: 12.4, unit: "mi", source: "candidate" },
};

const pendingCard: Schema["FitSummary"] = {
  status: "not_scored",
  score: null,
  score_100: null,
  tier: null,
  reason: "evaluation_failed",
};

// The three cards of the first column, in the order the board's own sort gives them.
const boardOrder = [ids.application, "10000000-0000-4000-8000-000000010001", "10000000-0000-4000-8000-000000010002"];
// The second card scores higher than the first, so a board that sorted by score would swap them.
const higher: Schema["FitSummary"] = { status: "scored", score: "4.5", score_100: 90, tier: "high", reason: null };
const fits = new Map([
  [boardOrder[0], scored],
  [boardOrder[1], higher],
]);

/** The pipeline fixture, with a score on the first two applications only. */
function scoredPipeline(first: () => Schema["FitSummary"]) {
  const fetchPipeline = pipelineFixture(3);
  return async (request: Request) => {
    const response = await fetchPipeline(request);
    if (!response.headers.get("content-type")?.includes("json")) return response;
    const body: unknown = JSON.parse(await response.text(), (_, value) =>
      value && typeof value === "object" && "fit" in value && fits.has(value.id)
        ? { ...value, fit: value.id === ids.application ? first() : fits.get(value.id) }
        : value,
    );
    return Response.json(body, { status: response.status, headers: response.headers });
  };
}

async function openBoard(page: Page, fit = evaluation, first = () => scored) {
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
      business_units: { [ids.businessUnit]: ["applications.read", "applications.manage", "jobs.read"] },
    },
    user: { id: ids.candidate, org_role: "owner", display_name: "Example Recruiter", email: "recruiter@example.test" },
  };
  await page.route("**/v1/me", (route) => route.fulfill({ json: me }));
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
  await installPipelineFixture(page, scoredPipeline(first));
  // Registered last, so these answer before the pipeline fixture's empty fit.
  await page.route(
    (url) => url.pathname.endsWith(`/applications/${ids.application}/fit`),
    (route) => route.fulfill({ json: fit }),
  );
  await page.goto(`/jobs/${ids.job}/pipeline`);
  await expect(page.getByTestId("pipeline-board")).toBeVisible();
}

scenario("shows the fit on cards and its breakdown in the drawer", async ({ page, appLocale }, testInfo) => {
  await openBoard(page);
  if (appLocale !== "en-US") {
    await chooseLocale(page, appLocale);
    await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
  }
  const score = page.getByTestId(`pipeline-fit-${ids.application}`);
  await expect(score).toHaveAttribute("data-tier", "high");
  await expect(score).toContainText(appLocale === "pt-BR" ? "4,0" : "4.0");
  await expect(page.getByTestId(`pipeline-fit-consent-${ids.application}`)).toBeInViewport({ ratio: 1 });
  await expect(page.getByTestId(`pipeline-fit-consent-${ids.application}`)).toContainText(
    translate(appLocale, "privacy.consents.status.active"),
  );
  const unscored = page.getByTestId(/^pipeline-fit-.*-reason$/);
  await expect(unscored).toHaveText(translate(appLocale, "jobs.matching.reasons.no_consent"));
  // The card may cut the reason: keyboard focus shows all of it.
  await unscored.focus();
  await expect(page.getByTestId(/^pipeline-fit-.*-reason-full$/)).toContainText(
    translate(appLocale, "jobs.matching.reasons.no_consent"),
  );
  // The reason takes the column's arrow keys, as the card's other controls do.
  await unscored.press("ArrowUp");
  await expect(page.getByTestId(`application-open-${boardOrder[1]}`)).toBeFocused();
  await expect(page.getByTestId(/^pipeline-fit-.*-reason-full$/)).toHaveCount(0);
  // A press, as a tap makes, shows it too.
  await unscored.click();
  await expect(page.getByTestId(/^pipeline-fit-.*-reason-full$/)).toContainText(
    translate(appLocale, "jobs.matching.reasons.no_consent"),
  );
  await page.keyboard.press("Escape");
  const cards = page.getByTestId(/^pipeline-card-/);
  await expect(cards).toHaveCount(boardOrder.length);
  for (const [index, id] of boardOrder.entries()) {
    await expect(cards.nth(index)).toHaveAttribute("data-testid", `pipeline-card-${id}`);
  }
  await page.screenshot({ path: testInfo.outputPath("fit-board.png"), animations: "disabled" });

  await page.getByTestId(`application-open-${ids.application}`).click();
  await expect(page.getByTestId("application-fit-score")).toHaveAttribute("data-tier", "high");
  await expect(page.getByTestId("application-fit-consent")).toHaveAttribute("data-status", "active");
  await expect(page.getByTestId("application-fit-overall_skill")).toBeVisible();
  // The job has no seniority level, so that component is not used.
  await expect(page.getByTestId("application-fit-seniority")).toContainText(
    translate(appLocale, "jobs.matching.breakdown.unused"),
  );
  await expect(page.getByTestId(`application-fit-criterion-${resumeMatchingFixtureIds.criterion}`)).toContainText(
    "Rust",
  );
  await expect(page.getByTestId("application-fit-distance")).toContainText(appLocale === "pt-BR" ? "12,4" : "12.4");
  await page.screenshot({ path: testInfo.outputPath("fit-drawer.png"), animations: "disabled" });

  for (const width of [1024, 768, 390]) {
    await page.setViewportSize({ width, height: 900 });
    await expect(page.getByTestId("application-fit")).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
    await page.screenshot({ path: testInfo.outputPath(`fit-drawer-${width}.png`), animations: "disabled" });
  }
});

scenario("shows no distance when there is none", async ({ page }) => {
  await openBoard(page, { ...evaluation, distance: null });
  await page.getByTestId(`application-open-${ids.application}`).click();
  await expect(page.getByTestId("application-fit-score")).toBeVisible();
  await expect(page.getByTestId("application-fit-distance")).toHaveCount(0);
});

const failed: Schema["FitEvaluation"] = {
  ...evaluation,
  status: "not_scored",
  reason: "evaluation_failed",
  score: null,
  score_100: null,
  tier: null,
  subscores: null,
  criteria: [],
};

/** Answers the drawer's reads from `answer`, and keeps each read's background mark. */
async function followFit(page: Page, answer: (read: number) => Schema["FitEvaluation"]) {
  const marks: (string | undefined)[] = [];
  await page.route(
    (url) => url.pathname.endsWith(`/applications/${ids.application}/fit`),
    (route) => {
      marks.push(route.request().headers()["x-talvoro-background"]);
      return route.fulfill({ json: answer(marks.length) });
    },
  );
  return marks;
}

scenario("reads a pending fit again without extending the session", async ({ page }) => {
  await openBoard(page);
  const marks = await followFit(page, (read) =>
    read < 3 ? { ...failed, status: "pending", reason: "parse_pending" } : evaluation,
  );
  await page.getByTestId(`application-open-${ids.application}`).click();
  await expect(page.getByTestId("application-fit-score")).toHaveAttribute("data-status", "scored", { timeout: 15_000 });
  // The first read is the recruiter's own; the rest are the drawer's.
  expect(marks).toEqual([undefined, "1", "1"]);
});

scenario("follows a new scoring after a failed one, in the drawer and on the card", async ({ page }) => {
  let done = false;
  await openBoard(page, failed, () => (done ? scored : pendingCard));
  await page.route(
    (url) => url.pathname.endsWith(`/applications/${ids.application}/fit/evaluate`),
    (route) => route.fulfill({ status: 202, json: {} }),
  );
  // The open and the read after the request still answer the failure.
  const marks = await followFit(page, (read) => {
    done = read > 2;
    return done ? evaluation : failed;
  });
  const card = page.getByTestId(`pipeline-fit-${ids.application}`);
  await expect(card).toHaveAttribute("data-status", "not_scored");

  await page.getByTestId(`application-open-${ids.application}`).click();
  await page.getByTestId("application-fit-evaluate").click();
  await expect(page.getByTestId("application-fit-requested")).toBeVisible();
  await expect(page.getByTestId("application-fit-score")).toHaveAttribute("data-status", "scored", { timeout: 15_000 });
  await expect(page.getByTestId("application-fit-requested")).toHaveCount(0);
  await expect(card).toHaveAttribute("data-status", "scored");
  expect(marks.at(-1)).toBe("1");
});

scenario("keeps the fit mounted while the board reads the application again", async ({ page }) => {
  await page.clock.install();
  await openBoard(page);
  const marks = await followFit(page, () => evaluation);
  let held: Promise<void> | undefined;
  let release = () => {};
  await page.route(
    (url) => url.pathname.endsWith(`/applications/${ids.application}`),
    async (route) => {
      await held;
      await route.fallback();
    },
  );
  await page.getByTestId(`application-open-${ids.application}`).click();
  await expect(page.getByTestId("application-fit-score")).toBeVisible();

  // The fixture ends the event stream, so the board polls. The fit answers before the application.
  const readsAgain = async () => {
    const before = marks.length;
    await expect
      .poll(async () => {
        await page.clock.runFor(5_000);
        return marks.length;
      })
      .toBeGreaterThan(before);
  };
  held = new Promise((resolve) => {
    release = resolve;
  });
  await readsAgain();
  await expect(page.getByTestId("pipeline-application-loading")).toBeVisible();
  release();
  await expect(page.getByTestId("application-fit-score")).toBeVisible();
  await readsAgain();
  expect(marks.slice(1)).not.toContain(undefined);
});

/** A stream that stays open and names nothing, so the board does not poll. */
const quietStream = () => {
  window.EventSource = class extends EventTarget {
    onopen: (() => void) | null = null;
    onerror = null;
    readyState = 1;
    constructor() {
      super();
      setTimeout(() => this.onopen?.(), 0);
    }
    close() {}
  } as unknown as typeof EventSource;
};

scenario("reads the board again while a card is Pending, and stops after", async ({ page, appLocale }) => {
  await page.clock.install();
  await page.addInitScript(quietStream);
  const pending: Schema["FitSummary"] = { ...pendingCard, status: "pending", reason: "parse_pending" };
  let stored = false;
  await openBoard(page, evaluation, () => (stored ? scored : pending));
  if (appLocale !== "en-US") {
    await chooseLocale(page, appLocale);
    await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
  }
  const marks: (string | undefined)[] = [];
  page.on("request", (request) => {
    if (new URL(request.url()).pathname.endsWith("/pipeline")) marks.push(request.headers()["x-talvoro-background"]);
  });
  const card = page.getByTestId(`pipeline-fit-${ids.application}`);
  await expect(card).toHaveAttribute("data-status", "pending");

  stored = true;
  await page.clock.runFor(31_000);
  await expect(card).toHaveAttribute("data-status", "scored");
  expect(marks).toEqual(["1"]);
  await page.clock.runFor(95_000);
  expect(marks).toEqual(["1"]);
});

scenario("gives the button back when a new scoring changes nothing", async ({ page }) => {
  await page.clock.install();
  await openBoard(page, failed, () => pendingCard);
  await page.route(
    (url) => url.pathname.endsWith(`/applications/${ids.application}/fit/evaluate`),
    (route) => route.fulfill({ status: 202, json: {} }),
  );
  await followFit(page, () => failed);
  await page.getByTestId(`application-open-${ids.application}`).click();
  const button = page.getByTestId("application-fit-evaluate");
  await button.click();
  await expect(page.getByTestId("application-fit-requested")).toBeVisible();
  // The fixture ends the event stream, so the board polls and resets the fit between the drawer's reads.
  // A reset hides the line for a moment too: only a shown fit without it says the wait is over.
  await expect
    .poll(
      async () => {
        await page.clock.runFor(3_000);
        const shown = await page.getByTestId("application-fit-score").isVisible();
        const waiting = await page.getByTestId("application-fit-requested").isVisible();
        return shown && !waiting && (await button.isEnabled());
      },
      { timeout: 45_000 },
    )
    .toBe(true);
});

const evaluateUrl = (url: URL) => url.pathname.endsWith(`/applications/${ids.application}/fit/evaluate`);

scenario("awaits the result of a new scoring whose answer was lost", async ({ page, appLocale, context }, testInfo) => {
  let done = false;
  await openBoard(page, failed, () => (done ? scored : pendingCard));
  if (appLocale !== "en-US") await chooseLocale(page, appLocale);
  // The request reaches the server, which queues the evaluation, and its answer is dropped.
  await page.route(evaluateUrl, (route) => route.abort("connectionreset"));
  await followFit(page, () => (done ? evaluation : failed));
  await page.getByTestId(`application-open-${ids.application}`).click();
  const button = page.getByTestId("application-fit-evaluate");
  await button.click();
  const alert = page.getByTestId("application-fit-evaluate-error");
  await expect(alert).toHaveText(translate(appLocale, "jobs.matching.breakdown.evaluateUnconfirmed"));
  await expect(page.getByTestId("application-fit-requested")).toHaveCount(0);
  await expect(button).toBeDisabled();
  await page.screenshot({ path: testInfo.outputPath("fit-unconfirmed.png"), animations: "disabled" });

  done = true;
  await expect(page.getByTestId("application-fit-score")).toHaveAttribute("data-status", "scored", { timeout: 15_000 });
  await expect(page.getByTestId(`pipeline-fit-${ids.application}`)).toHaveAttribute("data-status", "scored");
  await expect(alert).toHaveCount(0);
  await expect(button).toBeEnabled();

  // The result settled that request, so a later offline one speaks only for itself.
  await context.setOffline(true);
  await button.click();
  await expect(alert).toHaveText(translate(appLocale, "jobs.matching.breakdown.evaluateFailed"));
});

/**
 * Runs the clock in steps until `done`, and awaits the fit reads each step starts.
 * The bound is twice what a whole wait of the drawer takes.
 */
async function runClockUntil(page: Page, done: () => Promise<boolean>) {
  const reads: Promise<unknown>[] = [];
  const track = (request: PageRequest) => {
    if (!new URL(request.url()).pathname.endsWith(`/applications/${ids.application}/fit`)) return;
    reads.push(request.response().then((response) => response?.finished()));
  };
  page.on("request", track);
  for (let step = 0; step < 40 && !(await done()); step += 1) {
    await page.clock.runFor(3_000);
    await Promise.all(reads.splice(0));
  }
  page.off("request", track);
}

scenario("awaits a new scoring requested before the first read answered", async ({ page }) => {
  await page.addInitScript(quietStream);
  await openBoard(page);
  let answer = () => {};
  const answered = new Promise<void>((resolve) => {
    answer = resolve;
  });
  await page.route(evaluateUrl, async (route) => {
    await answered;
    await route.fulfill({ status: 202, json: {} });
  });
  let load = () => {};
  const loaded = new Promise<void>((resolve) => {
    load = resolve;
  });
  await page.route(
    (url) => url.pathname.endsWith(`/applications/${ids.application}/fit`),
    async (route) => {
      await loaded;
      await route.fallback();
    },
  );
  await page.getByTestId(`application-open-${ids.application}`).click();
  await expect(page.getByTestId("application-fit-loading")).toBeVisible();
  const button = page.getByTestId("application-fit-evaluate");
  await button.click();
  load();
  await expect(page.getByTestId("application-fit-score")).toBeVisible();
  answer();
  await expect(page.getByTestId("application-fit-requested")).toBeVisible();
  await expect(button).toBeDisabled();
});

scenario("awaits a new scoring answered before the first read", async ({ page, appLocale }, testInfo) => {
  await page.addInitScript(quietStream);
  await openBoard(page);
  if (appLocale !== "en-US") await chooseLocale(page, appLocale);
  await page.route(evaluateUrl, (route) => route.fulfill({ status: 202, json: {} }));
  let load = () => {};
  const loaded = new Promise<void>((resolve) => {
    load = resolve;
  });
  let done = false;
  await page.route(
    (url) => url.pathname.endsWith(`/applications/${ids.application}/fit`),
    async (route) => {
      const answer = done
        ? { ...evaluation, evaluated_at: "2027-01-02T03:04:05Z", score: "4.5", score_100: 90 }
        : evaluation;
      await loaded;
      await route.fulfill({ json: answer });
    },
  );
  await page.getByTestId(`application-open-${ids.application}`).click();
  await expect(page.getByTestId("application-fit-loading")).toBeVisible();
  const button = page.getByTestId("application-fit-evaluate");
  await button.click();
  const requested = page.getByTestId("application-fit-requested");
  await expect(requested).toHaveText(translate(appLocale, "jobs.matching.breakdown.requested"));
  await expect(page.getByTestId("application-fit-loading")).toBeVisible();
  await expect(button).toBeDisabled();
  await page.screenshot({ path: testInfo.outputPath("fit-requested-before-read.png"), animations: "disabled" });

  load();
  const score = page.getByTestId("application-fit-score");
  await expect(score).toBeVisible();
  await expect(requested).toBeVisible();
  done = true;
  await expect(score).toContainText(appLocale === "pt-BR" ? "4,5" : "4.5", { timeout: 15_000 });
  await expect(requested).toHaveCount(0);
  await expect(button).toBeEnabled();
});

scenario("frees the button when the result is shown before the answer is lost", async ({ page }) => {
  await page.clock.install();
  let done = false;
  await openBoard(page, failed, () => (done ? scored : pendingCard));
  let loseAnswer = () => {};
  const held = new Promise<void>((resolve) => {
    loseAnswer = resolve;
  });
  await page.route(evaluateUrl, async (route) => {
    await held;
    await route.abort("connectionreset");
  });
  await followFit(page, () => (done ? evaluation : failed));
  await page.getByTestId(`application-open-${ids.application}`).click();
  const button = page.getByTestId("application-fit-evaluate");
  await button.click();
  await expect(button).toBeDisabled();

  // The fixture ends the event stream, so the board polls and reads the fit while the request is open.
  done = true;
  const score = page.getByTestId("application-fit-score");
  await runClockUntil(page, () => score.and(page.locator('[data-status="scored"]')).isVisible());
  await expect(score).toHaveAttribute("data-status", "scored");
  const lost = page.waitForEvent("requestfailed", (request) => evaluateUrl(new URL(request.url())));
  loseAnswer();
  await lost;
  await expect(button).toBeEnabled();
  await expect(page.getByTestId("application-fit-evaluate-error")).toHaveCount(0);
});

scenario("starts no new wait for an offline attempt after a lost answer", async ({ page, appLocale, context }) => {
  await page.clock.install();
  // A board poll would reset the fit, which enables the button for a moment during the wait.
  await page.addInitScript(quietStream);
  await openBoard(page, failed, () => pendingCard);
  if (appLocale !== "en-US") await chooseLocale(page, appLocale);
  await page.route(evaluateUrl, (route) => route.abort("connectionreset"));
  await followFit(page, () => failed);
  await page.getByTestId(`application-open-${ids.application}`).click();
  const button = page.getByTestId("application-fit-evaluate");
  const alert = page.getByTestId("application-fit-evaluate-error");
  const unconfirmed = translate(appLocale, "jobs.matching.breakdown.evaluateUnconfirmed");
  await button.click();
  await expect(alert).toHaveText(unconfirmed);
  await expect(button).toBeDisabled();
  await runClockUntil(page, () => button.isEnabled());
  await expect(button).toBeEnabled();

  await context.setOffline(true);
  await button.click();
  // Runs the timers that deliver the attempt's end.
  await page.clock.runFor(1_000);
  await expect(button).toBeEnabled();
  await expect(alert).toHaveText(unconfirmed);
});

scenario("ends the wait when a new scoring repeats the result", async ({ page }) => {
  await page.addInitScript(quietStream);
  await openBoard(page);
  await page.route(evaluateUrl, (route) => route.fulfill({ status: 202, json: {} }));
  let done = false;
  await followFit(page, () => (done ? { ...evaluation, evaluated_at: "2027-01-02T03:04:05Z" } : evaluation));
  let boardReads = 0;
  page.on("request", (request) => {
    if (new URL(request.url()).pathname.endsWith("/pipeline")) boardReads += 1;
  });
  await page.getByTestId(`application-open-${ids.application}`).click();
  await expect(page.getByTestId("application-fit-score")).toBeVisible();
  const reread = page.waitForResponse((response) => new URL(response.url()).pathname.endsWith("/pipeline"));
  await page.getByTestId("application-fit-evaluate").click();
  await reread;
  await expect(page.getByTestId("application-fit-requested")).toBeVisible();
  const before = boardReads;

  done = true;
  await expect(page.getByTestId("application-fit-requested")).toHaveCount(0, { timeout: 15_000 });
  await expect(page.getByTestId("application-fit-evaluate")).toBeEnabled();
  expect(boardReads).toBe(before);
});

scenario("says why a new scoring was not requested", async ({ page, appLocale, context }) => {
  await openBoard(page);
  if (appLocale !== "en-US") await chooseLocale(page, appLocale);
  let sent = 0;
  await page.route(evaluateUrl, (route) => {
    sent += 1;
    const [status, type] = sent === 1 ? [403, "forbidden"] : [409, "consent-required"];
    return route.fulfill({
      status,
      contentType: "application/problem+json",
      json: { type: `urn:talvoro:problem:${type}`, title: type, status },
    });
  });
  await page.getByTestId(`application-open-${ids.application}`).click();
  const button = page.getByTestId("application-fit-evaluate");
  const alert = page.getByTestId("application-fit-evaluate-error");
  await button.click();
  await expect(alert).toHaveText(translate(appLocale, "jobs.matching.breakdown.evaluateFailed"));
  await button.click();
  await expect(alert).toHaveText(translate(appLocale, "jobs.matching.breakdown.consentRequired"));
  await context.setOffline(true);
  await button.click();
  await expect(alert).toHaveText(translate(appLocale, "jobs.matching.breakdown.evaluateFailed"));
  expect(sent).toBe(2);
});
