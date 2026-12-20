import type { Browser, Page } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { otherAccountFor } from "./support/accounts";
import { expect, test } from "./support/app-test";
import { openJob } from "./support/pipeline-job";
import { OwnerApi, signInAs, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";

type Schema = components["schemas"];

/** A board of this unit's job, opened in its own context as `user`. */
async function secondBoard(
  browser: Browser,
  origin: string,
  appTheme: "light" | "dark",
  user: Parameters<typeof signInAs>[2],
  path: string,
) {
  const context = await browser.newContext({ baseURL: origin, colorScheme: appTheme });
  const page = await context.newPage();
  await signInAs(page, origin, user);
  await page.goto(path);
  return { context, page };
}

/** Waits until the board's stream is open: it shows itself as live. */
async function liveBoard(page: Page) {
  await expect(page.getByTestId("pipeline-live-status")).toHaveAttribute("data-live", "true");
}

/**
 * Watches the stream URL from the page itself, the way the board does, and records the event kinds
 * it receives. A stream the API refuses closes on its own; the caller waits for that.
 */
async function watchStream(page: Page, url: string) {
  await page.evaluate((url) => {
    const watch = { events: [] as string[], closed: false };
    (window as unknown as { liveWatch: typeof watch }).liveWatch = watch;
    const source = new EventSource(url, { withCredentials: true });
    for (const kind of [
      "application_created",
      "applications_moved",
      "stages_changed",
      "panel_changed",
      "scorecards_changed",
      "candidates_changed",
      "resync",
      "ended",
    ]) {
      source.addEventListener(kind, () => watch.events.push(kind));
    }
    source.onerror = () => {
      if (source.readyState === EventSource.CLOSED) watch.closed = true;
    };
  }, url);
}

async function watched(page: Page) {
  await page.waitForFunction(() => (window as unknown as { liveWatch?: { closed: boolean } }).liveWatch?.closed);
  return page.evaluate(() => (window as unknown as { liveWatch: { events: string[] } }).liveWatch.events);
}

test.describe("Live board", () => {
  test("a move reaches the other open board without a reload", async ({ app, page, browser, account, appTheme }) => {
    test.setTimeout(180_000);
    const origin = app.monitor.appOrigin;
    const owner = await OwnerApi.signIn(origin, account);
    const unit = await owner.createUnit(`Live ${randomUUID().slice(0, 8)}`);
    const recruiter = await owner.createUser("live-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const peer = await owner.createUser("live-peer", "member", [{ business_unit_id: unit, role: "recruiter" }]);
    const approver = await owner.createUser("live-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const candidate = await owner.createCandidate(unit, {
      fullName: "Live Board Example",
      email: uniqueEmail(account, "live-board"),
      locale: app.locale,
    });
    const job = await openJob(app, unit, recruiter, approver);
    const created = await page.request.post(`${job.url}/applications`, {
      headers: { Origin: origin },
      data: { candidate_id: candidate },
    });
    expect(created.status(), "create the application").toBe(201);
    const application: Schema["PipelineApplicationCard"] = await created.json();
    const applied = job.stage("applied");
    const screening = job.stage("screening");
    await app.open(job.path);
    await liveBoard(page);
    const second = await secondBoard(browser, origin, appTheme, peer, job.path);
    try {
      await liveBoard(second.page);
      await expect(second.page.getByTestId(`pipeline-count-${applied}`)).toHaveText("1");
      await expect(second.page.getByTestId(`pipeline-count-${screening}`)).toHaveText("0");

      const unitUrl = job.url.slice(0, job.url.indexOf("/jobs/"));
      const moved = await page.request.post(`${unitUrl}/applications/${application.id}/move-stage`, {
        headers: { Origin: origin },
        data: { to_stage_id: screening, from_stage_id: applied },
      });
      expect(moved.status(), "move the application").toBe(200);

      // No reload: the event refetched the board and the two columns it named.
      await expect(
        second.page.getByTestId(`pipeline-column-${screening}`).getByTestId(`pipeline-card-${application.id}`),
      ).toBeVisible();
      await expect(
        second.page.getByTestId(`pipeline-column-${applied}`).getByTestId(`pipeline-card-${application.id}`),
      ).toHaveCount(0);
      await expect(second.page.getByTestId(`pipeline-count-${applied}`)).toHaveText("0");
      await expect(second.page.getByTestId(`pipeline-count-${screening}`)).toHaveText("1");
      for (const width of [1440, 1024, 768, 390]) {
        await page.setViewportSize({ width, height: 900 });
        const status = page.getByTestId("pipeline-live-status");
        await expect(status).toBeInViewport();
        await page.screenshot({ path: test.info().outputPath(`live-board-${width}.png`) });
      }
    } finally {
      await second.context.close();
    }
  });

  test("nothing reaches another organization or a user without applications.read", async ({
    app,
    page,
    browser,
    account,
    appTheme,
  }, testInfo) => {
    test.setTimeout(180_000);
    const origin = app.monitor.appOrigin;
    const owner = await OwnerApi.signIn(origin, account);
    const unit = await owner.createUnit(`Live ${randomUUID().slice(0, 8)}`);
    const recruiter = await owner.createUser("live-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const interviewer = await owner.createUser("live-interviewer", "member", [
      { business_unit_id: unit, role: "interviewer" },
    ]);
    const approver = await owner.createUser("live-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const job = await openJob(app, unit, recruiter, approver);
    const url = new URL(`v1/business-units/${unit}/jobs/${job.id}/pipeline/events`, app.monitor.apiBase).toString();
    await app.open(job.path);
    await liveBoard(page);

    const outsider = await secondBoard(browser, origin, appTheme, otherAccountFor(testInfo.project.name), "/");
    try {
      await watchStream(outsider.page, url);
      expect(await watched(outsider.page), "frames for another organization").toEqual([]);
    } finally {
      await outsider.context.close();
    }

    const forbidden = await secondBoard(browser, origin, appTheme, interviewer, job.path);
    try {
      await expect(forbidden.page.getByTestId("forbidden-page")).toBeVisible();
      await watchStream(forbidden.page, url);
      expect(await watched(forbidden.page), "frames without applications.read").toEqual([]);
    } finally {
      await forbidden.context.close();
    }
  });

  test("a board that goes offline catches up when it returns", async ({ app, page, browser, account, appTheme }) => {
    test.setTimeout(180_000);
    const origin = app.monitor.appOrigin;
    const owner = await OwnerApi.signIn(origin, account);
    const unit = await owner.createUnit(`Live ${randomUUID().slice(0, 8)}`);
    const recruiter = await owner.createUser("live-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const peer = await owner.createUser("live-peer", "member", [{ business_unit_id: unit, role: "recruiter" }]);
    const approver = await owner.createUser("live-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const candidate = await owner.createCandidate(unit, {
      fullName: "Offline Example",
      email: uniqueEmail(account, "offline"),
      locale: app.locale,
    });
    const job = await openJob(app, unit, recruiter, approver);
    const created = await page.request.post(`${job.url}/applications`, {
      headers: { Origin: origin },
      data: { candidate_id: candidate },
    });
    expect(created.status()).toBe(201);
    const application: Schema["PipelineApplicationCard"] = await created.json();
    const applied = job.stage("applied");
    const screening = job.stage("screening");
    await app.open(job.path);
    await liveBoard(page);
    const second = await secondBoard(browser, origin, appTheme, peer, job.path);
    try {
      await liveBoard(second.page);
      await second.context.setOffline(true);
      const unitUrl = job.url.slice(0, job.url.indexOf("/jobs/"));
      const moved = await page.request.post(`${unitUrl}/applications/${application.id}/move-stage`, {
        headers: { Origin: origin },
        data: { to_stage_id: screening, from_stage_id: applied },
      });
      expect(moved.status()).toBe(200);
      await second.context.setOffline(false);
      // The browser reconnects with its last event id, or resyncs, and the board catches up.
      await expect(
        second.page.getByTestId(`pipeline-column-${screening}`).getByTestId(`pipeline-card-${application.id}`),
      ).toBeVisible({ timeout: 60_000 });
    } finally {
      await second.context.close();
    }
  });

  test("a search stays active while a move updates the columns", async ({ app, page, browser, account, appTheme }) => {
    test.setTimeout(180_000);
    const origin = app.monitor.appOrigin;
    const owner = await OwnerApi.signIn(origin, account);
    const unit = await owner.createUnit(`Live ${randomUUID().slice(0, 8)}`);
    const recruiter = await owner.createUser("live-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const peer = await owner.createUser("live-peer", "member", [{ business_unit_id: unit, role: "recruiter" }]);
    const approver = await owner.createUser("live-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const candidate = await owner.createCandidate(unit, {
      fullName: "Searchable Example",
      email: uniqueEmail(account, "searchable"),
      locale: app.locale,
    });
    const job = await openJob(app, unit, recruiter, approver);
    const created = await page.request.post(`${job.url}/applications`, {
      headers: { Origin: origin },
      data: { candidate_id: candidate },
    });
    expect(created.status()).toBe(201);
    const application: Schema["PipelineApplicationCard"] = await created.json();
    const applied = job.stage("applied");
    const screening = job.stage("screening");
    const second = await secondBoard(browser, origin, appTheme, peer, job.path);
    try {
      await liveBoard(second.page);
      const search = second.page.getByTestId("pipeline-search");
      await search.fill("Searchable");
      await search.press("Enter");
      await expect(second.page).toHaveURL(/q=Searchable/);
      await expect(
        second.page.getByTestId(`pipeline-column-${applied}`).getByTestId(`pipeline-card-${application.id}`),
      ).toBeVisible();

      const unitUrl = job.url.slice(0, job.url.indexOf("/jobs/"));
      const moved = await page.request.post(`${unitUrl}/applications/${application.id}/move-stage`, {
        headers: { Origin: origin },
        data: { to_stage_id: screening, from_stage_id: applied },
      });
      expect(moved.status()).toBe(200);

      // The card leaves the old column and appears in the new one, the search still applied.
      await expect(
        second.page.getByTestId(`pipeline-column-${screening}`).getByTestId(`pipeline-card-${application.id}`),
      ).toBeVisible();
      await expect(
        second.page.getByTestId(`pipeline-column-${applied}`).getByTestId(`pipeline-card-${application.id}`),
      ).toHaveCount(0);
      await expect(second.page).toHaveURL(/q=Searchable/);
    } finally {
      await second.context.close();
    }
  });
});
