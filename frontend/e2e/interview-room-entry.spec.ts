import type { Page } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { translate } from "./support/locale-bundles";
import { readFileSync } from "node:fs";

test.use({ trace: "off", screenshot: "off" });

const path = "/interview-room/open";
const room: components["schemas"]["InterviewRoom"] = {
  organization_name: "Northwind",
  job_title: "Engineer",
  locale: "en-US",
  status: "invited",
  notices: {
    ai_disclosure: { version: 1, sha256: "a".repeat(64), text: "AI notice" },
    privacy: { version: 2, sha256: "b".repeat(64), text: "Privacy notice" },
    interview_recording: { version: 3, sha256: "c".repeat(64), text: "Recording notice" },
  },
  consent: "none",
  attempts: { practice_used: 0, official_used: 0, max_practice: 3, max_official: 2 },
  current_attempt: null,
  expires_at: "2099-01-01T00:00:00Z",
};

function candidateNotices(locale: "en-US" | "pt-BR") {
  const noticeText = (purpose: "privacy" | "interview_recording") =>
    readFileSync(
      new URL(`../../crates/ats-core/src/country_packs/br/notices/${purpose}.${locale}.md`, import.meta.url),
      "utf8",
    )
      .split("---")
      .at(-1)
      ?.trim()
      .replaceAll("{organization_name}", "Northwind")
      .replaceAll("{business_unit_name}", "Operations") ?? "";
  return {
    ai_disclosure: { ...room.notices.ai_disclosure, text: translate(locale, "interviewRoom.ai") },
    privacy: { ...room.notices.privacy, text: noticeText("privacy") },
    interview_recording: { ...room.notices.interview_recording, text: noticeText("interview_recording") },
  };
}

async function expectNotices(page: Page, locale: string, notices: typeof room.notices) {
  await expect(page.locator("html")).toHaveAttribute("lang", locale);
  for (const [key, notice] of Object.entries(notices)) {
    const region = page.getByTestId(`interview-room-${key}`);
    await expect(region).toBeVisible();
    await expect(region).toHaveAttribute("lang", locale);
    await expect(region).toContainText(notice.text.replace(/^# /, "").split("\n", 1)[0] ?? "");
  }
}

test("the invitation is removed before the room read and the candidate sees all notices", async ({
  page,
  appLocale,
}, testInfo) => {
  const locale = appLocale === "en-US" ? "pt-BR" : "en-US";
  const notices = candidateNotices(locale);
  const requests: string[] = [];
  await page.route("**/v1/interview-room", async (route) => {
    requests.push(new URL(page.url()).hash, route.request().headers().authorization ?? "");
    await route.fulfill({ json: { ...room, locale, notices } });
  });
  await page.goto(`${path}#token=synthetic`);
  await expect(page.getByTestId("interview-room-consent")).toBeVisible();
  expect(requests).toEqual(["", "Interview synthetic"]);
  await expectNotices(page, locale, notices);
  await expect(page.getByTestId("interview-room-human")).toBeVisible();
  for (const width of [1440, 1280, 1024, 768, 390]) {
    await page.setViewportSize({ width, height: 720 });
    await expect(page.getByTestId("interview-room-consent")).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
    if (width === 1280) await expect(page.getByTestId("interview-room-consent")).toBeInViewport();
    await page.screenshot({ path: testInfo.outputPath(`room-${width}.png`), fullPage: true });
  }
  expect(await page.evaluate(() => JSON.stringify([localStorage, sessionStorage, history.state]))).not.toContain(
    "synthetic",
  );
  await page.reload();
  await expect(page.getByTestId("interview-room-invalid")).toBeVisible();
  expect(requests).toHaveLength(2);
});

test("a changed recording notice requires a second decision", async ({ page, appLocale, monitor }) => {
  let current = { ...room, locale: appLocale };
  const decisions: unknown[] = [];
  await page.route("**/v1/interview-room", (route) => route.fulfill({ json: current }));
  monitor.expectErrorResponse({ url: /\/v1\/interview-room\/consent$/, status: 409 });
  await page.route("**/v1/interview-room/consent", async (route) => {
    decisions.push(route.request().postDataJSON());
    if (decisions.length === 1) {
      current = {
        ...current,
        notices: {
          ...current.notices,
          interview_recording: { version: 4, sha256: "d".repeat(64), text: "Updated notice" },
        },
      };
      await route.fulfill({
        status: 409,
        contentType: "application/problem+json",
        json: { type: "urn:talvoro:problem:notice-changed", status: 409, title: "Notice changed" },
      });
    } else {
      current = { ...current, consent: "active" };
      await route.fulfill({ status: 200 });
    }
  });
  await page.goto(`${path}#token=synthetic`);
  const consent = page.getByTestId("interview-room-consent");
  await expect(consent).toBeVisible();
  await consent.focus();
  await page.keyboard.press("Enter");
  await expect(page.getByTestId("interview-room-changed")).toBeVisible();
  await expect(page.getByTestId("interview-room-interview_recording")).toHaveText("Updated notice");
  await expect(page.getByTestId("interview-room-attempt")).toHaveCount(0);
  expect(decisions).toHaveLength(1);
  await consent.click();
  await expect(page.getByTestId("interview-room-attempt")).toBeVisible();
  expect(decisions).toEqual([
    { notice_version: 3, notice_sha256: "c".repeat(64) },
    { notice_version: 4, notice_sha256: "d".repeat(64) },
  ]);
});

test("a running attempt keeps the human choice and requires confirmation", async ({ page, appLocale }) => {
  const locale = appLocale === "en-US" ? "pt-BR" : "en-US";
  const notices = candidateNotices(locale);
  let grants = 0;
  await page.route("**/v1/interview-room/consent", async (route) => {
    grants++;
    await route.fulfill({ status: 200 });
  });
  await page.route("**/v1/interview-room", (route) =>
    route.fulfill({
      json: {
        ...room,
        locale,
        notices,
        consent: "active",
        status: "in_progress",
        current_attempt: {
          mode: "official",
          number: 1,
          status: "in_progress",
          id: "00000000-0000-4000-8000-000000000001",
          started_at: "2099-01-01T00:00:00Z",
          deadline_at: "2099-01-01T00:30:00Z",
          server_now: "2099-01-01T00:01:00Z",
          question: null,
          answered: 0,
          total: 4,
        },
      },
    }),
  );
  let calls = 0;
  await page.route("**/v1/interview-room/opt-out", async (route) => {
    calls++;
    await route.fulfill({ json: { status: "opted_out" } });
  });
  await page.goto(`${path}#token=synthetic`);
  await expect(page.getByTestId("interview-room-attempt")).toBeVisible();
  await expectNotices(page, locale, notices);
  await expect(page.getByTestId("interview-room-consent")).toHaveCount(0);
  const human = page.getByTestId("interview-room-human");
  await expect(human).toHaveText(translate(locale, "interviewRoom.human"));
  await human.focus();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("alertdialog")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(human).toBeFocused();
  expect(calls).toBe(0);
  await page.keyboard.press("Enter");
  await page.getByTestId("interview-room-confirm").press("Enter");
  await expect(page.getByTestId("interview-room-opted-out")).toBeVisible();
  await expect(page.getByTestId("interview-room-attempt")).toHaveCount(0);
  await expect(human).toHaveCount(0);
  expect(calls).toBe(1);
  expect(grants).toBe(0);
});

test("a failed consent leaves the confirmed human choice available", async ({ page, monitor }) => {
  await page.route("**/v1/interview-room", (route) => route.fulfill({ json: room }));
  monitor.expectErrorResponse({ url: /\/v1\/interview-room\/consent$/, status: 429 });
  await page.route("**/v1/interview-room/consent", (route) => route.fulfill({ status: 429 }));
  await page.route("**/v1/interview-room/opt-out", (route) => route.fulfill({ json: { status: "opted_out" } }));
  await page.goto(`${path}#token=synthetic`);
  await page.getByTestId("interview-room-consent").click();
  await expect(page.getByTestId("interview-room-choice-error-retry")).toBeVisible();
  await expect(page.getByTestId("interview-room-attempt")).toHaveCount(0);
  await expect(page.getByTestId("interview-room-consent")).toHaveCount(0);
  await page.getByTestId("interview-room-human").click();
  await expect(page.getByRole("alertdialog")).toBeVisible();
  await page.getByTestId("interview-room-confirm").click();
  await expect(page.getByTestId("interview-room-opted-out")).toBeVisible();
});

test("a failed opt-out withholds the attempt until the room is checked again", async ({ page, monitor }) => {
  let reads = 0;
  await page.route("**/v1/interview-room", async (route) => {
    reads++;
    await route.fulfill({ json: { ...room, consent: "active" } });
  });
  monitor.expectErrorResponse({ url: /\/v1\/interview-room\/opt-out$/, status: 429 });
  await page.route("**/v1/interview-room/opt-out", (route) => route.fulfill({ status: 429 }));
  await page.goto(`${path}#token=synthetic`);
  const attempt = page.getByTestId("interview-room-attempt");
  await expect(attempt).toBeVisible();
  const human = page.getByTestId("interview-room-human");
  await human.click();
  await page.getByTestId("interview-room-confirm").click();
  const retry = page.getByTestId("interview-room-choice-error-retry");
  await expect(retry).toBeVisible();
  await expect(human).toBeEnabled();
  await expect(attempt).toHaveCount(0);
  expect(reads).toBe(1);
  await retry.click();
  await expect(attempt).toBeVisible();
  expect(reads).toBe(2);
});

for (const action of ["consent", "opt-out"] as const) {
  test(`a revoked invitation during ${action} closes the room`, async ({ page, monitor }) => {
    await page.route("**/v1/interview-room", (route) =>
      route.fulfill({ json: { ...room, consent: action === "consent" ? "none" : "active" } }),
    );
    const url = new RegExp(`/v1/interview-room/${action}$`);
    monitor.expectErrorResponse({ url, status: 401 });
    await page.route(url, (route) => route.fulfill({ status: 401 }));
    await page.goto(`${path}#token=synthetic`);
    if (action === "opt-out") {
      await expect(page.getByTestId("interview-room-attempt")).toBeVisible();
      await page.getByTestId("interview-room-human").click();
    }
    await page.getByTestId(action === "consent" ? "interview-room-consent" : "interview-room-confirm").click();
    await expect(page.getByTestId("interview-room-invalid")).toBeVisible();
    await expect(page.getByTestId("interview-room-human")).toHaveCount(0);
    await expect(page.getByTestId("interview-room-attempt")).toHaveCount(0);
    await expect(page.getByTestId("interview-room-choice-error-retry")).toHaveCount(0);
  });
}

for (const [status, state] of [
  [401, "invalid"],
  [403, "unavailable"],
] as const) {
  test(`a ${status} room check blocks entry`, async ({ page, monitor }) => {
    monitor.expectErrorResponse({ url: /\/v1\/interview-room$/, status });
    await page.route("**/v1/interview-room", (route) => route.fulfill({ status }));
    await page.goto(`${path}#token=synthetic`);
    await expect(page.getByTestId(`interview-room-${state}`)).toBeVisible();
    await expect(page.getByTestId("interview-room-consent")).toHaveCount(0);
    await expect(page.getByTestId("interview-room-attempt")).toHaveCount(0);
  });
}

test("a state conflict rechecks the room and removes the choices when it has ended", async ({ page, monitor }) => {
  let ended = false;
  await page.route("**/v1/interview-room", (route) =>
    route.fulfill({ json: { ...room, status: ended ? "cancelled" : "invited" } }),
  );
  monitor.expectErrorResponse({ url: /\/v1\/interview-room\/opt-out$/, status: 409 });
  await page.route("**/v1/interview-room/opt-out", async (route) => {
    ended = true;
    await route.fulfill({
      status: 409,
      contentType: "application/problem+json",
      json: { type: "urn:talvoro:problem:interview-state-conflict", status: 409, title: "Conflict" },
    });
  });
  await page.goto(`${path}#token=synthetic`);
  await page.getByTestId("interview-room-human").click();
  await page.getByTestId("interview-room-confirm").click();
  await expect(page.getByTestId("interview-room-ended")).toBeVisible();
  await expect(page.getByTestId("interview-room-consent")).toHaveCount(0);
  await expect(page.getByTestId("interview-room-human")).toHaveCount(0);
});
