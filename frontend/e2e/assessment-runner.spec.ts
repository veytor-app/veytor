import type { Page, Route } from "@playwright/test";

import type { RunnerState } from "../src/lib/assessment-api";
import { expect, test } from "./support/app-test";

const root = "/v1/assessments/current";
const link = "/assessments/open#token=demo";
const now = "2026-01-01T00:00:00Z";
const deadline = "2026-01-01T00:02:00Z";
const items: NonNullable<RunnerState["items"]> = [
  {
    id: "one",
    type: "single_choice",
    prompt: "Choose one",
    options: [
      { id: "a", label: "First" },
      { id: "b", label: "Second" },
    ],
  },
  { id: "two", type: "free_text", prompt: "Explain your choice", options: [] },
];
function fixture(locale: string): RunnerState {
  return {
    organization_name: "Company",
    business_unit_name: "Unit",
    job_title: "Engineer",
    locale,
    status: "started",
    server_now: now,
    deadline_at: deadline,
    expires_at: deadline,
    started_at: now,
    assessment: {
      kind: "technical",
      title: "Assessment",
      instructions: "Read each question.",
      instrument: null,
      item_count: 2,
      time_limit_minutes: 2,
    },
    notice: { text: "Notice", version: 1, sha256: "hash" },
    items,
    answers: {},
  };
}
function reply(route: Route, json: unknown) {
  return route.fulfill({ json, headers: { "Cache-Control": "private, no-store" } });
}
function refusal(route: Route, status: number, seconds: number) {
  const type = status === 429 ? "rate-limited" : "service-unavailable";
  return route.fulfill({
    status,
    json: { type: `urn:talvoro:problem:${type}`, status, title: "Unavailable", detail: "Retry" },
    headers: {
      "Retry-After": String(seconds),
      "Cache-Control": "private, no-store",
      "Content-Type": "application/problem+json",
    },
  });
}
async function open(page: Page, locale: string, handler: (route: Route, path: string) => Promise<void>) {
  await page.addInitScript((value) => localStorage.setItem("veytor.locale", value), locale);
  await page.clock.install({ time: new Date(now) });
  await page.route("**/v1/assessments/current**", (route) => {
    const request = route.request();
    expect(request.headers().authorization).toBe("Assessment demo");
    expect(request.headers().cookie).toBeUndefined();
    return handler(route, new URL(request.url()).pathname.slice(root.length));
  });
  await page.goto(link);
  await expect(page.getByTestId("assessment-runner")).toBeVisible();
  await expect(page).toHaveURL(/\/assessments\/open$/);
  await expect(page.locator("html")).toHaveAttribute("lang", locale);
}

test("notice, autosave, reload and countdown submission", async ({ page, appLocale }) => {
  const state = fixture(appLocale);
  let started = false;
  const answers: NonNullable<RunnerState["answers"]> = {};
  const bodies: string[] = [];
  await open(page, appLocale, async (route, path) => {
    const request = route.request();
    if (path === "/start") {
      expect(request.postDataJSON()).toEqual({ notice_version: 1, notice_sha256: "hash" });
      started = true;
    }
    if (path.startsWith("/answers/")) {
      const answer = request.postDataJSON();
      answers[path.slice(9)] = answer;
      return reply(route, { saved_at: now, server_now: now, deadline_at: deadline, revision: answer.revision });
    }
    if (path === "/submit") {
      bodies.push(request.postData() ?? "");
      return reply(route, { ...state, status: "submitted", items: null, answers: null });
    }
    return reply(
      route,
      started
        ? { ...state, answers }
        : { ...state, status: "invited", started_at: null, deadline_at: null, items: null, answers: null },
    );
  });
  await page.getByTestId("assessment-start").click();
  await expect(page.getByTestId("assessment-time")).toHaveText("2:00");
  await page.getByTestId("assessment-option-0").click();
  await page.getByTestId("assessment-next").click();
  await page.getByTestId("assessment-text").fill("Reason");
  await expect.poll(() => Object.keys(answers).length).toBe(2);
  state.server_now = "2026-01-01T00:00:30Z";
  await page.clock.fastForward(30000);
  await page.reload();
  await expect(page.getByTestId("assessment-text")).toHaveValue("Reason");
  await expect(page.getByTestId("assessment-time")).toHaveText("1:30");
  await page.getByTestId("assessment-previous").click();
  await expect(page.getByTestId("assessment-option-0")).toBeChecked();
  // Each scheduled state read sees the same elapsed time as the browser.
  for (const [sample, display] of [
    ["00:00:50", "1:10"],
    ["00:01:10", "0:50"],
    ["00:01:30", "0:30"],
    ["00:01:50", "0:10"],
  ] as const) {
    state.server_now = `2026-01-01T${sample}Z`;
    const refreshed = page.waitForResponse((response) => response.url().endsWith(root));
    await page.clock.fastForward(20000);
    await refreshed;
    await expect(page.getByTestId("assessment-time")).toHaveText(display);
  }
  await expect(page.getByTestId("assessment-announcement")).not.toBeEmpty();
  await page.clock.fastForward(11000);
  await expect(page.getByTestId("assessment-submitted")).toBeVisible();
  expect(bodies.map((body) => JSON.parse(body))).toEqual([{ answers }]);
});

test("DISC accepts distinct choices by keyboard alone", async ({ page, appLocale }) => {
  const state = fixture(appLocale);
  state.assessment = { ...state.assessment, kind: "disc", item_count: 1, instrument: "talvoro-disc-v1" };
  state.items = [{ id: "b01", statements: ["b01s1", "b01s2", "b01s3", "b01s4"] }];
  await open(page, appLocale, async (route, path) => {
    if (path === "/answers/b01") {
      expect(route.request().postDataJSON()).toEqual({ most: "b01s1", least: "b01s2", revision: 1 });
      return reply(route, { saved_at: now, server_now: now, deadline_at: deadline, revision: 1 });
    }
    if (path === "/submit") return reply(route, { ...state, status: "submitted", items: null, answers: null });
    return reply(route, state);
  });
  await page.getByTestId("assessment-most-0").focus();
  await page.keyboard.press("Space");
  await expect(page.getByTestId("assessment-least-0")).toBeDisabled();
  await page.keyboard.press("Tab");
  await page.keyboard.press("Space");
  await expect(page.getByTestId("assessment-least-1")).toBeChecked();
  await page.keyboard.press("Tab");
  await page.keyboard.press("Enter");
  await page.getByTestId("assessment-confirm").press("Enter");
  await expect(page.getByTestId("assessment-submitted")).toBeVisible();
});

for (const code of [429, 503]) {
  test(`a ${code} recheck cannot renew display after 30 seconds`, async ({ page, appLocale }) => {
    let reads = 0;
    await open(page, appLocale, async (route) => {
      reads++;
      if (reads === 1) return reply(route, fixture(appLocale));
      if (reads === 2) return refusal(route, code, 15);
      return route.fulfill({ status: 401, json: { type: "urn:talvoro:problem:invalid-token" } });
    });
    await expect(page.getByTestId("assessment-question")).toBeVisible();
    await page.clock.fastForward(20000);
    await expect.poll(() => reads).toBe(2);
    await expect(page.getByTestId("assessment-submit")).toBeDisabled();
    await page.clock.fastForward(10000);
    await expect(page.getByTestId("assessment-question")).toHaveCount(0);
    expect(reads).toBe(2);
    await page.clock.fastForward(5000);
    await expect(page.getByTestId("assessment-invalid")).toBeVisible();
    expect(await page.evaluate(() => sessionStorage.getItem("veytor.assessment.token"))).toBeNull();
  });
  test(`a ${code} submit requires fresh status before identical replay`, async ({ page, appLocale }) => {
    const state = fixture(appLocale);
    let checks = 0;
    const bodies: string[] = [];
    await open(page, appLocale, async (route, path) => {
      if (path === "/submit") {
        bodies.push(route.request().postData() ?? "");
        if (bodies.length === 1) return refusal(route, code, 5);
        return reply(route, { ...state, status: "submitted", items: null, answers: null });
      }
      if (path === "/submit-status") {
        checks++;
        if (checks === 1) return refusal(route, code, 2);
        return reply(route, { status: "started", server_now: now, deadline_at: deadline });
      }
      return reply(route, state);
    });
    await page.getByTestId("assessment-submit").click();
    await page.getByTestId("assessment-confirm").click();
    await expect(page.getByTestId("assessment-pending")).toBeVisible();
    await expect(page.getByTestId("assessment-question")).toHaveCount(0);
    await expect.poll(() => bodies.length).toBe(1);
    await page.clock.fastForward(5000);
    await expect.poll(() => checks).toBe(1);
    await page.clock.fastForward(2000);
    await expect(page.getByTestId("assessment-submitted")).toBeVisible();
    expect(bodies).toHaveLength(2);
    expect(bodies[1]).toBe(bodies[0]);
  });
}
