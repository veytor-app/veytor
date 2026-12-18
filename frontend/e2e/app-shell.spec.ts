import type { Page } from "@playwright/test";

import { type AppTheme, expect, test } from "./support/app-test";
import { focusRingUsesRingToken } from "./support/audits";
import { translate } from "./support/locale-bundles";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const BRAND_DIR = join(import.meta.dirname, "..", "..", "assets", "brand");
const SIDEBAR_EXPANDED_PX = 240;
const SIDEBAR_COLLAPSED_PX = 56;
const HEADER_HEIGHT_PX = 52;
const WORKSPACE_NAV = ["overview", "jobs", "candidates", "pipeline", "interviews", "inbox", "documents"] as const;

const BACKGROUND: Record<AppTheme, string> = { light: "rgb(248, 250, 252)", dark: "rgb(9, 9, 11)" };

function oppositeTheme(theme: AppTheme): AppTheme {
  return theme === "dark" ? "light" : "dark";
}

async function sidebarWidth(page: Page): Promise<number> {
  const box = await page.getByTestId("app-sidebar").boundingBox();
  return Math.round(box?.width ?? 0);
}

/** Presses Tab (or Shift+Tab) until the element with `testId` has focus; fails after `maxPresses`. */
async function tabTo(page: Page, testId: string, { backwards = false, maxPresses = 40 } = {}): Promise<void> {
  for (let press = 0; press < maxPresses; press += 1) {
    await page.keyboard.press(backwards ? "Shift+Tab" : "Tab");
    const focused = await page.evaluate(() => document.activeElement?.getAttribute("data-testid") ?? null);
    if (focused === testId) {
      return;
    }
  }
  throw new Error(`Tab never reached ${testId}`);
}

test.describe("App shell", () => {
  test("Overview renders the branded shell", async ({ app, page, appTheme }, testInfo) => {
    await app.open("/");

    const overview = page.getByTestId("page-overview");
    await expect(overview).toBeVisible();
    const { displayName } = await app.ownerNames();
    const firstName = displayName.trim().split(/\s+/)[0] ?? "";
    await expect(overview.getByRole("heading", { level: 1 })).toHaveText(
      app.t("overview.greeting", { name: firstName }),
    );
    await expect(page.getByTestId("overview-greeting-name")).toHaveText(firstName);
    // One `main` landmark per page.
    await expect(page.getByRole("main")).toHaveCount(1);
    await expect(page.getByRole("main")).toContainText(app.t("overview.subtitle"));
    await expect(page.getByTestId("overview-attention")).toBeVisible();
    await expect(page.getByTestId("overview-attention")).toContainText(app.t("overview.attention.title"));
    const attentionEmpty = page.getByTestId("overview-attention-empty");
    await expect(attentionEmpty).toBeVisible();
    await expect(attentionEmpty.locator("svg")).toBeVisible();
    await expect(attentionEmpty).toHaveText(app.t("overview.attention.empty"));
    await expect(page.getByTestId("overview-upcoming")).toBeVisible();
    await expect(page.getByTestId("active-business-unit")).toBeVisible();

    // AC-S1: the theme's mark, every Workspace link plus Settings, and the active link.
    const mark = page.getByTestId(appTheme === "dark" ? "sidebar-mark-dark-theme" : "sidebar-mark-light-theme");
    await expect(mark).toBeVisible();
    await expect(mark).toHaveAttribute("src", appTheme === "dark" ? "/veytor-mark-light.svg" : "/veytor-mark-dark.svg");
    await expect(
      page.getByTestId(appTheme === "dark" ? "sidebar-mark-light-theme" : "sidebar-mark-dark-theme"),
    ).toBeHidden();
    expect(await mark.evaluate((image: HTMLImageElement) => image.complete && image.naturalWidth > 0)).toBe(true);
    for (const key of WORKSPACE_NAV) {
      await expect(page.getByTestId(`nav-${key}`)).toHaveText(app.t(`nav.${key}`));
    }
    await expect(page.getByTestId("nav-settings")).toHaveText(app.t("nav.settings"));
    await expect(page.getByTestId("nav-overview")).toHaveAttribute("aria-current", "page");
    await expect(page.locator('[data-testid^="nav-"][aria-current="page"]')).toHaveCount(1);

    // AC-S2 / AC-S3: geometry, sticky header, breadcrumb in the active locale.
    expect(await sidebarWidth(page)).toBe(SIDEBAR_EXPANDED_PX);
    const header = page.getByTestId("app-header");
    expect(Math.round((await header.boundingBox())?.height ?? 0)).toBe(HEADER_HEIGHT_PX);
    await expect(header).toHaveCSS("position", "sticky");
    await expect(header).toHaveCSS("top", "0px");
    await expect(page.getByTestId("breadcrumb")).toHaveText(
      new RegExp(`${app.t("nav.groups.workspace")}\\s*${app.t("nav.overview")}`),
    );

    await app.expectGlobalCriteria("nav.overview");
    await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    await page.screenshot({ path: testInfo.outputPath(`overview-${testInfo.project.name}.png`), fullPage: true });
  });

  test("an unknown path renders the not-found page with a working link home", async ({ app, page }, testInfo) => {
    await app.open("/no-such-page/at-all");

    const notFound = page.getByTestId("page-not-found");
    await expect(notFound).toBeVisible();
    await expect(notFound.getByRole("heading", { level: 1 })).toHaveText(app.t("errors.notFound.title"));
    await expect(page.getByTestId("breadcrumb")).toHaveText(app.t("errors.notFound.title"));
    await expect(page.locator('[data-testid^="nav-"][aria-current="page"]')).toHaveCount(0);
    await app.expectGlobalCriteria("errors.notFound.title");
    await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    await page.screenshot({ path: testInfo.outputPath(`not-found-${testInfo.project.name}.png`), fullPage: true });

    await page.getByTestId("not-found-home-link").click();
    await expect(page).toHaveURL("/");
    await expect(page.getByTestId("page-overview")).toBeVisible();
    await expect(page).toHaveTitle(app.t("common.titleTemplate", { page: app.t("nav.overview") }));
    expect(app.monitor.consoleErrors).toEqual([]);
  });

  test("the sidebar collapses to 56px, expands to 240px, and remembers its state", async ({ app, page }) => {
    await app.open("/");
    const toggle = page.getByTestId("sidebar-toggle");
    await expect(toggle).toHaveAccessibleName(app.t("shell.toggleSidebar"));

    await toggle.click();
    await expect.poll(() => sidebarWidth(page)).toBe(SIDEBAR_COLLAPSED_PX);
    await expect(page.getByTestId("sidebar-home")).toBeVisible();

    await page.reload();
    await expect(page.getByTestId("page-overview")).toBeVisible();
    await expect.poll(() => sidebarWidth(page)).toBe(SIDEBAR_COLLAPSED_PX);

    await page.getByTestId("sidebar-toggle").click();
    await expect.poll(() => sidebarWidth(page)).toBe(SIDEBAR_EXPANDED_PX);
    await page.reload();
    await expect(page.getByTestId("page-overview")).toBeVisible();
    await expect.poll(() => sidebarWidth(page)).toBe(SIDEBAR_EXPANDED_PX);
    expect(app.monitor.consoleErrors).toEqual([]);
  });

  test("the theme toggle persists and the theme applies before the first paint", async ({ app, page, appTheme }) => {
    await app.open("/");
    const next = oppositeTheme(appTheme);
    await expect(page.locator("body")).toHaveCSS("background-color", BACKGROUND[appTheme]);

    const toggle = page.getByTestId("theme-toggle");
    await expect(toggle).toHaveAccessibleName(app.t(next === "dark" ? "theme.switchToDark" : "theme.switchToLight"));
    await toggle.click();
    await app.expectTheme(next);
    await expect(page.locator("body")).toHaveCSS("background-color", BACKGROUND[next]);
    expect(await page.evaluate(() => localStorage.getItem("talvoro.theme"))).toBe(next);
    expect(app.monitor.consoleErrors).toEqual([]);

    // With every script bundle blocked, only the inline head script can apply the stored theme and
    // locale: the reloaded page paints the chosen theme with no flash of the system theme.
    await page.route("**/assets/*.js", (route) => route.abort());
    await page.reload({ waitUntil: "domcontentloaded" });
    await app.expectTheme(next);
    await expect(page.locator("body")).toHaveCSS("background-color", BACKGROUND[next]);
    await expect(page.locator("html")).toHaveAttribute("lang", app.locale);
  });

  test("the locale switcher switches without a reload and persists", async ({ app, page }) => {
    await app.open("/");
    const other = app.locale === "en-US" ? "pt-BR" : "en-US";
    const switcher = page.getByTestId("locale-switcher");
    await expect(switcher).toHaveText(app.t(`locale.${app.locale}`));

    // A marker on `window` survives only if the page is never reloaded.
    const greetingName = (await page.getByTestId("overview-greeting-name").textContent()) ?? "";
    await page.evaluate(() => Object.assign(window, { __noReload: true }));
    await app.switchLocale(other);
    const overviewHeading = translate(other, "overview.greeting", { name: greetingName });
    await expect(page.getByTestId("page-overview").getByRole("heading", { level: 1 })).toHaveText(overviewHeading);
    await expect(page).toHaveTitle(
      translate(other, "common.titleTemplate", { page: translate(other, "nav.overview") }),
    );
    expect(await page.evaluate(() => Reflect.get(window, "__noReload"))).toBe(true);

    await page.reload();
    await expect(page.locator("html")).toHaveAttribute("lang", other);
    await expect(page.getByTestId("locale-switcher")).toHaveText(translate(other, `locale.${other}`));
    expect(app.monitor.consoleErrors).toEqual([]);
  });

  test("the sidebar, theme toggle, and locale switcher work with the keyboard only", async ({
    app,
    page,
    appTheme,
  }) => {
    await app.open("/no-such-page");
    await expect(page.getByTestId("page-not-found")).toBeVisible();

    // Every sidebar link takes focus in order with a visible --ring focus ring (AC-S5).
    for (const key of [...WORKSPACE_NAV, "settings"]) {
      await tabTo(page, `nav-${key}`);
      // The ring fades in with a CSS transition, so poll until it is fully painted.
      await expect.poll(() => focusRingUsesRingToken(page)).toBe(true);
    }
    // Shift+Tab walks back to Overview, and Enter navigates.
    await tabTo(page, "nav-overview", { backwards: true });
    await page.keyboard.press("Enter");
    await expect(page.getByTestId("page-overview")).toBeVisible();

    // Theme toggle: Enter switches the theme.
    await tabTo(page, "theme-toggle");
    // The ring fades in with a CSS transition, so poll until it is fully painted.
    await expect.poll(() => focusRingUsesRingToken(page)).toBe(true);
    await page.keyboard.press("Enter");
    await app.expectTheme(oppositeTheme(appTheme));

    // Locale switcher: Enter opens, arrows move, Enter selects, Esc closes and restores focus.
    const other = app.locale === "en-US" ? "pt-BR" : "en-US";
    await tabTo(page, "locale-switcher");
    // The ring fades in with a CSS transition, so poll until it is fully painted.
    await expect.poll(() => focusRingUsesRingToken(page)).toBe(true);
    await page.keyboard.press("Enter");
    const menu = page.getByTestId("locale-menu");
    await expect(menu).toBeVisible();
    // Only the active locale shows the radio indicator, and it renders with a real size.
    const indicator = (locale: string) =>
      page.getByTestId(`locale-option-${locale}`).locator('[data-slot="dropdown-menu-radio-indicator"]');
    await expect(indicator(app.locale)).toBeVisible();
    await expect(indicator(other)).toHaveCount(0);
    // The menu focuses its first item (en-US); the arrow keys move between items.
    await expect(page.getByTestId("locale-option-en-US")).toBeFocused();
    await page.keyboard.press("ArrowDown");
    await expect(page.getByTestId("locale-option-pt-BR")).toBeFocused();
    if (other === "en-US") {
      await page.keyboard.press("ArrowUp");
    }
    await expect(page.getByTestId(`locale-option-${other}`)).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(page.locator("html")).toHaveAttribute("lang", other);
    await expect(menu).toBeHidden();

    await page.getByTestId("locale-switcher").focus();
    await page.keyboard.press("Enter");
    await expect(page.getByTestId("locale-menu")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(page.getByTestId("locale-menu")).toBeHidden();
    await expect(page.getByTestId("locale-switcher")).toBeFocused();
    expect(app.monitor.consoleErrors).toEqual([]);
  });

  test("the favicon and OG image are the shipped brand assets", async ({ app, page }) => {
    await app.open("/");

    const assets: [string, string][] = [
      ['link[rel="icon"][type="image/svg+xml"]', "favicon.svg"],
      ['link[rel="icon"][type="image/png"]', "favicon-32.png"],
      ['link[rel="apple-touch-icon"]', "apple-touch-icon-180.png"],
    ];
    for (const [selector, file] of assets) {
      await expect(page.locator(selector)).toHaveAttribute("href", `/${file}`);
    }
    await expect(page.locator('meta[property="og:image"]')).toHaveAttribute("content", "/og-image-1200x630.png");

    for (const file of [...assets.map(([, name]) => name), "og-image-1200x630.png", "veytor-mark-dark.svg"]) {
      const response = await page.request.get(`/${file}`);
      expect(response.ok()).toBe(true);
      expect(
        Buffer.compare(await response.body(), readFileSync(join(BRAND_DIR, file))),
        `${file} is byte-identical`,
      ).toBe(0);
    }
  });
});
