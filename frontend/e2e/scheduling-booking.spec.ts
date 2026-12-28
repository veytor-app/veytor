// The booking journey against the real API, the calendar stand-in, and Mailpit (interview
// scheduling spec §9 S6 criterion 6). `scheduling-booking-contract-ui.spec.ts` covers the page's
// own states on fixtures.

import type { Browser, Page, TestInfo } from "@playwright/test";

import { type AppDriver, expect, test } from "./support/app-test";
import { eventsOf, INTERVIEWER_HOURS, INTERVIEWER_ZONE, prepareInterviewing } from "./support/booking-journey";
import { maskedNumber, whatsappConsent } from "./support/booking-page";
import { visitorOnPhone } from "./support/career-journey";
import { emailedBookingLink, linkToken } from "./support/mailpit";
import { readFile } from "node:fs/promises";

const CANDIDATE_ZONE = "America/Sao_Paulo";

async function openPage(browser: Browser, app: AppDriver, testInfo: TestInfo, link: URL) {
  const visitor = await visitorOnPhone(browser, app, testInfo);
  await visitor.page.goto(`${link.pathname}${link.hash}`);
  return visitor;
}

/**
 * Shows the second day with slots. The server's minimum notice cuts the first one, so how much of it
 * is left depends on the time of day. The second day always has all of the working hours.
 */
async function showFullDay(page: Page) {
  const day = page.locator('[data-testid^="booking-day-"]').nth(1);
  await day.click();
  await expect(day).toHaveAttribute("aria-pressed", "true");
}

/** Picks the candidate's zone and returns the instants of a full day. */
async function pickZone(page: Page): Promise<string[]> {
  await page.getByTestId("booking-time-zone").selectOption(CANDIDATE_ZONE);
  await showFullDay(page);
  const slots = page.locator('[data-testid^="booking-slot-2"]');
  await expect(slots.first()).toBeVisible();
  const ids = await slots.evaluateAll((elements) => elements.map((element) => element.getAttribute("data-testid")));
  return ids.map((id) => (id ?? "").slice("booking-slot-".length));
}

const clock = (locale: string, instant: string, timeZone: string) =>
  new Intl.DateTimeFormat(locale, { timeZone, hour: "numeric", minute: "2-digit" }).format(new Date(instant));

const berlin = (instant: string) =>
  new Intl.DateTimeFormat("en-GB", { timeZone: INTERVIEWER_ZONE, hour: "2-digit", minute: "2-digit" }).format(
    new Date(instant),
  );

async function book(page: Page, instant: string) {
  await page.getByTestId(`booking-slot-${instant}`).click();
  await page.getByTestId("booking-confirm").click();
  await expect(page.getByTestId("booking-booked")).toBeVisible();
}

/** The one event that stands for the candidate's interview, once the sync worker has written it. */
async function syncedEvent(email: string) {
  await expect.poll(async () => (await eventsOf(email)).filter((event) => !event.cancelled).length).toBe(1);
  const [event] = (await eventsOf(email)).filter((candidate) => !candidate.cancelled);
  if (!event) throw new Error("The calendar stand-in holds no event.");
  return event;
}

test("a candidate books from the emailed link, in their own time zone", async ({
  app,
  appLocale,
  browser,
}, testInfo) => {
  const interviewing = await prepareInterviewing(app);
  const email = interviewing.email("candidate");
  await interviewing.invite({ email });
  // The privacy notice is the first email, so the invitation is at least the second.
  const visitor = await openPage(browser, app, testInfo, await emailedBookingLink(email, 2));
  const { page } = visitor;

  const offered = await pickZone(page);
  for (const instant of offered) {
    const start = berlin(instant);
    expect(start >= INTERVIEWER_HOURS.start && start < INTERVIEWER_HOURS.end, `${start} in Berlin`).toBe(true);
  }
  const [first = ""] = offered;
  await expect(page.getByTestId(`booking-slot-${first}`)).toHaveText(clock(appLocale, first, CANDIDATE_ZONE));
  await page.getByTestId(`booking-slot-${first}`).click();
  await expect(page.getByTestId("booking-channel-email")).toBeVisible();
  await book(page, first);
  await page.screenshot({ path: testInfo.outputPath("booked.png"), fullPage: true });

  const event = await syncedEvent(email);
  expect(Date.parse(event.body.start.dateTime)).toBe(Date.parse(first));
  // The page reads the link when it opens, so the link of a synced event shows on the next load.
  await expect(async () => {
    await page.reload();
    await expect(page.getByTestId("booking-video-link")).toHaveAttribute(
      "href",
      `https://meet.example.test/${event.id}`,
      { timeout: 2_000 },
    );
  }).toPass();
  expect(visitor.errors).toEqual([]);
  await visitor.close();
  await interviewing.owner.dispose();
});

test("two candidates confirm the same slot and one of them gets it", async ({ app, browser }, testInfo) => {
  const interviewing = await prepareInterviewing(app);
  const contenders = [];
  for (const local of ["first", "second"]) {
    const email = interviewing.email(local);
    const link = await interviewing.invite({ email });
    const visitor = await openPage(browser, app, testInfo, await link.share());
    contenders.push({ email, visitor, offered: await pickZone(visitor.page) });
  }
  const [slot = ""] = contenders[0]?.offered ?? [];
  for (const { visitor } of contenders) {
    await visitor.page.getByTestId(`booking-slot-${slot}`).click();
  }

  const answers = await Promise.all(
    contenders.map(async (contender) => {
      const { page } = contender.visitor;
      const [response] = await Promise.all([
        page.waitForResponse((answer) => new URL(answer.url()).pathname.endsWith("/v1/scheduling/current/book")),
        page.getByTestId("booking-confirm").click(),
      ]);
      return { ...contender, status: response.status() };
    }),
  );
  expect(answers.map(({ status }) => status).sort()).toEqual([200, 409]);

  for (const { email, visitor, status } of answers) {
    if (status === 200) {
      await expect(visitor.page.getByTestId("booking-booked")).toBeVisible();
      await syncedEvent(email);
    } else {
      await expect(visitor.page.getByTestId("booking-notice-slotTaken")).toBeVisible();
      await expect(visitor.page.getByTestId(`booking-slot-${slot}`)).toHaveCount(0);
      expect(await eventsOf(email)).toEqual([]);
    }
    await visitor.close();
  }
  await interviewing.owner.dispose();
});

test("a messaging channel shows the masked number and email stays choosable", async ({ app, browser }, testInfo) => {
  const interviewing = await prepareInterviewing(app);
  const email = interviewing.email("candidate");
  const link = await (await interviewing.invite({ email })).share();
  const visitor = await visitorOnPhone(browser, app, testInfo);
  const { page } = visitor;
  // A real WhatsApp choice needs the server side of S7: only its entry is added to the real state.
  await page.route(
    (url) => url.pathname.endsWith("/v1/scheduling/current"),
    async (route) => {
      const response = await route.fetch();
      const state = await response.json();
      state.reminder_channels.push({
        channel: "whatsapp",
        destination_hint: maskedNumber,
        reminder_offer: "offer-1",
        consent_text: whatsappConsent,
      });
      await route.fulfill({ response, json: state });
    },
  );
  await page.goto(`${link.pathname}${link.hash}`);
  const [first = ""] = await pickZone(page);
  await page.getByTestId(`booking-slot-${first}`).click();
  await expect(page.getByTestId("booking-consent-whatsapp")).toHaveText(whatsappConsent);
  await page.getByTestId("booking-channel-email").check();
  await page.getByTestId("booking-confirm").click();
  await expect(page.getByTestId("booking-booked")).toBeVisible();
  await visitor.close();
  await interviewing.owner.dispose();
});

test("a candidate without an email books a shared link and saves the calendar file", async ({
  app,
  browser,
}, testInfo) => {
  const interviewing = await prepareInterviewing(app);
  const phone = `+1202555${String(Math.floor(Math.random() * 10_000)).padStart(4, "0")}`;
  const link = await (await interviewing.invite({ phone })).share();
  const visitor = await openPage(browser, app, testInfo, link);
  const { page } = visitor;
  const [first = ""] = await pickZone(page);
  await page.getByTestId(`booking-slot-${first}`).click();
  await expect(page.getByTestId("booking-channel-none")).toBeVisible();
  await expect(page.getByTestId("booking-channel-email")).toHaveCount(0);
  await page.getByTestId("booking-confirm").click();
  await expect(page.getByTestId("booking-booked")).toBeVisible();

  const [download] = await Promise.all([
    page.waitForEvent("download"),
    page.getByTestId("booking-add-to-calendar").click(),
  ]);
  const file = await readFile(await download.path(), "utf8");
  expect(file).toContain(`DTSTART:${new Date(first).toISOString().replace(/[-:]|\.\d{3}/g, "")}`);
  expect(file).not.toContain(linkToken(link));
  await visitor.close();
  await interviewing.owner.dispose();
});

test("a reschedule moves the interview, a resend ends the old link, and a cancel ends the new one", async ({
  app,
  browser,
}, testInfo) => {
  const interviewing = await prepareInterviewing(app);
  const email = interviewing.email("candidate");
  const invitation = await interviewing.invite({ email });
  const oldLink = await emailedBookingLink(email, 2);
  const visitor = await openPage(browser, app, testInfo, oldLink);
  const { page } = visitor;
  const offered = await pickZone(page);
  // The day's first and last slots do not overlap.
  const [first = ""] = offered;
  const later = offered.at(-1) ?? "";
  await book(page, first);
  await syncedEvent(email);

  await page.getByTestId("booking-reschedule").click();
  await page.getByTestId("booking-reschedule-confirm").click();
  await expect(page.getByTestId("booking-notice-rescheduling")).toBeVisible();
  await showFullDay(page);
  await book(page, later);
  await expect.poll(async () => Date.parse((await syncedEvent(email)).body.start.dateTime)).toBe(Date.parse(later));

  // The old time is free again for another candidate of the same interviewer.
  const other = await interviewing.invite({ email: interviewing.email("other") });
  const next = await openPage(browser, app, testInfo, await other.share());
  await pickZone(next.page);
  await expect(next.page.getByTestId(`booking-slot-${first}`)).toBeVisible();
  await next.close();

  await invitation.resend();
  await expect.poll(async () => linkToken(await emailedBookingLink(email, 2)) !== linkToken(oldLink)).toBe(true);
  const newLink = await emailedBookingLink(email, 2);
  await visitor.close();

  const stale = await openPage(browser, app, testInfo, oldLink);
  await expect(stale.page.getByTestId("booking-invalid")).toBeVisible();
  await stale.close();

  const current = await openPage(browser, app, testInfo, newLink);
  await current.page.getByTestId("booking-cancel").click();
  await current.page.getByTestId("booking-cancel-confirm").click();
  await expect(current.page.getByTestId("booking-cancelled")).toBeVisible();
  await expect.poll(async () => (await eventsOf(email)).every((event) => event.cancelled)).toBe(true);
  await current.close();

  const ended = await openPage(browser, app, testInfo, newLink);
  await expect(ended.page.getByTestId("booking-invalid")).toBeVisible();
  await ended.close();
  await interviewing.owner.dispose();
});
