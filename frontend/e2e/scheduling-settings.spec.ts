/**
 * Interview scheduling spec §9 S5 criterion 7, against the real API, the calendar stand-in, and
 * Mailpit: two interviewers connect their calendars, a recruiter pools them, schedules from the
 * drawer, and shares a link with a candidate who has only a phone. Runs in every project: `en-US`
 * and `pt-BR`, Light and Dark.
 */
import { type Page, request, type TestInfo } from "@playwright/test";

import { STORAGE_KEYS } from "../src/lib/preferences";
import { type AppDriver, expect, test } from "./support/app-test";
import { expectLocalizedStrings, findContrastFailures } from "./support/audits";
import { grantAsMockAccount } from "./support/calendar-account";
import { createOpenJob, visitorOnPhone } from "./support/career-journey";
import { calendarMockOrigin } from "./support/editions";
import { waitForSubject } from "./support/mailpit";
import { type CreatedUser, OwnerApi, signInAs, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";

/**
 * Over the pipeline board, `strings` is off (candidate names are not bundle strings) and `scope`
 * leaves out the board that the drawer dims.
 */
async function audit(app: AppDriver, testInfo: TestInfo, name: string, { strings = true, scope = "body" } = {}) {
  await app.monitor.idle();
  if (strings) await expectLocalizedStrings(app.page, app.locale);
  await expect.poll(() => findContrastFailures(app.page, scope), { message: `contrast of ${name}` }).toEqual([]);
  for (const width of [1440, 1280, 1024, 768, 390]) {
    await app.page.setViewportSize({ width, height: width === 1280 ? 720 : 900 });
    expect(
      await app.page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth),
      `${name} scrolls sideways at ${width}px`,
    ).toBeLessThanOrEqual(0);
    await app.page.screenshot({
      path: testInfo.outputPath(`${name}-${width}-${testInfo.project.name}.png`),
      animations: "disabled",
    });
  }
  await app.page.setViewportSize({ width: 1280, height: 720 });
}

async function tellCalendar(path: string, data?: unknown) {
  const context = await request.newContext();
  try {
    const response = await context.post(`${calendarMockOrigin()}${path}`, data === undefined ? {} : { data });
    expect(response.ok(), "tell the calendar stand-in").toBe(true);
  } finally {
    await context.dispose();
  }
}

/** Connects the user's calendar on the settings page and saves working hours in `zone`. */
async function connectCalendar(
  app: AppDriver,
  page: Page,
  user: CreatedUser,
  provider: "google" | "microsoft",
  zone: string,
) {
  await signInAs(page, app.monitor.appOrigin, user);
  app.signedIn();
  await app.open("/settings/calendar");
  await grantAsMockAccount(user.email, async () => {
    await page.getByTestId(`calendar-connect-${provider}`).click();
    await expect(page.getByTestId("calendar-result")).toBeVisible();
  });
  await expect(page.getByTestId("calendar-result")).toContainText(
    app.t("interviews.scheduling.calendar.results.connected"),
  );
  await expect(page.getByTestId("calendar-account")).toContainText(user.email);
  await expect(page.getByTestId("calendar-status")).toHaveText(app.t("interviews.scheduling.calendar.status.active"));

  await page.getByTestId("hours-time-zone").fill(zone);
  await page.getByTestId("hours-add-mon").click();
  await page.getByTestId("hours-start-mon-0").fill("09:00");
  await page.getByTestId("hours-end-mon-0").fill("18:00");
  await page.getByTestId("hours-copy-mon").click();
  await page.getByTestId("hours-save").click();
  await expect(page.getByTestId("hours-saved")).toHaveText(app.t("settings.workingHours.saved"));
  await audit(app, test.info(), `calendar-${provider}`);
}

/** The first weekday at least two days ahead, past every minimum notice. */
function freeWeekday(): string {
  const day = new Date();
  day.setUTCDate(day.getUTCDate() + 2);
  while (day.getUTCDay() === 0 || day.getUTCDay() === 6) day.setUTCDate(day.getUTCDate() + 1);
  return day.toISOString().slice(0, 10);
}

function invitationSubject(locale: string, job: string, organization: string): string {
  const template = readFileSync(
    join(import.meta.dirname, `../../crates/ats-core/src/country_packs/us/scheduling/invitation.${locale}.txt`),
    "utf8",
  );
  const [subject = ""] = template.split("\n");
  return subject.replace("{job_title}", job).replace("{organization_name}", organization);
}

test("calendars, a pool, and scheduling from the drawer", async ({ app, appLocale, browser, page }, testInfo) => {
  test.setTimeout(6 * 60_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, app.account);
  const suffix = randomUUID().slice(0, 8);
  try {
    const unit = await owner.createUnit(`Scheduling ${suffix}`, { countryCode: "US" });
    const base = `/v1/business-units/${unit}`;
    const member = (role: "interviewer" | "recruiter") => [{ business_unit_id: unit, role }];
    const ana = await owner.createUser("ana", "member", member("interviewer"), `Ana ${suffix}`);
    const bruno = await owner.createUser("bruno", "member", member("interviewer"), `Bruno ${suffix}`);
    const rita = await owner.createUser("rita", "member", member("recruiter"), `Rita ${suffix}`);

    // The owner opens the job; the recruiter does everything after.
    await app.open("/jobs");
    const me: { user: { id: string } } = await (await page.request.get("/v1/me")).json();
    await page.evaluate(({ key, value }) => localStorage.setItem(key, value), {
      key: `${STORAGE_KEYS.activeBusinessUnit}.${me.user.id}`,
      value: unit,
    });
    const job = await createOpenJob(app, unit, `Platform engineer ${suffix}`);
    const apply = async (fullName: string, contact: { email: string } | { phone: string }) => {
      const candidate = await owner.createCandidate(unit, { fullName, locale: appLocale, ...contact });
      const application = await owner.write<{ id: string }>("post", `${base}/jobs/${job.id}/applications`, {
        candidate_id: candidate,
      });
      return application.id;
    };
    const email = uniqueEmail(app.account, "candidate");
    const emailed = await apply("Jordan Example", { email });
    const phoneOnly = await apply("Rafa Souza", {
      phone: `+1202555${String(Math.floor(Math.random() * 10_000)).padStart(4, "0")}`,
    });

    await test.step("Ana connects Google, in Berlin", () => connectCalendar(app, page, ana, "google", "Europe/Berlin"));
    await test.step("Bruno connects Microsoft 365, in São Paulo", () =>
      connectCalendar(app, page, bruno, "microsoft", "America/Sao_Paulo"));

    const day = freeWeekday();
    // 09:00 UTC is working time in Berlin only; 14:00 UTC is working time for both.
    const slot = (hour: string) => page.locator(`[data-testid="availability-slot"][data-start^="${day}T${hour}:00"]`);
    async function openPreview() {
      await page.goto("/settings/interviewer-pools");
      await page.getByTestId("pool-preview").click();
      await expect(page.getByTestId("availability-member")).toHaveCount(2);
    }

    await test.step("Rita pools both and reads the preview", async () => {
      await signInAs(page, app.monitor.appOrigin, rita);
      await app.open("/settings/interviewer-pools");
      await page.getByTestId("pool-create").click();
      await page.getByTestId("pool-name").fill(`Panel ${suffix}`);
      for (const user of [ana, bruno]) {
        await page.getByTestId("pool-add-member").click();
        await page.getByTestId(`pool-option-${user.id}`).click();
        await expect(page.getByTestId("pool-add-member")).toBeFocused();
      }
      await page.getByTestId("pool-save").click();
      await expect(page.getByTestId("pool-dialog")).toBeHidden();
      await expect(page.getByTestId("pool-eligibility")).toHaveText([
        app.t("settings.interviewerPools.eligibility.eligible"),
        app.t("settings.interviewerPools.eligibility.eligible"),
      ]);

      await openPreview();
      await expect(slot("09").getByTestId("availability-free")).toHaveText([new RegExp(ana.displayName)]);
      await expect(slot("14").getByTestId("availability-free")).toHaveCount(2);
      await audit(app, testInfo, "preview");

      await tellCalendar(`/inspector/accounts/${encodeURIComponent(ana.email)}/busy`, {
        busy: [{ start: `${day}T08:00:00Z`, end: `${day}T11:00:00Z` }],
      });
      await openPreview();
      await expect(slot("14")).toBeVisible();
      await expect(slot("09")).toHaveCount(0);
    });

    const openDrawer = async (application: string) => {
      await page.goto(`/jobs/${job.id}/pipeline?application=${application}`);
      await expect(page.getByTestId("interviews-section")).toBeVisible();
    };
    const schedule = async () => {
      const { items } = await owner.read<{ items: { id: string }[] }>(`${base}/interviewer-pools`);
      await page.getByTestId("scheduling-open").click();
      await page.getByTestId("scheduling-interviewer").click();
      await page.getByTestId(`scheduling-pool-${items[0]?.id}`).click();
      await page.getByTestId("scheduling-title").fill("Technical interview");
      await page.getByTestId("scheduling-submit").click();
      await expect(page.getByTestId("scheduling-dialog")).toBeHidden();
    };
    const invitation = page.getByTestId("scheduling-invitation");

    await test.step("the link is emailed", async () => {
      await openDrawer(emailed);
      await schedule();
      const { organizationName } = await app.ownerNames();
      const text = await waitForSubject(email, invitationSubject(appLocale, job.title, organizationName));
      expect(text).toContain("/schedule/open#token=");
      await expect(async () => {
        await openDrawer(emailed);
        await expect(invitation).toHaveAttribute("data-invitation", "email", { timeout: 2_000 });
      }).toPass();
      await audit(app, testInfo, "drawer-emailed", {
        strings: false,
        scope: '[data-testid="interviews-section"]',
      });
    });

    await test.step("a candidate with only a phone gets the link by hand", async () => {
      await openDrawer(phoneOnly);
      await schedule();
      await expect(async () => {
        await openDrawer(phoneOnly);
        await expect(invitation).toHaveAttribute("data-invitation", "notSent", { timeout: 2_000 });
      }).toPass();
      await expect(invitation).toHaveText(app.t("interviews.scheduling.link.invitation.notSent"));
      await page.getByTestId("scheduling-share").click();
      await page.getByTestId("scheduling-confirm-accept").click();
      const field = page.getByTestId("scheduling-share-url");
      await expect(field).toHaveValue(/\/schedule\/open#token=/);
      const link = new URL(await field.inputValue());
      await page.getByTestId("scheduling-share-close").click();
      await expect(invitation).toHaveAttribute("data-invitation", "shared");

      const visitor = await visitorOnPhone(browser, app, testInfo);
      await visitor.page.goto(`${link.pathname}${link.hash}`);
      await expect(visitor.page.locator('[data-testid^="booking-slot-2"]').first()).toBeVisible();
      expect(visitor.errors).toEqual([]);
      await visitor.close();
    });

    await test.step("a revoked calendar asks to reconnect", async () => {
      await tellCalendar(`/inspector/accounts/${encodeURIComponent(bruno.email)}/revoke`);
      await expect(async () => {
        await openPreview();
        await expect(page.locator(`[data-testid="availability-member"][data-user="${bruno.id}"]`)).toHaveAttribute(
          "data-eligibility",
          "needs_reconnect",
          { timeout: 5_000 },
        );
      }).toPass();
      await audit(app, testInfo, "preview-needs-reconnect");
    });
  } finally {
    await owner.dispose();
  }
});
