import type { Browser, Page } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { enterpriseAccountFor, otherAccountFor } from "./support/accounts";
import { expect, test } from "./support/app-test";
import { boardWriterOrigin, enterpriseAppOrigin } from "./support/editions";
import { openJob } from "./support/pipeline-job";
import { idleExpiry } from "./support/pipeline-seed";
import { endSessionThroughApi } from "./support/session";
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
  beforeOpen?: (page: Page) => Promise<void>,
) {
  const context = await browser.newContext({ baseURL: origin, colorScheme: appTheme });
  const page = await context.newPage();
  await signInAs(page, origin, user);
  await beforeOpen?.(page);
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

/** Dispatch a transport control at a known boundary while keeping the real API reads. */
async function control(page: Page, kind: string) {
  await page.evaluate((type) => window.dispatchEvent(new CustomEvent("board-control", { detail: type })), kind);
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
    const streams: string[] = [];
    const second = await secondBoard(browser, origin, appTheme, peer, job.path, async (reader) => {
      await reader.addInitScript(() => {
        window.EventSource = class extends EventSource {
          constructor(url: string | URL, options?: EventSourceInit) {
            super(url, options);
            window.addEventListener("expire-guard", () => {
              this.dispatchEvent(new MessageEvent("ended"));
              this.dispatchEvent(new MessageEvent("ended"));
              this.dispatchEvent(new MessageEvent("live"));
            });
          }
        };
      });
      reader.on("request", (request) => {
        if (new URL(request.url()).pathname.endsWith("/pipeline/events")) streams.push(request.url());
      });
    });
    try {
      await liveBoard(second.page);
      const authorize = second.page.waitForRequest(
        (request) =>
          new URL(request.url()).pathname.endsWith("/pipeline") && request.headers()["x-veytor-background"] === "1",
      );
      const replacement = second.page.waitForRequest((request) =>
        new URL(request.url()).pathname.endsWith("/pipeline/events"),
      );
      await second.page.evaluate(() => window.dispatchEvent(new Event("expire-guard")));
      await authorize;
      await replacement;
      await liveBoard(second.page);
      expect(streams).toHaveLength(2);
      await expect(second.page.getByTestId(`pipeline-count-${applied}`)).toHaveText("1");
      await expect(second.page.getByTestId(`pipeline-count-${screening}`)).toHaveText("0");

      // Both boards subscribe on the primary. The move must cross a process boundary.
      const writer = boardWriterOrigin();
      expect(writer).not.toBe(origin);
      const unitUrl = `${writer}/v1/business-units/${unit}`;
      const moved = await page.request.post(`${unitUrl}/applications/${application.id}/move-stage`, {
        headers: { Origin: writer },
        data: { to_stage_id: screening, from_stage_id: applied, expected_revision: application.revision },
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
      await endSessionThroughApi(second.page, origin);
      await second.page.evaluate(() => window.dispatchEvent(new Event("expire-guard")));
      await expect(second.page.getByTestId("page-auth-sign-in")).toBeVisible();
      expect(streams).toHaveLength(2);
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
        data: { to_stage_id: screening, from_stage_id: applied, expected_revision: application.revision },
      });
      expect(moved.status()).toBe(200);
      await second.context.setOffline(false);
      // The browser reconnects with its last event id, or resyncs, and the board catches up.
      await expect(
        second.page.getByTestId(`pipeline-column-${screening}`).getByTestId(`pipeline-card-${application.id}`),
      ).toBeVisible({ timeout: 60_000 });
      // Expire the session in another client while this page remains mounted.
      await endSessionThroughApi(second.page, origin);
      await expect(second.page.getByTestId("page-auth-sign-in")).toBeVisible({ timeout: 60_000 });
    } finally {
      await second.context.close();
    }
  });

  test("retries missed reads, clears an erased drawer and hides a denied board", async ({
    app,
    browser,
    account,
    appTheme,
    page,
  }) => {
    test.setTimeout(180_000);
    const origin = app.monitor.appOrigin;
    const owner = await OwnerApi.signIn(origin, account);
    const unit = await owner.createUnit(`Live ${randomUUID().slice(0, 8)}`);
    const recruiter = await owner.createUser("live-reader", "member", [{ business_unit_id: unit, role: "recruiter" }]);
    const approver = await owner.createUser("live-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const candidate = await owner.createCandidate(unit, {
      fullName: "Drawer Canary",
      email: uniqueEmail(account, "drawer"),
      locale: app.locale,
    });
    const job = await openJob(app, unit, recruiter, approver);
    const created = await page.request.post(`${job.url}/applications`, {
      headers: { Origin: origin },
      data: { candidate_id: candidate },
    });
    expect(created.status()).toBe(201);
    const card: Schema["PipelineApplicationCard"] = await created.json();
    const context = await browser.newContext({ baseURL: origin, colorScheme: appTheme });
    try {
      const reader = await context.newPage();
      await signInAs(reader, origin, recruiter);
      await reader.addInitScript(() => {
        // An outage can lose every data frame. Deliver only the controls under test.
        window.EventSource = class extends EventSource {
          constructor(url: string | URL, options?: EventSourceInit) {
            super(url, options);
            this.addEventListener("open", () => this.close(), { once: true });
            window.addEventListener("board-control", (event) =>
              this.dispatchEvent(new MessageEvent((event as CustomEvent<string>).detail)),
            );
          }
        };
      });
      await reader.goto(job.path);
      await liveBoard(reader);
      const status = reader.getByTestId("pipeline-live-status");
      const handle = reader.getByTestId(`drag-${card.id}`);
      await handle.focus();
      await reader.keyboard.press("Space");
      await expect(reader.getByTestId("pipeline-drag-overlay")).toBeVisible();
      const boardUrl = `${new URL(job.url).pathname}/pipeline`;
      const reads: string[] = [];
      reader.on("request", (request) => {
        if (request.headers()["x-veytor-background"] === "1") reads.push(new URL(request.url()).pathname);
      });
      await control(reader, "resync");
      expect(reads).toEqual([]);
      const flushed = reader.waitForResponse((response) => new URL(response.url()).pathname === boardUrl);
      await reader.keyboard.press("Escape");
      await flushed;
      expect(reads).toContain(boardUrl);
      await reader.getByTestId(`application-open-${card.id}`).click();
      const drawer = reader.getByTestId("pipeline-application-sheet");
      await expect(drawer).toContainText("Drawer Canary");
      await signInAs(page, origin, account);
      const erased = await page.request.post(`/v1/business-units/${unit}/candidates/${candidate}/erasure`, {
        headers: { Origin: origin },
        data: { confirm: true },
      });
      expect(erased.status()).toBe(200);
      const pattern = (url: URL) => url.pathname === boardUrl;
      await reader.route(pattern, (route) =>
        route.fulfill({ status: 503, json: { status: 503, title: "Unavailable" } }),
      );
      await control(reader, "resync");
      await expect(status).toHaveAttribute("data-live", "false", { timeout: 20000 });
      await reader.unroute(pattern);
      await expect(status).toHaveAttribute("data-live", "true", { timeout: 30000 });
      await expect(drawer).toBeVisible();
      await expect(drawer).not.toContainText("Drawer Canary");
      await expect(reader.getByTestId(`pipeline-card-${card.id}`)).not.toContainText("Drawer Canary");
      const detail = `/v1/business-units/${unit}/applications/${card.id}`;
      expect(reads).toContain(detail);
      expect(reads).toContain(`${detail}/scorecards`);
      await control(reader, "delayed");
      const poll = reader.waitForRequest(
        (request) => new URL(request.url()).pathname === boardUrl && request.headers()["x-veytor-background"] === "1",
        { timeout: 25000 },
      );
      await poll;
      await reader.route(pattern, (route) => route.fulfill({ status: 403, json: { status: 403, title: "Forbidden" } }));
      await control(reader, "resync");
      await expect(reader.getByTestId("forbidden-page")).toBeVisible();
      await expect(drawer).toHaveCount(0);
      await expect(reader.getByTestId(`pipeline-card-${card.id}`)).toHaveCount(0);
    } finally {
      await context.close();
      await owner.dispose();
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
        data: { to_stage_id: screening, from_stage_id: applied, expected_revision: application.revision },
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

test("a composite snapshot catches a move and later Interview feedback updates Offer", async ({
  app,
  browser,
  account,
  appTheme,
  page,
}) => {
  test.setTimeout(180_000);
  const origin = app.monitor.appOrigin;
  const headers = { Origin: origin };
  const owner = await OwnerApi.signIn(origin, account);
  const unit = await owner.createUnit(`Live ${randomUUID().slice(0, 8)}`);
  const recruiter = await owner.createUser("live-recruiter", "member", [{ business_unit_id: unit, role: "recruiter" }]);
  const manager = await owner.createUser("live-manager", "member", [
    { business_unit_id: unit, role: "hiring_manager" },
  ]);
  const interviewer = await owner.createUser("live-interviewer", "member", [
    { business_unit_id: unit, role: "interviewer" },
  ]);
  const candidate = await owner.createCandidate(unit, {
    fullName: "Snapshot Canary",
    email: uniqueEmail(account, "snapshot"),
    locale: app.locale,
  });
  const job = await openJob(app, unit, recruiter, manager);
  const created = await page.request.post(`${job.url}/applications`, { headers, data: { candidate_id: candidate } });
  expect(created.status()).toBe(201);
  const card: Schema["PipelineApplicationCard"] = await created.json();
  const application = `/v1/business-units/${unit}/applications/${card.id}`;
  const interview = job.stage("interview");
  const offer = job.stage("offer");
  const attribute = randomUUID();
  const template = await page.request.put(`${job.url}/stages/${interview}/scorecard-template`, {
    headers,
    data: {
      attributes: [{ id: attribute, name: "Communication", description: "", criterion_id: null }],
    },
  });
  expect(template.status()).toBe(200);
  let revision = card.revision;
  const move = async (from: string, to: string) => {
    const response = await page.request.post(`${application}/move-stage`, {
      headers,
      data: { from_stage_id: from, to_stage_id: to, expected_revision: revision },
    });
    expect(response.status()).toBe(200);
    revision += 1;
  };
  await move(job.stage("applied"), interview);
  const context = await browser.newContext({ baseURL: origin, colorScheme: appTheme });
  try {
    const reader = await context.newPage();
    await signInAs(reader, origin, recruiter);
    let release!: () => void;
    const moved = new Promise<void>((resolve) => {
      release = resolve;
    });
    let captured = false;
    const boardPath = `${new URL(job.url).pathname}/pipeline`;
    await reader.route(
      (url) => url.pathname === boardPath,
      async (route) => {
        const url = new URL(route.request().url());
        if (!captured && url.searchParams.has("q")) {
          captured = true;
          const snapshot = await route.fetch();
          try {
            await move(interview, offer);
            await route.fulfill({ response: snapshot });
          } finally {
            release();
          }
        } else {
          await moved;
          await route.continue();
        }
      },
    );
    const stream = reader.waitForRequest((request) => new URL(request.url()).pathname === `${boardPath}/events`);
    await reader.goto(`${job.path}?q=Snapshot&stage=${interview}`);
    expect(new URL((await stream).url()).searchParams.has("after")).toBe(false);
    await liveBoard(reader);
    const inStage = (stage: string) =>
      reader.getByTestId(`pipeline-column-${stage}`).getByTestId(`pipeline-card-${card.id}`);
    await expect(inStage(interview)).toHaveCount(0);
    await expect(inStage(offer)).toBeVisible();
    const stagePath = `${application}/stages/${interview}`;
    const assignment = await page.request.put(`${stagePath}/panel`, { headers, data: { user_ids: [recruiter.id] } });
    expect(assignment.status()).toBe(200);
    const other = await owner.createCandidate(unit, {
      fullName: "Other Candidate",
      email: uniqueEmail(account, "other"),
      locale: app.locale,
    });
    const added = await page.request.post(`${job.url}/applications`, { headers, data: { candidate_id: other } });
    expect(added.status()).toBe(201);
    const otherCard: Schema["PipelineApplicationCard"] = await added.json();
    const rename = async (id: string, name: string) => {
      const result = await page.request.patch(`/v1/business-units/${unit}/candidates/${id}`, {
        headers,
        data: { full_name: name },
      });
      expect(result.status()).toBe(200);
    };
    await reader.addInitScript(() => {
      window.EventSource = class extends EventSource {
        constructor(url: string | URL, options?: EventSourceInit) {
          super(url, options);
          this.addEventListener("panel_changed", () => {
            document.documentElement.dataset.panelReceived = "true";
          });
          window.addEventListener("board-control", (e) => {
            const kind = (e as CustomEvent<string>).detail;
            this.dispatchEvent(
              new MessageEvent(kind, { data: JSON.stringify({ application_ids: ["another"], stage_ids: [] }) }),
            );
          });
        }
      };
    });
    await reader.goto(job.path);
    await liveBoard(reader);
    const stagesPath = `${new URL(job.url).pathname}/stages`;
    const stagesReads: (string | undefined)[] = [];
    reader.on("request", (request) => {
      if (new URL(request.url()).pathname === stagesPath) stagesReads.push(request.headers()["x-veytor-background"]);
    });
    await reader.getByTestId(`application-open-${card.id}`).click();
    await reader.getByTestId(`scorecard-open-${interview}`).click();
    const notes = reader.getByTestId("scorecard-notes-input");
    const rating = reader.getByTestId(`scorecard-rating-${attribute}-yes`);
    expect(stagesReads).toEqual([undefined]);
    stagesReads.length = 0;
    await reader.clock.setFixedTime(Date.now() + 120_000);
    await rating.click();
    await notes.fill("Unsubmitted feedback");
    const checkDraft = async () => {
      await expect(notes).toHaveValue("Unsubmitted feedback");
      await expect(rating.locator("input")).toBeChecked();
    };
    const matchDetail = (url: URL) => url.pathname === application;
    const holdDetail = async (trigger: () => Promise<void>) => {
      let unblock!: () => void;
      const gate = new Promise<void>((resolve) => {
        unblock = resolve;
      });
      const detailReads: string[] = [];
      await reader.route(matchDetail, async (route) => {
        detailReads.push(route.request().url());
        await gate;
        await route.continue();
      });
      try {
        const boardRefresh = reader.waitForResponse((response) => new URL(response.url()).pathname === boardPath);
        await control(reader, "candidates_changed");
        await boardRefresh;
        await checkDraft();
        expect(detailReads).toHaveLength(0);
        const heldRead = reader.waitForRequest((request) => matchDetail(new URL(request.url())));
        await trigger();
        expect((await heldRead).headers()["x-veytor-background"]).toBe("1");
        await expect(notes).toHaveCount(0);
        await expect(reader.getByTestId("pipeline-application-sheet")).not.toContainText("Snapshot Canary");
      } finally {
        unblock();
      }
      await checkDraft();
      await reader.unroute(matchDetail);
    };
    await holdDetail(() => rename(candidate, "Snapshot Canary Updated"));
    await expect(reader.getByTestId("scorecard-sheet")).toContainText("Snapshot Canary Updated");
    expect(stagesReads).toEqual([]);
    await holdDetail(() => control(reader, "resync"));
    expect(stagesReads).toEqual(["1"]);
    await control(reader, "delayed");
    const fallback = await reader.waitForResponse((response) => matchDetail(new URL(response.url())), {
      timeout: 25000,
    });
    expect(fallback.request().headers()["x-veytor-background"]).toBe("1");
    await checkDraft();
    await control(reader, "live");
    const me: Schema["Me"] = await (await page.request.get(app.monitor.sessionUrl())).json();
    const expiry = idleExpiry(me.organization.id, recruiter.id);
    const feedbackReads: (string | undefined)[] = [];
    reader.on("request", (request) => {
      if (new URL(request.url()).pathname === `${application}/scorecards`)
        feedbackReads.push(request.headers()["x-veytor-background"]);
    });
    for (const recovery of ["fallback", "rename"]) {
      await reader.clock.setFixedTime(Date.now() + (recovery === "fallback" ? 240_000 : 360_000));
      stagesReads.length = 0;
      feedbackReads.length = 0;
      const attempts: (string | undefined)[] = [];
      await reader.route(
        matchDetail,
        (route) => {
          attempts.push(route.request().headers()["x-veytor-background"]);
          return route.fulfill({ status: 503, json: { status: 503, title: "Unavailable" } });
        },
        { times: 3 },
      );
      await rename(candidate, `Snapshot Canary ${recovery}`);
      await expect(reader.getByTestId("pipeline-application-error")).toBeVisible({ timeout: 15000 });
      expect(attempts).toEqual(["1", "1", "1"]);
      if (recovery === "rename") await rename(candidate, "Snapshot Canary Recovered");
      await expect(reader.getByTestId("scorecard-sheet")).toContainText(
        recovery === "rename" ? "Snapshot Canary Recovered" : "Snapshot Canary fallback",
        { timeout: 25000 },
      );
      await checkDraft();
      expect.soft(stagesReads).toEqual(recovery === "fallback" ? ["1"] : []);
      expect.soft(feedbackReads).toEqual(["1", "1"]);
      expect.soft(idleExpiry(me.organization.id, recruiter.id)).toBe(expiry);
    }
    // Complete the old feedback read but hold a column until the panel event
    // has been superseded by a candidate change for a different application.
    let releaseColumn!: () => void;
    const columnGate = new Promise<void>((resolve) => {
      releaseColumn = resolve;
    });
    const columnPath = `${new URL(job.url).pathname}/applications`;
    const isColumn = (url: URL) => url.pathname === columnPath;
    await reader.route(
      isColumn,
      async (route) => {
        const snapshot = await route.fetch();
        await columnGate;
        await route.fulfill({ response: snapshot });
      },
      { times: 1 },
    );
    const oldFeedback = reader.waitForResponse((response) => response.url().endsWith(`${application}/scorecards`));
    const column = reader.waitForRequest((request) => isColumn(new URL(request.url())));
    await control(reader, "applications_moved");
    await column;
    await (await oldFeedback).finished();
    await checkDraft();
    try {
      const cleared = await page.request.put(`${stagePath}/panel`, { headers, data: { user_ids: [] } });
      expect(cleared.status()).toBe(200);
      await reader.waitForFunction(() => document.documentElement.dataset.panelReceived === "true");
      await rename(other, "Other Updated");
      await expect(reader.getByTestId(`pipeline-card-${otherCard.id}`)).toContainText("Other Updated", {
        timeout: 20000,
      });
      await expect(reader.getByTestId("scorecard-sheet").getByTestId("scorecard-panel-empty")).toBeVisible({
        timeout: 20000,
      });
      await expect(notes).toHaveCount(0);
    } finally {
      releaseColumn();
    }
    const restored = await page.request.put(`${stagePath}/panel`, { headers, data: { user_ids: [recruiter.id] } });
    expect(restored.status()).toBe(200);
    await expect(notes).toHaveValue("", { timeout: 20000 });
    await expect(rating.locator("input")).not.toBeChecked();
    expect((await page.request.put(`${stagePath}/panel`, { headers, data: { user_ids: [] } })).status()).toBe(200);
    await reader.goto(`${job.path}?scorecards=pending`);
    await liveBoard(reader);
    await expect(inStage(offer)).toHaveCount(0);
    const panel = await page.request.put(`${stagePath}/panel`, { headers, data: { user_ids: [interviewer.id] } });
    expect(panel.status()).toBe(200);
    await expect(inStage(offer)).toBeVisible({ timeout: 20000 });
    await signInAs(page, origin, interviewer);
    const submitted = await page.request.post(`${stagePath}/scorecard`, {
      headers,
      data: {
        ratings: [{ attribute_id: attribute, rating: "yes", note: "Feedback Canary" }],
        recommendation: "strong_yes",
        notes: "Feedback Canary",
      },
    });
    expect(submitted.status()).toBe(201);
    await expect(inStage(offer)).toHaveCount(0, { timeout: 20000 });
    await reader.goto(`${job.path}?scorecards=complete`);
    await expect(inStage(offer)).toBeVisible();
    await liveBoard(reader);
    const openCard = (tab: Page) => tab.getByTestId(`application-open-${card.id}`).click();
    const openFeedback = (tab: Page) => tab.getByTestId(`scorecard-open-${interview}`).click();
    await openCard(reader);
    await openFeedback(reader);
    await expect(reader.getByTestId("scorecard-notes")).toHaveText("Feedback Canary");
    await reader.keyboard.press("Escape");
    await expect(reader.getByTestId("scorecard-sheet")).toHaveCount(0);
    await reader.keyboard.press("Escape");
    await expect(reader.getByTestId("pipeline-application-sheet")).toHaveCount(0);

    // A second drawer has received the old notes at the proxy, but its first
    // response has not yet reached the page when the erasure commits.
    const pending = await context.newPage();
    await pending.goto(job.path);
    await liveBoard(pending);
    let resume!: () => void;
    const paused = new Promise<void>((resolve) => {
      resume = resolve;
    });
    let snapshotReady!: (body: string) => void;
    const oldNotes = new Promise<string>((resolve) => {
      snapshotReady = resolve;
    });
    const feedback = `${application}/scorecards`;
    let first = true;
    await pending.route(
      (url) => url.pathname === feedback,
      async (route) => {
        if (!first) return route.continue();
        first = false;
        const response = await route.fetch();
        snapshotReady(await response.text());
        await paused;
        await route.fulfill({ response });
      },
    );
    try {
      await openCard(pending);
      expect(await oldNotes).toContain("Feedback Canary");
      await signInAs(page, origin, account);
      const updated = pending.waitForResponse(
        (response) => response.url().endsWith(feedback) && response.request().headers()["x-veytor-background"] === "1",
      );
      const erased = await page.request.post(`/v1/business-units/${unit}/candidates/${candidate}/erasure`, {
        headers,
        data: { confirm: true },
      });
      expect(erased.status()).toBe(200);
      expect(await (await updated).text()).not.toContain("Feedback Canary");
      await expect(inStage(offer)).not.toContainText("Snapshot Canary");
    } finally {
      resume();
    }
    await openCard(reader);
    for (const tab of [reader, pending]) {
      await openFeedback(tab);
      const submission = tab.getByTestId(`scorecard-submission-${interviewer.id}`);
      await expect(submission).toBeVisible();
      await expect(submission).not.toContainText("Feedback Canary");
      await expect(tab.getByTestId("pipeline-application-sheet")).not.toContainText("Snapshot Canary");
    }
  } finally {
    await context.close();
    await owner.dispose();
  }
});

test.describe("Live client access", () => {
  test.use({ baseURL: enterpriseAppOrigin() });
  test("a client reviewer keeps the open application and later moves and reads no scorecards", async ({
    app,
    page,
    browser,
    appTheme,
  }, info) => {
    test.setTimeout(180_000);
    const origin = app.monitor.appOrigin;
    const account = enterpriseAccountFor(info.project.name);
    const owner = await OwnerApi.signIn(origin, account);
    const unit = await owner.createUnit(`Client ${randomUUID().slice(0, 8)}`, { externalClient: true });
    const recruiter = await owner.createUser("live-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const manager = await owner.createUser("live-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const peer = await owner.createUser("live-client", "member", [{ business_unit_id: unit, role: "client_reviewer" }]);
    const candidate = await owner.createCandidate(unit, {
      fullName: "Client Canary",
      email: uniqueEmail(account, "live-client"),
      locale: app.locale,
    });
    await owner.dispose();
    const job = await openJob(app, unit, recruiter, manager);
    const headers = { Origin: origin };
    const created = await page.request.post(`${job.url}/applications`, { headers, data: { candidate_id: candidate } });
    expect(created.status()).toBe(201);
    const card: Schema["PipelineApplicationCard"] = await created.json();
    const { page: reader, context } = await secondBoard(browser, origin, appTheme, peer, job.path);
    try {
      await liveBoard(reader);
      const detail = `/v1/business-units/${unit}/applications/${card.id}`;
      const scorecardReads: string[] = [];
      reader.on("request", (request) => {
        if (request.url().endsWith(`${detail}/scorecards`)) scorecardReads.push(request.url());
      });
      const reread = () => reader.waitForResponse((response) => response.url().endsWith(detail));
      const initial = reread();
      await reader.getByTestId(`application-open-${card.id}`).click();
      await initial;
      await expect(reader.getByTestId("pipeline-application-stage")).toBeVisible();
      let revision = card.revision;
      for (const [from, to] of [
        [job.stage("applied"), job.stage("screening")],
        [job.stage("screening"), job.stage("interview")],
      ] as const) {
        const reloaded = reread();
        const moved = await page.request.post(`${detail}/move-stage`, {
          headers,
          data: { from_stage_id: from, to_stage_id: to, expected_revision: revision },
        });
        expect(moved.status()).toBe(200);
        revision += 1;
        expect((await reloaded).request().headers()["x-veytor-background"]).toBe("1");
        await expect(reader.getByTestId(`pipeline-column-${to}`).getByTestId(`pipeline-card-${card.id}`)).toBeVisible();
        await expect(reader.getByTestId("pipeline-application-sheet")).toBeVisible();
        await expect(reader.getByTestId("application-scorecards")).toHaveCount(0);
        await expect(reader.getByTestId("pipeline-application-error")).toHaveCount(0);
        await liveBoard(reader);
      }
      expect(scorecardReads).toEqual([]);
    } finally {
      await context.close();
    }
  });
});
