import { expect, test } from "./support/app-test";

const HEADER_HEIGHT_PX = 52;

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
