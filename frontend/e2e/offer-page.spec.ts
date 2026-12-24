import type { Page } from "@playwright/test";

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

test("a candidate declines with a reason", async ({ app, appLocale, page }) => {
  await useOfferPageFixture(page, { language: appLocale });
  await openLink(app, offerPageTokens.open);
  await page.getByTestId("offer-decline-toggle").click();
  await page.getByTestId("offer-decline-confirm").click();
  await expect(page.getByTestId("offer-reason-error")).toBeVisible();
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
