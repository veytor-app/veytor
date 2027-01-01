import type { Page } from "@playwright/test";

import { expect, test } from "./support/app-test";
import { createActiveUnit, createOpenJob, publishSite, visitorOnPhone } from "./support/career-journey";
import { careerSiteFixtureIds, serveAppShell, useCareerSiteFixture } from "./support/career-site";
import { fastApplyForm } from "./support/fast-apply";
import { type AppLocale, translate } from "./support/locale-bundles";
import { OwnerApi } from "./support/team-api";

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

type ServerPage = { title: string; description?: string; heading: string; lang: string; extra?: string };

/** Answers the address with the built shell, filled in as ADR 0025 §3 says. */
async function serveServerPage(page: Page, path: string, server: ServerPage) {
  await page.route(`**${path}`, async (route) => {
    const canonical = new URL(path, route.request().url()).href;
    const shell = await route.fetch({ url: new URL("/", route.request().url()).href });
    let body = (await shell.text())
      .replace("<title>Veytor</title>", `<title>${server.title}</title>`)
      .replace(/(<meta property="og:title" content=")[^"]*/, `$1${server.title}`)
      .replace("</head>", `<link rel="canonical" href="${canonical}"/></head>`)
      .replace(
        "<body>",
        `<body><div id="server-page" lang="${server.lang}"><h1>${server.heading}</h1><p>${server.description ?? ""}</p>` +
          `<p><a href="/careers/acme">All open jobs</a></p>${"<p>We work in small teams.</p>".repeat(60)}` +
          `${server.extra ?? ""}</div>`,
      );
    if (server.description) {
      body = body
        .replace(/(<meta name="description" content=")[^"]*/, `$1${server.description}`)
        .replace(/(<meta property="og:description" content=")[^"]*/, `$1${server.description}`);
    }
    await route.fulfill({ contentType: "text/html; charset=utf-8", body });
  });
}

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
  await serveServerPage(page, jobPath, {
    title,
    description,
    heading: job.title,
    lang: "en-US",
    extra: `<a href="${jobPath}/apply">Apply</a><script type="application/ld+json">${JSON.stringify(posting)}</script>`,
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
  await expectApplyHead(page);
});

test("keeps one posting while the visitor holds the server's Apply link", async ({ page, appLocale }) => {
  const api = await serverRenderedJob(page, appLocale);
  const requested = page.waitForRequest("**/v1/public/**");
  await page.goto(jobPath);
  await requested;
  const link = page.locator("#server-page").getByRole("link", { name: "Apply" });
  await link.focus();
  await link.scrollIntoViewIfNeeded();
  const box = await link.boundingBox();
  if (!box) throw new Error("The server's Apply link is missing");
  const touch = await page.context().newCDPSession(page);
  await touch.send("Input.dispatchTouchEvent", {
    type: "touchStart",
    touchPoints: [{ x: box.x + box.width / 2, y: box.y + box.height / 2 }],
  });
  api.release();
  await expect(page.getByTestId("careers-job")).toBeAttached();
  await expect(link).toBeAttached();
  await expect(postings(page)).toHaveCount(1);
  await expect(page.getByTestId("careers-json-ld")).toBeAttached();

  await touch.send("Input.dispatchTouchEvent", { type: "touchCancel", touchPoints: [] });
  await expect(page.locator("#server-page")).toHaveCount(0);
  await expect(page.getByTestId("careers-apply")).toBeFocused();
  await expect(postings(page)).toHaveCount(1);
});

/** The application form is another page: it must not call itself a copy of the job page. */
async function expectApplyHead(page: Page) {
  await page.route("**/v1/public/**/application-form?*", (route) => route.fulfill({ json: fastApplyForm }));
  await page.getByTestId("careers-apply").click();
  await expect(page.getByTestId("apply-form")).toBeVisible();
  await expect(page).toHaveTitle("Veytor");
  await expect(page.locator('link[rel="canonical"]')).toHaveCount(0);
}

test("gives the next page its own head after a job page the server did not render", async ({ page }) => {
  await serveAppShell(page);
  await page.route("**/v1/countries", (route) => route.fulfill({ json: { countries: [] } }));
  await page.route("**/v1/public/**", (route) => route.fulfill({ json: job }));
  await page.goto(jobPath);
  await expect(page).toHaveTitle(title);
  await expect(page.locator('link[rel="canonical"]')).toHaveCount(1);
  await expectApplyHead(page);
});

test("leaves a visitor who scrolled before the scripts loaded where they are", async ({ page, appLocale }) => {
  const api = await serverRenderedJob(page, appLocale);
  let release = () => {};
  const scripts = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/assets/*.js", async (route) => {
    await scripts;
    await route.fallback();
  });
  await page.goto(jobPath, { waitUntil: "commit" });
  await expect(page.locator("#server-page h1")).toBeVisible();
  await page.evaluate(() => window.scrollTo(0, 600));
  release();
  api.release();
  await expect(page.getByTestId("careers-job")).toBeVisible();
  await expect(page.locator("#server-page")).toHaveCount(0);
  expect(await page.evaluate(() => window.scrollY)).toBe(600);
});

for (const input of ["tap", "click"] as const) {
  test(`the first ${input} opens a job when the roles arrive during the press`, async ({
    app,
    account,
    browser,
  }, testInfo) => {
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const visitor = await visitorOnPhone(browser, app, testInfo);
    try {
      await app.signIn();
      const unit = await createActiveUnit(app, owner);
      const job = await createOpenJob(app, unit, "Product Engineer");
      const site = await publishSite(app, unit);
      const { page } = visitor;
      const roles = "**/v1/public/organizations/*/jobs?career_site=*";
      let release = () => {};
      const held = new Promise<void>((resolve) => {
        release = resolve;
      });
      await page.route(roles, async (route) => {
        await held;
        await route.continue();
      });
      const requested = page.waitForRequest(roles);
      await page.goto(site);
      await requested;
      const link = page.getByRole("link", { name: job.title });
      await link.scrollIntoViewIfNeeded();
      const box = await link.boundingBox();
      if (!box) throw new Error("The job link is missing");
      const touch = input === "tap" ? await page.context().newCDPSession(page) : undefined;
      const point = { x: box.x + box.width / 2, y: box.y + box.height / 2 };
      if (touch) {
        await touch.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [point] });
      } else {
        await page.mouse.move(point.x, point.y);
        await page.mouse.down();
      }
      release();
      // Let the app render the returned roles before the visitor releases the link.
      await expect(page.getByTestId(`career-role-${job.id}`)).toBeAttached();
      if (touch) {
        await touch.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
      } else {
        await page.mouse.up();
      }
      await expect(page).toHaveURL(`/careers/${account.organizationSlug}/jobs/${job.id}`);
      await expect(page.getByTestId("careers-apply")).toBeVisible();
      expect(visitor.errors).toEqual([]);
    } finally {
      await visitor.close();
      await owner.dispose();
    }
  });
}

const organizationPath = `/careers/${careerSiteFixtureIds.organizationSlug}`;
const namedPages = [
  {
    kind: "site page with a roles board",
    path: `${organizationPath}/${careerSiteFixtureIds.careerSiteSlug}`,
    server: { title: "Northstar", description: "Make work better", heading: "Build with us", lang: "en-US" },
    ready: "career-block-open_roles_board",
  },
  {
    kind: "organization page",
    path: organizationPath,
    server: { title: "Northstar", heading: "Northstar", lang: "en-US" },
    ready: "careers-list",
  },
];

for (const { kind, path, server, ready } of namedPages) {
  test(`takes over a server-rendered ${kind}`, async ({ page, monitor }) => {
    await useCareerSiteFixture(page, { published: true });
    await page.route("**/v1/countries", (route) => route.fulfill({ json: { countries: [] } }));
    await serveServerPage(page, path, server);
    let release = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    await page.route("**/v1/public/**", async (route) => {
      await held;
      await route.fallback();
    });
    const apiAsked = page.waitForRequest("**/v1/public/**");
    await page.goto(path);
    await apiAsked;
    await expect(page.locator("#server-page")).toBeVisible();
    release();

    await expect(page.getByTestId(ready)).toBeVisible();
    await expect(page.locator("#server-page")).toHaveCount(0);
    await expect(page.locator("h1:visible")).toHaveCount(1);
    await expect(page).toHaveTitle(server.title);
    await expect(page.locator('meta[name="description"]')).toHaveCount(1);
    if (server.description) {
      await expect(page.locator('meta[name="description"]')).toHaveAttribute("content", server.description);
    }
    await expect(page.locator('meta[property="og:title"]')).toHaveCount(1);
    await expect(page.locator('link[rel="canonical"]')).toHaveCount(1);
    await expect(page.locator('link[rel="canonical"]')).toHaveAttribute("href", new URL(path, page.url()).href);
    expect(monitor.consoleErrors).toEqual([]);
    expect(monitor.pageErrors).toEqual([]);
  });
}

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
