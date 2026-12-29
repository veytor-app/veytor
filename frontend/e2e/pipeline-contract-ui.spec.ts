import { expect, type Locator, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { batchIntersections, heldIntersections } from "./support/batched-intersections";
import { chooseLocale } from "./support/locale";
import { translate } from "./support/locale-bundles";
import { actOffline } from "./support/offline";
import { CARD_HEIGHT, pipelineFixtureIds as ids, installPipelineFixture, pipelineFixture } from "./support/pipeline";

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});
const board = `/jobs/${ids.job}/pipeline`;

function latch() {
  let release: () => void = () => undefined;
  const wait = new Promise<void>((resolve) => {
    release = resolve;
  });
  return { wait, release };
}

type Me = components["schemas"]["Me"];

async function openFixture(page: Page, fetchPipeline: ReturnType<typeof pipelineFixture>, patch: Partial<Me> = {}) {
  const me: Me = {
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
      business_units: { [ids.businessUnit]: ["applications.read", "applications.manage", "jobs.read", "jobs.manage"] },
    },
    user: { id: ids.candidate, org_role: "owner", display_name: "Example Recruiter", email: "recruiter@example.test" },
    ...patch,
  };
  await page.route("**/v1/me", (route) => route.fulfill({ json: me }));
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
  await installPipelineFixture(page, fetchPipeline);
  await page.goto(board);
  await expect(page.getByTestId("pipeline-board")).toBeVisible();
  return me;
}

async function switchLocale(page: Page, locale: AppOptions["appLocale"]) {
  if (locale === "en-US") return;
  await chooseLocale(page, locale);
  await expect(page.locator("html")).toHaveAttribute("lang", locale);
}

async function mouseDrag(page: Page, from: Locator, to: Locator) {
  await from.scrollIntoViewIfNeeded();
  const source = await from.boundingBox();
  const target = await to.boundingBox();
  if (!source || !target) throw new Error("Drag source or target is outside the board.");
  await page.mouse.move(source.x + source.width / 2, source.y + source.height / 2);
  await page.mouse.down();
  await page.mouse.move(source.x + source.width / 2 - 12, source.y + source.height / 2, { steps: 2 });
  await page.mouse.move(target.x + 15, target.y + 15, { steps: 12 });
  await page.mouse.up();
}

scenario(
  "moves with the pointer and keyboard, confirms history, and edits stages",
  async ({ page, appLocale }, testInfo) => {
    await openFixture(page, pipelineFixture(2));
    await switchLocale(page, appLocale);
    const screening = page.getByTestId(`pipeline-column-${ids.screening}`);
    await expect(screening.getByRole("heading")).toHaveText(translate(appLocale, "pipeline.stages.screening"));
    const source = page.getByTestId(`pipeline-column-${ids.applied}`);
    const second = await source
      .getByTestId(/^pipeline-card-/)
      .nth(1)
      .getAttribute("data-testid");
    const secondId = second?.replace("pipeline-card-", "");
    if (!second || !secondId) throw new Error("Second fixture application is missing.");
    await mouseDrag(page, page.getByTestId(`drag-${ids.application}`), screening);
    await expect(screening.getByTestId(`pipeline-card-${ids.application}`)).toBeVisible();
    const handle = page.getByTestId(`drag-${secondId}`);
    await expect(handle).toBeEnabled();
    await handle.focus();
    await expect(handle).toBeFocused();
    await page.keyboard.press("Space");
    await expect(page.getByRole("status").filter({ hasText: translate(appLocale, "pipeline.pickedUp") })).toHaveCount(
      1,
    );
    await expect(page.getByTestId("pipeline-drag-overlay")).toBeVisible();
    await page.keyboard.press("ArrowRight");
    await expect(
      page.getByRole("status").filter({
        hasText: translate(appLocale, "pipeline.targetStage", {
          stage: translate(appLocale, "pipeline.stages.screening"),
        }),
      }),
    ).toHaveCount(1);
    await page.keyboard.press("Enter");
    await expect(screening.getByTestId(second)).toBeVisible();
    await page.reload();
    await expect(screening.getByTestId(second)).toBeVisible();
    await page.getByTestId(`application-open-${secondId}`).click();
    await expect(page.getByTestId("pipeline-history-entry")).toHaveCount(2);
    await page.getByTestId("pipeline-application-close").click();
    await expect(page.getByTestId("pipeline-application-sheet")).toBeHidden();

    for (const width of [1440, 1024, 768, 390]) {
      await page.setViewportSize({ width, height: 900 });
      await expect(page.getByTestId("pipeline-columns")).toBeVisible();
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
      await page.screenshot({ path: testInfo.outputPath(`pipeline-board-${width}.png`) });
    }
    await page.getByTestId("pipeline-stage-settings").click();
    await page.getByTestId("pipeline-stage-add").click();
    await page.getByTestId("pipeline-stage-name").fill("Technical test");
    await page.getByTestId("pipeline-stage-after").click();
    await page.getByTestId(`pipeline-stage-after-${ids.screening}`).click();
    const addStage = () => page.getByTestId("pipeline-stage-save").click();
    await actOffline(page, addStage, page.getByTestId("pipeline-stage-error"), translate(appLocale, "errors.notSent"));
    // A create whose answer is lost stays unconfirmed, and the retry sends the same request key.
    const keys: unknown[] = [];
    const stagesPath = `/jobs/${ids.job}/stages`;
    page.on("request", (request) => {
      if (request.method() === "POST" && new URL(request.url()).pathname.endsWith(stagesPath)) {
        keys.push(request.postDataJSON().request_key);
      }
    });
    let lose = true;
    await page.route(
      ({ pathname }) => pathname.endsWith(stagesPath),
      (route) => {
        if (!lose || route.request().method() !== "POST") return route.fallback();
        lose = false;
        return route.abort("connectionreset");
      },
    );
    const unconfirmed = translate(appLocale, "pipeline.error.stageCreateUncertain");
    await addStage();
    await expect(page.getByTestId("pipeline-stage-error")).toHaveText(unconfirmed);
    await actOffline(page, addStage, page.getByTestId("pipeline-stage-error"), unconfirmed);
    await page.getByTestId("pipeline-stage-save").click();
    await expect.poll(() => keys.length).toBe(2);
    expect(keys[1]).toBe(keys[0]);
    const stage = page.getByTestId(/^pipeline-stage-[0-9a-f-]+$/).filter({ hasText: "Technical test" });
    await expect(stage).toBeVisible();
    await stage.getByTestId(/^pipeline-stage-rename-/).click();
    await page.getByTestId("pipeline-stage-name").fill("Technical exercise");
    await page.getByTestId("pipeline-stage-save").click();
    const renamed = page.getByTestId(/^pipeline-stage-[0-9a-f-]+$/).filter({ hasText: "Technical exercise" });
    await expect(renamed).toBeVisible();
    await renamed.getByTestId(/^pipeline-stage-automation-/).click();
    // A dialog that animates its size on a viewport change leaves a scroll made meanwhile short of Save.
    await expect(page.getByTestId("pipeline-automation-dialog")).toHaveCSS("transition-property", "none");
    await page.getByTestId("pipeline-automation-add").click();
    await page.getByTestId("pipeline-automation-subject-0").fill("Update for {{candidate_name}}");
    await page.getByTestId("pipeline-automation-body-0").fill("Thank you for applying to {{job_title}}.");
    for (const index of [1, 2, 3, 4]) {
      await page.getByTestId("pipeline-automation-add").click();
      await page.getByTestId(`pipeline-automation-subject-${index}`).fill("Stage update");
      await page.getByTestId(`pipeline-automation-body-${index}`).fill("Thank you for applying.");
    }
    for (const viewport of [
      { width: 390, height: 600 },
      { width: 768, height: 320 },
    ]) {
      await page.setViewportSize(viewport);
      const dialog = page.getByTestId("pipeline-automation-dialog");
      const save = page.getByTestId("pipeline-automation-save");
      const cancel = page.getByTestId("pipeline-automation-cancel");
      await save.scrollIntoViewIfNeeded();
      await expect(save).toBeInViewport({ ratio: 1 });
      await expect(cancel).toBeInViewport({ ratio: 1 });
      const box = await dialog.boundingBox();
      expect(box).not.toBeNull();
      if (!box) throw new Error("The automation dialog has no bounds.");
      expect(box.y).toBeGreaterThanOrEqual(0);
      expect(box.y + box.height).toBeLessThanOrEqual(viewport.height);
      await page.screenshot({ path: testInfo.outputPath(`pipeline-automation-${viewport.width}.png`) });
    }
    await page.getByTestId("pipeline-automation-save").click();
    await expect(page.getByTestId("pipeline-automation-dialog")).toBeHidden();
    for (const width of [1440, 1024, 768, 390]) {
      await page.setViewportSize({ width, height: 900 });
      await expect(page.getByTestId("pipeline-settings")).toBeVisible();
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
      await page.screenshot({ path: testInfo.outputPath(`pipeline-settings-${width}.png`) });
    }
  },
);

scenario("pages through 2,000 applications while bounding the mounted cards", async ({ page }) => {
  await openFixture(page, pipelineFixture(2_000));
  const column = page.getByTestId(`pipeline-column-${ids.applied}`);
  const scroll = page.getByTestId(`pipeline-scroll-${ids.applied}`);
  const cards = column.getByTestId(/^pipeline-card-/);
  const last = column.getByText("Candidate 2000", { exact: true });
  const firstWindow = await cards.count();
  expect(firstWindow).toBeGreaterThan(0);
  expect(firstWindow).toBeLessThanOrEqual(40);
  const open = column.getByTestId(/^application-open-/);
  for (let step = 0; step < firstWindow; step++) {
    if (step === 0) await open.first().focus();
    await page.keyboard.press("ArrowDown");
  }
  await expect(column.getByRole("button", { name: `Candidate ${firstWindow + 1}`, exact: true })).toBeFocused();

  for (let pageIndex = 1; pageIndex <= 40; pageIndex++) {
    if (pageIndex > 1)
      await expect
        .poll(() => scroll.evaluate((node) => node.scrollHeight))
        .toBeGreaterThanOrEqual(pageIndex * 50 * CARD_HEIGHT);
    await scroll.evaluate((node) => {
      node.scrollTop = node.scrollHeight;
    });
    const atEnd = column.getByText(`Candidate ${pageIndex * 50}`, { exact: true });
    await expect(atEnd).toBeVisible();
    expect(await cards.count()).toBeLessThanOrEqual(40);
  }
  await expect(last).toBeVisible();
  const lastCard = cards.filter({ hasText: "Candidate 2000" });
  const screening = page.getByTestId(`pipeline-column-${ids.screening}`);
  await mouseDrag(page, lastCard.getByTestId(/^drag-/), screening);
  await expect(screening.getByText("Candidate 2000", { exact: true })).toBeVisible();
});

scenario("loads the next page when one report says the column end left the view and came back", async ({ page }) => {
  await page.addInitScript(batchIntersections);
  await openFixture(page, pipelineFixture(100));
  const column = page.getByTestId(`pipeline-column-${ids.applied}`);
  await expect(column.getByTestId(/^pipeline-card-/).first()).toBeVisible();
  const scroll = page.getByTestId(`pipeline-scroll-${ids.applied}`);
  await expect.poll(() => page.evaluate(heldIntersections)).toBeGreaterThan(0);
  await scroll.evaluate((node) => {
    node.scrollTop = node.scrollHeight;
  });
  await expect.poll(() => scroll.evaluate((node) => node.scrollHeight)).toBeGreaterThanOrEqual(100 * CARD_HEIGHT);
});

scenario("preserves the server placement when the refresh after a stale bulk move fails", async ({ page, context }) => {
  const write = latch();
  const fetch = pipelineFixture(2);
  let failRefresh = false;
  const intercepted: typeof fetch = async (request) => {
    const path = new URL(request.url).pathname;
    if (path.endsWith(`/jobs/${ids.job}/applications/move-stage`)) {
      await write.wait;
      failRefresh = true;
    }
    if (failRefresh && request.method === "GET" && (path.endsWith("/pipeline") || path.endsWith("/applications"))) {
      return new Response(null, { status: 422 });
    }
    return fetch(request);
  };
  const peer = await context.newPage();
  try {
    await openFixture(page, intercepted);
    await openFixture(peer, fetch);
    const applied = page.getByTestId(`pipeline-column-${ids.applied}`);
    const rejected = page.getByTestId(`pipeline-column-${ids.rejected}`);
    const screening = page.getByTestId(`pipeline-column-${ids.screening}`);
    await peer.getByTestId(`pipeline-move-${ids.application}`).click();
    await peer.getByTestId(`pipeline-move-${ids.application}-${ids.screening}`).click();
    await expect(peer.getByTestId(`pipeline-column-${ids.screening}`).getByText("Example Candidate")).toBeVisible();
    await expect(peer.getByTestId(`drag-${ids.application}`)).not.toHaveAttribute("aria-disabled", "true");

    const selections = applied.getByTestId(/^pipeline-select-/);
    await selections.first().click();
    await selections.nth(1).click();
    await page.getByTestId("pipeline-bulk-move").click();
    const sent = page.waitForRequest((request) => request.url().endsWith(`/jobs/${ids.job}/applications/move-stage`));
    await page.getByTestId(`pipeline-bulk-to-${ids.rejected}`).click();
    await sent;
    await expect(rejected.getByTestId(/^pipeline-card-/)).toHaveCount(2);
    await expect(applied.getByTestId(/^pipeline-card-/)).toHaveCount(0);
    write.release();
    const warning = page.getByTestId("pipeline-move-error");
    await expect(warning).toContainText("Example Candidate");
    await expect(warning).not.toContainText("Candidate 2");
    const retry = page.getByTestId("pipeline-refresh-retry");
    await expect(retry).toBeVisible();
    await expect(page.getByTestId(`pipeline-count-${ids.screening}`)).toHaveText("1");
    await expect(page.getByTestId(`pipeline-count-${ids.applied}`)).toHaveText("1");
    await expect(rejected.getByTestId(/^pipeline-card-/)).toHaveCount(0);
    await expect(screening.getByText("Example Candidate")).toBeVisible();
    await expect(applied.getByText("Candidate 2")).toBeVisible();
    failRefresh = false;
    await retry.click();
    await expect(retry).toBeHidden();
    await expect(screening.getByText("Example Candidate")).toBeVisible();
    await expect(page.getByTestId(`drag-${ids.application}`)).not.toHaveAttribute("aria-disabled", "true");
  } finally {
    write.release();
    await peer.close();
  }
});

scenario("keeps affected cards and counts together when an unrelated column refresh fails", async ({ page }) => {
  const fetch = pipelineFixture(2);
  const failColumn = latch();
  let peerApplication: string;
  let partialRefresh = false;
  try {
    await openFixture(page, async (request) => {
      const url = new URL(request.url);
      if (url.pathname.endsWith(`/applications/${ids.application}/move-stage`)) {
        const moved = await fetch(request);
        const peerMove = await fetch(
          new Request(url.href.replace(ids.application, peerApplication), {
            method: "POST",
            body: JSON.stringify({ from_stage_id: ids.applied, to_stage_id: ids.screening, expected_revision: 0 }),
          }),
        );
        expect(peerMove.status).toBe(200);
        partialRefresh = true;
        return moved;
      }
      if (partialRefresh && url.searchParams.get("stage_id") === ids.interview) {
        await failColumn.wait;
        return new Response(null, { status: 422 });
      }
      return fetch(request);
    });
    const peerCard = page.getByTestId(/^pipeline-card-/).filter({ hasText: "Candidate 2" });
    const peerTestId = await peerCard.getAttribute("data-testid");
    if (!peerTestId) throw new Error("The peer application is missing.");
    peerApplication = peerTestId.replace("pipeline-card-", "");
    const boardRead = page.waitForResponse((response) => partialRefresh && response.url().includes("/pipeline?"));
    const screeningRead = page.waitForResponse(
      (response) => partialRefresh && response.url().includes(`stage_id=${ids.screening}`),
    );
    const screening = page.getByTestId(`pipeline-column-${ids.screening}`);
    const count = page.getByTestId(`pipeline-count-${ids.screening}`);
    const cards = screening.getByTestId(/^pipeline-card-/);
    await page.getByTestId(`pipeline-move-${ids.application}`).click();
    await page.getByTestId(`pipeline-move-${ids.application}-${ids.screening}`).click();
    const [fresh, freshScreening] = await Promise.all([boardRead, screeningRead]);
    const boardData: components["schemas"]["PipelineBoard"] = await fresh.json();
    const columnData: components["schemas"]["PipelineApplicationPage"] = await freshScreening.json();
    expect(boardData.stages.find(({ stage }) => stage.id === ids.screening)?.application_count).toBe(2);
    expect(columnData.items).toHaveLength(2);
    await expect(count).toHaveText("1");
    await expect(cards).toHaveCount(1);
    failColumn.release();

    const retry = page.getByTestId("pipeline-refresh-retry");
    await expect(retry).toBeVisible();
    await expect(count).toHaveText("1");
    await expect(cards).toHaveCount(1);
    await expect(screening.getByText("Example Candidate")).toBeVisible();
    partialRefresh = false;
    await retry.click();
    await expect(retry).toBeHidden();
    await expect(count).toHaveText("2");
    await expect(cards).toHaveCount(2);
    await expect(screening.getByText("Candidate 2")).toBeVisible();
  } finally {
    failColumn.release();
  }
});

scenario("reads the board again after a poll that found an older read in flight", async ({ page, appLocale }) => {
  const older = latch();
  const held = latch();
  const fetch = pipelineFixture();
  let boardReads = 0;
  await page.clock.install();
  try {
    await openFixture(page, async (request) => {
      if (!new URL(request.url).pathname.endsWith("/pipeline")) return fetch(request);
      boardReads += 1;
      const read = boardReads;
      const response = await fetch(request);
      // The first read loads the board; the second follows the ended stream and stays in flight.
      if (read === 1) return response;
      const board: components["schemas"]["PipelineBoard"] = await response.json();
      if (read === 2) {
        held.release();
        await older.wait;
        return Response.json({ ...board, job: { ...board.job, title: "Older answer" } });
      }
      return Response.json({ ...board, job: { ...board.job, title: "Newer answer" } });
    });
    await held.wait;
    await switchLocale(page, appLocale);
    await expect(page.getByTestId("pipeline-live-status")).toHaveAttribute("data-live", "false");
    // The 15-second poll comes due while the older read is unanswered.
    await page.clock.fastForward(16_000);
    older.release();
    // No more time is advanced, so only the dropped poll's own follow-up can bring this.
    await expect(page.getByRole("heading", { name: "Newer answer" })).toBeVisible();
  } finally {
    older.release();
  }
});

scenario("lets a column slower than the poll finish, then reads it once more", async ({ page, appLocale }) => {
  const slow = latch();
  const held = latch();
  const silent = latch();
  let streams = 0;
  const fetch = pipelineFixture();
  let reads = 0;
  let cancelled = 0;
  const appliedColumn = (url: string) =>
    new URL(url).pathname.endsWith("/applications") && new URL(url).searchParams.get("stage_id") === ids.applied;
  page.on("requestfailed", (request) => {
    if (appliedColumn(request.url())) cancelled += 1;
  });
  await page.clock.install();
  try {
    await openFixture(page, async (request) => {
      // Only the first stream ends; a retry stays unanswered, so the polls alone ask for more.
      if (new URL(request.url).pathname.endsWith("/pipeline/events") && ++streams > 1) await silent.wait;
      if (!appliedColumn(request.url)) return fetch(request);
      reads += 1;
      held.release();
      await slow.wait;
      return fetch(request);
    });
    await held.wait;
    await switchLocale(page, appLocale);
    await expect(page.getByTestId("pipeline-live-status")).toHaveAttribute("data-live", "false");
    // Two polls come due while the column is still unanswered.
    await page.clock.fastForward(16_000);
    await page.clock.fastForward(16_000);
    slow.release();
    // No more time is advanced, so only the waiting polls can bring the second read.
    await expect.poll(() => reads).toBe(2);
    expect(cancelled).toBe(0);
  } finally {
    slow.release();
    silent.release();
  }
});

scenario("keeps a pending move when an older board read completes", async ({ page, appLocale }) => {
  const read = latch();
  const write = latch();
  const holding = latch();
  const later = latch();
  const fetch = pipelineFixture();
  let delayRead = false;
  let staleResponse: Promise<Response> | undefined;
  let boardAnswers = 0;
  page.on("requestfinished", (request) => {
    if (new URL(request.url()).pathname.endsWith("/pipeline")) boardAnswers += 1;
  });
  await page.clock.install();
  try {
    await openFixture(page, async (request) => {
      const path = new URL(request.url).pathname;
      if (delayRead && !staleResponse && path.endsWith("/pipeline")) {
        staleResponse = fetch(request);
        holding.release();
        await read.wait;
        const stale: components["schemas"]["PipelineBoard"] = await (await staleResponse).json();
        return Response.json({ ...stale, job: { ...stale.job, title: "Background read completed" } });
      }
      // The board reads again after the held read; hold that too, so the old answer stays visible.
      if (staleResponse && path.endsWith("/pipeline")) await later.wait;
      if (path.endsWith("/move-stage")) await write.wait;
      return fetch(request);
    });
    // The board reads once to appear and once more when the fixture ends its stream.
    await expect.poll(() => boardAnswers).toBeGreaterThanOrEqual(2);
    await switchLocale(page, appLocale);
    delayRead = true;
    await page.clock.fastForward(31_000);
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    await holding.wait;
    const posted = page.waitForRequest((request) => request.url().endsWith("/move-stage"));
    await page.getByTestId(`pipeline-move-${ids.application}`).click();
    await page.getByTestId(`pipeline-move-${ids.application}-${ids.screening}`).click();
    await posted;
    const screening = page.getByTestId(`pipeline-column-${ids.screening}`);
    await expect(screening.getByTestId(`pipeline-card-${ids.application}`)).toBeVisible();
    read.release();
    await expect(page.getByRole("heading", { name: "Background read completed" })).toBeVisible();
    await expect(screening.getByTestId(`pipeline-card-${ids.application}`)).toBeVisible();
    await expect(page.getByTestId(`pipeline-count-${ids.screening}`)).toHaveText("1");
    later.release();
    write.release();
    await expect(page.getByTestId(`drag-${ids.application}`)).not.toHaveAttribute("aria-disabled", "true");
  } finally {
    read.release();
    later.release();
    write.release();
  }
});

scenario(
  "Tab cancels a keyboard drag and a deliberate drop focuses a full destination",
  async ({ page, appLocale }) => {
    const fetch = pipelineFixture(1, 50);
    let writes = 0;
    let rejectMove = true;
    await openFixture(page, (request) => {
      if (new URL(request.url).pathname.endsWith("/move-stage")) {
        writes++;
        if (rejectMove) return Promise.resolve(new Response(null, { status: 422 }));
      }
      return fetch(request);
    });
    if (appLocale !== "en-US") {
      await chooseLocale(page, appLocale);
      await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
      // Start the keyboard journey with the saved locale and no dropdown focus restoration pending.
      await page.reload();
      await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
      await expect(page.getByTestId("pipeline-board")).toBeVisible();
    }
    const handle = page.getByTestId(`drag-${ids.application}`);
    async function pickUpAndTargetScreening() {
      await handle.focus();
      await expect(handle).toBeFocused();
      await page.keyboard.press("Space");
      await expect(page.getByRole("status").filter({ hasText: translate(appLocale, "pipeline.pickedUp") })).toHaveCount(
        1,
      );
      await expect(page.getByTestId("pipeline-drag-overlay")).toBeVisible();
      await page.keyboard.press("ArrowRight");
      await expect(
        page.getByRole("status").filter({
          hasText: translate(appLocale, "pipeline.targetStage", {
            stage: translate(appLocale, "pipeline.stages.screening"),
          }),
        }),
      ).toHaveCount(1);
    }

    await pickUpAndTargetScreening();
    await page.keyboard.press("Tab");
    await expect(
      page.getByRole("status").filter({ hasText: translate(appLocale, "pipeline.dragCancelled") }),
    ).toHaveCount(1);
    await expect(page.getByTestId("pipeline-drag-overlay")).toBeHidden();
    await expect(handle).toBeFocused();
    expect(writes).toBe(0);
    // A fast next keystroke must work even before the overlay has rendered.
    await page.keyboard.press("Space");
    await page.keyboard.press("ArrowRight");
    await expect(
      page.getByRole("status").filter({
        hasText: translate(appLocale, "pipeline.targetStage", {
          stage: translate(appLocale, "pipeline.stages.screening"),
        }),
      }),
    ).toHaveCount(1);
    await page.keyboard.press("Escape");
    await expect(
      page.getByRole("status").filter({ hasText: translate(appLocale, "pipeline.dragCancelled") }),
    ).toHaveCount(1);
    await expect(page.getByTestId("pipeline-drag-overlay")).toBeHidden();
    await expect(handle).toBeFocused();
    expect(writes).toBe(0);
    await pickUpAndTargetScreening();
    await page.keyboard.press("Enter");
    await expect(page.getByTestId("pipeline-move-error")).toBeVisible();
    await expect(page.getByTestId(`pipeline-column-heading-${ids.applied}`)).toBeFocused();
    await expect(handle).not.toHaveAttribute("aria-disabled", "true");
    rejectMove = false;
    await pickUpAndTargetScreening();
    await page.keyboard.press("Enter");
    await expect(page.getByTestId(`pipeline-column-heading-${ids.screening}`)).toBeFocused();
    await expect(page.getByTestId(`pipeline-count-${ids.screening}`)).toHaveText("51");
    const firstSelection = page
      .getByTestId(`pipeline-column-${ids.screening}`)
      .getByTestId(/^pipeline-select-/)
      .first();
    // The optimistic count appears before reconciliation re-enables selection.
    await expect(firstSelection).toBeEnabled();
    await expect(page.getByTestId(`pipeline-column-heading-${ids.screening}`)).toBeFocused();
    await page.keyboard.press("Tab");
    await expect(firstSelection).toBeFocused();
    expect(writes).toBe(2);
  },
);

scenario("read-only board hides application writes and denies stage settings", async ({ page }) => {
  await openFixture(page, pipelineFixture(), {
    permissions: {
      organization: ["organization.read"],
      business_units: { [ids.businessUnit]: ["applications.read", "jobs.read"] },
    },
  });
  const surface = page.getByTestId("pipeline-board");
  await expect(surface.getByTestId(`application-open-${ids.application}`)).toBeVisible();
  for (const control of [
    `drag-${ids.application}`,
    `pipeline-move-${ids.application}`,
    `pipeline-select-${ids.application}`,
    "pipeline-bulk-move",
    "pipeline-add-candidate",
    "pipeline-stage-settings",
  ]) {
    await expect(surface.getByTestId(control)).toHaveCount(0);
  }
  await page.goto(`${board}/settings`);
  await expect(page.getByTestId("forbidden-page")).toBeVisible();
  await expect(page.getByTestId("pipeline-settings")).toHaveCount(0);
});

type Rediscovery = components["schemas"]["JobRediscovery"];

const suggestionId = "20000000-0000-4000-8000-000000000001";
const rediscoveryRun: NonNullable<Rediscovery["run"]> = {
  id: "20000000-0000-4000-8000-000000000002",
  trigger: "job_opened",
  status: "succeeded",
  semantic: "unavailable",
  failure_code: null,
  created_at: "2026-01-01T00:00:00Z",
  completed_at: "2026-01-01T00:01:00Z",
};
const suggestion: Rediscovery["items"][number] = {
  id: suggestionId,
  job_id: ids.job,
  rank: 1,
  status: "suggested",
  source_channel: "talent_rediscovery",
  created_at: "2026-01-01T00:01:00Z",
  candidate: {
    id: "20000000-0000-4000-8000-000000000003",
    full_name: "Sam Sourced",
    email: null,
    phone: null,
    linkedin_url: null,
    country_code: "US",
    anonymized: false,
    masked_fields: [],
  },
  justification: {
    experience_years: 4,
    distance: null,
    matched_skills: [{ chip: "Rust", skill: "Rust", last_used: "2026-01" }],
    preferences: null,
    semantic: null,
    text: { rank: 1 },
    masked_fields: [],
  },
};

const reader = (...extra: Me["permissions"]["organization"]): Partial<Me> => ({
  permissions: {
    organization: ["organization.read"],
    business_units: { [ids.businessUnit]: ["applications.read", "jobs.read", "candidates.pii.read", ...extra] },
  },
});

/** Answers the job's rediscovery with `answers` in turn, the last one from then on. */
async function answerRediscovery(page: Page, ...answers: Rediscovery[]) {
  let reads = 0;
  await page.route("**/jobs/*/rediscovery", (route) =>
    route.fulfill({ json: answers[Math.min(reads++, answers.length - 1)] }),
  );
  return () => reads;
}

scenario("the rediscovery column reads a pending run again and is read-only without manage", async ({ page }) => {
  await answerRediscovery(
    page,
    { run: { ...rediscoveryRun, status: "pending", semantic: null, completed_at: null }, items: [] },
    { run: rediscoveryRun, items: [suggestion] },
  );
  await openFixture(page, pipelineFixture(), reader());
  const column = page.getByTestId("rediscovery-column");
  await expect(column.getByTestId("rediscovery-run")).toHaveText(translate("en-US", "pipeline.rediscovery.pending"));
  await expect(column.getByTestId(`rediscovery-contact-${suggestionId}`)).toHaveText(
    translate("en-US", "talentPool.noEmail"),
  );
  await expect(column.getByTestId("rediscovery-semantic-unavailable")).toBeVisible();
  await column.getByTestId(`rediscovery-open-${suggestionId}`).click();
  await expect(page.getByTestId("rediscovery-why-skills")).toContainText("Rust");
  await expect(page.getByTestId("rediscovery-add")).toHaveCount(0);
  await expect(page.getByTestId("rediscovery-dismiss")).toHaveCount(0);
});

scenario("an empty column says whether the job has opened", async ({ page }) => {
  await answerRediscovery(page, { run: null, items: [] });
  await openFixture(page, pipelineFixture(), reader());
  await expect(page.getByTestId("rediscovery-empty")).toHaveText(
    translate("en-US", "pipeline.rediscovery.neverOpened"),
  );
});

scenario("a refused or unpermitted viewer keeps the board, without the column", async ({ page }) => {
  let reads = 0;
  await page.route("**/jobs/*/rediscovery", (route) => {
    reads += 1;
    return route.fulfill({
      status: 403,
      contentType: "application/problem+json",
      json: { type: "urn:talvoro:problem:forbidden", title: "Forbidden", status: 403 },
    });
  });
  await openFixture(page, pipelineFixture(), reader());
  await expect.poll(() => reads).toBe(1);
  await expect(page.getByTestId("rediscovery-column")).toHaveCount(0);
  await expect(page.getByTestId(`application-open-${ids.application}`)).toBeVisible();

  await page.unroute("**/v1/me");
  await openFixture(page, pipelineFixture());
  await expect(page.getByTestId(`application-open-${ids.application}`)).toBeVisible();
  await expect(page.getByTestId("rediscovery-column")).toHaveCount(0);
  expect(reads).toBe(1);
});

scenario("an add for someone who already applied links to the application", async ({ page }) => {
  await answerRediscovery(page, { run: rediscoveryRun, items: [suggestion] });
  await page.route("**/add-plan", (route) =>
    route.fulfill({
      json: { plan_token: "plan", stage: { id: ids.applied, name: "Applied" }, automations: [] },
    }),
  );
  await page.route("**/rediscovery-suggestions/*/add", (route) =>
    route.fulfill({
      status: 409,
      contentType: "application/problem+json",
      json: {
        type: "urn:talvoro:problem:application-exists",
        title: "Application Exists",
        status: 409,
        application_id: ids.application,
      },
    }),
  );
  await openFixture(page, pipelineFixture(), reader("applications.manage"));
  await page.getByTestId(`rediscovery-open-${suggestionId}`).click();
  await page.getByTestId("rediscovery-add").click();
  await expect(page.getByTestId("rediscovery-no-automations")).toBeVisible();
  await page.getByTestId("rediscovery-add-confirm").click();
  await expect(page.getByTestId("rediscovery-add-error")).toHaveText(translate("en-US", "pipeline.error.exists"));
  await expect(page.getByTestId("rediscovery-add-confirm")).toHaveCount(0);
  await page.getByTestId("rediscovery-open-application").click();
  await expect(page.getByTestId("pipeline-application-sheet")).toBeVisible();
});

/** Answers the job's rediscovery and the add plan of its one suggestion. */
async function openSuggestion(page: Page, locale: AppOptions["appLocale"] = "en-US") {
  await answerRediscovery(page, { run: rediscoveryRun, items: [suggestion] });
  await page.route("**/add-plan", (route) =>
    route.fulfill({
      json: { plan_token: "plan", stage: { id: ids.applied, name: "Applied" }, automations: [] },
    }),
  );
  await openFixture(page, pipelineFixture(), reader("applications.manage"));
  await switchLocale(page, locale);
  await page.getByTestId(`rediscovery-open-${suggestionId}`).click();
}

const problem = (status: number, type: string) => ({
  status,
  contentType: "application/problem+json",
  json: { type: `urn:talvoro:problem:${type}`, title: type, status },
});

for (const locale of ["en-US", "pt-BR"] as const) {
  scenario.describe(`rediscovery texts in ${locale}`, () => {
    scenario.use({ appLocale: locale });

    scenario("the column says when the talent pool was searched and when it found nobody", async ({ page }) => {
      await answerRediscovery(page, { run: { ...rediscoveryRun, semantic: null }, items: [] });
      await openFixture(page, pipelineFixture(), reader());
      await switchLocale(page, locale);
      const formatted = (value: string) =>
        page.evaluate(
          ([time = "", language]) =>
            new Intl.DateTimeFormat(language, { dateStyle: "medium", timeStyle: "long" }).format(new Date(time)),
          [value, locale],
        );
      await expect(page.getByTestId("rediscovery-run")).toHaveText(
        translate(locale, "pipeline.rediscovery.completed", {
          time: await formatted(rediscoveryRun.completed_at ?? ""),
        }),
      );
      await expect(page.getByTestId("rediscovery-empty")).toHaveText(
        translate(locale, "pipeline.rediscovery.empty", { time: await formatted(rediscoveryRun.created_at) }),
      );
    });

    scenario("a failed add-plan read says that it did not load, and retries", async ({ page }, testInfo) => {
      await openSuggestion(page, locale);
      let reads = 0;
      await page.route("**/add-plan", (route) =>
        reads++ === 0 ? route.fulfill(problem(500, "internal")) : route.fallback(),
      );
      await page.getByTestId("rediscovery-add").click();
      await expect(page.getByTestId("rediscovery-plan-error")).toContainText(
        translate(locale, "pipeline.rediscovery.error.planLoadFailed"),
      );
      await expect(page.getByTestId("rediscovery-add-stage")).toHaveText("");
      await page.screenshot({ path: testInfo.outputPath(`add-plan-error-${locale}.png`), animations: "disabled" });
      await page.getByTestId("rediscovery-plan-error-retry").click();
      await expect(page.getByTestId("rediscovery-no-automations")).toBeVisible();
    });
  });
}

scenario("an offline dismiss and an offline add say that nothing was sent", async ({ page }) => {
  const writes: string[] = [];
  page.on("request", (request) => {
    if (request.method() === "POST" && request.url().includes("/rediscovery-suggestions/")) writes.push(request.url());
  });
  await openSuggestion(page);
  const nothingSent = translate("en-US", "errors.notSent");
  await actOffline(
    page,
    () => page.getByTestId("rediscovery-dismiss").click(),
    page.getByTestId("rediscovery-dismiss-error"),
    nothingSent,
  );
  await page.getByTestId("rediscovery-add").click();
  await expect(page.getByTestId("rediscovery-no-automations")).toBeVisible();
  await actOffline(
    page,
    () => page.getByTestId("rediscovery-add-confirm").click(),
    page.getByTestId("rediscovery-add-error"),
    nothingSent,
  );
  await expect(page.getByTestId("rediscovery-add-confirm")).toBeEnabled();
  expect(writes).toEqual([]);
});

for (const [status, type, message] of [
  [409, "conflict", "pipeline.rediscovery.error.decided"],
  [404, "not-found", "pipeline.rediscovery.error.gone"],
  [409, "consent-required", "pipeline.rediscovery.error.consent"],
  [410, "candidate-anonymized", "pipeline.error.anonymized"],
] as const) {
  scenario(`after a ${type} add the drawer closes and offers nothing`, async ({ page }) => {
    await openSuggestion(page);
    await page.route("**/rediscovery-suggestions/*/add", (route) => route.fulfill(problem(status, type)));
    await page.getByTestId("rediscovery-add").click();
    await page.getByTestId("rediscovery-add-confirm").click();
    await expect(page.getByTestId("rediscovery-add-error")).toHaveText(translate("en-US", message));
    await page.getByTestId("rediscovery-add-cancel").click();
    await expect(page.getByTestId("rediscovery-sheet")).toHaveCount(0);
    await expect(page.getByRole("heading", { name: translate("en-US", "pipeline.rediscovery.title") })).toBeFocused();
  });

  scenario(`after a ${type} dismiss the drawer offers no add or dismiss`, async ({ page }) => {
    await openSuggestion(page);
    await page.route("**/rediscovery-suggestions/*/dismiss", (route) => route.fulfill(problem(status, type)));
    await page.getByTestId("rediscovery-dismiss").click();
    await expect(page.getByTestId("rediscovery-dismiss-error")).toHaveText(translate("en-US", message));
    await expect(page.getByTestId("rediscovery-add")).toHaveCount(0);
    await expect(page.getByTestId("rediscovery-dismiss")).toHaveCount(0);
  });
}

for (const [status, type, message] of [
  [409, "job-state-conflict", "pipeline.error.jobConflict"],
  [409, "pipeline-not-ready", "pipeline.error.notReady"],
  [409, "conflict", "pipeline.rediscovery.error.decided"],
  [404, "not-found", "pipeline.rediscovery.error.gone"],
  [410, "candidate-anonymized", "pipeline.error.anonymized"],
] as const) {
  const kept = type === "job-state-conflict" || type === "pipeline-not-ready";
  scenario(`closing after a ${type} add plan ${kept ? "keeps" : "closes"} the drawer`, async ({ page }) => {
    await openSuggestion(page);
    await page.route("**/add-plan", (route) => route.fulfill(problem(status, type)));
    await page.getByTestId("rediscovery-add").click();
    await expect(page.getByTestId("rediscovery-add-error")).toHaveText(translate("en-US", message));
    await expect(page.getByTestId("rediscovery-add-confirm")).toHaveCount(0);
    await page.getByTestId("rediscovery-add-cancel").click();
    await expect(page.getByTestId("rediscovery-add-dialog")).toHaveCount(0);
    if (!kept) return expect(page.getByTestId("rediscovery-sheet")).toHaveCount(0);
    // A closing drawer still shows its buttons while it slides out: its state says that it stays.
    await expect(page.getByTestId("rediscovery-sheet")).toHaveAttribute("data-state", "open");
    await expect(page.getByTestId("rediscovery-dismiss")).toBeEnabled();
  });
}

for (const action of ["add", "dismiss"] as const) {
  scenario(`focus stays off the body after ${action} while the list is read slowly`, async ({ page }) => {
    const list = latch();
    await openSuggestion(page);
    await page.route("**/jobs/*/rediscovery", async (route) => {
      await list.wait;
      await route.fulfill({ json: { run: rediscoveryRun, items: [] } });
    });
    await page.route(`**/rediscovery-suggestions/*/${action}`, (route) => route.fulfill({ json: {} }));
    const heading = page.getByRole("heading", { name: translate("en-US", "pipeline.rediscovery.title") });
    try {
      await page.getByTestId(`rediscovery-${action}`).click();
      if (action === "add") await page.getByTestId("rediscovery-add-confirm").click();
      await expect(page.getByTestId("rediscovery-sheet")).toHaveCount(0);
      await expect(heading).toBeFocused();
      list.release();
      await expect(page.getByTestId(`rediscovery-card-${suggestionId}`)).toHaveCount(0);
      await expect(heading).toBeFocused();
    } finally {
      list.release();
    }
  });
}

scenario("a card that leaves while it holds the focus passes it to the column heading", async ({ page }) => {
  const list = latch();
  await openSuggestion(page);
  await page.route("**/jobs/*/rediscovery", async (route) => {
    await list.wait;
    await route.fulfill({ json: { run: rediscoveryRun, items: [] } });
  });
  await page.route("**/rediscovery-suggestions/*/add", (route) =>
    route.fulfill({ ...problem(409, "application-exists") }),
  );
  try {
    await page.getByTestId("rediscovery-add").click();
    await page.getByTestId("rediscovery-add-confirm").click();
    await page.getByTestId("rediscovery-add-cancel").click();
    await page.getByTestId("rediscovery-sheet-close").click();
    await expect(page.getByTestId(`rediscovery-open-${suggestionId}`)).toBeFocused();
    list.release();
    await expect(page.getByTestId(`rediscovery-card-${suggestionId}`)).toHaveCount(0);
    await expect(page.getByRole("heading", { name: translate("en-US", "pipeline.rediscovery.title") })).toBeFocused();
  } finally {
    list.release();
  }
});

scenario("the drawer keeps its content while it closes", async ({ page }) => {
  await openSuggestion(page);
  // A long exit, so the closing drawer can be read before it leaves.
  await page.addStyleTag({ content: '[data-testid="rediscovery-sheet"] { animation-duration: 3s !important; }' });
  await page.getByTestId("rediscovery-sheet-close").click();
  const sheet = page.getByTestId("rediscovery-sheet");
  await expect(sheet).toHaveAttribute("data-state", "closed");
  await expect(sheet.getByTestId("rediscovery-sheet-name")).toHaveText("Sam Sourced");
  await expect(sheet).toHaveCount(0);
});

scenario("drops the create-and-add continuation after the initiating session ends", async ({ page }) => {
  const response = latch();
  const fetch = pipelineFixture();
  let intakeWrites = 0;
  const candidates = (url: URL) => url.pathname === `/v1/business-units/${ids.businessUnit}/candidates`;
  await page.route(candidates, async (route) => {
    if (route.request().method() === "GET") return route.fulfill({ json: { items: [] } });
    await response.wait;
    const submitted = route.request().postDataJSON() as { full_name: string; email: string };
    return route.fulfill({
      status: 201,
      json: { ...submitted, id: ids.candidate, business_unit_id: ids.businessUnit },
    });
  });
  try {
    const me = await openFixture(
      page,
      (request) => {
        if (request.method === "POST" && new URL(request.url).pathname.endsWith("/applications")) intakeWrites++;
        return fetch(request);
      },
      {
        permissions: {
          organization: ["organization.read"],
          business_units: {
            [ids.businessUnit]: ["applications.read", "applications.manage", "candidates.manage", "jobs.read"],
          },
        },
      },
    );
    await page.getByTestId("pipeline-add-candidate").click();
    await page.getByTestId("pipeline-create-candidate").click();
    await page.getByTestId("field-candidate-full-name").fill("Delayed Candidate");
    await page.getByTestId("field-candidate-email").fill("delayed@example.test");
    const sent = page.waitForRequest((request) => request.method() === "POST" && candidates(new URL(request.url())));
    await page.getByTestId("candidate-create-submit").click();
    await sent;

    me.user = { id: ids.applied, org_role: "owner", display_name: "New Recruiter", email: "new@example.test" };
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    await expect(page.getByTestId("candidate-create-submit")).toBeHidden();
    await expect(page.getByTestId("user-menu")).toHaveAccessibleName(/New Recruiter/);
    const returned = page.waitForResponse(
      (reply) => reply.request().method() === "POST" && candidates(new URL(reply.url())),
    );
    response.release();
    expect((await returned).status()).toBe(201);

    await page.getByTestId("pipeline-add-candidate").click();
    await expect(page.getByTestId("pipeline-candidate-select")).toBeDisabled();
    await expect(page.getByTestId("pipeline-intake-error")).toHaveCount(0);
    expect(intakeWrites).toBe(0);
  } finally {
    response.release();
  }
});

scenario("a refused stream retries and polls without extending the session", async ({ page }) => {
  const fixture = pipelineFixture(2);
  const opened = latch();
  const retried = latch();
  const refreshed = latch();
  let connections = 0;
  page.on("request", (request) => {
    const url = new URL(request.url());
    if (url.pathname.endsWith("/pipeline") && request.headers()["x-veytor-background"] === "1") {
      refreshed.release();
    }
  });
  await openFixture(page, async (request) => {
    const url = new URL(request.url);
    if (url.pathname.endsWith("/pipeline/events")) {
      expect(url.searchParams.get("after")).toBe("fixture-events-position");
      connections += 1;
      if (connections === 1) opened.release();
      else retried.release();
      return new Response(null, { status: 429, headers: { "Retry-After": "10" } });
    }
    return fixture(request);
  });
  await opened.wait;
  await expect(page.getByTestId("pipeline-live-status")).toHaveAttribute("data-live", "false");
  await Promise.all([refreshed.wait, retried.wait]);
  expect(connections).toBe(2);
});
