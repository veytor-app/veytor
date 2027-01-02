/**
 * `/settings/messaging` and the screening questions editor of the job page (screening spec §9 S5,
 * criteria 1 and 2), against the real API, by keyboard. Runs in `en-US` and `pt-BR`, Light and Dark.
 *
 * The verify token is shown once. Screenshots and videos are uploaded as evidence, so the page gets
 * a placeholder in its place.
 */
import type { Locator, Page, TestInfo } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { screeningAccountFor } from "./support/accounts";
import { type AppDriver, expect, test } from "./support/app-test";
import { animationsFinished, expectLocalizedStrings, findContrastFailures } from "./support/audits";
import { inspectorAccount } from "./support/screening";
import { OwnerApi } from "./support/team-api";

type Schema = components["schemas"];

const PROJECTS = ["en-US-light", "en-US-dark", "pt-BR-light", "pt-BR-dark"];
const REDACTED_TOKEN = "redacted-by-the-e2e-test";

/** Moves to `target` and activates it with the keyboard. */
async function press(target: Locator, key = "Enter") {
  await target.focus();
  await expect(target).toBeFocused();
  await target.press(key);
}

/** Types into a field the way a keyboard user does: focus, then keys. */
async function type(target: Locator, value: string) {
  await target.focus();
  await target.press("ControlOrMeta+a");
  await target.pressSequentially(value);
}

async function screenshot(page: Page, testInfo: TestInfo, name: string) {
  await page.screenshot({ path: testInfo.outputPath(`${name}.png`), animations: "disabled" });
}

async function redactVerifyToken(page: Page) {
  await page.route("**/v1/messaging/accounts", async (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    const response = await route.fetch();
    if (response.status() !== 201) return route.fulfill({ response });
    const body = (await response.json()) as Schema["CreatedMessagingAccount"];
    expect(body.verify_token, "a WhatsApp account has a verify token").toBeTruthy();
    await route.fulfill({ response, json: { ...body, verify_token: REDACTED_TOKEN } });
  });
}

/** An organization has one active account per channel: earlier runs' accounts go first. */
async function disableAccounts(owner: OwnerApi) {
  const { items } = await owner.read<Schema["MessagingAccountList"]>("/v1/messaging/accounts");
  for (const account of items.filter((item) => item.status === "active")) {
    await owner.write("post", `/v1/messaging/accounts/${account.id}/disable`);
  }
}

async function owner(app: AppDriver) {
  return OwnerApi.signIn(app.monitor.appOrigin, app.account);
}

test("adds a WhatsApp account, shows its one-time values once, and disables it", async ({ app, page }, testInfo) => {
  const api = await owner(app);
  await disableAccounts(api);
  await redactVerifyToken(page);
  await app.open("/settings/messaging");
  // The server checks the credentials with the provider: the project's second inspector account.
  const provider = inspectorAccount(4 + PROJECTS.indexOf(testInfo.project.name));

  await press(page.getByTestId("messaging-add"));
  const dialog = page.getByTestId("messaging-account-dialog");
  await type(dialog.getByTestId("field-display_name"), "Recruiting line");
  await type(dialog.getByTestId("field-sender_id"), provider.phoneNumberId);
  await type(dialog.getByTestId("field-provider_account_id"), provider.businessAccountId);
  await type(dialog.getByTestId("field-access_secret"), provider.accessToken);
  await type(dialog.getByTestId("field-webhook_secret"), provider.appSecret);
  await screenshot(page, testInfo, "messaging-form");
  // The create is held back: while it runs, nothing closes the dialog.
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/v1/messaging/accounts", async (route) => {
    if (route.request().method() === "POST") await held;
    await route.fallback();
  });
  await dialog.getByTestId("field-webhook_secret").press("Enter");
  await expect(dialog.getByTestId("messaging-account-cancel")).toBeDisabled();
  release();

  await expect(page.getByTestId("messaging-webhook-url")).toHaveValue(/\/v1\/webhooks\/messaging\/whatsapp_cloud\//);
  await expect(page.getByTestId("messaging-verify-token")).toHaveValue(REDACTED_TOKEN);
  await screenshot(page, testInfo, "messaging-one-time-values");
  // The values leave only by the button that says so.
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("messaging-created")).toBeVisible();
  await press(page.getByTestId("messaging-created-done"));
  await expect(dialog).toBeHidden();

  const row = page.getByTestId("messaging-table").locator('tr[data-status="active"]');
  await expect(row).toContainText("Recruiting line");
  await press(row.getByTestId("messaging-edit"));
  await expect(dialog.getByTestId("field-access_secret")).toHaveValue("");
  await expect(page.getByTestId("messaging-verify-token")).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();

  await press(row.getByTestId("messaging-disable"));
  await press(page.getByTestId("messaging-disable-confirm"));
  await expect(page.getByTestId("messaging-disable-dialog")).toBeHidden();
  await expect(page.getByTestId("messaging-table").locator('tr[data-status="active"]')).toHaveCount(0);
  await expect(page.getByTestId("messaging-edit")).toHaveCount(0);
  await screenshot(page, testInfo, "messaging-accounts");
  await expectLocalizedStrings(page, app.locale);
  await animationsFinished(page);
  expect(await findContrastFailures(page), "contrast").toEqual([]);
  expect(app.monitor.pageErrors).toEqual([]);
  await api.dispose();
});

test.describe("the screening editor", () => {
  test.use({
    account: async ({ browserName: _ }, use, testInfo) => {
      await use(screeningAccountFor(testInfo.project.name));
    },
  });

  test("saves three screening questions after the guardrail refuses one", async ({ app, page }, testInfo) => {
    const api = await owner(app);
    const units = await api.read<Schema["BusinessUnitList"]>("/v1/business-units");
    const unit = units.business_units[0]?.id;
    expect(unit).toBeTruthy();
    const job = await api.write<{ id: string }>("post", `/v1/business-units/${unit}/jobs`, {
      title: "Screening editor role",
      language: "en-US",
      contract_type: "clt",
      location_country_code: "BR",
      location_subdivision_code: "BR-SP",
      description: "Answer customers.",
      requirements_json: { criteria: [{ name: "Service", weight: 100 }] },
    } satisfies Schema["CreateJob"]);
    await app.open(`/jobs/${job.id}`);
    const section = page.getByTestId("job-screening");
    // A job without questions answers `404`.
    app.monitor.expectErrorResponse({ url: /\/screening-questions$/, status: 404 });
    await press(section.getByTestId("job-screening-open"));
    await expect(section.getByTestId("job-screening-empty")).toBeVisible();

    const questions = ["Which shifts can you work?", "How old are you?", "Tell us about a hard customer."];
    for (const [index, text] of questions.entries()) {
      await press(section.getByTestId("job-screening-add"));
      await type(section.getByTestId(`field-screening-question-${index}-text`), text);
      await type(section.getByTestId(`field-screening-question-${index}-criterion-0`), "Gives an example");
    }
    await press(section.getByTestId("screening-question-2-follow-up-add"));
    await type(section.getByTestId("field-screening-question-2-follow-up"), "What did you do next?");

    app.monitor.expectErrorResponse({ url: /\/screening-questions$/, status: 422 });
    await press(section.getByTestId("job-screening-save"));
    await expect(section.getByTestId("field-screening-question-1-text-error")).toHaveText(
      app.t("jobs.workflow.rules.generic.knockout.age"),
    );
    await expect(section.getByTestId("field-screening-question-1-text")).toBeFocused();
    await screenshot(page, testInfo, "screening-finding");

    await type(section.getByTestId("field-screening-question-1-text"), "Why do you want this role?");
    await press(section.getByTestId("job-screening-save"));
    await expect(section.getByTestId("job-screening-saved")).toBeVisible();

    // Reordering keeps the keyboard on the question that moved.
    await press(section.getByTestId("screening-question-2-up"));
    await expect(section.getByTestId("screening-question-1-up")).toBeFocused();
    await press(section.getByTestId("job-screening-save"));
    await expect(section.getByTestId("job-screening-saved")).toBeVisible();

    await page.reload();
    await press(section.getByTestId("job-screening-open"));
    await expect(section.getByTestId("field-screening-question-1-text")).toHaveValue("Tell us about a hard customer.");
    await expect(section.getByTestId("field-screening-question-1-follow-up")).toHaveValue("What did you do next?");
    await section.scrollIntoViewIfNeeded();
    await screenshot(page, testInfo, "screening-questions");
    await animationsFinished(page);
    expect(await findContrastFailures(page), "contrast").toEqual([]);

    // A colleague saves while this person is on another page: opening again shows their texts.
    await press(page.getByTestId("job-back"));
    const path = `/v1/business-units/${unit}/jobs/${job.id}/screening-questions`;
    const stored = await api.read<Schema["ScreeningQuestionSetBody"]>(path);
    await api.write("put", path, {
      questions: stored.questions.map(({ id, text, follow_up, criteria }, index) => ({
        id,
        text: index === 0 ? "Saved by a colleague?" : text,
        follow_up,
        criteria,
      })),
    } satisfies Schema["PutScreeningQuestions"]);
    // Back in history, so the app and its cache stay loaded.
    await page.goBack();
    await press(section.getByTestId("job-screening-open"));
    const first = section.getByTestId("field-screening-question-0-text");
    await expect(first).toHaveValue("Saved by a colleague?");

    // The job closes under the open editor: the refusal and the typed text stay on screen.
    await type(first, "Typed before the job closed?");
    await page.route(`**/v1/business-units/${unit}/jobs/${job.id}`, async (route) => {
      const response = await route.fetch();
      await route.fulfill({ response, json: { ...(await response.json()), status: "closed" } });
    });
    await page.route(`**${path}`, (route) =>
      route.fulfill({
        status: 409,
        contentType: "application/problem+json",
        json: { type: "urn:talvoro:problem:job-state-conflict", title: "Job State Conflict", status: 409 },
      }),
    );
    app.monitor.expectErrorResponse({ url: /\/screening-questions$/, status: 409 });
    await press(section.getByTestId("job-screening-save"));
    await expect(page.getByTestId("job-status")).toHaveAttribute("data-status", "closed");
    await expect(section.getByTestId("job-screening-error")).toHaveText(app.t("jobs.screening.errors.jobClosed"));
    await expect(first).toHaveValue("Typed before the job closed?");
    await screenshot(page, testInfo, "screening-job-closed");
    await api.dispose();
  });
});
