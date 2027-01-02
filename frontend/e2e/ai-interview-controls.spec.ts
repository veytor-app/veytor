import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { build } from "vite";

import type { components } from "../src/lib/api-types.gen";
import en from "../src/locales/en-US.json" with { type: "json" };
import pt from "../src/locales/pt-BR.json" with { type: "json" };
import { expect, test } from "./support/app-test";
import { animationsFinished, findContrastFailures } from "./support/audits";

// Spelled out: the app module reads Vite's environment, which the test runner lacks.
const ENTERPRISE_FEATURE_TYPE = "urn:talvoro:problem:enterprise-feature";

// Bundle the isolated fixture in memory. The production router never exposes a test page.
let script: string;
let styles: string;
test.beforeAll(async () => {
  const result = await build({
    configFile: false,
    define: { "process.env.NODE_ENV": JSON.stringify("production") },
    publicDir: false,
    logLevel: "error",
    resolve: { tsconfigPaths: true },
    plugins: [react(), tailwindcss()],
    build: {
      write: false,
      minify: false,
      lib: { entry: "e2e/fixtures/ai-interview.tsx", name: "fixtureApp", formats: ["iife"] },
    },
  });
  const bundle = Array.isArray(result) ? result[0] : result;
  if (!bundle || !("output" in bundle)) throw new Error("Expected a browser bundle");
  for (const file of bundle.output) {
    if (file.type === "chunk") script = file.code;
    if (file.type === "asset" && file.fileName.endsWith(".css")) styles = String(file.source);
  }
});

test.beforeEach(async ({ page, appLocale, appTheme }) => {
  await page.setContent("<!doctype html><html><body></body></html>");
  await page.addStyleTag({ content: styles });
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.addScriptTag({ content: script });
  expect(errors).toEqual([]);
  await page.evaluate(
    ({ appLocale, appTheme }) => {
      window.fixture = window.fixtureApp.mount(appLocale, appTheme);
    },
    { appLocale, appTheme },
  );
});

test("keyboard invitation, counters, history and link revocation", async ({ page, appLocale }) => {
  const copy = (appLocale === "pt-BR" ? pt : en).interviews.ai;
  const control = (id: string) => page.getByTestId(`ai-${id}`);
  await expect(control("questions")).toHaveValue("5");
  await expect(control("days")).toHaveValue("7");
  await page.keyboard.press("Tab");
  await expect(control("stage")).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(control("stage-screen")).toBeFocused();
  await page.keyboard.press("End");
  await expect(control("stage-panel")).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(control("stage")).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(control("questions")).toBeFocused();
  await page.keyboard.press("ArrowUp");
  await page.keyboard.press("Tab");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Tab");
  await page.keyboard.press("Enter");
  await expect(control("notice")).toHaveText(copy.sent);
  expect(await page.evaluate(() => window.fixture.calls[0])).toEqual(
    JSON.stringify({
      path: { business_unit_id: "unit", application_id: "application" },
      body: { stage_id: "panel", question_count: 6, expires_in_days: 6 },
    }),
  );
  await expect(control("practice-first")).toContainText("1");
  await expect(control("official-first")).toContainText("2");
  await expect(control("expiry-first")).toBeVisible();
  await expect(control("attempt-practice")).toContainText(copy.states.in_progress);
  await expect(control("attempt-practice")).toContainText(copy.deadline);
  await control("resend-first").press("Enter");
  await expect(page.getByRole("alertdialog")).toContainText(copy.resendWarning);
  const answerLoss = copy.cancelWarning.split(". ").at(-1);
  if (!answerLoss) throw new Error("Missing answer loss warning");
  await expect(page.getByRole("alertdialog")).toContainText(answerLoss);
  await page.keyboard.press("Escape");
  await expect(control("resend-first")).toBeFocused();
  await control("resend-first").press("Enter");
  await control("confirm").press("Enter");
  await expect(control("notice")).toHaveText(copy.resent);
  await expect(control("interview-first")).toContainText(copy.states.invited);
  await expect(control("attempt-practice")).toContainText(copy.states.timed_out);
  await expect(control("attempt-practice")).toContainText(copy.ended);
  await expect(control("attempt-practice")).not.toContainText(copy.deadline);
  expect(await page.evaluate(() => window.fixture.calls.slice(2))).toEqual([
    "attempts:first",
    "resend:first",
    "refresh:application:first",
    "attempts:first",
  ]);
  await control("cancel-first").click();
  await expect(page.getByRole("alertdialog")).toContainText(copy.cancelWarning);
  await animationsFinished(page);
  await control("keep").click();
  await expect(page.getByRole("alertdialog")).toHaveCount(0);
  await control("cancel-first").click();
  await animationsFinished(page);
  await control("confirm").click();
  await expect(control("notice")).toHaveText(copy.revoked);
  await expect(control("interview-first")).toContainText(copy.states.cancelled);
  await expect(control("resend-first")).toHaveCount(0);
  const calls = await page.evaluate(() => window.fixture.calls);
  expect(calls.filter((call) => call.startsWith("resend:") || call.startsWith("cancel:"))).toEqual([
    "resend:first",
    "cancel:first",
  ]);
});

test("resend supersedes a pending practice read even when the interview stays invited", async ({ page, appLocale }) => {
  const copy = (appLocale === "pt-BR" ? pt : en).interviews.ai;
  await page.evaluate(() => {
    window.fixture.hold();
    window.fixture.show("invited");
  });
  await expect(page.getByTestId("ai-loading")).toBeVisible();
  await expect.poll(() => page.evaluate(() => window.fixture.calls)).toEqual(["attempts:first"]);
  await page.getByTestId("ai-resend-first").click();
  await page.getByTestId("ai-confirm").click();
  const attempt = page.getByTestId("ai-attempt-practice");
  await expect(attempt).toContainText(copy.states.timed_out);
  await page.evaluate(() => window.fixture.release());
  await expect.poll(() => page.evaluate(() => window.fixture.calls)).toContain("read-aborted");
  await expect(attempt).toContainText(copy.states.timed_out);
  await expect(attempt).toContainText(copy.ended);
});

test("invalid limits and server errors prevent a second invitation", async ({ page, appLocale }) => {
  const copy = (appLocale === "pt-BR" ? pt : en).interviews.ai;
  const send = page.getByTestId("ai-send");
  for (const [field, invalid, valid] of [
    ["questions", "2", "3"],
    ["questions", "9", "8"],
    ["days", "0", "1"],
    ["days", "15", "14"],
  ] as const) {
    const input = page.getByTestId(`ai-${field}`);
    await input.fill(invalid);
    await send.click();
    await expect(input).toBeFocused();
    await input.fill(valid);
  }
  expect(await page.evaluate(() => window.fixture.calls)).toEqual([]);
  await page.evaluate(() => window.fixture.fail({ status: 422, errors: [{ code: "candidate.no_email" }] }));
  await send.click();
  await expect(page.getByRole("alert")).toHaveText(copy.missing);
  await expect(send).toBeDisabled();
  const alreadyOpen: components["schemas"]["InterviewAlreadyOpen"] = {
    type: "urn:talvoro:problem:interview-already-open",
    title: "Interview already open",
    detail: "This application already has an open interview.",
    status: 409,
    interview_id: "first",
  };
  await page.evaluate((problem) => {
    window.fixture.render({ email: "updated@example.org" });
    window.fixture.fail(problem);
  }, alreadyOpen);
  await send.click();
  await expect(page.getByTestId("ai-notice")).toHaveText(copy.duplicate);
  await expect(send).toHaveCount(0);
  expect(await page.evaluate(() => window.fixture.calls)).toContain("refresh:application:first");
  await page.evaluate(() => window.fixture.fail({ status: 409, type: "urn:talvoro:problem:interview-state-conflict" }));
  await page.getByTestId("ai-resend-first").click();
  await expect(page.getByTestId("ai-keep")).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(page.getByTestId("ai-confirm")).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("alertdialog")).toHaveCount(0);
  await expect(page.getByTestId("ai-notice")).toHaveText(copy.conflict);
  expect(await page.evaluate(() => window.fixture.calls)).toContain("refresh:application:undefined");
  await page.evaluate(() => window.fixture.fail({ status: 410 }));
  await page.getByTestId("ai-resend-first").click();
  await expect(page.getByTestId("ai-keep")).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(page.getByTestId("ai-confirm")).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("alertdialog")).toHaveCount(0);
  await expect(page.getByRole("alert")).toHaveText(copy.anonymous);
  await expect(page.getByTestId("ai-resend-first")).toHaveCount(0);
});

for (const action of ["send", "resend", "cancel"] as const) {
  test(`an unlicensed ${action} says the feature is unavailable and locks the actions`, async ({ page, appLocale }) => {
    const copy = (appLocale === "pt-BR" ? pt : en).interviews.ai;
    await page.evaluate(
      ({ action, type }) => {
        if (action !== "send") window.fixture.show("invited");
        window.fixture.fail({ status: 403, type });
      },
      { action, type: ENTERPRISE_FEATURE_TYPE },
    );
    if (action !== "send") await expect(page.getByTestId("ai-attempt-practice")).toBeVisible();
    await page.getByTestId(action === "send" ? "ai-send" : `ai-${action}-first`).click();
    if (action !== "send") await page.getByTestId("ai-confirm").click();
    await expect(page.getByTestId("ai-unavailable")).toHaveText(copy.unavailable);
    await expect(page.getByTestId("ai-notice")).toHaveCount(0);
    if (action === "send") await expect(page.getByTestId("ai-send")).toBeDisabled();
    else {
      await expect(page.getByTestId("ai-resend-first")).toBeDisabled();
      await expect(page.getByTestId("ai-cancel-first")).toBeDisabled();
      // Reading needs no license: the history that loaded stays.
      await expect(page.getByTestId("ai-attempt-practice")).toBeVisible();
    }
    expect(await page.evaluate(() => window.fixture.calls.filter((call) => call.startsWith("refresh:")))).toEqual([]);
    // The disabled controls are exempt from the contrast rule: audit the notice.
    expect(await findContrastFailures(page, '[data-testid="ai-unavailable"]')).toEqual([]);
  });
}

test("an unlicensed attempt history locks the actions without a retry", async ({ page, appLocale }) => {
  const copy = (appLocale === "pt-BR" ? pt : en).interviews.ai;
  await page.evaluate((type) => {
    window.fixture.failAttempts(type);
    window.fixture.show("invited");
  }, ENTERPRISE_FEATURE_TYPE);
  await expect(page.getByTestId("ai-unavailable")).toHaveText(copy.unavailable);
  await expect(page.getByTestId("ai-resend-first")).toBeDisabled();
  await expect(page.getByTestId("ai-cancel-first")).toBeDisabled();
  await expect(page.getByTestId("forbidden-page")).toHaveCount(0);
  await expect(page.getByTestId("ai-history-error")).toHaveCount(0);
  await page.evaluate(() => window.fixture.show("cancelled"));
  await expect(page.getByTestId("ai-send")).toBeDisabled();
});

test("another refusal of the attempt history shows the no-access page", async ({ page }) => {
  await page.evaluate(() => {
    window.fixture.failAttempts("urn:talvoro:problem:forbidden");
    window.fixture.show("invited");
  });
  await expect(page.getByTestId("forbidden-page")).toBeVisible();
  await expect(page.getByTestId("ai-unavailable")).toHaveCount(0);
  await expect(page.getByTestId("ai-resend-first")).toBeEnabled();
});

test("edition, permission changes and late responses stay scoped", async ({ page, appLocale }) => {
  const copy = (appLocale === "pt-BR" ? pt : en).interviews.ai;
  await expect(page.getByTestId("ai-send")).toBeVisible();
  await page.evaluate(() => {
    window.fixture.show("invited");
    window.fixture.render({ edition: "community" });
  });
  await expect(page.getByTestId("ai-interview")).toHaveCount(0);
  await page.evaluate(() => window.fixture.render({ edition: "enterprise", canRead: false }));
  await expect(page.getByTestId("ai-resend-first")).toBeVisible();
  expect(await page.evaluate(() => window.fixture.calls)).toEqual([]);
  await page.getByTestId("ai-resend-first").click();
  await page.getByTestId("ai-confirm").click();
  await expect(page.getByTestId("ai-notice")).toHaveText(copy.resent);
  expect(await page.evaluate(() => window.fixture.calls)).toEqual(["resend:first", "refresh:application:first"]);
  await page.evaluate(() => {
    window.fixture.hold();
    window.fixture.render({ canRead: true, canManage: false });
  });
  await expect(page.getByTestId("ai-loading")).toBeVisible();
  await expect(page.getByTestId("ai-resend-first")).toHaveCount(0);
  await page.evaluate(() => window.fixture.render({ canRead: false }));
  await expect(page.getByTestId("ai-interview")).toHaveCount(0);
  await page.evaluate(() => window.fixture.release());
  await expect.poll(() => page.evaluate(() => window.fixture.calls)).toContain("read-aborted");
  await page.evaluate(() => {
    window.fixture.show("opted_out");
    window.fixture.render({ canRead: true });
  });
  await expect(page.getByTestId("ai-interview-first")).toContainText(copy.states.opted_out);
  await expect(page.getByTestId("ai-attempt-practice")).toBeVisible();
  await page.evaluate(() => window.fixture.render({ canManage: true, interviews: [] }));
  for (const changes of [
    { identity: "other" },
    { application: { business_unit_id: "unit", application_id: "other" } },
    { canManage: false },
  ]) {
    await page.evaluate(() => window.fixture.hold());
    await page.getByTestId("ai-send").click();
    await expect(page.getByTestId("ai-send")).toBeDisabled();
    await page.evaluate((changes) => window.fixture.render(changes), changes);
    if (changes.canManage === false) await expect(page.getByTestId("ai-interview")).toHaveCount(0);
    else await expect(page.getByTestId("ai-send")).toBeEnabled();
    await page.evaluate(() => window.fixture.release());
    await expect.poll(() => page.evaluate(() => window.fixture.calls.at(-1))).toBe("aborted");
    await expect(page.getByTestId("ai-notice")).toHaveCount(0);
  }
  expect(await page.evaluate(() => window.fixture.calls.filter((call) => call.startsWith("refresh:")))).toEqual([
    "refresh:application:first",
  ]);
});

test("invitation and attempt layouts fit the drawer", async ({ page }) => {
  for (const width of [1440, 1280, 1024, 768, 390]) {
    await page.setViewportSize({ width, height: 720 });
    for (const state of ["form", "history"] as const) {
      await page.evaluate((state) => {
        if (state === "form") window.fixture.render({ interviews: [] });
        else window.fixture.show("in_progress");
      }, state);
      const visible = page.getByTestId(state === "form" ? "ai-send" : "ai-attempt-practice");
      await expect(visible).toBeVisible();
      await expect(visible).toBeInViewport();
      expect(await visible.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
      expect(await findContrastFailures(page)).toEqual([]);
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width);
      await page.screenshot({ path: test.info().outputPath(`${state}-${width}.png`) });
    }
  }
});
