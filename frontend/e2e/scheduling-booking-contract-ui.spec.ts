import type { Page, TestInfo } from "@playwright/test";

import { type AppDriver, expect, test } from "./support/app-test";
import { animationsFinished, expectLocalizedStrings, findContrastFailures } from "./support/audits";
import {
  bookingPageTokens,
  fixtureSlots,
  maskedNumber,
  newConsent,
  useBookingPageFixture,
  whatsappConsent,
} from "./support/booking-page";
import type { AppLocale } from "./support/locale-bundles";
import { readFile } from "node:fs/promises";

const api = (app: AppDriver, path: string) => new URL(`v1/scheduling/current${path}`, app.monitor.apiBase).href;

// The candidate's browser is in Sao Paulo, whatever the host's zone.
test.use({ timezoneId: "America/Sao_Paulo" });

/** A candidate has no session, and reaches the page only through its link. */
async function openLink(app: AppDriver, token: string) {
  await app.page.goto(`/schedule/open#token=${token}`);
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

async function screenshot(page: Page, testInfo: TestInfo, name: string) {
  await page.screenshot({ path: testInfo.outputPath(`${name}.png`), fullPage: true });
}

const time = (locale: string, instant: string, timeZone: string) =>
  new Intl.DateTimeFormat(locale, { timeZone, hour: "numeric", minute: "2-digit" }).format(new Date(instant));

function bookBodies(page: Page): unknown[] {
  const bodies: unknown[] = [];
  page.on("request", (request) => {
    if (request.url().endsWith("/v1/scheduling/current/book")) bodies.push(request.postDataJSON());
  });
  return bodies;
}

test("a candidate changes the zone, books, and saves the calendar file", async ({ app, appLocale, page }, testInfo) => {
  const now = Date.now();
  await useBookingPageFixture(page, { locale: appLocale, now });
  const bodies = bookBodies(page);
  const slotReads: string[] = [];
  page.on("request", (request) => {
    if (new URL(request.url()).pathname.endsWith("/slots")) slotReads.push(request.url());
  });
  await openLink(app, bookingPageTokens.open);
  await expect(page.getByTestId("booking-title")).toHaveText("Technical interview");
  await expect(page.getByTestId("booking-time-zone")).toHaveValue("America/Sao_Paulo");
  await expect.poll(() => new URL(page.url()).hash).toBe("");

  const [first = ""] = fixtureSlots(now, 1);
  const slot = page.getByTestId(`booking-slot-${first}`);
  await expect(slot).toHaveText(time(appLocale, first, "America/Sao_Paulo"));
  await page.getByTestId("booking-time-zone").selectOption("Europe/Berlin");
  await expect(slot).toHaveText(time(appLocale, first, "Europe/Berlin"));
  expect(slotReads).toHaveLength(1);
  await audit(app, page, appLocale);

  await page.getByTestId("booking-slots-more").click();
  await expect(page.getByTestId(/^booking-day-/)).toHaveCount(3);
  expect(slotReads).toHaveLength(2);

  await slot.press("Enter");
  await expect(page.getByTestId("booking-channel-email")).toBeChecked();
  await screenshot(page, testInfo, "picking");
  await page.getByTestId("booking-confirm").dblclick();
  await expect(page.getByTestId("booking-booked")).toBeVisible();
  await expect(page.getByTestId("booking-title")).toBeVisible();
  await expect(page.getByTestId("booking-video-pending")).toBeVisible();
  expect(bodies).toEqual([
    { starts_at: first, time_zone: "Europe/Berlin", reminder_channel: "email", reminder_offer: null },
  ]);
  await audit(app, page, appLocale);
  await screenshot(page, testInfo, "booked");

  const downloading = page.waitForEvent("download");
  await page.getByTestId("booking-add-to-calendar").click();
  const download = await downloading;
  expect(download.suggestedFilename()).toBe("interview.ics");
  const content = await readFile(await download.path(), "utf8");
  expect(content).toContain(`DTSTART:${first.replace(/[-:]|\.\d{3}/g, "")}`);
  expect(content).not.toContain(bookingPageTokens.open);

  // The tab keeps the token, so a reload reads the booking.
  await page.reload();
  await expect(page.getByTestId("booking-booked")).toBeVisible();
});

test("a slot taken meanwhile is said and no longer listed", async ({ app, appLocale, page }) => {
  const now = Date.now();
  const fixture = await useBookingPageFixture(page, { locale: appLocale, now });
  app.monitor.expectErrorResponse({ url: api(app, "/book"), status: 409 });
  await openLink(app, bookingPageTokens.open);
  const [first = ""] = fixtureSlots(now, 1);
  await page.getByTestId(`booking-slot-${first}`).click();
  fixture.take(first);
  await page.getByTestId("booking-confirm").click();
  await expect(page.getByTestId("booking-notice-slotTaken")).toBeVisible();
  await expect(page.getByTestId(`booking-slot-${first}`)).toHaveCount(0);
  await expect(page.getByTestId("booking-form")).toHaveCount(0);
});

test("a booking the server refuses says so", async ({ app, appLocale, page }) => {
  const now = Date.now();
  const fixture = await useBookingPageFixture(page, { locale: appLocale, now });
  app.monitor.expectErrorResponse({ url: api(app, "/book"), status: 422 });
  fixture.failNext("book", 422, "validation-failed");
  await openLink(app, bookingPageTokens.open);
  const [first = ""] = fixtureSlots(now, 1);
  await page.getByTestId(`booking-slot-${first}`).click();
  await page.getByTestId("booking-confirm").click();
  await expect(page.getByTestId("booking-notice-bookingFailed")).toBeVisible();
  await expect(page.getByTestId("booking-form")).toHaveCount(0);
});

test("a failed reload of the slots reads them again on retry", async ({ app, appLocale, page }) => {
  const now = Date.now();
  const fixture = await useBookingPageFixture(page, { locale: appLocale, now });
  app.monitor.expectErrorResponse({ url: api(app, "/book"), status: 409 });
  await openLink(app, bookingPageTokens.open);
  const [first = ""] = fixtureSlots(now, 1);
  await page.getByTestId(`booking-slot-${first}`).click();
  // Every window is loaded, so a retry has no later one to ask for.
  await page.getByTestId("booking-slots-more").click();
  await expect(page.getByTestId(/^booking-day-/)).toHaveCount(3);
  // The third window ends at the horizon. The click waits for the second one to have loaded.
  await page.getByTestId("booking-slots-more").click();
  await expect(page.getByTestId("booking-slots-more")).toHaveCount(0);
  app.monitor.expectErrorResponse({ url: /\/scheduling\/current\/slots\?/, status: 503 });
  fixture.take(first);
  fixture.failNext("slots", 503, "calendar-unavailable");
  await page.getByTestId("booking-confirm").click();
  await expect(page.getByTestId("booking-slots-error")).toBeVisible();
  await page.getByTestId("booking-slots-error-retry").click();
  await expect(page.getByTestId("booking-slots-error")).toHaveCount(0);
  await expect(page.getByTestId(`booking-slot-${first}`)).toHaveCount(0);
});

test("a calendar that cannot be read at booking offers a retry that books", async ({ app, appLocale, page }) => {
  const now = Date.now();
  const fixture = await useBookingPageFixture(page, { locale: appLocale, now });
  app.monitor.expectErrorResponse({ url: api(app, "/book"), status: 503 });
  fixture.failNext("book", 503, "calendar-unavailable");
  await openLink(app, bookingPageTokens.open);
  const [first = ""] = fixtureSlots(now, 1);
  await page.getByTestId(`booking-slot-${first}`).click();
  await page.getByTestId("booking-confirm").click();
  await expect(page.getByTestId("booking-error-unavailable")).toBeVisible();
  await page.getByTestId("booking-confirm").click();
  await expect(page.getByTestId("booking-booked")).toBeVisible();
});

test("a changed number is shown, and the reminder choice starts again", async ({ app, appLocale, page }) => {
  const now = Date.now();
  const fixture = await useBookingPageFixture(page, { locale: appLocale, now });
  const bodies = bookBodies(page);
  app.monitor.expectErrorResponse({ url: api(app, "/book"), status: 409 });
  await openLink(app, bookingPageTokens.whatsapp);
  const [first = ""] = fixtureSlots(now, 1);
  await page.getByTestId(`booking-slot-${first}`).click();
  await page.getByTestId("booking-channel-whatsapp").check();
  fixture.changeNumber(bookingPageTokens.whatsapp);
  await page.getByTestId("booking-confirm").click();
  await expect(page.getByTestId("booking-notice-destinationChanged")).toBeVisible();
  await expect(page.getByTestId("booking-consent-whatsapp")).toHaveText(newConsent);
  await expect(page.getByTestId("booking-channel-email")).toBeChecked();
  await page.getByTestId("booking-channel-whatsapp").check();
  await page.getByTestId("booking-confirm").click();
  await expect(page.getByTestId("booking-booked")).toBeVisible();
  expect(bodies.at(-1)).toEqual(expect.objectContaining({ reminder_channel: "whatsapp", reminder_offer: "offer-2" }));
});

test("a link booked meanwhile shows its booking", async ({ app, appLocale, page }) => {
  const now = Date.now();
  const fixture = await useBookingPageFixture(page, { locale: appLocale, now });
  app.monitor.expectErrorResponse({ url: api(app, "/book"), status: 409 });
  await openLink(app, bookingPageTokens.open);
  const [first = "", second = ""] = fixtureSlots(now, 1);
  await page.getByTestId(`booking-slot-${first}`).click();
  fixture.bookElsewhere(bookingPageTokens.open, second);
  await page.getByTestId("booking-confirm").click();
  await expect(page.getByTestId("booking-notice-alreadyBooked")).toBeVisible();
  await expect(page.getByTestId("booking-booked")).toBeVisible();
});

test("a change that is closed is said, and the booking stays", async ({ app, appLocale, page }) => {
  const fixture = await useBookingPageFixture(page, { locale: appLocale });
  app.monitor.expectErrorResponse({ url: api(app, "/cancel"), status: 409 });
  fixture.failNext("cancel", 409, "scheduling-change-closed");
  await openLink(app, bookingPageTokens.booked);
  await page.getByTestId("booking-cancel").click();
  await page.getByTestId("booking-cancel-confirm").click();
  await expect(page.getByTestId("booking-notice-changeClosed")).toBeVisible();
  await expect(page.getByTestId("booking-booked")).toBeVisible();
});

test("the whatsapp choice shows its consent text, and email still books", async ({ app, appLocale, page }) => {
  const now = Date.now();
  await useBookingPageFixture(page, { locale: appLocale, now });
  const bodies = bookBodies(page);
  await openLink(app, bookingPageTokens.whatsapp);
  const [first = ""] = fixtureSlots(now, 1);
  await page.getByTestId(`booking-slot-${first}`).click();
  await expect(page.getByTestId("booking-consent-whatsapp")).toHaveText(whatsappConsent);
  await expect(page.getByTestId("booking-consent-whatsapp")).toContainText(maskedNumber);
  await expect(page.getByTestId("booking-channel-email")).toBeChecked();
  await page.getByTestId("booking-confirm").click();
  await expect(page.getByTestId("booking-booked")).toBeVisible();
  expect(bodies).toEqual([expect.objectContaining({ reminder_channel: "email", reminder_offer: null })]);
});

test("a candidate without an email books with no reminder messages", async ({ app, appLocale, page }) => {
  const now = Date.now();
  await useBookingPageFixture(page, { locale: appLocale, now });
  const bodies = bookBodies(page);
  await openLink(app, bookingPageTokens.noEmail);
  const [first = ""] = fixtureSlots(now, 1);
  await page.getByTestId(`booking-slot-${first}`).click();
  await expect(page.getByTestId("booking-channel-email")).toHaveCount(0);
  await expect(page.getByTestId("booking-channel-none")).toBeChecked();
  await page.getByTestId("booking-confirm").click();
  await expect(page.getByTestId("booking-booked")).toBeVisible();
  expect(bodies).toEqual([expect.objectContaining({ reminder_channel: "none" })]);
});

test("a reschedule opens the slots again and a cancel ends the link", async ({ app, appLocale, page }, testInfo) => {
  const now = Date.now();
  await useBookingPageFixture(page, { locale: appLocale, now });
  await openLink(app, bookingPageTokens.booked);
  await expect(page.getByTestId("booking-video-link")).toHaveAttribute("href", "https://meet.example.test/abc");
  await page.getByTestId("booking-reschedule").click();
  await audit(app, page, appLocale);
  await screenshot(page, testInfo, "reschedule-confirmation");
  await page.getByTestId("booking-reschedule-confirm").click();
  await expect(page.getByTestId("booking-notice-rescheduling")).toBeVisible();

  const [, second = ""] = fixtureSlots(now, 1);
  await page.getByTestId(`booking-slot-${second}`).click();
  await page.getByTestId("booking-confirm").click();
  await expect(page.getByTestId("booking-booked")).toBeVisible();
  await page.getByTestId("booking-cancel").click();
  await page.getByTestId("booking-cancel-confirm").click();
  await expect(page.getByTestId("booking-cancelled")).toBeVisible();
  await audit(app, page, appLocale);
});

test("a booking changed elsewhere is shown before anything changes", async ({ app, appLocale, page }) => {
  const fixture = await useBookingPageFixture(page, { locale: appLocale });
  app.monitor.expectErrorResponse({ url: api(app, "/cancel"), status: 409 });
  await openLink(app, bookingPageTokens.booked);
  await expect(page.getByTestId("booking-booked")).toBeVisible();
  fixture.replaceBooking(bookingPageTokens.booked);
  await page.getByTestId("booking-cancel").click();
  await page.getByTestId("booking-cancel-confirm").click();
  await expect(page.getByTestId("booking-notice-bookingChanged")).toBeVisible();
  await expect(page.getByTestId("booking-booked")).toBeVisible();
});

test("a cancel whose answer is lost says the interview is cancelled or the link is over", async ({
  app,
  appLocale,
  page,
}) => {
  await useBookingPageFixture(page, { locale: appLocale, lostCancels: 1 });
  app.monitor.expectFailedRequest(api(app, "/cancel"));
  app.monitor.expectErrorResponse({ url: api(app, ""), status: 401 });
  await openLink(app, bookingPageTokens.booked);
  await page.getByTestId("booking-cancel").click();
  await page.getByTestId("booking-cancel-confirm").click();
  await expect(page.getByTestId("booking-cancel-refused")).toBeVisible();
});

test("every refused link reads the same", async ({ app, appLocale, page }) => {
  await useBookingPageFixture(page, { locale: appLocale });
  app.monitor.expectErrorResponse({ url: api(app, ""), status: 401 });
  await openLink(app, bookingPageTokens.invalid);
  if (appLocale === "pt-BR") await app.switchLocale(appLocale);
  await expect(page.getByTestId("booking-invalid")).toBeVisible();
  await audit(app, page, appLocale);
});
