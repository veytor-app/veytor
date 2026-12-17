import { expect, type Locator, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { translate } from "./support/locale-bundles";
import { pipelineFixtureIds as ids, installPipelineFixture, pipelineFixture } from "./support/pipeline";

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});
const board = `/jobs/${ids.job}/pipeline`;

async function openFixture(page: Page, fetchPipeline: ReturnType<typeof pipelineFixture>) {
  const me: components["schemas"]["Me"] = {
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
    permissions: {
      organization: ["organization.read"],
      business_units: { [ids.businessUnit]: ["applications.read", "applications.manage", "jobs.read", "jobs.manage"] },
    },
    user: { id: ids.candidate, org_role: "owner", display_name: "Example Recruiter", email: "recruiter@example.test" },
  };
  await page.route("**/v1/me", (route) => route.fulfill({ json: me }));
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
  await installPipelineFixture(page, fetchPipeline);
  await page.goto(board);
  await expect(page.getByTestId("pipeline-board")).toBeVisible();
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
    if (appLocale !== "en-US") {
      await page.getByTestId("locale-switcher").click();
      await page.getByTestId(`locale-option-${appLocale}`).click();
      await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
    }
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
    await handle.focus();
    await expect(handle).toBeFocused();
    await page.keyboard.press("Space");
    await page.keyboard.press("ArrowRight");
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
    await page.getByTestId("pipeline-stage-save").click();
    const stage = page.getByTestId(/^pipeline-stage-[0-9a-f-]+$/).filter({ hasText: "Technical test" });
    await expect(stage).toBeVisible();
    await stage.getByTestId(/^pipeline-stage-rename-/).click();
    await page.getByTestId("pipeline-stage-name").fill("Technical exercise");
    await page.getByTestId("pipeline-stage-save").click();
    const renamed = page.getByTestId(/^pipeline-stage-[0-9a-f-]+$/).filter({ hasText: "Technical exercise" });
    await expect(renamed).toBeVisible();
    await renamed.getByTestId(/^pipeline-stage-automation-/).click();
    await page.getByTestId("pipeline-automation-add").click();
    await page.getByTestId("pipeline-automation-subject-0").fill("Update for {{candidate_name}}");
    await page.getByTestId("pipeline-automation-body-0").fill("Thank you for applying to {{job_title}}.");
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
      await expect.poll(() => scroll.evaluate((node) => node.scrollHeight)).toBeGreaterThanOrEqual(pageIndex * 50 * 88);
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

scenario("rolls back a stale bulk move and names only the conflicting application", async ({ page, context }) => {
  let release: () => void = () => undefined;
  const responseGate = new Promise<void>((resolve) => {
    release = resolve;
  });
  const fetch = pipelineFixture(2);
  const intercepted: typeof fetch = async (request) => {
    if (new URL(request.url).pathname.endsWith(`/jobs/${ids.job}/applications/move-stage`)) {
      await responseGate;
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
    release();
    const warning = page.getByTestId("pipeline-move-error");
    await expect(warning).toContainText("Example Candidate");
    await expect(warning).not.toContainText("Candidate 2");
    await expect(rejected.getByTestId(/^pipeline-card-/)).toHaveCount(0);
    await expect(screening.getByText("Example Candidate")).toBeVisible();
    await expect(applied.getByText("Candidate 2")).toBeVisible();
  } finally {
    release();
    await peer.close();
  }
});
