import { expect, test } from "./support/app-test";

const HEADER_HEIGHT_PX = 80;

test("the app header fits the viewport on desktop, tablet, and mobile", async ({ app, page }, testInfo) => {
  const height = 900;
  await page.setViewportSize({ width: 1440, height });
  await app.open("/");
  await expect(page.getByTestId("page-overview")).toBeVisible();

  const header = page.getByTestId("app-header");
  const userMenu = header.getByTestId("user-menu");
  await expect(userMenu).toBeVisible();
  await page.evaluate(() => document.fonts.ready.then(() => undefined));

  for (const width of [1440, 1024, 768, 390]) {
    await test.step(`Fit the app shell at ${width}px`, async () => {
      await page.setViewportSize({ width, height });
      await expect.soft.poll(() => page.evaluate(() => document.documentElement.scrollWidth)).toBe(width);
      if (width >= 1024) {
        expect.soft(Math.round((await header.boundingBox())?.height ?? 0)).toBe(HEADER_HEIGHT_PX);
      }
      await page.screenshot({ path: testInfo.outputPath(`app-header-${width}-${testInfo.project.name}.png`) });
    });
  }
});

test("the page title and actions keep their room on tablets and laptops", async ({ app, page }) => {
  await app.open("/settings/business-units");
  const header = page.getByTestId("app-header");
  const title = header.locator('[aria-current="page"]');
  await expect(title).toHaveText(app.t("nav.settingsBusinessUnits"));
  await page.evaluate(() => document.fonts.ready.then(() => undefined));

  for (const width of [768, 1024, 1280, 1440]) {
    await test.step(`Read the page title at ${width}px`, async () => {
      await page.setViewportSize({ width, height: 900 });
      await expect.poll(() => title.evaluate((node) => node.scrollWidth - node.clientWidth)).toBeLessThanOrEqual(0);

      // Every part of the breadcrumb stays on one line and ends before the search button starts.
      const trigger = header.getByTestId("command-palette-trigger");
      await expect(trigger).toHaveAccessibleName(app.t("shell.commandPalette.trigger"));
      const search = await trigger.boundingBox();
      for (const item of await header.locator('[data-slot="breadcrumb-item"]:visible').all()) {
        const box = await item.boundingBox();
        expect(box && search && box.x + box.width <= search.x, `breadcrumb under the search at ${width}px`).toBe(true);
        expect(box?.height).toBeLessThanOrEqual(24);
      }

      // The page's own action stays on the screen, clear of the heading.
      const heading = await page.getByRole("heading", { level: 1 }).boundingBox();
      const action = page.getByTestId("business-unit-create");
      await expect(action).toBeInViewport({ ratio: 1 });
      const button = await action.boundingBox();
      const apart =
        (heading && button && (heading.x + heading.width <= button.x || heading.y + heading.height <= button.y)) ??
        false;
      expect(apart, `heading under the action at ${width}px`).toBe(true);
    });
  }
});

test("the open page stays marked in sight in the menu and in the settings row", async ({ app, page }) => {
  await page.setViewportSize({ width: 768, height: 640 });
  await app.open("/settings/license");
  const settings = page.getByTestId("settings-subnav");
  await expect(settings.locator('[aria-current="page"]')).toHaveText(app.t("nav.settingsLicense"));
  await expect(settings.locator('[aria-current="page"]')).toBeInViewport({ ratio: 1 });

  await app.open("/talent-pool");
  const menu = page.getByTestId("sidebar-content");
  await expect(menu.locator('[aria-current="page"]')).toHaveText(app.t("nav.talentPool"));
  await expect(menu.locator('[aria-current="page"]')).toBeInViewport({ ratio: 1 });
});
