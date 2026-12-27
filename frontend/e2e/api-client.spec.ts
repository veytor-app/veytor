/**
 * Shared core spec S7, AC 5: the app shell's request to `/readyz` goes through the generated API
 * client and succeeds against the real API, with no new visible UI. Runs in every project:
 * `en-US` and `pt-BR`, Light and Dark.
 */
import type { Response } from "@playwright/test";

import { expect, test } from "./support/app-test";
import { readPageStrings } from "./support/audits";
import { overviewRequests } from "./support/overview";

/** The `Accept` header only the generated client sends (`src/lib/api-client.ts`). */
const CLIENT_ACCEPT = "application/json, application/problem+json";

/** Words of the readiness body that would show if the probe ever rendered its result. */
const PROBE_WORDS = /\b(readyz|readiness|database|migrations)\b/i;

test.describe("Generated API client", () => {
  test("the app shell's /readyz request goes through the generated client and succeeds", async ({
    app,
    page,
    monitor,
  }, testInfo) => {
    const readinessUrl = monitor.readinessUrl();
    const readiness: Promise<Response> = page.waitForResponse(
      (response) => response.url() === readinessUrl && response.request().method() === "GET",
    );
    await app.open("/");
    const response = await readiness;

    // Sent by the client: a `fetch` to the API base with the client's headers and no body.
    const request = response.request();
    expect(request.resourceType()).toBe("fetch");
    expect(await request.headerValue("accept")).toBe(CLIENT_ACCEPT);
    expect(request.postData()).toBeNull();

    // Answered by the API with the documented `Readiness` body: every check passes.
    expect(response.status()).toBe(200);
    expect(response.headers()["content-type"]).toContain("application/json");
    expect(await response.json()).toEqual({
      status: "ready",
      checks: expect.arrayContaining([
        { name: "database", status: "pass" },
        { name: "migrations", status: "pass" },
      ]),
    });

    // One probe per page load: switching the locale or the theme does not send it again. The only
    // other API calls are the route guard's session check and the Overview's own reads.
    await monitor.idle();
    const overview = overviewRequests(monitor);
    expect(
      monitor
        .apiRequests()
        .filter((url) => !overview.includes(url))
        .toSorted(),
    ).toEqual([readinessUrl, monitor.sessionUrl()].toSorted());

    // No new visible UI: the probe's result is never rendered, and the page passes the global audit.
    await expect(page.getByTestId("page-overview")).toBeVisible();
    const strings = await readPageStrings(page);
    expect(strings.texts.filter((text) => PROBE_WORDS.test(text))).toEqual([]);
    await app.expectGlobalCriteria("nav.overview", { apiRequests: overviewRequests(monitor) });
    await page.screenshot({ path: testInfo.outputPath(`api-client-readyz-${testInfo.project.name}.png`) });
  });
});
