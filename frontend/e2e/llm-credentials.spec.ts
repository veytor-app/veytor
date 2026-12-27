/**
 * The AI provider settings page (multi-tenant workspaces spec §7.9, §11 S9b), against the real API
 * through the one-origin static server. Each project signs in as the owner of its own organization
 * (`support/global-setup.ts`), and the configuration belongs to the organization, so the scenarios
 * of this file run one after another and each arranges its own starting state through the API.
 * Runs in every project: `en-US` and `pt-BR`, Light and Dark.
 *
 * The key is write-only (spec §4 "Secrets"): every scenario checks that the key it typed never
 * comes back in a response, the page, the key field, or a console line.
 */
import { type APIRequestContext, type Page, request } from "@playwright/test";

import { llmCredentialsAccountFor, otherAccountFor } from "./support/accounts";
import { type AppDriver, test as appTest, expect } from "./support/app-test";
import { signInThroughApi } from "./support/session";
import { randomUUID } from "node:crypto";

const test = appTest.extend({
  // biome-ignore lint/correctness/noEmptyPattern: Playwright requires a destructured fixture parameter.
  account: async ({}, use, testInfo) => {
    await use(llmCredentialsAccountFor(testInfo.project.name));
  },
});

const BASE_URL = "https://llm.example.com/v1";
const OTHER_BASE_URL = "https://other.example.com/v1";
const MOVED_BASE_URL = "https://moved.example.com/v1";

/** A made-up provider key, unique per scenario, so a leak is found wherever it lands. */
function fakeKey(): string {
  return `sk-e2e-${randomUUID()}`;
}

function credentialsUrl(app: AppDriver): string {
  return new URL("v1/llm-credentials", app.monitor.apiBase).toString();
}

/**
 * Arranges and reads the configuration through the API, as the owner, in an API context of its
 * own, so the browser's session is never touched. Every unsafe request carries the app's `Origin`.
 */
class CredentialsApi {
  private constructor(private readonly context: APIRequestContext) {}

  static async signIn(app: AppDriver): Promise<CredentialsApi> {
    const origin = app.monitor.appOrigin;
    const context = await request.newContext({ baseURL: origin, extraHTTPHeaders: { Origin: origin } });
    const { organizationSlug, email, password } = app.account;
    const response = await context.post("/v1/auth/sessions", {
      data: { organization_slug: organizationSlug, email, password },
    });
    expect(response.status(), "owner sign-in through the API").toBe(200);
    return new CredentialsApi(context);
  }

  async dispose(): Promise<void> {
    await this.context.dispose();
  }

  /** Removes any configuration (idempotent). */
  async remove(): Promise<void> {
    expect((await this.context.delete("/v1/llm-credentials")).status(), "remove the configuration").toBe(204);
  }

  async save(body: Record<string, unknown>): Promise<void> {
    expect((await this.context.put("/v1/llm-credentials", { data: body })).status(), "save a configuration").toBe(200);
  }

  /** The stored configuration, or `null` (`404`). */
  async read(): Promise<Record<string, unknown> | null> {
    const response = await this.context.get("/v1/llm-credentials");
    if (response.status() === 404) {
      return null;
    }
    expect(response.status(), "read the configuration").toBe(200);
    return (await response.json()) as Record<string, unknown>;
  }
}

/** Collects every console line of the page, to prove the key never reaches one. */
function consoleLines(page: Page): string[] {
  const lines: string[] = [];
  page.on("console", (message) => lines.push(message.text()));
  return lines;
}

/** Collects the body of every answer of the credentials endpoint, to prove the key is never in one. */
function credentialsAnswers(page: Page, url: string): Promise<string>[] {
  const bodies: Promise<string>[] = [];
  page.on("response", (response) => {
    if (response.url() === url) {
      bodies.push(response.text().catch(() => ""));
    }
  });
  return bodies;
}

/** The key is nowhere: not in the key field, the page, an answer, or a console line. */
async function expectKeyNowhere(app: AppDriver, key: string, answers: Promise<string>[], lines: string[]) {
  const { page } = app;
  await expect(page.getByTestId("field-api-key")).toHaveValue("");
  expect(await page.content(), "the page").not.toContain(key);
  for (const body of await Promise.all(answers)) {
    expect(body, "an answer of the credentials endpoint").not.toContain(key);
  }
  expect(
    lines.filter((line) => line.includes(key)),
    "console lines with the key",
  ).toEqual([]);
}

async function screenshot(page: Page, name: string, outputPath: (name: string) => string): Promise<void> {
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.screenshot({ path: outputPath(name), fullPage: true });
}

/** Submits the form and waits for the API's answer to the `PUT`. */
async function save(app: AppDriver): Promise<{ status: number; body: Record<string, unknown> }> {
  const { page } = app;
  const url = credentialsUrl(app);
  const answer = page.waitForResponse((response) => response.url() === url && response.request().method() === "PUT");
  await page.getByTestId("ai-settings-save").click();
  const response = await answer;
  return { status: response.status(), body: (response.request().postDataJSON() ?? {}) as Record<string, unknown> };
}

/** The key status the page shows: "key set" or "no key". */
async function expectKeyStatus(app: AppDriver, set: boolean): Promise<void> {
  const badge = app.page.getByTestId("ai-settings-key-status");
  await expect(badge).toHaveAttribute("data-key-set", String(set));
  await expect(badge).toHaveText(app.t(set ? "settings.ai.status.keySet" : "settings.ai.status.keyNotSet"));
}

/** The key field and its label say whether a key must be entered. */
async function expectKeyRequired(app: AppDriver, required: boolean): Promise<void> {
  const { page } = app;
  await expect(page.getByTestId("field-api-key")).toHaveAttribute("data-key-required", String(required));
  await expect(
    page.getByTestId("ai-settings-form").getByText(app.t("settings.ai.form.apiKeyRequired"), { exact: true }),
  ).toHaveCount(required ? 1 : 0);
}

/** A read of the configuration that the page starts by itself, as after a minute in the background. */
async function backgroundRead(page: Page, url: string): Promise<void> {
  await page.clock.fastForward("01:00");
  const read = page.waitForResponse((response) => response.url() === url);
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await read;
}

/**
 * Lets the server take the next `PUT` to `url` and store it, then drops the answer. With `offline`,
 * the connection is gone from then on, so the page cannot read what is stored.
 */
async function loseNextAnswer(app: AppDriver, url: string, { offline = false } = {}): Promise<void> {
  let lost = false;
  app.monitor.expectFailedRequest(url);
  await app.page.route(url, async (route) => {
    if (lost || route.request().method() !== "PUT") {
      await route.fallback();
      return;
    }
    lost = true;
    const response = await route.fetch();
    expect(response.ok(), "the server stored the write").toBe(true);
    if (offline) {
      await app.page.context().setOffline(true);
    }
    await route.abort();
  });
}

test.describe("AI provider settings", () => {
  // One configuration per organization: the scenarios must not change it at the same time.
  test.describe.configure({ mode: "serial" });

  test("an owner saves a configuration; after a reload the page shows the key set without the key, and a model change keeps it", async ({
    app,
    page,
  }, testInfo) => {
    const lines = consoleLines(page);
    const url = credentialsUrl(app);
    const answers = credentialsAnswers(page, url);
    const api = await CredentialsApi.signIn(app);
    const key = fakeKey();

    try {
      await api.remove();
      // No configuration yet: the API answers `404`, which the page reads as "not configured".
      app.monitor.expectErrorResponse({ url, status: 404 });
      await app.open("/settings/ai");
      const root = page.getByTestId("page-settings-ai");
      await expect(root.getByRole("heading", { level: 1 })).toHaveText(app.t("nav.settingsAi"));
      await expect(page.getByTestId("nav-settings-ai")).toHaveAttribute("aria-current", "page");
      await expect(page.getByTestId("ai-settings-configured")).toHaveText(app.t("settings.ai.status.notConfigured"));
      await expect(page.getByTestId("ai-settings-empty")).toHaveText(app.t("settings.ai.status.emptyHint"));
      await expectKeyStatus(app, false);
      await expect(page.getByTestId("ai-settings-remove")).toHaveCount(0);
      await expect(page.getByTestId("field-provider")).toHaveText(app.t("settings.ai.providers.openai-compatible"));
      await expectKeyRequired(app, true);
      await app.expectGlobalCriteria("nav.settingsAi", { apiRequests: [url] });
      const embedding = page.getByTestId("field-embedding-model");
      await page.getByTestId("field-provider").click();
      await page.getByTestId("provider-option-anthropic").click();
      await expect(embedding).toHaveAccessibleDescription(app.t("settings.ai.form.embeddingModelHintAnthropic"));
      await page.getByTestId("field-provider").click();
      await page.getByTestId("provider-option-openai-compatible").click();
      await expect(embedding).toHaveAccessibleDescription(app.t("settings.ai.form.embeddingModelHint"));
      await screenshot(page, `ai-settings-empty-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

      // A provider that needs a key cannot be saved without one; the page says so on the key field.
      await page.getByTestId("field-base-url").fill(BASE_URL);
      await page.getByTestId("field-model").fill("model-e2e-a");
      await page.getByTestId("field-embedding-model").fill("embed-e2e-a");
      await page.getByTestId("ai-settings-save").click();
      await expect(page.getByTestId("field-api-key-error")).toHaveText(app.t("errors.fields.api_key.required"));
      await expect(page.getByTestId("field-api-key")).toBeFocused();

      // With the key, the save stores it; the field is emptied at once.
      await page.getByTestId("field-api-key").fill(key);
      const first = await save(app);
      expect(first.status).toBe(200);
      expect(first.body).toEqual({
        provider: "openai-compatible",
        base_url: BASE_URL,
        model: "model-e2e-a",
        embedding_model: "embed-e2e-a",
        api_key: key,
        expected_version: null,
      });
      await expect(page.getByTestId("ai-settings-outcome")).toHaveText(app.t("settings.ai.status.saved"));
      await expect(page.getByTestId("ai-settings-configured")).toHaveText(app.t("settings.ai.status.configured"));
      await expectKeyStatus(app, true);
      await expect(page.getByTestId("field-api-key")).toHaveValue("");
      await expectKeyRequired(app, false);

      // After a reload: the stored values and "key set", never the key.
      await page.reload();
      await expect(page.getByTestId("ai-settings-form")).toBeVisible();
      await expect(page.locator("html")).toHaveAttribute("lang", app.locale);
      await expect(page.getByTestId("field-base-url")).toHaveValue(BASE_URL);
      await expect(page.getByTestId("field-model")).toHaveValue("model-e2e-a");
      await expect(page.getByTestId("field-embedding-model")).toHaveValue("embed-e2e-a");
      await expectKeyStatus(app, true);
      await expect(page.getByTestId("ai-settings-updated-at")).not.toHaveText(app.t("settings.ai.status.never"));
      await expect(page.getByTestId("field-api-key")).toHaveAttribute("type", "password");
      await expectKeyRequired(app, false);
      await expectKeyNowhere(app, key, answers, lines);

      // Changing only the model keeps the stored key, without asking for it.
      await page.getByTestId("field-model").fill("model-e2e-b");
      await expect(page.getByTestId("ai-settings-endpoint-notice")).toHaveCount(0);
      await expectKeyRequired(app, false);
      const second = await save(app);
      expect(second.status).toBe(200);
      expect(second.body).not.toHaveProperty("api_key");
      await expectKeyStatus(app, true);
      expect(await api.read()).toMatchObject({ model: "model-e2e-b", base_url: BASE_URL, api_key_set: true });

      await expectKeyNowhere(app, key, answers, lines);
      await app.expectGlobalCriteria("nav.settingsAi", { apiRequests: [url] });
      await screenshot(page, `ai-settings-saved-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
    } finally {
      await api.dispose();
    }
  });

  test("changing the base URL without a key requires the key again, also when the API finds it, and the configuration is removed", async ({
    app,
    page,
  }, testInfo) => {
    const lines = consoleLines(page);
    const url = credentialsUrl(app);
    const answers = credentialsAnswers(page, url);
    const api = await CredentialsApi.signIn(app);
    const key = fakeKey();
    const puts: string[] = [];
    page.on("request", (sent) => {
      if (sent.url() === url && sent.method() === "PUT") {
        puts.push(sent.url());
      }
    });

    try {
      await api.save({ provider: "openai-compatible", base_url: BASE_URL, model: "model-e2e-a", api_key: key });
      await app.open("/settings/ai");
      await expectKeyStatus(app, true);
      await expect(page.getByTestId("field-base-url")).toHaveValue(BASE_URL);
      await expectKeyRequired(app, false);
      await expect(page.getByTestId("ai-settings-endpoint-notice")).toHaveCount(0);

      // A new base URL: the page says the key must be entered again, and will not save without it.
      await page.getByTestId("field-base-url").fill(OTHER_BASE_URL);
      await expect(page.getByTestId("ai-settings-endpoint-notice")).toHaveText(
        app.t("settings.ai.form.endpointChanged"),
      );
      await expectKeyRequired(app, true);
      await expect(page.getByTestId("field-api-key")).toHaveAttribute("aria-required", "true");
      await page.getByTestId("ai-settings-save").click();
      await expect(page.getByTestId("field-api-key-error")).toHaveText(app.t("errors.fields.api_key.required"));
      expect(puts, "a PUT without the key").toEqual([]);
      await app.expectGlobalCriteria("nav.settingsAi", { apiRequests: [url] });
      await screenshot(page, `ai-settings-key-required-${testInfo.project.name}.png`, (name) =>
        testInfo.outputPath(name),
      );

      // The same base URL again: the stored key is usable, so the key is optional.
      await page.getByTestId("field-base-url").fill(`${BASE_URL}/`);
      await expect(page.getByTestId("ai-settings-endpoint-notice")).toHaveCount(0);
      await expectKeyRequired(app, false);
      await expect(page.getByTestId("field-api-key-error")).toHaveCount(0);

      // Someone else moves the stored configuration to another endpoint meanwhile. This page's save
      // is out of date: it is refused, and the page then shows that its endpoint needs a key.
      await api.save({ provider: "openai-compatible", base_url: MOVED_BASE_URL, model: "model-e2e-a", api_key: key });
      await page.getByTestId("field-model").fill("model-e2e-c");
      app.monitor.expectErrorResponse({ url, status: 409 });
      const refused = await save(app);
      expect(refused.status).toBe(409);
      expect(refused.body).not.toHaveProperty("api_key");
      await expect(page.getByTestId("ai-settings-save-notice")).toHaveText(app.t("settings.ai.notice.changed"));
      await expect(page.getByTestId("field-model")).toHaveValue("model-e2e-c");
      await expectKeyRequired(app, true);
      await page.getByTestId("ai-settings-save").click();
      await expect(page.getByTestId("field-api-key-error")).toHaveText(app.t("errors.fields.api_key.required"));
      expect(puts, "only the refused PUT").toHaveLength(1);
      expect(await api.read()).toMatchObject({ base_url: MOVED_BASE_URL, model: "model-e2e-a", api_key_set: true });

      // Remove the configuration, with a confirmation.
      const removal = page.waitForResponse(
        (response) => response.url() === url && response.request().method() === "DELETE",
      );
      await page.getByTestId("ai-settings-remove").click();
      const dialog = page.getByTestId("ai-settings-remove-dialog");
      await expect(dialog).toBeVisible();
      await expect(dialog.getByRole("heading")).toHaveText(app.t("settings.ai.remove.title"));
      await page.getByTestId("ai-settings-remove-confirm").click();
      expect((await removal).status()).toBe(204);
      await expect(dialog).toBeHidden();
      await expect(page.getByTestId("ai-settings-outcome")).toHaveText(app.t("settings.ai.status.removed"));
      await expect(page.getByTestId("ai-settings-configured")).toHaveText(app.t("settings.ai.status.notConfigured"));
      await expectKeyStatus(app, false);
      await expect(page.getByTestId("ai-settings-remove")).toHaveCount(0);
      await expect(page.getByTestId("field-base-url")).toHaveValue("");
      await expect(page.getByTestId("field-model")).toHaveValue("");
      expect(await api.read()).toBeNull();

      await expectKeyNowhere(app, key, answers, lines);
      await app.expectGlobalCriteria("nav.settingsAi", { apiRequests: [url] });
      await screenshot(page, `ai-settings-removed-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
    } finally {
      await api.dispose();
    }
  });

  test("an out-of-date save is refused, keeps the person's change and shows the colleague's", async ({
    app,
    page,
  }, testInfo) => {
    const url = credentialsUrl(app);
    const api = await CredentialsApi.signIn(app);
    const config = { provider: "openai-compatible", base_url: BASE_URL, model: "model-e2e-a" };
    try {
      await api.save({ ...config, embedding_model: "embed-e2e-a", api_key: fakeKey() });
      const seen = (await api.read())?.version;
      await page.clock.install();
      await app.open("/settings/ai");
      await expect(page.getByTestId("field-model")).toHaveValue("model-e2e-a");

      // With no open edit, a newer configuration replaces the values with no notice.
      await api.save({ ...config, embedding_model: "embed-e2e-b" });
      await backgroundRead(page, url);
      await expect(page.getByTestId("field-embedding-model")).toHaveValue("embed-e2e-b");
      await expect(page.getByTestId("ai-settings-save-notice")).toHaveCount(0);
      const started = (await api.read())?.version;
      expect(started).not.toBe(seen);

      // With an open edit, the save carries the version the edit started from.
      await page.getByTestId("field-model").fill("model-e2e-mine");
      await api.save({ ...config, embedding_model: "embed-e2e-theirs" });
      await backgroundRead(page, url);
      app.monitor.expectErrorResponse({ url, status: 409 });
      const refused = await save(app);
      expect(refused.status).toBe(409);
      expect(refused.body).toMatchObject({ expected_version: started });
      const notice = page.getByTestId("ai-settings-save-notice");
      await expect(notice).toHaveText(app.t("settings.ai.notice.changed"));
      await expect(page.getByTestId("field-model")).toHaveValue("model-e2e-mine");
      await expect(page.getByTestId("field-embedding-model")).toHaveValue("embed-e2e-theirs");
      await expect(page.getByTestId("ai-settings-outcome")).toHaveCount(0);
      expect(await api.read()).toMatchObject({ model: "model-e2e-a" });
      await screenshot(page, `ai-settings-changed-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

      const again = await save(app);
      expect(again.status).toBe(200);
      expect(await api.read()).toMatchObject({ model: "model-e2e-mine", embedding_model: "embed-e2e-theirs" });
      await expect(notice).toHaveCount(0);

      // A typed key never follows a configuration that a colleague moved to another endpoint.
      const typed = fakeKey();
      await page.getByTestId("field-api-key").fill(typed);
      await api.save({ ...config, base_url: MOVED_BASE_URL, api_key: fakeKey() });
      app.monitor.expectErrorResponse({ url, status: 409 });
      expect((await save(app)).status).toBe(409);
      await expect(notice).toContainText(app.t("settings.ai.notice.keyCleared"));
      await expect(page.getByTestId("field-api-key")).toHaveValue("");
      await expect(page.getByTestId("field-base-url")).toHaveValue(MOVED_BASE_URL);
      const afterwards = await save(app);
      expect(afterwards.status).toBe(200);
      expect(afterwards.body).not.toHaveProperty("api_key");
    } finally {
      await api.dispose();
    }
  });

  test("after a background read, a save over a moved endpoint is still sent and refused as out of date", async ({
    app,
    page,
  }) => {
    const url = credentialsUrl(app);
    const api = await CredentialsApi.signIn(app);
    const config = { provider: "openai-compatible", base_url: BASE_URL, model: "model-e2e-a" };
    try {
      await api.save({ ...config, api_key: fakeKey() });
      const seen = (await api.read())?.version;
      await page.clock.install();
      await app.open("/settings/ai");
      await expect(page.getByTestId("field-model")).toHaveValue("model-e2e-a");
      await page.getByTestId("field-model").fill("model-e2e-mine");
      await api.save({ ...config, base_url: MOVED_BASE_URL, api_key: fakeKey() });
      await backgroundRead(page, url);

      // The edit still goes to the endpoint it started from, so no key is asked for yet.
      await expectKeyRequired(app, false);
      await expect(page.getByTestId("ai-settings-endpoint-notice")).toHaveCount(0);
      app.monitor.expectErrorResponse({ url, status: 409 });
      const answer = page.waitForResponse((r) => r.url() === url && r.request().method() === "PUT");
      await page.getByTestId("ai-settings-save").click();
      const refused = await answer;
      expect(refused.status()).toBe(409);
      expect(refused.request().postDataJSON()).toMatchObject({ expected_version: seen });
      await expect(page.getByTestId("ai-settings-save-notice")).toHaveText(app.t("settings.ai.notice.changed"));
      await expect(page.getByTestId("field-model")).toHaveValue("model-e2e-mine");
      await expect(page.getByTestId("field-base-url")).toHaveValue(MOVED_BASE_URL);
    } finally {
      await api.dispose();
    }
  });

  test("a save whose connection drops is reported as unconfirmed, also while offline", async ({ app, page }) => {
    const url = credentialsUrl(app);
    const api = await CredentialsApi.signIn(app);
    try {
      await api.save({ provider: "openai-compatible", base_url: BASE_URL, model: "model-e2e-a", api_key: fakeKey() });
      await app.open("/settings/ai");
      await expect(page.getByTestId("field-model")).toHaveValue("model-e2e-a");
      await page.getByTestId("field-model").fill("model-e2e-offline");
      await page.getByTestId("field-api-key").fill(fakeKey());
      await loseNextAnswer(app, url, { offline: true });
      await page.getByTestId("ai-settings-save").click();

      await expect(page.getByTestId("ai-settings-save-notice")).toContainText(
        app.t("settings.ai.notice.unconfirmedUnread"),
      );
      // The notice asks for the key again, so the field must not still hold it.
      await expect(page.getByTestId("ai-settings-save-notice")).toContainText(app.t("settings.ai.notice.keyUnchecked"));
      await expect(page.getByTestId("field-api-key")).toHaveValue("");
      await expect(page.getByTestId("ai-settings-save")).toBeEnabled();
      await expect(page.getByTestId("field-model")).toHaveValue("model-e2e-offline");
    } finally {
      await page.context().setOffline(false);
      await api.dispose();
    }
  });

  test("a save whose answer is lost is reported as unconfirmed, with what is stored", async ({
    app,
    page,
  }, testInfo) => {
    const url = credentialsUrl(app);
    const api = await CredentialsApi.signIn(app);
    try {
      await api.remove();
      app.monitor.expectErrorResponse({ url, status: 404 });
      await app.open("/settings/ai");
      await page.getByTestId("field-base-url").fill(BASE_URL);
      await page.getByTestId("field-model").fill("model-e2e-lost");
      await page.getByTestId("field-api-key").fill(fakeKey());
      await loseNextAnswer(app, url);
      const sent = page.waitForRequest((request) => request.url() === url && request.method() === "PUT");
      await page.getByTestId("ai-settings-save").click();
      expect((await sent).postDataJSON()).toMatchObject({ expected_version: null });

      const notice = page.getByTestId("ai-settings-save-notice");
      await expect(notice).toContainText(app.t("settings.ai.notice.unconfirmed"));
      await expect(notice).toContainText(app.t("settings.ai.notice.keyUnchecked"));
      await expect(page.getByTestId("ai-settings-outcome")).toHaveCount(0);
      await expect(page.getByTestId("ai-settings-form-error")).toHaveCount(0);
      await expect(page.getByTestId("ai-settings-configured")).toHaveText(app.t("settings.ai.status.configured"));
      await expect(page.getByTestId("field-model")).toHaveValue("model-e2e-lost");
      await expect(page.getByTestId("field-api-key")).toHaveValue("");
      await screenshot(page, `ai-settings-unconfirmed-${testInfo.project.name}.png`, (name) =>
        testInfo.outputPath(name),
      );
    } finally {
      await api.dispose();
    }
  });

  test("a save of the first organization that resolves after the session changed does not replace the second organization's configuration", async ({
    app,
    page,
  }, testInfo) => {
    const url = credentialsUrl(app);
    const api = await CredentialsApi.signIn(app);
    const secondPage = await page.context().newPage();
    const savedForFirst = {
      provider: "openai-compatible",
      base_url: BASE_URL,
      model: "model-e2e-first",
      embedding_model: null,
      api_key_set: true,
      updated_at: "2020-01-02T10:00:00Z",
      updated_by: "00000000-0000-0000-0000-000000000001",
    };

    try {
      await api.remove();
      app.monitor.expectErrorResponse({ url, status: 404 });
      await app.open("/settings/ai");
      await expect(page.getByTestId("ai-settings-form")).toBeVisible();

      // The first organization's save is held in the browser: it answers only when released.
      let release: () => void = () => undefined;
      const released = new Promise<void>((resolve) => {
        release = resolve;
      });
      await page.route(url, async (route) => {
        if (route.request().method() !== "PUT") {
          await route.fallback();
          return;
        }
        await released;
        await route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(savedForFirst) });
      });
      await page.getByTestId("field-base-url").fill(BASE_URL);
      await page.getByTestId("field-model").fill("model-e2e-first");
      await page.getByTestId("field-api-key").fill(fakeKey());
      await page.getByTestId("ai-settings-save").click();

      // Another tab signs in as the owner of a second organization and stores its configuration.
      await signInThroughApi(secondPage, app.monitor.appOrigin, otherAccountFor(testInfo.project.name));
      const origin = { Origin: app.monitor.appOrigin };
      const stored = await secondPage.request.put("/v1/llm-credentials", {
        headers: origin,
        data: {
          provider: "openai-compatible",
          base_url: OTHER_BASE_URL,
          model: "model-e2e-second",
          api_key: fakeKey(),
        },
      });
      expect(stored.status(), "the second organization's configuration").toBe(200);

      // This tab learns of the change on its next session check and shows the second organization's.
      await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange", { bubbles: true })));
      await expect(page.getByTestId("field-model")).toHaveValue("model-e2e-second");
      await expect(page.getByTestId("field-base-url")).toHaveValue(OTHER_BASE_URL);
      // The status card renders the cached record itself, unlike the fields, which are seeded once.
      const updatedAt = page.getByTestId("ai-settings-updated-at");
      const secondUpdatedAt = (await updatedAt.textContent()) ?? "";
      expect(secondUpdatedAt).not.toContain("2020");

      // The save settles in the microtasks that follow the app's read of the answer's body, so a
      // task queued at that read runs after it. Two frames later React has rendered.
      await page.evaluate((saveUrl) => {
        (window as Window & { lateSaveSettled?: Promise<void> }).lateSaveSettled = new Promise<void>((done) => {
          const rendered = () => requestAnimationFrame(() => requestAnimationFrame(() => done()));
          for (const method of ["json", "text"] as const) {
            const read = Response.prototype[method];
            Response.prototype[method] = function (this: Response) {
              const body = read.call(this);
              if (this.url === saveUrl) {
                void body.then(() => setTimeout(rendered));
              }
              return body;
            };
          }
        });
      }, url);

      // The first organization's answer arrives now. It must not replace the second's.
      release();
      await page.evaluate(() => (window as Window & { lateSaveSettled?: Promise<void> }).lateSaveSettled);
      await expect(updatedAt).toHaveText(secondUpdatedAt);
      await expect(page.getByTestId("field-model")).toHaveValue("model-e2e-second");
      await expect(page.getByTestId("field-base-url")).toHaveValue(OTHER_BASE_URL);
      await page.reload();
      await expect(page.getByTestId("field-model")).toHaveValue("model-e2e-second");

      await secondPage.request.delete("/v1/llm-credentials", { headers: origin });
    } finally {
      await secondPage.close();
      await api.dispose();
    }
  });
});
