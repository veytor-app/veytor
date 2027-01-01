import { expect, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { expectLocalizedStrings, PageMonitor } from "./support/audits";
import { chooseLocale } from "./support/locale";
import { translate } from "./support/locale-bundles";
import { pipelineFixtureIds as ids, installPipelineFixture, pipelineFixture } from "./support/pipeline";
import {
  authorizationUrl,
  brokenConnection,
  installSchedulingFixture,
  interview,
  schedulingFixtureIds,
  sharedBookingUrl,
} from "./support/scheduling";

type Schema = components["schemas"];

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});

async function signIn(page: Page, scheduling = ["scheduling.read", "scheduling.manage"]) {
  const me: Schema["Me"] = {
    business_units: [
      {
        id: ids.businessUnit,
        name: "Engineering",
        archived: false,
        country_code: "US",
        currency_code: "USD",
        distance_unit: "mi",
        is_external_client: false,
      },
    ],
    organization: { id: ids.businessUnit, name: "Example", slug: "example" },
    edition: "community",
    enterprise_modules: [],
    permissions: {
      organization: ["organization.read"],
      business_units: {
        [ids.businessUnit]: ["applications.read", "jobs.read", ...scheduling],
      },
    },
    user: { id: ids.candidate, org_role: "member", display_name: "Example Recruiter", email: "r@example.test" },
  };
  await page.route("**/v1/me", (route) => route.fulfill({ json: me }));
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
}

async function switchLocale(page: Page, locale: AppOptions["appLocale"]) {
  if (locale === "en-US") return;
  await chooseLocale(page, locale);
  await expect(page.locator("html")).toHaveAttribute("lang", locale);
}

async function captureWidths(page: Page, name: string, path: (file: string) => string) {
  for (const width of [1440, 1280, 1024, 768, 390]) {
    await page.setViewportSize({ width, height: 900 });
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
    await page.screenshot({ path: path(`${name}-${width}.png`) });
  }
  await page.setViewportSize({ width: 1280, height: 900 });
}

scenario("reconnects, reports the redirect result, and disconnects", async ({ page, appLocale, baseURL }, testInfo) => {
  const monitor = new PageMonitor(page, new URL(baseURL ?? "").origin);
  await signIn(page);
  let connection: Schema["CalendarConnection"] | null = brokenConnection;
  await page.route("**/v1/me/calendar-connection", (route) => {
    if (route.request().method() === "DELETE") {
      connection = null;
      return route.fulfill({ status: 204 });
    }
    return route.fulfill({
      json: { connection, available_providers: ["google", "microsoft"] } satisfies Schema["MyCalendarConnection"],
    });
  });
  await page.route("**/v1/me/calendar-connection/authorize", (route) =>
    route.fulfill({ json: { authorization_url: authorizationUrl } satisfies Schema["CalendarAuthorization"] }),
  );
  await page.route(authorizationUrl, (route) =>
    route.fulfill({ contentType: "text/html", body: '<p data-testid="provider">provider</p>' }),
  );
  await page.route("**/v1/me/scheduling-preferences", (route) =>
    route.fulfill({
      json: {
        time_zone: "UTC",
        weekly_hours: null,
        buffer_minutes: 15,
        daily_cap: 3,
        updated_at: null,
      } satisfies Schema["SchedulingPreferences"],
    }),
  );
  await page.goto("/settings/calendar?result=scope_missing");
  await expect(page.getByTestId("calendar-connection")).toBeVisible();
  await switchLocale(page, appLocale);
  await expect(page.getByTestId("calendar-result")).toContainText(
    translate(appLocale, "interviews.scheduling.calendar.results.scope_missing"),
  );
  await expect(page.getByTestId("calendar-reason")).toBeVisible();
  await expect(page.getByTestId("hours-form")).toBeVisible();
  await expectLocalizedStrings(page, appLocale);
  await captureWidths(page, "calendar", (file) => testInfo.outputPath(file));
  await page.getByTestId("calendar-disconnect").click();
  await page.getByTestId("calendar-disconnect-confirm").click();
  await expect(page.getByTestId("calendar-empty")).toBeVisible();
  await expect(page.getByTestId("calendar-result")).toBeHidden();
  await page.getByTestId("calendar-connect-microsoft").click();
  await expect(page.getByTestId("provider")).toBeVisible();
  expect(monitor.consoleErrors).toEqual([]);
});

scenario("shows the user's own upcoming interviews", async ({ page, appLocale, baseURL }, testInfo) => {
  const monitor = new PageMonitor(page, new URL(baseURL ?? "").origin);
  await signIn(page);
  await page.route("**/v1/me/interviews", (route) =>
    route.fulfill({
      json: {
        items: [{ ...interview(ids.application, ids.job), calendar_sync_reason: "conflict" }],
      } satisfies Schema["ScheduledInterviewList"],
    }),
  );
  await page.goto("/interviews");
  await expect(page.getByTestId(`my-interview-${schedulingFixtureIds.event}`)).toBeVisible();
  await switchLocale(page, appLocale);
  await expect(page.getByTestId("interview-video")).toHaveAttribute("href", "https://meet.example.test/room");
  await expect(page.getByTestId("interview-sync")).toHaveText(
    translate(appLocale, "interviews.scheduling.interview.syncReason.conflict"),
  );
  await expectLocalizedStrings(page, appLocale);
  await captureWidths(page, "my-interviews", (file) => testInfo.outputPath(file));
  expect(monitor.consoleErrors).toEqual([]);
});

scenario("schedules, shares a link once, and cancels from the drawer", async ({ page, appLocale }, testInfo) => {
  await signIn(page);
  await installPipelineFixture(page, pipelineFixture(2));
  const fixture = await installSchedulingFixture(page, {
    unit: ids.businessUnit,
    application: ids.application,
    job: ids.job,
  });
  await page.goto(`/jobs/${ids.job}/pipeline`);
  await expect(page.getByTestId("pipeline-board")).toBeVisible();
  await switchLocale(page, appLocale);
  await page.getByTestId(`application-open-${ids.application}`).click();
  const section = page.getByTestId("interviews-section");
  await expect(section.getByTestId("scheduling-invitation")).toHaveText(
    translate(appLocale, "interviews.scheduling.link.invitation.notSent"),
  );

  await page.getByTestId("scheduling-open").click();
  await page.getByTestId("scheduling-submit").click();
  await expect(page.getByTestId("scheduling-missing")).toBeVisible();
  await page.getByTestId("scheduling-interviewer").click();
  await page.getByTestId(`scheduling-interviewer-${schedulingFixtureIds.interviewer}`).click();
  // The select restores focus to its trigger on close, before the next field can take focus.
  await expect(page.getByTestId("scheduling-interviewer")).toBeFocused();
  await page.getByTestId("scheduling-title").fill("Portfolio review");
  await captureWidths(page, "schedule-dialog", (file) => testInfo.outputPath(file));
  await page.getByTestId("scheduling-submit").click();
  await expect(page.getByTestId("scheduling-dialog")).toBeHidden();

  await section.getByTestId("scheduling-share").click();
  await page.getByTestId("scheduling-confirm-accept").click();
  await expect(page.getByTestId("scheduling-share-url")).toHaveValue(sharedBookingUrl);
  expect(page.url()).not.toContain("FixtureBookingCredential");
  expect(await page.evaluate(() => JSON.stringify([{ ...localStorage }, { ...sessionStorage }]))).not.toContain(
    "FixtureBookingCredential",
  );
  await page.getByTestId("scheduling-share-close").click();
  await expect(page.getByTestId("scheduling-share-dialog")).toBeHidden();
  await expect(section.getByTestId("scheduling-share")).toBeFocused();

  await section.getByTestId("interview-cancel").click();
  await page.getByTestId("scheduling-reopen").click();
  await page.getByTestId("scheduling-confirm-accept").click();
  await expect(section.getByTestId("interview-not-told")).toBeVisible();
  await captureWidths(page, "drawer", (file) => testInfo.outputPath(file));
  expect(fixture.writes).toEqual([
    {
      path: "create",
      body: {
        interviewer_user_id: schedulingFixtureIds.interviewer,
        title: "Portfolio review",
        duration_minutes: 60,
        min_notice_minutes: 720,
        horizon_days: 14,
        expires_in_days: 7,
      },
    },
    { path: "share", body: null },
    { path: "cancel-interview", body: { reopen_link: false } },
  ]);
});

async function openDrawer(page: Page, locale: AppOptions["appLocale"]) {
  await page.goto(`/jobs/${ids.job}/pipeline`);
  await expect(page.getByTestId("pipeline-board")).toBeVisible();
  await switchLocale(page, locale);
  await page.getByTestId(`application-open-${ids.application}`).click();
  await expect(page.getByTestId("pipeline-application-stage")).toBeVisible();
}

scenario("explains refused schedules, then resends and cancels a link", async ({ page, appLocale }) => {
  await signIn(page);
  await installPipelineFixture(page, pipelineFixture(2));
  const fixture = await installSchedulingFixture(page, {
    unit: ids.businessUnit,
    application: ids.application,
    job: ids.job,
  });
  fixture.refusals.push(
    {
      status: 409,
      type: "urn:talvoro:problem:calendar-not-connected",
      interviewers: [
        {
          user: { id: schedulingFixtureIds.interviewer, display_name: "Sam Interviewer" },
          eligibility: "needs_reconnect",
        },
      ],
    },
    {
      status: 422,
      type: "urn:talvoro:problem:validation-failed",
      errors: [{ pointer: "/title", message: "Invalid", code: "invalid" }],
    },
  );
  await openDrawer(page, appLocale);
  await page.getByTestId("scheduling-open").click();
  await page.getByTestId("scheduling-interviewer").click();
  await page.getByTestId(`scheduling-interviewer-${schedulingFixtureIds.interviewer}`).click();
  await expect(page.getByTestId("scheduling-interviewer")).toBeFocused();
  await page.getByTestId("scheduling-title").fill("Portfolio review");

  const notice = page.getByTestId("scheduling-min_notice_hours");
  await notice.fill("");
  await page.getByTestId("scheduling-submit").click();
  await expect(notice).toHaveValue("");
  await expect(notice).toHaveAttribute("aria-invalid", "true");
  await expect(notice).toBeFocused();
  await expect(notice).toHaveAccessibleDescription(translate(appLocale, "interviews.scheduling.form.numberRequired"));
  expect(fixture.writes).toEqual([]);
  await notice.fill("6");

  await page.getByTestId("scheduling-submit").click();
  await expect(page.getByTestId("scheduling-ineligible")).toContainText(
    `Sam Interviewer: ${translate(appLocale, "interviews.scheduling.eligibility.needs_reconnect")}`,
  );
  expect(fixture.writes).toMatchObject([{ path: "create", body: { min_notice_minutes: 360 } }]);
  await page.getByTestId("scheduling-submit").click();
  const title = page.getByTestId("scheduling-title");
  await expect(title).toHaveAttribute("aria-invalid", "true");
  await expect(title).toHaveAccessibleDescription(
    `${translate(appLocale, "interviews.scheduling.form.titleHint")} ${translate(appLocale, "errors.fields.invalid")}`,
  );
  await expect(page.getByTestId("field-scheduling-title-error")).toBeVisible();
  await page.keyboard.press("Escape");

  const section = page.getByTestId("interviews-section");
  await section.getByTestId("scheduling-resend").click();
  await expect.poll(() => fixture.writes.at(-1)).toEqual({ path: "resend", body: {} });
  await section.getByTestId("scheduling-cancel-link").click();
  await page.getByTestId("scheduling-confirm-accept").click();
  await expect(section.getByTestId("scheduling-link-status")).toHaveText(
    translate(appLocale, "interviews.scheduling.link.status.cancelled"),
  );
  await expect(section.getByTestId("scheduling-resend")).toHaveCount(0);
  expect(fixture.writes.at(-1)).toEqual({ path: "cancel-link", body: null });
});

scenario("schedules with an interviewer pool", async ({ page, appLocale }, testInfo) => {
  await signIn(page);
  await installPipelineFixture(page, pipelineFixture(2));
  const fixture = await installSchedulingFixture(page, {
    unit: ids.businessUnit,
    application: ids.application,
    job: ids.job,
  });
  fixture.refusals.push({
    status: 422,
    type: "urn:talvoro:problem:validation-failed",
    errors: [{ pointer: "/pool_id", message: "Archived", code: "scheduling.pool_archived" }],
  });
  await openDrawer(page, appLocale);
  await page.getByTestId("scheduling-open").click();
  await page.getByTestId("scheduling-interviewer").click();
  await page.getByTestId(`scheduling-pool-${schedulingFixtureIds.pool}`).click();
  await expect(page.getByTestId("scheduling-interviewer")).toHaveAccessibleDescription(
    translate(appLocale, "interviews.scheduling.form.poolHint_other", {
      allocation: translate(appLocale, "settings.interviewerPools.allocations.round_robin.label"),
      eligible: "1",
      count: "2",
    }),
  );
  await page.getByTestId("scheduling-title").fill("Panel interview");
  await captureWidths(page, "schedule-dialog-pool", (file) => testInfo.outputPath(file));
  await page.getByTestId("scheduling-submit").click();
  await expect(page.getByTestId("field-scheduling-interviewer-error")).toHaveText(
    translate(appLocale, "errors.fields.scheduling.pool_archived"),
  );
  await page.getByTestId("scheduling-submit").click();
  await expect(page.getByTestId("scheduling-dialog")).toBeHidden();
  expect(fixture.writes.at(-1)?.body).toEqual({
    pool_id: schedulingFixtureIds.pool,
    title: "Panel interview",
    duration_minutes: 60,
    min_notice_minutes: 720,
    horizon_days: 14,
    expires_in_days: 7,
  });
});

scenario("previews when a pool is free, a week at a time", async ({ page, appLocale }, testInfo) => {
  await signIn(page);
  await installSchedulingFixture(page, { unit: ids.businessUnit, application: ids.application, job: ids.job });
  await page.goto("/settings/interviewer-pools");
  await expect(page.getByTestId("pool-card")).toBeVisible();
  await switchLocale(page, appLocale);
  await page.getByTestId("pool-preview").click();
  const sheet = page.getByTestId("availability-sheet");
  await expect(sheet.getByTestId("availability-slot")).toHaveCount(2);
  const free = (slot: number) => sheet.getByTestId("availability-slot").nth(slot).getByTestId("availability-free");
  await expect(free(0).locator("bdi")).toHaveText(["Sam Interviewer"]);
  await expect(free(1).locator("bdi")).toHaveText(["Sam Interviewer", "Maria Aparecida dos Santos Albuquerque"]);
  await expect(free(1).locator("bdi").last()).toBeVisible();
  await expect(sheet.locator('[data-eligibility="provider_unavailable"]')).toContainText(
    translate(appLocale, "settings.interviewerPools.eligibility.provider_unavailable"),
  );
  await expect(sheet.getByTestId("availability-previous")).toBeDisabled();
  const week = await sheet.getByTestId("availability-week").textContent();
  await sheet.getByTestId("availability-next").click();
  await expect(sheet.getByTestId("availability-week")).not.toHaveText(week ?? "");
  await expectLocalizedStrings(page, appLocale);
  await captureWidths(page, "availability", (file) => testInfo.outputPath(file));
  await page.keyboard.press("Escape");
  await expect(sheet).toBeHidden();
  await expect(page.getByTestId("pool-preview")).toBeFocused();
});

for (const [name, permissions] of [
  ["shows no interviews section without scheduling.read", []],
  ["shows no interview actions without scheduling.manage", ["scheduling.read"]],
] as const) {
  scenario(name, async ({ page, appLocale }) => {
    await signIn(page, [...permissions]);
    await installPipelineFixture(page, pipelineFixture(2));
    await installSchedulingFixture(page, { unit: ids.businessUnit, application: ids.application, job: ids.job });
    await openDrawer(page, appLocale);
    const section = page.getByTestId("interviews-section");
    if (permissions.length === 0) {
      await expect(section).toHaveCount(0);
      return;
    }
    await expect(section.getByTestId("interview-status")).toBeVisible();
    for (const action of [
      "scheduling-open",
      "scheduling-resend",
      "scheduling-share",
      "scheduling-cancel-link",
      "interview-cancel",
    ]) {
      await expect(section.getByTestId(action)).toHaveCount(0);
    }
  });
}
