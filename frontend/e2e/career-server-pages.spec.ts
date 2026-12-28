import type { Page } from "@playwright/test";

import { expect, test } from "./support/app-test";
import { type AppLocale, translate } from "./support/locale-bundles";

/**
 * The web app takes over a careers page the API rendered (ADR 0025 §3). The API's HTML is a fixture:
 * the built shell with the head values and the `#server-page` element the contract names.
 */
const jobPath = "/careers/acme/jobs/0192f000-0000-7000-8000-000000000001";
const title = "Night Nurse - Acme Health";
const description = "Care for people.";
const posting = { "@context": "https://schema.org", "@type": "JobPosting", title: "Night Nurse" };

const job = {
  id: "0192f000-0000-7000-8000-000000000001",
  title: "Night Nurse",
  language: "en-US",
  description: `${description}\n\n${"We work in small teams.\n\n".repeat(60)}`,
  requirements: [],
  career_site_slug: null,
  business_unit: { display_name: "Acme Health" },
  department: null,
  location: { country_code: "US", city: "Austin", subdivision: null },
  workplace_type: "onsite",
  contract_type: null,
  salary: null,
  posting_json_ld: posting,
};

/** Serves the server page for the job's address, and answers the public API once `release` runs. */
async function serverRenderedJob(page: Page, locale: AppLocale, { found = true } = {}) {
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.addInitScript((stored) => {
    localStorage.setItem("veytor.locale", stored);
    const titles: string[] = [];
    Object.assign(window, { titles });
    new MutationObserver(() => {
      if (document.title && titles.at(-1) !== document.title) titles.push(document.title);
    }).observe(document, { subtree: true, childList: true, characterData: true });
  }, locale);
  await page.route(`**${jobPath}`, async (route) => {
    const shell = await (await route.fetch()).text();
    const canonical = new URL(jobPath, route.request().url()).href;
    const body = shell
      .replace("<title>Veytor</title>", `<title>${title}</title>`)
      .replace(/(<meta name="description" content=")[^"]*/, `$1${description}`)
      .replace(/(<meta property="og:title" content=")[^"]*/, `$1${title}`)
      .replace(/(<meta property="og:description" content=")[^"]*/, `$1${description}`)
      .replace("</head>", `<link rel="canonical" href="${canonical}"/></head>`)
      .replace(
        "<body>",
        `<body><div id="server-page" lang="en-US"><h1>${job.title}</h1><p>${description}</p>` +
          `<p><a href="/careers/acme">All open jobs</a></p>${"<p>We work in small teams.</p>".repeat(60)}` +
          `<script type="application/ld+json">${JSON.stringify(posting)}</script></div>`,
      );
    await route.fulfill({ contentType: "text/html; charset=utf-8", body });
  });
  await page.route("**/v1/countries", (route) => route.fulfill({ json: { countries: [] } }));
  await page.route("**/v1/public/**", async (route) => {
    await held;
    await route.fulfill(
      found
        ? { json: job }
        : { status: 404, contentType: "application/problem+json", json: { title: "not found", status: 404 } },
    );
  });
  return { release };
}

const postings = (page: Page) => page.locator('script[type="application/ld+json"]');
const titles = (page: Page) => page.evaluate(() => (window as unknown as { titles: string[] }).titles);

test("takes over a server-rendered job page", async ({ page, monitor, appLocale }, testInfo) => {
  const api = await serverRenderedJob(page, appLocale);
  const apiAsked = page.waitForRequest("**/v1/public/**");
  await page.goto(jobPath);
  await apiAsked;

  // While the app loads, the server's page is all the visitor sees.
  await expect(page.locator("#server-page")).toBeVisible();
  await expect(page.getByTestId("careers-loading")).toBeHidden();
  await expect(page.locator("h1:visible")).toHaveCount(1);
  await expect(postings(page)).toHaveCount(1);
  const link = page.getByRole("link", { name: "All open jobs" });
  await link.focus();
  await page.evaluate(() => window.scrollTo(0, 400));
  api.release();

  await expect(page.getByTestId("careers-job")).toBeVisible();
  await expect(page.locator("#server-page")).toHaveCount(0);
  await expect(page.locator("h1")).toHaveCount(1);
  await expect(postings(page)).toHaveCount(1);
  await expect(page.getByTestId("careers-back")).toBeFocused();
  expect(await page.evaluate(() => window.scrollY)).toBe(400);
  await expect(page.locator('meta[name="description"]')).toHaveCount(1);
  await expect(page.locator('meta[name="description"]')).toHaveAttribute("content", description);
  await expect(page.locator('meta[property="og:title"]')).toHaveCount(1);
  await expect(page.locator('meta[property="og:title"]')).toHaveAttribute("content", title);
  await expect(page.locator('meta[property="og:description"]')).toHaveCount(1);
  await expect(page.locator('link[rel="canonical"]')).toHaveCount(1);
  expect(await titles(page)).toEqual([title]);
  expect(monitor.consoleErrors).toEqual([]);
  expect(monitor.pageErrors).toEqual([]);
  await page.screenshot({ path: testInfo.outputPath("taken-over.png") });

  // Leaving the page takes the server's values with it.
  await page.getByTestId("careers-apply").click();
  await expect(page).toHaveURL(/\/apply$/);
  await expect(page).not.toHaveTitle(title);
  await expect(page.locator('link[rel="canonical"]')).toHaveCount(0);
});

test("removes the server's page when the visitor leaves before the app is ready", async ({ page, appLocale }) => {
  const api = await serverRenderedJob(page, appLocale);
  const apiAsked = page.waitForRequest("**/v1/public/**");
  await page.goto(jobPath);
  await apiAsked;
  await expect(page.locator("#server-page")).toBeVisible();
  await page.evaluate(() => {
    history.pushState({}, "", "/careers/other");
  });
  await expect(page.locator("#server-page")).toHaveCount(0);
  api.release();
});

test("shows its own not-found page in place of the server's page", async ({ page, appLocale }) => {
  const api = await serverRenderedJob(page, appLocale, { found: false });
  await page.goto(jobPath);
  api.release();
  await expect(page.getByTestId("careers-not-found")).toHaveText(translate(appLocale, "jobs.careers.notFoundTitle"));
  await expect(page.locator("#server-page")).toHaveCount(0);
  await expect(page.locator("h1")).toHaveCount(1);
  await expect(postings(page)).toHaveCount(0);
  await expect(page).not.toHaveTitle(title);
});

test.describe("without JavaScript", () => {
  test.use({ javaScriptEnabled: false });

  test("the server's page is readable", async ({ page }) => {
    // No init script runs here, so the stored language does not matter.
    await serverRenderedJob(page, "en-US");
    await page.goto(jobPath);
    await expect(page.locator("#server-page h1")).toBeVisible();
    await expect(page.getByRole("link", { name: "All open jobs" })).toBeVisible();
    await expect(page.locator("h1")).toHaveCount(1);
  });
});
