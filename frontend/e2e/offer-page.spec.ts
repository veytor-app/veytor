import type { Page, Route } from "@playwright/test";

import { type AppDriver, expect, test } from "./support/app-test";
import { animationsFinished, expectLocalizedStrings, findContrastFailures } from "./support/audits";
import type { AppLocale } from "./support/locale-bundles";
import { offerPageTokens, offerStateFixture, useOfferPageFixture } from "./support/offer-page";

const api = (app: AppDriver, path: string) => new URL(`v1/offers/current${path}`, app.monitor.apiBase).href;

/** A candidate has no session, and reaches the page only through its link. */
async function openLink(app: AppDriver, token: string) {
  await app.page.goto(`/offer/open#token=${token}`);
  await expect(app.page.getByTestId("auth-layout")).toBeVisible();
  await app.expectTheme(app.theme);
}

async function audit(app: AppDriver, page: Page, locale: AppLocale) {
  await app.monitor.idle();
  expect(app.monitor.consoleErrors).toEqual([]);
  expect(app.monitor.pageErrors).toEqual([]);
  app.monitor.expectNoErrorResponses();
  expect(app.monitor.foreignRequests()).toEqual([]);
  await expect(page.locator("html")).toHaveAttribute("lang", locale);
  await expectLocalizedStrings(page, locale);
  await animationsFinished(page);
  expect(await findContrastFailures(page)).toEqual([]);
}

/** The candidate is at the form, far below: the answer brings them to its confirmation. */
async function expectConfirmationFocused(page: Page, answer: "accepted" | "declined") {
  const heading = page.getByTestId(`offer-${answer}`).getByRole("heading");
  await expect(heading).toBeFocused();
  await expect(heading).toBeInViewport();
}

async function sign(page: Page) {
  await page.getByTestId("offer-signature").fill("Alex Example");
  await page.getByTestId("offer-agree").click();
}

function acceptRequests(page: Page): string[] {
  const bodies: string[] = [];
  page.on("request", (request) => {
    if (request.url().endsWith("/v1/offers/current/accept")) bodies.push(request.postData() ?? "");
  });
  return bodies;
}

test("a candidate reads the offer and signs it with a double click", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale });
  const accepts = acceptRequests(page);
  await page.setViewportSize({ width: 390, height: 640 });
  await openLink(app, offerPageTokens.open);
  await expect(page.getByTestId("offer-job-title")).toHaveText(offerStateFixture.job_title);
  await expect(page.getByTestId("offer-letter")).toContainText("Alex Example");
  await expect(page.getByTestId("offer-base-salary")).toContainText(
    new Intl.NumberFormat(appLocale, { style: "currency", currency: "USD" }).format(120_000),
  );
  await expect.poll(() => new URL(page.url()).hash).toBe("");
  await audit(app, page, appLocale);

  await page.getByTestId("offer-accept").click();
  await expect(page.getByTestId("offer-agree-error")).toBeVisible();
  await expect(page.getByTestId("offer-agree")).toHaveAttribute("aria-invalid", "true");
  await expect(page.getByTestId("offer-agree")).toHaveAccessibleDescription(app.t("offerPage.sign.agreeError"));
  expect(accepts).toHaveLength(0);
  await sign(page);
  await page.getByTestId("offer-accept").dblclick();
  await expect(page.getByTestId("offer-accepted")).toBeVisible();
  await expect(page.getByTestId("offer-signed-by")).toHaveText("Alex Example");
  await expect(page.getByTestId("offer-no-receipt")).toHaveCount(0);
  await expect(page.getByTestId("offer-answer-error")).toHaveCount(0);
  expect(accepts).toHaveLength(1);
  await expectConfirmationFocused(page, "accepted");
  await audit(app, page, appLocale);

  // The tab keeps the token, so a reload reads the answered offer.
  await page.reload();
  await expect(page.getByTestId("offer-accepted")).toBeVisible();
  await expect(page.getByTestId("offer-accepted").getByRole("heading")).not.toBeFocused();
});

test("an accept whose response is lost is sent again and ends accepted", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale, lostAnswers: 1 });
  app.monitor.expectFailedRequest(api(app, "/accept"));
  const accepts = acceptRequests(page);
  await openLink(app, offerPageTokens.open);
  await sign(page);
  await page.getByTestId("offer-accept").click();
  await expect(page.getByTestId("offer-accepted")).toBeVisible();
  await expect(page.getByTestId("offer-answer-error")).toHaveCount(0);
  expect(accepts).toHaveLength(2);
  expect(accepts[1]).toBe(accepts[0]);
});

const unconfirmed = (app: AppDriver) => app.t("offerPage.errors.unconfirmed");

/** Answers each matching request with `respond`; the fixture answers the others. */
async function intercept(page: Page, method: "GET" | "POST", respond: (route: Route) => Promise<void>) {
  await page.route(
    ({ pathname }) => pathname.startsWith("/v1/offers/current"),
    (route) => (route.request().method() === method ? respond(route) : route.fallback()),
  );
}

const lose = (route: Route) => route.abort("connectionreset");

const refuse = (status: number, slug: string) => (route: Route) =>
  route.fulfill({
    status,
    contentType: "application/problem+json",
    body: JSON.stringify({ type: `urn:talvoro:problem:${slug}`, title: slug, status }),
  });

/** The form stays, with its message, and the answer can be sent again. */
async function expectAnswerProblem(page: Page, message: string) {
  await expect(page.getByRole("alert").filter({ hasText: message })).toBeVisible();
  await expect(page.getByTestId("offer-accept")).toBeEnabled();
}

test("an accept that was stored while every response was lost ends accepted", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale, lostAnswers: 3 });
  app.monitor.expectFailedRequest(api(app, "/accept"));
  const accepts = acceptRequests(page);
  await openLink(app, offerPageTokens.open);
  await sign(page);
  await page.getByTestId("offer-accept").click();
  await expectConfirmationFocused(page, "accepted");
  await expect(page.getByTestId("offer-answer-error")).toHaveCount(0);
  expect(accepts).toHaveLength(3);
});

test("a lost accept that reads as open is not confirmed, and is sent again", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale });
  app.monitor.expectFailedRequest(api(app, "/accept"));
  await openLink(app, offerPageTokens.open);
  await intercept(page, "POST", lose);
  await sign(page);
  await page.getByTestId("offer-accept").click();
  await expectAnswerProblem(page, unconfirmed(app));
  await audit(app, page, appLocale);

  await page.unrouteAll();
  await useOfferPageFixture(page, { language: appLocale });
  await page.getByTestId("offer-accept").click();
  await expect(page.getByTestId("offer-accepted")).toBeVisible();
});

test("a lost decline whose follow-up read fails is not confirmed", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale });
  app.monitor.expectFailedRequest(api(app, "/decline"));
  app.monitor.expectFailedRequest(api(app, ""));
  await openLink(app, offerPageTokens.open);
  await expect(page.getByTestId("offer-document")).toBeVisible();
  await intercept(page, "POST", lose);
  await intercept(page, "GET", lose);
  await page.getByTestId("offer-decline-toggle").click();
  await page.getByTestId("offer-decline-reason").click();
  await page.getByTestId("offer-reason-compensation").click();
  await page.getByTestId("offer-decline-confirm").click();
  await expect(page.getByTestId("offer-answer-error")).toHaveText(unconfirmed(app));
  await expect(page.getByTestId("offer-decline-confirm")).toBeEnabled();
});

const unusable = [
  { name: "a 403", status: 403, respond: refuse(403, "forbidden") },
  { name: "a 404", status: 404, respond: refuse(404, "not-found") },
  {
    name: "an unreadable 2xx",
    status: 200,
    respond: (route: Route) => route.fulfill({ status: 200, contentType: "text/html", body: "<html></html>" }),
  },
  { name: "an empty 2xx", status: 200, respond: (route: Route) => route.fulfill({ status: 200, body: "" }) },
];

for (const { name, status, respond } of unusable) {
  test(`${name} to an accept shows a message`, async ({ app, appLocale, page }) => {
    await useOfferPageFixture(page, { language: appLocale });
    if (status >= 400) app.monitor.expectErrorResponse({ url: api(app, "/accept"), status });
    await openLink(app, offerPageTokens.open);
    await intercept(page, "POST", respond);
    await sign(page);
    await page.getByTestId("offer-accept").click();
    await expectAnswerProblem(page, unconfirmed(app));
  });
}

for (const [status, slug] of [
  [409, "offer-state-conflict"],
  [422, "validation-failed"],
] as const) {
  for (const read of ["fails", "shows the same open offer"] as const) {
    test(`a ${status} whose follow-up read ${read} shows a message`, async ({ app, appLocale, page }) => {
      await useOfferPageFixture(page, { language: appLocale });
      app.monitor.expectErrorResponse({ url: api(app, "/accept"), status });
      await openLink(app, offerPageTokens.open);
      await expect(page.getByTestId("offer-document")).toBeVisible();
      await intercept(page, "POST", refuse(status, slug));
      if (read === "fails") {
        app.monitor.expectFailedRequest(api(app, ""));
        await intercept(page, "GET", lose);
      }
      await sign(page);
      await page.getByTestId("offer-accept").click();
      await expectAnswerProblem(page, unconfirmed(app));
      await expect(page.getByTestId("offer-changed")).toHaveCount(0);
    });
  }
}

test("a stale letter shows the changed offer to read again", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale });
  app.monitor.expectErrorResponse({ url: api(app, "/accept"), status: 422 });
  await openLink(app, offerPageTokens.open);
  await expect(page.getByTestId("offer-document")).toBeVisible();
  await intercept(page, "POST", refuse(422, "validation-failed"));
  await intercept(page, "GET", (route) =>
    route.fulfill({
      json: {
        ...offerStateFixture,
        language: appLocale,
        letter: { text: "A revised letter.", sha256: "3".repeat(64) },
      },
    }),
  );
  await sign(page);
  await page.getByTestId("offer-accept").click();
  await expect(page.getByTestId("offer-changed")).toBeVisible();
  await expect(page.getByTestId("offer-letter")).toHaveText("A revised letter.");
  await expect(page.getByTestId("offer-signature")).toHaveValue("");
  await expect(page.getByTestId("offer-expires-at")).toContainText("UTC");
  await audit(app, page, appLocale);
});

test("too many attempts are named", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale });
  app.monitor.expectErrorResponse({ url: api(app, "/accept"), status: 429 });
  await openLink(app, offerPageTokens.open);
  await intercept(page, "POST", refuse(429, "rate-limited"));
  await sign(page);
  await page.getByTestId("offer-accept").click();
  await expectAnswerProblem(page, app.t("offerPage.errors.rateLimited"));
  await expect(page.getByTestId("offer-expires-at")).toContainText("UTC");
});

test("a 429 on the retry of a lost accept shows the stored answer", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale, lostAnswers: 1 });
  app.monitor.expectFailedRequest(api(app, "/accept"));
  app.monitor.expectErrorResponse({ url: api(app, "/accept"), status: 429 });
  await openLink(app, offerPageTokens.open);
  let attempts = 0;
  await intercept(page, "POST", (route) => {
    attempts += 1;
    return attempts === 1 ? route.fallback() : refuse(429, "rate-limited")(route);
  });
  await sign(page);
  await page.getByTestId("offer-accept").click();
  await expect(page.getByTestId("offer-accepted")).toBeVisible();
  await expect(page.getByTestId("offer-answer")).toHaveCount(0);
  expect(attempts).toBe(2);
});

test("an unconfirmed answer stays unconfirmed through a 429, the decline toggle and an offline send", async ({
  app,
  appLocale,
  context,
  page,
}) => {
  await useOfferPageFixture(page, { language: appLocale });
  app.monitor.expectFailedRequest(api(app, "/accept"));
  app.monitor.expectFailedRequest(api(app, "/decline"));
  app.monitor.expectErrorResponse({ url: api(app, "/accept"), status: 429 });
  await openLink(app, offerPageTokens.open);
  await intercept(page, "POST", lose);
  await sign(page);
  await page.getByTestId("offer-accept").click();
  await expectAnswerProblem(page, unconfirmed(app));

  await intercept(page, "POST", refuse(429, "rate-limited"));
  const refused = page.waitForResponse(api(app, "/accept"));
  const read = page.waitForResponse(api(app, ""));
  await page.getByTestId("offer-accept").click();
  await refused;
  await read;
  await expectAnswerProblem(page, unconfirmed(app));

  await page.getByTestId("offer-decline-toggle").click();
  await expect(page.getByTestId("offer-answer-error")).toHaveText(unconfirmed(app));
  await page.getByTestId("offer-decline-reason").click();
  await page.getByTestId("offer-reason-compensation").click();
  await intercept(page, "POST", (route) => route.abort("internetdisconnected"));
  await context.setOffline(true);
  const dropped = page.waitForEvent("requestfailed");
  await page.getByTestId("offer-decline-confirm").click();
  await dropped;
  await expect(page.getByTestId("offer-decline-confirm")).toBeEnabled();
  await expect(page.getByTestId("offer-answer-error")).toHaveText(unconfirmed(app));
  await context.setOffline(false);
});

test("a refused name after a lost accept keeps the unconfirmed message", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale });
  app.monitor.expectFailedRequest(api(app, "/accept"));
  app.monitor.expectErrorResponse({ url: api(app, "/accept"), status: 422 });
  await openLink(app, offerPageTokens.open);
  await intercept(page, "POST", lose);
  await sign(page);
  await page.getByTestId("offer-accept").click();
  await expectAnswerProblem(page, unconfirmed(app));

  await intercept(page, "POST", (route) =>
    route.fulfill({
      status: 422,
      contentType: "application/problem+json",
      body: JSON.stringify({
        type: "urn:talvoro:problem:validation-failed",
        title: "Validation failed",
        status: 422,
        errors: [{ pointer: "/signature_name", code: "invalid", message: "invalid" }],
      }),
    }),
  );
  await page.getByTestId("offer-signature").fill("Another Name");
  await page.getByTestId("offer-accept").click();
  await expect(page.locator("#offer-signature-error")).toBeVisible();
  await expect(page.getByTestId("offer-answer-error")).toHaveText(unconfirmed(app));
});

test("offline, the answer fails at once and is not sent on reconnect", async ({ app, appLocale, context, page }) => {
  await useOfferPageFixture(page, { language: appLocale });
  app.monitor.expectFailedRequest(api(app, "/accept"));
  const accepts = acceptRequests(page);
  await openLink(app, offerPageTokens.open);
  await sign(page);
  // Routed requests are answered even offline, so the route drops them as the network would.
  await intercept(page, "POST", (route) => route.abort("internetdisconnected"));
  await context.setOffline(true);
  await page.getByTestId("offer-accept").click();
  await expectAnswerProblem(page, app.t("offerPage.errors.offline"));
  expect(accepts).toHaveLength(1);

  await page.unrouteAll();
  await useOfferPageFixture(page, { language: appLocale });
  await context.setOffline(false);
  await expect.poll(() => page.evaluate(() => navigator.onLine)).toBe(true);
  await expect(page.getByTestId("offer-answer")).toBeVisible();
  expect(accepts).toHaveLength(1);
  await page.getByTestId("offer-accept").click();
  await expect(page.getByTestId("offer-accepted")).toBeVisible();
  expect(accepts).toHaveLength(2);
});

test("a link with an empty token is broken, also in a tab that opened an offer", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale });
  await openLink(app, offerPageTokens.open);
  await expect(page.getByTestId("offer-document")).toBeVisible();
  await page.goto("/offer/open#token=");
  await expect(page.getByTestId("offer-invalid")).toBeVisible();
  await expect(page.getByTestId("offer-document")).toHaveCount(0);
  await expect.poll(() => new URL(page.url()).hash).toBe("");
});

test("displayed times name their time zone", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale });
  await openLink(app, offerPageTokens.open);
  await expect(page.getByTestId("offer-expires-at")).toContainText("UTC");
  await sign(page);
  await page.getByTestId("offer-accept").click();
  await expect(page.getByTestId("offer-answered-at")).toContainText("UTC");
});

test("a candidate declines with a reason", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale });
  await openLink(app, offerPageTokens.open);
  await page.getByTestId("offer-decline-toggle").click();
  await page.getByTestId("offer-decline-confirm").click();
  await expect(page.getByTestId("offer-reason-error")).toBeVisible();
  await expect(page.getByTestId("offer-decline-reason")).toHaveAttribute("aria-invalid", "true");
  await expect(page.getByTestId("offer-decline-reason")).toHaveAccessibleDescription(
    app.t("offerPage.decline.reasonError"),
  );
  await page.getByTestId("offer-decline-reason").click();
  await page.getByTestId("offer-reason-compensation").click();
  await audit(app, page, appLocale);
  await page.getByTestId("offer-decline-confirm").click();
  await expect(page.getByTestId("offer-declined")).toBeVisible();
  await expect(page.getByTestId("offer-answer")).toHaveCount(0);
  await expectConfirmationFocused(page, "declined");
});

test("an offer answered elsewhere shows what was recorded and moves to it", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale });
  await page.setViewportSize({ width: 390, height: 640 });
  await openLink(app, offerPageTokens.open);
  await sign(page);
  // Another tab declines before this one accepts.
  await page.evaluate(
    async ({ url, token }) => {
      await fetch(url, {
        method: "POST",
        headers: { Authorization: `Offer ${token}`, "Content-Type": "application/json" },
        body: JSON.stringify({ reason: "compensation", note: null }),
      });
    },
    { url: api(app, "/decline"), token: offerPageTokens.open },
  );
  app.monitor.expectErrorResponse({ url: api(app, "/accept"), status: 409 });
  await page.getByTestId("offer-accept").click();
  await expectConfirmationFocused(page, "declined");
});

test("an answered offer without an emailed receipt says so", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale });
  await openLink(app, offerPageTokens.shared);
  await sign(page);
  await page.getByTestId("offer-accept").click();
  await expect(page.getByTestId("offer-no-receipt")).toHaveText(app.t("offerPage.accepted.noReceipt"));
  await audit(app, page, appLocale);
});

test("an expired offer shows no offer content", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale });
  await openLink(app, offerPageTokens.expired);
  await expect(page.getByTestId("offer-expired")).toBeVisible();
  await expect(page.getByTestId("offer-document")).toHaveCount(0);
  await expect(page.getByText(offerStateFixture.job_title)).toHaveCount(0);
  await audit(app, page, appLocale);
});

test("an altered link shows the invalid state", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale });
  app.monitor.expectErrorResponse({ url: api(app, ""), status: 400 });
  await openLink(app, offerPageTokens.invalid);
  await expect(page.getByTestId("offer-invalid")).toBeVisible();
  if (appLocale !== "en-US") await app.switchLocale(appLocale);
  await audit(app, page, appLocale);
});

test("a link refused while answering ends on the invalid state", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale });
  await openLink(app, offerPageTokens.open);
  await expect(page.getByTestId("offer-document")).toBeVisible();

  // The link is replaced while the page is open: the API now refuses the answer.
  app.monitor.expectErrorResponse({ url: api(app, "/accept"), status: 400 });
  await page.route(
    (url) => url.pathname.endsWith("/v1/offers/current/accept"),
    (route) =>
      route.fulfill({
        status: 400,
        contentType: "application/problem+json",
        body: JSON.stringify({ type: "urn:talvoro:problem:invalid-token", title: "Invalid Token", status: 400 }),
      }),
  );
  await sign(page);
  await page.getByTestId("offer-accept").click();
  await expect(page.getByTestId("offer-invalid")).toBeVisible();
});

test("the page is written in the offer's language, whatever the browser's", async ({ app, appLocale, page }) => {
  const other = appLocale === "en-US" ? "pt-BR" : "en-US";
  await useOfferPageFixture(page, { language: other });
  await openLink(app, offerPageTokens.open);
  await expect(page.getByTestId("offer-document")).toBeVisible();
  await expect(page.getByTestId("locale-switcher")).toHaveCount(0);
  await audit(app, page, other);
});
