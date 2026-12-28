/**
 * Proves the page monitor every scenario relies on: it fails a test on any undeclared same-origin
 * or API response with status >= 400, and it watches the base the API client actually uses.
 */

import { expect, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { accountFor } from "./support/accounts";
import { apiBaseUrl } from "./support/api-base";
import { PageMonitor } from "./support/audits";
import { candidatesListRequests } from "./support/candidates";
import { interviewsListRequests } from "./support/interviews-list";
import { jobsListRequests } from "./support/jobs-list";
import { overviewRequests } from "./support/overview";
import { signInThroughApi } from "./support/session";
import { randomUUID } from "node:crypto";

const MISSING = "/__monitor-probe/missing";
const BROKEN = "/__monitor-probe/broken";
const HEALTH = "/health";
// Not stubbed: the static server itself answers, as it would for a broken build.
const MISSING_SCRIPT = "/assets/__monitor-probe-missing.js";
const MISSING_STYLE = "/assets/__monitor-probe-missing.css";

function appOrigin(baseURL: string | undefined): string {
  if (!baseURL) {
    throw new Error("The Playwright config must set `use.baseURL`.");
  }
  return new URL(baseURL).origin;
}

/** Signs in, opens the app, and waits for the shell's readiness probe to get its answer. */
async function openApp(page: Page, origin: string): Promise<void> {
  await signInThroughApi(page, origin, accountFor(test.info().project.name));
  const readiness = page.waitForResponse((response) => new URL(response.url()).pathname.endsWith("/readyz"));
  await page.goto("/");
  await expect(page.getByTestId("app-sidebar")).toBeVisible();
  await readiness;
}

/** Sends `fetch` requests from the page, as the API client would, and waits for every response. */
async function fetchFromPage(page: Page, monitor: PageMonitor, paths: string[]): Promise<void> {
  const statuses = await page.evaluate(
    (urls) => Promise.all(urls.map((url) => fetch(url).then((response) => response.status))),
    paths,
  );
  expect(statuses).toHaveLength(paths.length);
  await monitor.idle();
}

/** Adds a script and a stylesheet to the page, as a build would, and waits for both to load or fail. */
async function loadAssets(page: Page, monitor: PageMonitor, script: string, style: string): Promise<void> {
  const outcomes = await page.evaluate(
    ({ scriptUrl, styleUrl }) => {
      const load = (element: HTMLScriptElement | HTMLLinkElement) =>
        new Promise<string>((resolve) => {
          element.addEventListener("load", () => resolve("load"));
          element.addEventListener("error", () => resolve("error"));
          document.head.append(element);
        });
      const scriptElement = document.createElement("script");
      scriptElement.type = "module";
      scriptElement.src = scriptUrl;
      const styleElement = document.createElement("link");
      styleElement.rel = "stylesheet";
      styleElement.href = styleUrl;
      return Promise.all([load(scriptElement), load(styleElement)]);
    },
    { scriptUrl: script, styleUrl: style },
  );
  expect(outcomes).toEqual(["error", "error"]);
  await monitor.idle();
}

test.describe("Page monitor", () => {
  test.beforeEach(async ({ page }) => {
    await page.route(`**${MISSING}`, (route) => route.fulfill({ status: 404, body: "" }));
    await page.route(`**${BROKEN}`, (route) => route.fulfill({ status: 500, body: "" }));
    await page.route(`**${HEALTH}`, (route) =>
      route.fulfill({ status: 200, contentType: "application/json", body: '{"status":"ok"}' }),
    );
  });

  test("fails on a 404 and on a 500 from a stubbed same-origin route", async ({ page, baseURL }) => {
    const origin = appOrigin(baseURL);
    const monitor = new PageMonitor(page, origin);
    await openApp(page, origin);
    await monitor.idle();
    // Loading the app itself produces no error response.
    expect(() => monitor.expectNoErrorResponses()).not.toThrow();

    await fetchFromPage(page, monitor, [MISSING, BROKEN]);

    const unexpected = [...monitor.unexpectedErrorResponses()].sort((a, b) => a.status - b.status);
    expect(unexpected).toEqual([
      { url: `${origin}${MISSING}`, status: 404 },
      { url: `${origin}${BROKEN}`, status: 500 },
    ]);
    expect(() => monitor.expectNoErrorResponses()).toThrow(/status >= 400/);
  });

  test("passes a 4xx only when the test declares it", async ({ page, baseURL }) => {
    const origin = appOrigin(baseURL);
    const monitor = new PageMonitor(page, origin);
    await openApp(page, origin);

    monitor.expectErrorResponse({ url: `${origin}${MISSING}`, status: 404 });
    // A declaration covers one status: the same URL answering 500 still fails.
    monitor.expectErrorResponse({ url: /\/__monitor-probe\/broken$/, status: 404 });
    await fetchFromPage(page, monitor, [MISSING, BROKEN]);

    expect(monitor.unexpectedErrorResponses()).toEqual([{ url: `${origin}${BROKEN}`, status: 500 }]);
    expect(() => monitor.expectNoErrorResponses()).toThrow(/status >= 400/);

    monitor.expectErrorResponse({ url: `${origin}${BROKEN}`, status: 500 });
    expect(() => monitor.expectNoErrorResponses()).not.toThrow();
  });

  test("watches the origin root when VITE_API_BASE_URL is unset (AC-G6)", async ({ page, baseURL }) => {
    const origin = appOrigin(baseURL);
    // The client's fallback: unset and empty both resolve to the origin root.
    expect(apiBaseUrl(origin, undefined)).toBe(`${origin}/`);
    expect(apiBaseUrl(origin, "")).toBe(`${origin}/`);
    expect(apiBaseUrl(origin, "/api")).toBe(`${origin}/api/`);
    expect(apiBaseUrl(origin, "https://api.example.test/v1/")).toBe("https://api.example.test/v1/");

    const monitor = new PageMonitor(page, origin, apiBaseUrl(origin, undefined));
    // The fallback this monitor used before: a request outside `/api/` slipped past it.
    const previousFallback = new PageMonitor(page, origin, `${origin}/api/`);
    await openApp(page, origin);
    await monitor.idle();
    // The document, scripts, styles, and fonts share the origin root but are not API requests; the
    // guard's session check, the shell's readiness probe, and the Overview's own reads are.
    const besidesOverview = () => {
      const overview = new Set(overviewRequests(monitor));
      return monitor
        .apiRequests()
        .filter((url) => !overview.has(url))
        .toSorted();
    };
    expect(monitor.requests.length).toBeGreaterThan(0);
    expect(monitor.readinessUrl()).toBe(`${origin}/readyz`);
    expect(monitor.sessionUrl()).toBe(`${origin}/v1/me`);
    expect(besidesOverview()).toEqual([`${origin}/readyz`, `${origin}/v1/me`]);

    await fetchFromPage(page, monitor, [HEALTH]);

    expect(besidesOverview()).toEqual([`${origin}${HEALTH}`, `${origin}/readyz`, `${origin}/v1/me`]);
    expect(previousFallback.apiRequests()).toEqual([]);
  });

  for (const [helper, declared, read] of [
    ["overviewRequests", overviewRequests, "jobs?status=open&limit=100"],
    ["jobsListRequests", jobsListRequests, "jobs?limit=100"],
    ["candidatesListRequests", candidatesListRequests, "candidates?limit=100"],
    ["interviewsListRequests", interviewsListRequests, "scorecard-requests?status=submitted&limit=100"],
  ] as const) {
    test(`${helper} declares a read of the user's own unit and not of a foreign one`, async ({ page, baseURL }) => {
      const origin = appOrigin(baseURL);
      const monitor = new PageMonitor(page, origin);
      await page.route("**/v1/business-units/**", (route) => route.fulfill({ json: { items: [] } }));
      const me = page.waitForResponse((response) => response.url() === monitor.sessionUrl());
      await openApp(page, origin);
      const [unit] = ((await (await me).json()) as components["schemas"]["Me"]).business_units;
      if (!unit) {
        throw new Error("The signed-in user has no business unit.");
      }
      const own = `${origin}/v1/business-units/${unit.id}/${read}`;
      const foreign = `${origin}/v1/business-units/${randomUUID()}/${read}`;

      await fetchFromPage(page, monitor, [own, foreign]);

      expect(declared(monitor)).toContain(own);
      expect(declared(monitor)).not.toContain(foreign);
    });
  }

  test("starts a new list of units when another user signs in", async ({ page, baseURL }) => {
    const origin = appOrigin(baseURL);
    const monitor = new PageMonitor(page, origin);
    const [first, second] = [randomUUID(), randomUUID()];
    let user = { id: randomUUID(), unit: first };
    await page.route(`${origin}/v1/me`, (route) =>
      route.fulfill({ json: { user: { id: user.id }, business_units: [{ id: user.unit }] } }),
    );
    await page.route("**/v1/business-units/**", (route) => route.fulfill({ json: { items: [] } }));
    // A static file: the app's own reads would not understand the stubbed `GET /v1/me`.
    await page.goto("/favicon.svg");
    const read = (unit: string) => `${origin}/v1/business-units/${unit}/jobs?limit=100`;

    await fetchFromPage(page, monitor, [`${origin}/v1/me`, read(first)]);
    user = { id: randomUUID(), unit: second };
    // The last read is the second user's, of the first user's unit.
    await fetchFromPage(page, monitor, [`${origin}/v1/me`]);
    await fetchFromPage(page, monitor, [read(second), `${read(first)}&cursor=next`]);

    // What the first user read stays theirs.
    expect(jobsListRequests(monitor)).toEqual([read(first), read(second)]);
  });

  test("counts the browser's console line for an error response unless that response is declared", async ({
    page,
    baseURL,
  }) => {
    const origin = appOrigin(baseURL);
    const monitor = new PageMonitor(page, origin);
    await openApp(page, origin);
    await monitor.idle();
    expect(monitor.consoleErrors).toEqual([]);

    // Undeclared: the 404 is an error response, and the browser's console line is a console error.
    await fetchFromPage(page, monitor, [MISSING]);
    await expect.poll(() => monitor.consoleErrors.length).toBe(1);
    expect(monitor.consoleErrors[0]).toMatch(/status of 404/);

    // Declaring the response (URL and status) also accepts its console line, and nothing else.
    monitor.expectErrorResponse({ url: `${origin}${MISSING}`, status: 404 });
    expect(monitor.consoleErrors).toEqual([]);
    await fetchFromPage(page, monitor, [BROKEN]);
    await expect.poll(() => monitor.consoleErrors.length).toBe(1);
    expect(monitor.consoleErrors[0]).toMatch(/status of 500/);
    await page.evaluate(() => console.error("a real console error"));
    await expect.poll(() => monitor.consoleErrors).toContain("a real console error");
  });

  test("accepts the console line of a request with no response only for the URL the test declared", async ({
    page,
    baseURL,
  }) => {
    const origin = appOrigin(baseURL);
    const monitor = new PageMonitor(page, origin);
    await openApp(page, origin);
    await monitor.idle();
    await page.route(`${origin}${MISSING}`, (route) => route.abort("connectionclosed"));
    await page.route(`${origin}${BROKEN}`, (route) => route.abort("connectionclosed"));
    const dropFromPage = (path: string) =>
      page.evaluate(
        (url) =>
          fetch(url).then(
            () => "answered",
            () => "dropped",
          ),
        path,
      );

    // The browser's console line for a dropped request names that request's URL.
    const consoleLineFor = (path: string) =>
      page.waitForEvent(
        "console",
        (message) => message.type() === "error" && message.location().url === `${origin}${path}`,
      );

    // Declared: the browser's console line for that URL is not a console error.
    monitor.expectFailedRequest(`${origin}${MISSING}`);
    let line = consoleLineFor(MISSING);
    expect(await dropFromPage(MISSING)).toBe("dropped");
    await line;
    expect(monitor.consoleErrors).toEqual([]);
    // Undeclared: the same failure on another URL is one.
    line = consoleLineFor(BROKEN);
    expect(await dropFromPage(BROKEN)).toBe("dropped");
    await line;
    expect(monitor.consoleErrors).toEqual(["Failed to load resource: net::ERR_CONNECTION_CLOSED"]);
  });

  test("accepts the session check's 401 only once the test says the browser is signed out", async ({
    page,
    baseURL,
  }) => {
    const origin = appOrigin(baseURL);
    const monitor = new PageMonitor(page, origin);
    const sessionCheck = page.waitForResponse((response) => response.url() === monitor.sessionUrl());
    await page.goto("/");
    expect((await sessionCheck).status()).toBe(401);
    await expect(page.getByTestId("page-auth-sign-in")).toBeVisible();
    await monitor.idle();
    expect(monitor.unexpectedErrorResponses()).toEqual([{ url: `${origin}/v1/me`, status: 401 }]);
    await expect.poll(() => monitor.consoleErrors.length).toBe(1);

    monitor.expectSignedOutSessionCheck();
    expect(() => monitor.expectNoErrorResponses()).not.toThrow();
    expect(monitor.consoleErrors).toEqual([]);
  });

  test("fails on a missing /assets/ file the server answers with 404", async ({ page, baseURL }) => {
    const origin = appOrigin(baseURL);
    const monitor = new PageMonitor(page, origin);
    await openApp(page, origin);
    await monitor.idle();
    expect(() => monitor.expectNoErrorResponses()).not.toThrow();

    await loadAssets(page, monitor, MISSING_SCRIPT, MISSING_STYLE);

    const unexpected = [...monitor.unexpectedErrorResponses()].sort((a, b) => a.url.localeCompare(b.url));
    expect(unexpected).toEqual([
      { url: `${origin}${MISSING_STYLE}`, status: 404 },
      { url: `${origin}${MISSING_SCRIPT}`, status: 404 },
    ]);
    expect(() => monitor.expectNoErrorResponses()).toThrow(/status >= 400/);
  });

  test("passes a missing /assets/ file only when the test declares it", async ({ page, baseURL }) => {
    const origin = appOrigin(baseURL);
    const monitor = new PageMonitor(page, origin);
    await openApp(page, origin);

    monitor.expectErrorResponse({ url: `${origin}${MISSING_SCRIPT}`, status: 404 });
    monitor.expectErrorResponse({ url: /\/assets\/__monitor-probe-missing\.css$/, status: 404 });
    await loadAssets(page, monitor, MISSING_SCRIPT, MISSING_STYLE);

    expect(monitor.errorResponses).toHaveLength(2);
    expect(() => monitor.expectNoErrorResponses()).not.toThrow();
  });
});
