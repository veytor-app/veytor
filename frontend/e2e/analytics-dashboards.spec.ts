import type { Locator, Page, Request, TestInfo } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { analyticsAccountFor } from "./support/accounts";
import { test as base, expect } from "./support/app-test";
import { animationsFinished, expectLocalizedStrings, findContrastFailures } from "./support/audits";
import { batchIntersections, heldIntersections } from "./support/batched-intersections";
import { holdRequest } from "./support/held-request";
import { openJob } from "./support/pipeline-job";
import { seedHistory, seedSources } from "./support/pipeline-seed";
import { OwnerApi, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";
import { writeFile } from "node:fs/promises";

type Schema = components["schemas"];

const test = base.extend({
  // biome-ignore lint/correctness/noEmptyPattern: Playwright reads a fixture's dependencies from this pattern; it has none.
  account: async ({}, use, info) => {
    await use(analyticsAccountFor(info.project.name));
  },
});

// West of UTC, so a date shown in local time would be the day before.
test.use({ timezoneId: "America/Sao_Paulo" });

const WIDTHS = [1440, 1280, 1024, 768, 390];

async function settledAnalyticsLink(page: Page) {
  const link = page.getByTestId("nav-analytics");
  await expect(link).toHaveAttribute("aria-current", "page");
  await link.evaluate(async (element) => {
    await document.fonts.ready;
    let previous = "";
    for (;;) {
      await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
      const bounds = [element, ...element.children].map((part) => part.getBoundingClientRect());
      const layout = JSON.stringify(bounds);
      // The subtree includes the moving ::before and ::after. A resize can start
      // their animations a frame after the viewport change.
      const moving = element
        .getAnimations({ subtree: true })
        .some((animation) => animation.playState === "running" || animation.pending);
      if (!moving && layout === previous) return;
      previous = moving ? "" : layout;
    }
  });
}

async function recordNavigation(page: Page, info: TestInfo) {
  await expect(page.getByTestId("nav-overview")).toHaveAttribute("aria-current", "page");
  await animationsFinished(page);
  const link = page.getByTestId("nav-analytics");
  await expect(link).toBeVisible();
  expect(await page.evaluate(() => matchMedia("(prefers-reduced-motion: no-preference)").matches)).toBe(true);

  // Keep the ordinary video and collect lossless frames for pixel sampling.
  const session = await page.context().newCDPSession(page);
  const frames: { timestamp: number; data: string }[] = [];
  session.on("Page.screencastFrame", ({ data, metadata, sessionId }) => {
    if (metadata.timestamp !== undefined) frames.push({ timestamp: metadata.timestamp, data });
    void session.send("Page.screencastFrameAck", { sessionId }).catch(() => undefined);
  });
  try {
    await session.send("Page.startScreencast", { format: "png", everyNthFrame: 1 });
    await link.click();
    await settledAnalyticsLink(page);
    await session.send("Page.stopScreencast");
  } finally {
    await session.detach();
  }
  const firstFrame = frames[0];
  if (!firstFrame) {
    throw new Error("No frames captured during navigation to Analytics");
  }
  const start = firstFrame.timestamp;
  for (const [index, frame] of frames.entries()) {
    const elapsed = Math.round((frame.timestamp - start) * 1000);
    await writeFile(info.outputPath(`analytics-nav-${index}-${elapsed}ms.png`), Buffer.from(frame.data, "base64"));
  }
  expect(await findContrastFailures(page, '[data-testid="nav-analytics"]')).toEqual([]);
  await page.screenshot({ path: info.outputPath("analytics-nav-settled.png") });
}

async function expectText(page: Page, expected: Record<string, string>) {
  for (const [testId, text] of Object.entries(expected)) {
    await expect(page.getByTestId(testId), testId).toHaveText(text);
  }
}

/**
 * Every next page of an open list that loads by itself carries the background mark; only the one
 * the button asks for does not. The list is made up here: pages of one row, or of enough rows to hide the list's end.
 */
async function expectDrilldownMarks(page: Page, opener: Locator) {
  const url = /\/v1\/analytics\/drilldown/;
  const list = { rows: 1, more: false, total: 1 };
  let reads: [string, string | undefined][] = [];
  let held: Promise<void> | undefined;
  await page.route(url, async (route) => {
    const request = new URL(route.request().url());
    const cursor = request.searchParams.get("cursor");
    reads.push([cursor ? "next" : "first", route.request().headers()["x-veytor-background"]]);
    const answer = { ...list };
    await held;
    request.searchParams.delete("cursor");
    const response = await route.fetch({ url: request.toString() });
    const body: Schema["AnalyticsDrilldown"] = await response.json();
    const [row] = body.items;
    const items = Array.from({ length: cursor ? 1 : answer.rows }, (_, index) => ({
      ...row,
      application_id: `0190f5a0-0000-7000-8000-${String((cursor ? 1000 : 0) + index).padStart(12, "0")}`,
    }));
    const next_cursor = !cursor && answer.more ? "second" : null;
    await route.fulfill({ response, json: { ...body, total: answer.total, items, next_cursor } });
  });
  const total = page.getByTestId("analytics-drilldown-total");
  const close = page.getByTestId("analytics-drilldown-close");
  const more = page.getByTestId("analytics-drilldown-more");
  const scrollToEnd = () =>
    page.getByTestId("analytics-drilldown-list").evaluate((element) => element.scrollTo(0, element.scrollHeight));
  const readAgain = async () => {
    list.total += 1;
    await page.clock.runFor(61_000);
    await expect(total).toHaveText(String(list.total));
  };

  // A short list is opened: the next page loads by itself after the person's read.
  list.more = true;
  await opener.click();
  await expect
    .poll(() => reads)
    .toEqual([
      ["first", undefined],
      ["next", "1"],
    ]);
  await close.click();

  // The list grows while its end is in view: the next page follows the background read.
  list.more = false;
  reads = [];
  await opener.click();
  await expect(total).toHaveText("1");
  list.more = true;
  await readAgain();
  await expect
    .poll(() => reads)
    .toEqual([
      ["first", undefined],
      ["first", "1"],
      ["next", "1"],
    ]);
  await close.click();

  // The reader scrolls to the end of a long list after a background read: that page loads by itself.
  list.rows = 40;
  await opener.click();
  await expect(more).toBeVisible();
  await readAgain();
  reads = [];
  await scrollToEnd();
  await expect.poll(() => reads).toEqual([["next", "1"]]);
  await close.click();

  // "Out of view" and "in view" arrive in one report: the newest one counts.
  await page.evaluate(batchIntersections);
  const heldBefore = await page.evaluate(heldIntersections);
  await opener.click();
  await expect(more).toBeVisible();
  await expect.poll(() => page.evaluate(heldIntersections)).toBeGreaterThan(heldBefore);
  reads = [];
  await scrollToEnd();
  await expect.poll(() => reads).toEqual([["next", "1"]]);
  await close.click();

  // A repeated read leaves "Load more" enabled and focused, and a click meanwhile is ignored.
  await opener.click();
  await expect(more).toBeVisible();
  await more.evaluate((button) => button.focus({ preventScroll: true }));
  let release = () => {};
  held = new Promise<void>((resolve) => {
    release = resolve;
  });
  reads = [];
  list.total += 1;
  await page.clock.runFor(61_000);
  await expect.poll(() => reads).toEqual([["first", "1"]]);
  await expect(more).toBeEnabled();
  await expect(more).toBeFocused();
  await more.press("Enter");
  held = undefined;
  release();
  await expect(total).toHaveText(String(list.total));
  expect(reads).toEqual([["first", "1"]]);
  // The click after it asks for the page, without the mark. The keyboard does not scroll the
  // button into view, which would load the page by itself first.
  reads = [];
  await page.keyboard.press("Enter");
  await expect.poll(() => reads).toEqual([["next", undefined]]);
  await close.click();
  await page.unroute(url);
}

test("dashboards show the exact numbers of a known history, list the applications behind a bar, and refresh", async ({
  app,
  page,
  account,
  appLocale,
  appTheme,
}, info) => {
  test.setTimeout(240_000);
  const origin = app.monitor.appOrigin;
  const headers = { Origin: origin };
  const percent = (value: string) => `${appLocale === "pt-BR" ? value.replace(".", ",") : value}%`;
  const owner = await OwnerApi.signIn(origin, account);
  try {
    // Two jobs, six applications from three sources, their moves, one hire, and one rejection.
    const unit = await owner.createUnit("Analytics unit");
    const recruiter = await owner.createUser("analytics-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const approver = await owner.createUser("analytics-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const first = await openJob(app, unit, recruiter, approver);
    const second = await openJob(app, unit, recruiter, approver);
    const unitUrl = first.url.slice(0, first.url.indexOf("/jobs/"));

    const history = [
      { key: "ada", job: first, source: "staff", moves: ["interview"] },
      { key: "bia", job: first, source: "career_site", moves: ["screening"] },
      { key: "caio", job: first, source: "referral", moves: ["interview", "offer", "hired"] },
      { key: "dora", job: first, source: "referral", moves: ["rejected"] },
      { key: "enzo", job: second, source: "job_board", sourceDetail: "indeed", moves: ["interview"] },
      { key: "flor", job: second, source: "job_board", moves: [] },
    ] as const;
    const ids: Record<string, string> = {};
    const revisions: Record<string, number> = {};
    const candidates: Record<string, string> = {};
    const move = async (job: typeof first, id: string, from: string, to: string, revision: number) => {
      const moved = await page.request.post(`${unitUrl}/applications/${id}/move-stage`, {
        headers,
        data: {
          from_stage_id: job.stage(from as Schema["PipelineStageDefaultKey"]),
          to_stage_id: job.stage(to as Schema["PipelineStageDefaultKey"]),
          expected_revision: revision,
        } satisfies Schema["MovePipelineApplication"],
      });
      expect(moved.status(), `move to ${to}`).toBe(200);
      return ((await moved.json()) as Schema["PipelineApplication"]).revision;
    };
    for (const person of history) {
      const candidate = await owner.createCandidate(unit, {
        fullName: `${person.key} Example`,
        email: uniqueEmail(account, `analytics-${person.key}`),
        locale: appLocale,
      });
      const added = await page.request.post(`${person.job.url}/applications`, {
        headers,
        data: { candidate_id: candidate },
      });
      expect(added.status(), `add ${person.key}`).toBe(201);
      candidates[person.key] = candidate;
      let { id, revision }: Schema["PipelineApplication"] = await added.json();
      ids[person.key] = id;
      let from = "applied";
      for (const to of person.moves) {
        revision = await move(person.job, id, from, to, revision);
        from = to;
      }
      revisions[person.key] = revision;
    }
    const organization = await owner.organizationId();
    seedSources(
      organization,
      history.map((person) => ({
        id: ids[person.key] ?? "",
        source: person.source,
        sourceDetail: "sourceDetail" in person ? person.sourceDetail : undefined,
      })),
    );
    // Four offers: accepted, declined, sent and expired, and a draft. Three interviews, one of them
    // cancelled, and one link that expired unused. Six scorecard requests, three of them answered.
    const offers = { caio: randomUUID(), dora: randomUUID(), bia: randomUUID(), flor: randomUUID() };
    const id = (key: string) => ids[key] ?? "";
    const interviewIn = (job: typeof first) => job.stage("interview");
    seedHistory(organization, recruiter.id, {
      offers: [
        { id: offers.caio, application: id("caio"), status: "accepted", approvalHours: 6, answerDays: 1 },
        { id: offers.dora, application: id("dora"), status: "declined", approvalHours: 12, answerDays: 3 },
        { id: offers.bia, application: id("bia"), status: "sent_to_candidate", approvalHours: 24 },
        { id: offers.flor, application: id("flor"), status: "draft" },
      ],
      interviews: [
        {
          application: id("bia"),
          stage: interviewIn(first),
          outcome: "held",
          daysAgo: 5,
          hoursToBook: 2,
          linkExpired: true,
        },
        { application: id("caio"), stage: interviewIn(first), outcome: "held", daysAgo: 4, hoursToBook: 4 },
        { application: id("dora"), stage: interviewIn(first), outcome: "cancelled", daysAgo: 3, hoursToBook: 6 },
        { application: id("flor"), stage: interviewIn(second), outcome: "expired", daysAgo: 3 },
      ],
      feedback: [
        ["caio", first, recruiter, 144, 10],
        ["caio", first, approver, 144, 100],
        ["bia", first, recruiter, 96, 20],
        ["dora", first, recruiter, 120],
        ["dora", first, approver, 1],
        ["flor", second, recruiter, 72],
      ].map((row) => {
        const [key, job, who, hoursAgo, hoursToSubmit] = row as [
          string,
          typeof first,
          typeof recruiter,
          number,
          number?,
        ];
        return { application: id(key), stage: interviewIn(job), interviewer: who.id, hoursAgo, hoursToSubmit };
      }),
    });

    await app.signIn();
    if (appTheme === "light") {
      await page.setViewportSize({ width: 1280, height: 720 });
      await app.open("/");
      await recordNavigation(page, info);
    }
    await page.clock.install();
    await app.open("/analytics");

    // Executive: screening was reached by four (an interview counts for it), interview by three.
    await expectText(page, {
      "analytics-value-open_jobs": "2",
      "analytics-value-applications_received": "6",
      "analytics-value-hires": "1",
      "analytics-reached-applied": "6",
      "analytics-reached-screening": "4",
      "analytics-reached-interview": "3",
      "analytics-reached-offer": "1",
      "analytics-reached-hired": "1",
      "analytics-rate-applied": percent("66.67"),
      "analytics-rate-screening": percent("75.00"),
      "analytics-rate-interview": percent("33.33"),
      "analytics-rate-offer": percent("100.00"),
      // One accepted, one declined, one expired.
      "analytics-value-offer_acceptance_rate": percent("33.33"),
    });
    await expect(page.getByTestId("analytics-updated")).toBeVisible();
    await expectLocalizedStrings(page, appLocale);

    // The only hire came the day of the application. It filled no opening, so time to fill has no number.
    await expectText(page, {
      "analytics-median-time_to_hire": appLocale === "pt-BR" ? "0,00 dia" : "0.00 days",
      "analytics-mean-time_to_hire": appLocale === "pt-BR" ? "0,00 dia" : "0.00 days",
      "analytics-count-time_to_hire": "1",
      "analytics-count-time_to_fill": "0",
    });
    const timeToFill = page.getByTestId("analytics-widget-time_to_fill");
    await expect(page.getByTestId("analytics-median-time_to_fill")).toContainText("—");
    await expect(page.getByTestId("analytics-mean-time_to_fill")).toContainText("—");
    await expect(timeToFill.getByText(app.t("analytics.noValue"), { exact: true }).last()).toBeVisible();
    for (const [series, total] of [
      ["applications_per_week", "6"],
      ["hires_per_week", "1"],
    ] as const) {
      await page.getByTestId(`analytics-view-${series}`).click();
      await expect(page.getByTestId(`analytics-point-${series}`).last()).toHaveText(total);
      await page.getByTestId(`analytics-view-${series}`).click();
    }

    // The funnel's drill-down lists exactly the applications of the bar, by keyboard.
    const interview = page.getByTestId("analytics-bar-interview");
    const rows = page.getByTestId(/^analytics-application-/);
    const listed = async (keys: string[]) => {
      await expect(page.getByTestId("analytics-drilldown-total")).toHaveText(String(keys.length));
      await expect(rows).toHaveCount(keys.length);
      for (const key of keys) {
        await expect(page.getByTestId(`analytics-application-${ids[key]}`)).toBeVisible();
      }
    };
    await interview.focus();
    await page.keyboard.press("Enter");
    await listed(["ada", "caio", "enzo"]);
    const storedUnits = () => page.evaluate(() => Object.values({ ...localStorage }));
    expect(await storedUnits()).not.toContain(unit);
    const tab = page.context().waitForEvent("page");
    await page.getByTestId(`analytics-open-${ids.ada}`).click({ button: "middle" });
    await (await tab).close();
    expect(await storedUnits()).toContain(unit);
    await animationsFinished(page);
    expect(await findContrastFailures(page), `drill-down contrast in ${appTheme}`).toEqual([]);
    await page.screenshot({ path: info.outputPath("analytics-drilldown.png") });
    await page.getByTestId("analytics-measure-did_not_move_on").click();
    await listed(["ada", "enzo"]);
    await page.getByTestId("analytics-measure-moved_on").click();
    await listed(["caio"]);
    await page.keyboard.press("Escape");
    await expect(page.getByTestId("analytics-drilldown")).toBeHidden();
    await expect(interview).toBeFocused();

    // A chart's table view holds the same values.
    await page.getByTestId("analytics-view-funnel").click();
    await expect(page.getByTestId("analytics-cell-funnel-interview")).toHaveText("3");
    await page.getByTestId("analytics-view-funnel").click();

    // A new move appears without a reload, at the next 60-second refresh.
    await move(second, ids.flor ?? "", "applied", "interview", revisions.flor ?? 0);
    await page.clock.runFor(61_000);
    await expect(page.getByTestId("analytics-reached-interview")).toHaveText("4");

    // A list whose total differs from its tile reads the dashboard again, once and marked.
    const executive = /\/v1\/analytics\/dashboards\/executive/;
    const drilled = /\/v1\/analytics\/drilldown/;
    const reads: (string | undefined)[] = [];
    const countRead = (request: Request) => {
      if (executive.test(request.url())) reads.push(request.headers()["x-veytor-background"]);
    };
    const reached = page.getByTestId("analytics-reached-interview");
    const listTotal = page.getByTestId("analytics-drilldown-total");
    const closeList = page.getByTestId("analytics-drilldown-close");

    // The next refresh shows an old number on the tile.
    await page.route(executive, async (route) => {
      const response = await route.fetch();
      const body: Schema["AnalyticsDashboard"] = await response.json();
      const widgets = body.widgets.map((widget) =>
        widget.kind === "funnel"
          ? { ...widget, bars: widget.bars.map((bar) => (bar.key === "interview" ? { ...bar, reached: 9 } : bar)) }
          : widget,
      );
      await route.fulfill({ response, json: { ...body, widgets } });
    });
    await page.clock.runFor(61_000);
    await expect(reached).toHaveText("9");
    await page.unroute(executive);
    page.on("request", countRead);
    await interview.click();
    await expect(listTotal).toHaveText("4");
    await expect(reached).toHaveText("4");
    await closeList.click();
    expect(reads).toEqual(["1"]);

    // A total that equals its tile reads nothing.
    reads.length = 0;
    await interview.click();
    await expect(listTotal).toHaveText("4");
    await closeList.click();
    expect(reads).toEqual([]);

    // A difference that stays is read once, not in a loop.
    await page.route(drilled, async (route) => {
      const response = await route.fetch();
      const body: Schema["AnalyticsDrilldown"] = await response.json();
      await route.fulfill({ response, json: { ...body, total: 99 } });
    });
    const again = page.waitForResponse(executive);
    await interview.click();
    await expect(listTotal).toHaveText("99");
    await (await again).finished();
    await closeList.click();
    expect(reads).toEqual(["1"]);
    page.off("request", countRead);
    await page.unroute(drilled);

    // A refresh that fails keeps the last numbers and says that they are not current.
    app.monitor.expectErrorResponse({ url: executive, status: 503 });
    await page.route(executive, (route) => route.fulfill({ status: 503 }));
    await expect(async () => {
      await page.clock.runFor(61_000);
      await expect(page.getByTestId("analytics-stale")).toBeVisible({ timeout: 1_000 });
    }).toPass();
    await expect(page.getByTestId("analytics-reached-interview")).toHaveText("4");
    await page.unroute(executive);
    await page.getByTestId("analytics-stale-retry").click();
    await expect(page.getByTestId("analytics-stale")).toBeHidden();

    const inspect = async (name: string) => {
      await page.evaluate(() => window.scrollTo(0, 0));
      for (const width of WIDTHS) {
        await page.setViewportSize({ width, height: width === 1280 ? 720 : 900 });
        await animationsFinished(page);
        if (name === "offers" && width === 1280) await settledAnalyticsLink(page);
        await expect(page.locator('[data-testid^="analytics-tab-"][aria-current="page"]')).toBeInViewport({ ratio: 1 });
        expect(await findContrastFailures(page), `${name} contrast at ${width} in ${appTheme}`).toEqual([]);
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
        await page.screenshot({
          path: info.outputPath(`analytics-${name}-${width}.png`),
          fullPage: true,
          animations: name === "offers" && width === 1280 ? "disabled" : "allow",
        });
      }
      await page.setViewportSize({ width: 1280, height: 900 });
    };
    await inspect("executive");

    // Jobs and funnel: the table, then one job's own funnel.
    await page.getByTestId("analytics-tab-jobs_funnel").click();
    await expectText(page, {
      [`analytics-value-jobs-${first.id}-applications`]: "4",
      [`analytics-value-jobs-${first.id}-hires`]: "1",
      [`analytics-value-jobs-${first.id}-passthrough_to_interview`]: percent("50.00"),
      [`analytics-value-jobs-${second.id}-applications`]: "2",
      [`analytics-value-jobs-${second.id}-hires`]: "0",
      [`analytics-value-jobs-${second.id}-passthrough_to_interview`]: percent("100.00"),
    });
    // A filter change keeps the focus on the control that made it.
    await page.getByTestId(`analytics-job-${second.id}`).focus();
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL(new RegExp(`job=${second.id}`));
    await expect(page.getByTestId("analytics-reached-applied")).toHaveText("2");
    await expect(page.getByTestId("analytics-reached-interview")).toHaveText("2");
    await expect(page.getByTestId(`analytics-job-${second.id}`)).toBeFocused();
    const jobFilter = page.getByTestId("analytics-job-filter");
    await jobFilter.focus();
    await page.keyboard.press("Enter");
    await expect(page.getByTestId("analytics-job-option-all")).toBeVisible();
    await page.keyboard.press("Home");
    await expect(page.getByTestId("analytics-job-option-all")).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(page.getByTestId("analytics-reached-applied")).toHaveText("6");
    await expect(jobFilter).toBeFocused();
    await page.screenshot({ path: info.outputPath("analytics-jobs.png"), fullPage: true });

    // A selected job that the table does not list is still named by the filter.
    const jobsFunnel = /\/v1\/analytics\/dashboards\/jobs_funnel/;
    await page.route(jobsFunnel, async (route) => {
      const response = await route.fetch();
      const body: Schema["AnalyticsDashboard"] = await response.json();
      const widgets = body.widgets.map((widget) =>
        widget.kind === "breakdown" && widget.key === "jobs"
          ? { ...widget, rows: widget.rows.filter((row) => row.key !== second.id) }
          : widget,
      );
      await route.fulfill({ response, json: { ...body, widgets } });
    });
    await app.open(`/analytics?tab=jobs_funnel&job=${second.id}`);
    await expect(jobFilter).toHaveText(app.t("analytics.unlistedJob"));
    await page.unroute(jobsFunnel);
    await app.open("/analytics?tab=jobs_funnel");

    await page.getByTestId("analytics-tab-sourcing").click();
    await expectText(page, {
      "analytics-value-sources-staff-applications": "1",
      "analytics-value-sources-staff-reached_interview": "1",
      "analytics-value-sources-staff-hires": "0",
      "analytics-value-sources-staff-conversion_rate": percent("0.00"),
      "analytics-value-sources-career_site-applications": "1",
      "analytics-value-sources-career_site-reached_interview": "0",
      "analytics-value-sources-job_board-applications": "2",
      "analytics-value-job_boards-indeed-applications": "1",
      "analytics-value-job_boards-indeed-reached_interview": "1",
      "analytics-value-job_boards-indeed-hires": "0",
      "analytics-value-job_boards-indeed-conversion_rate": percent("0.00"),
      "analytics-value-job_boards-indeed-share_of_hires": percent("0.00"),
      "analytics-value-job_boards-(unknown)-applications": "1",
      "analytics-value-job_boards-(unknown)-reached_interview": "1",
      "analytics-value-job_boards-(unknown)-hires": "0",
      "analytics-value-job_boards-(unknown)-conversion_rate": percent("0.00"),
      "analytics-value-job_boards-(unknown)-share_of_hires": percent("0.00"),
      "analytics-value-sources-referral-applications": "2",
      "analytics-value-sources-referral-hires": "1",
      "analytics-value-sources-referral-conversion_rate": percent("50.00"),
      "analytics-value-sources-referral-share_of_hires": percent("100.00"),
    });
    await page.getByTestId("analytics-view-hires_by_source").click();
    await expectText(page, {
      "analytics-value-hires_by_source-staff-hires": "0",
      "analytics-value-hires_by_source-career_site-hires": "0",
      "analytics-value-hires_by_source-referral-hires": "1",
    });

    // The list is cut in two pages here, so the second one loads as the reader reaches the end.
    const drilldown = /\/v1\/analytics\/drilldown/;
    const cursors: (string | null)[] = [];
    await page.route(drilldown, async (route) => {
      const url = new URL(route.request().url());
      const cursor = url.searchParams.get("cursor");
      cursors.push(cursor);
      url.searchParams.delete("cursor");
      const response = await route.fetch({ url: url.toString() });
      const body: Schema["AnalyticsDrilldown"] = await response.json();
      const page = cursor ? body.items.slice(1) : body.items.slice(0, 1);
      const items = page.map((item) => ({ ...item, event_at: "2026-01-15T00:30:00Z" }));
      await route.fulfill({ response, json: { ...body, items, next_cursor: cursor ? null : "second" } });
    });
    const referrals = page.getByTestId("analytics-cell-sources-referral-applications");
    await referrals.click();
    await listed(["caio", "dora"]);
    expect(cursors).toEqual([null, "second"]);
    // A row shows the UTC day, as the period does.
    await expect(page.getByTestId(`analytics-application-${ids.caio}`).locator("time")).toContainText("15");
    await page.getByTestId("analytics-drilldown-close").click();
    await page.unroute(drilldown);

    // A list that cannot be read says so, and the retry reads it from the start.
    app.monitor.expectErrorResponse({ url: drilldown, status: 503 });
    await page.route(drilldown, (route) => route.fulfill({ status: 503 }));
    await referrals.click();
    await expect(async () => {
      await page.clock.runFor(10_000);
      await expect(page.getByTestId("analytics-drilldown-error")).toBeVisible({ timeout: 1_000 });
    }).toPass();
    await page.unroute(drilldown);
    const reread = page.waitForRequest((request) => drilldown.test(request.url()));
    await page.getByTestId("analytics-drilldown-error-retry").click();
    expect(new URL((await reread).url()).searchParams.get("cursor")).toBeNull();
    await expect(page.getByTestId("analytics-drilldown-error")).toBeHidden();
    await listed(["caio", "dora"]);
    await page.getByTestId("analytics-drilldown-close").click();
    await expectDrilldownMarks(page, referrals);
    await inspect("sourcing");

    // A list that is refused closes, while its dashboard still answers.
    await referrals.click();
    await listed(["caio", "dora"]);
    app.monitor.expectErrorResponse({ url: drilldown, status: 403 });
    await page.route(drilldown, (route) => route.fulfill({ status: 403 }));
    await expect(async () => {
      await page.clock.runFor(61_000);
      await expect(page.getByTestId("analytics-drilldown")).toBeHidden({ timeout: 1_000 });
    }).toPass();
    await expect(referrals).toBeVisible();
    await page.unroute(drilldown);

    // The job board rows list their own applications; a board nobody named is translated.
    await expect(page.getByTestId("analytics-row-job_boards-(unknown)")).toContainText(app.t("analytics.unknownBoard"));
    for (const [board, key] of [
      ["indeed", "enzo"],
      ["(unknown)", "flor"],
    ] as const) {
      await page.getByTestId(`analytics-cell-job_boards-${board}-applications`).click();
      await listed([key]);
      await page.getByTestId("analytics-drilldown-close").click();
    }

    // Interviews & SLA: booked 2, 4, and 6 hours after the link; feedback after 10, 20, and 100 hours.
    const number = (value: string) => (appLocale === "pt-BR" ? value.replace(".", ",") : value);
    const durations = async (expected: Record<string, [string, string, string]>) => {
      for (const [key, [median, mean, count]] of Object.entries(expected)) {
        await expect(page.getByTestId(`analytics-median-${key}`), key).toContainText(number(median));
        await expect(page.getByTestId(`analytics-mean-${key}`), key).toContainText(number(mean));
        await expect(page.getByTestId(`analytics-count-${key}`), key).toHaveText(count);
      }
    };
    await page.getByTestId("analytics-tab-interviews").click();
    await expectText(page, {
      "analytics-value-interviews_booked": "3",
      "analytics-value-interviews_held": "2",
      "analytics-value-interviews_cancelled-staff-interviews": "1",
      "analytics-value-links_expired_rate": percent("50.00"),
      "analytics-value-feedback_requested": "6",
      "analytics-value-feedback_within_sla_rate": percent("66.67"),
      "analytics-value-feedback_overdue": "2",
      [`analytics-value-feedback_by_job-${first.id}-requested`]: "5",
      [`analytics-value-feedback_by_job-${first.id}-submitted`]: "3",
      [`analytics-value-feedback_by_job-${first.id}-within_sla_rate`]: percent("66.67"),
      [`analytics-value-feedback_by_job-${first.id}-overdue`]: "1",
      [`analytics-value-feedback_by_job-${second.id}-requested`]: "1",
      [`analytics-value-feedback_by_job-${second.id}-submitted`]: "0",
      [`analytics-value-feedback_by_job-${second.id}-overdue`]: "1",
    });
    const secondJobRate = page.getByTestId(`analytics-value-feedback_by_job-${second.id}-within_sla_rate`);
    await expect(secondJobRate).toContainText("—");
    await expect(secondJobRate.getByTestId("analytics-no-value")).toHaveAttribute("title", app.t("analytics.noValue"));
    await durations({ link_to_booking: ["4.00", "4.00", "3"], feedback_latency: ["20.00", "43.33", "3"] });
    await expectLocalizedStrings(page, appLocale);
    await inspect("interviews");

    // The SLA lives in the URL, and only this dashboard is asked with it.
    await page.getByTestId("analytics-sla").fill("500");
    await page.getByTestId("analytics-sla-apply").click();
    await expect(page.getByTestId("analytics-sla-error")).toBeVisible();
    await page.getByTestId("analytics-sla").fill("12");
    await page.getByTestId("analytics-sla-apply").click();
    await expect(page).toHaveURL(/feedback_sla_hours=12/);
    await expect(page.getByTestId("analytics-value-feedback_within_sla_rate")).toHaveText(percent("33.33"));

    // Offers: the funnel's lists are of offers, so their rows carry the offer's ID.
    const offersRead = page.waitForRequest((request) => request.url().includes("/v1/analytics/dashboards/offers"));
    await page.getByTestId("analytics-tab-offers").click();
    expect(new URL((await offersRead).url()).searchParams.has("feedback_sla_hours")).toBe(false);
    await expectText(page, {
      "analytics-value-offer_acceptance_rate": percent("33.33"),
      "analytics-reached-created": "4",
      "analytics-reached-approved": "3",
      "analytics-reached-sent": "3",
      "analytics-reached-accepted": "1",
      "analytics-rate-created": percent("75.00"),
      "analytics-rate-approved": percent("100.00"),
      "analytics-rate-sent": percent("33.33"),
      "analytics-value-offer_outcomes-accepted-offers": "1",
      "analytics-value-offer_outcomes-declined-offers": "1",
      "analytics-value-offer_outcomes-expired-offers": "1",
      "analytics-value-offer_outcomes-withdrawn-offers": "0",
      "analytics-value-decline_reasons-compensation-offers": "1",
    });
    await durations({ approval_time: ["12.00", "14.00", "3"], time_to_answer: ["2.00", "2.00", "2"] });
    await expectLocalizedStrings(page, appLocale);
    const offerRows = async (keys: (keyof typeof offers)[]) => {
      await expect(page.getByTestId("analytics-drilldown-total")).toHaveText(String(keys.length));
      await expect(rows).toHaveCount(keys.length);
      for (const key of keys) await expect(page.getByTestId(`analytics-application-${offers[key]}`)).toBeVisible();
    };
    await page.getByTestId("analytics-bar-sent").click();
    await offerRows(["caio", "dora", "bia"]);
    await page.getByTestId("analytics-measure-did_not_move_on").click();
    await offerRows(["dora", "bia"]);
    await page.getByTestId("analytics-measure-moved_on").click();
    await offerRows(["caio"]);
    await page.screenshot({ path: info.outputPath("analytics-offer-drilldown.png") });
    await page.getByTestId("analytics-drilldown-close").click();
    await expect(page.getByTestId("analytics-drilldown-close")).toBeHidden();
    await inspect("offers");

    await page.getByTestId("analytics-tab-talent_privacy").click();
    await expectText(page, {
      "analytics-value-talent_pool_size": "0",
      "analytics-value-legal_holds": "0",
      "analytics-value-anonymized": "0",
      "analytics-value-retention_backlog": "0",
      "analytics-value-object_deletion_backlog": "0",
      "analytics-value-consents-ai_scoring-active": "0",
      "analytics-value-privacy_requests-erasure-open": "0",
    });
    await expect(page.getByTestId("analytics-units")).toHaveCount(0);
    // No request was completed, so the on-time rate has no number.
    const onTime = page.getByTestId("analytics-value-privacy_requests-erasure-on_time_rate");
    await expect(onTime).toContainText("—");
    await expect(onTime.getByTestId("analytics-no-value")).toHaveAttribute("title", app.t("analytics.noValue"));
    await animationsFinished(page);
    expect(await findContrastFailures(page), `privacy contrast in ${appTheme}`).toEqual([]);
    await page.screenshot({ path: info.outputPath("analytics-privacy.png"), fullPage: true });

    // A backlog that is not zero is warned about. A test cannot age the data, so the answer is changed.
    const privacy = /\/v1\/analytics\/dashboards\/talent_privacy/;
    const backlogs = ["retention_backlog", "object_deletion_backlog"];
    await page.route(privacy, async (route) => {
      const response = await route.fetch();
      const body: Schema["AnalyticsDashboard"] = await response.json();
      const widgets = body.widgets.map((widget) => (backlogs.includes(widget.key) ? { ...widget, value: 2 } : widget));
      await route.fulfill({ response, json: { ...body, widgets } });
    });
    await expect(async () => {
      await page.clock.runFor(61_000);
      await expect(page.getByTestId("analytics-warning-retention_backlog")).toBeVisible({ timeout: 1_000 });
    }).toPass();
    await expect(page.getByTestId("analytics-warning-object_deletion_backlog")).toHaveText(
      app.t("analytics.backlogWarning"),
    );
    await page.unroute(privacy);

    // After a refusal, a filter change brings none of the old numbers back while it loads.
    const dashboards = /\/v1\/analytics\/dashboards\//;
    app.monitor.expectErrorResponse({ url: dashboards, status: 403 });
    await page.route(dashboards, (route) => route.fulfill({ status: 403 }));
    await expect(async () => {
      await page.clock.runFor(61_000);
      await expect(page.getByTestId("forbidden-page")).toBeVisible({ timeout: 1_000 });
    }).toPass();
    await page.unroute(dashboards);
    let release = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    await page.route(dashboards, async (route) => {
      await held;
      await route.continue();
    });
    await page.getByTestId("analytics-period-365").click();
    await expect(page.getByTestId("analytics-loading")).toBeVisible();
    await expect(page.getByTestId("analytics-value-talent_pool_size")).toHaveCount(0);
    release();
    await expect(page.getByTestId("analytics-value-talent_pool_size")).toHaveText("0");
    await page.unroute(dashboards);

    // The period lives in the URL, and a range over 366 days is refused before any request.
    await page.getByTestId("analytics-period-30").click();
    await expect(page).toHaveURL(/period=30/);
    await page.getByTestId("analytics-period-custom").click();
    await page.getByTestId("analytics-from").fill("2024-01-01");
    await page.getByTestId("analytics-to").fill("2025-06-01");
    await page.getByTestId("analytics-apply").click();
    await expect(page.getByTestId("analytics-period-error")).toHaveText(app.t("analytics.periodProblem.tooLong"));
    // A range that is applied keeps the focus on the button.
    await page.getByTestId("analytics-from").fill("2025-01-01");
    await page.getByTestId("analytics-apply").focus();
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL(/from=2025-01-01/);
    await expect(page.getByTestId("analytics-updating")).toBeHidden();
    await expect(page.getByTestId("analytics-apply")).toBeFocused();

    // Dates the API would refuse are named before any request.
    for (const [from, to] of [
      ["1999-12-01", "1999-12-31"],
      ["2099-01-01", "2099-01-31"],
    ] as const) {
      await page.getByTestId("analytics-from").fill(from);
      await page.getByTestId("analytics-to").fill(to);
      await page.getByTestId("analytics-apply").click();
      await expect(page.getByTestId("analytics-period-error")).toHaveText(app.t("analytics.periodProblem.outOfRange"));
    }

    // Leaving an applied range by a link, not by a preset button, leaves only the preset selected.
    await page.locator('a[href="/analytics"]').first().click();
    await expect(page.getByTestId("analytics-period-90")).toHaveAttribute("aria-pressed", "true");
    await expect(page.getByTestId("analytics-period-custom")).toHaveAttribute("aria-pressed", "false");
    await expect(page.getByTestId("analytics-from")).toHaveCount(0);

    // An open list is read again, so a candidate erased meanwhile leaves it without a click.
    // Only those repeated reads carry the background mark.
    const marks: (string | undefined)[] = [];
    page.on("request", (request) => {
      if (drilldown.test(request.url())) marks.push(request.headers()["x-veytor-background"]);
    });
    const list = page.getByTestId("analytics-drilldown");
    await interview.click();
    await listed(["ada", "caio", "enzo", "flor"]);
    await expect(list).toContainText("ada Example");
    expect(marks).toEqual([undefined]);
    await owner.eraseCandidate(unit, candidates.ada ?? "");
    await expect(async () => {
      await page.clock.runFor(61_000);
      await expect(list).not.toContainText("ada Example", { timeout: 1_000 });
    }).toPass();
    expect(marks.length).toBeGreaterThan(1);
    expect(marks.slice(1).every((mark) => mark === "1")).toBe(true);

    // A closed list is dropped: reopening it shows no old name while the new read is slow.
    await expect(list).toContainText("enzo Example");
    await page.getByTestId("analytics-drilldown-close").click();
    await owner.eraseCandidate(unit, candidates.enzo ?? "");
    const slow = await holdRequest(page, drilldown, () => true);
    marks.length = 0;
    await interview.click();
    await slow.answered;
    await expect(page.getByTestId("analytics-drilldown-loading")).toBeVisible();
    await expect(rows).toHaveCount(0);
    expect(marks).toEqual([undefined]);
    await slow.release();
    await expect(list).toContainText("flor Example");
    await expect(list).not.toContainText("enzo Example");
    await page.unroute(drilldown);

    // A refused dashboard closes the list for good: it does not come back with the numbers.
    const executiveReads = /\/v1\/analytics\/dashboards\/executive/;
    app.monitor.expectErrorResponse({ url: executiveReads, status: 403 });
    await page.route(executiveReads, (route) => route.fulfill({ status: 403 }));
    await expect(async () => {
      await page.clock.runFor(61_000);
      await expect(page.getByTestId("forbidden-page")).toBeVisible({ timeout: 1_000 });
    }).toPass();
    await page.unroute(executiveReads);
    await expect(async () => {
      await page.clock.runFor(61_000);
      await expect(interview).toBeVisible({ timeout: 1_000 });
    }).toPass();
    await expect(list).toHaveCount(0);

    // Access to the shown tab is lost: the page moves on by itself, and marks that read.
    await app.open("/analytics?tab=talent_privacy");
    await expect(page.getByTestId("analytics-value-talent_pool_size")).toBeVisible();
    await page.route("**/v1/me", async (route) => {
      const response = await route.fetch();
      const me: Schema["Me"] = await response.json();
      const organization = me.permissions.organization.filter((permission) => permission !== "privacy.read");
      await route.fulfill({ response, json: { ...me, permissions: { ...me.permissions, organization } } });
    });
    const movedTo = page.waitForRequest((request) => executiveReads.test(request.url()));
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    expect((await movedTo).headers()["x-veytor-background"]).toBe("1");
    await expect(page.getByTestId("analytics-reached-applied")).toBeVisible();
    // Access comes back: the page returns to the tab in the URL by itself, and marks that read too.
    await page.unroute("**/v1/me");
    const movedBack = page.waitForRequest((request) => privacy.test(request.url()));
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    expect((await movedBack).headers()["x-veytor-background"]).toBe("1");
    await expect(page.getByTestId("analytics-value-talent_pool_size")).toBeVisible();
  } finally {
    await owner.dispose();
  }
});
