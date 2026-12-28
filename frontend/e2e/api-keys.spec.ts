/**
 * The API keys page (multi-tenant workspaces spec §7.7, §11 S8b), against the real API through
 * the one-origin static server. Each project signs in as the owner of its own organization
 * (`support/global-setup.ts`), and the keys belong to the organization, so the scenarios of this
 * file run one after another and each arranges its own key. Runs in every project: `en-US` and
 * `pt-BR`, Light and Dark.
 *
 * A full key is shown once, at creation. Videos, screenshots, and page snapshots are uploaded as
 * evidence, so the page never receives it: the test takes it from the create response and hands the
 * page a placeholder instead. The real key is used only for a plain HTTP request to `GET /v1/me`,
 * on a loopback address; it is never printed or asserted on. Traces are off for this file, because
 * they record request headers and response bodies.
 */
import { type APIRequestContext, type Locator, type Page, request } from "@playwright/test";

import { otherAccountFor } from "./support/accounts";
import { type AppDriver, expect, test } from "./support/app-test";
import { loseAnswer } from "./support/lost-answer";
import { actOffline } from "./support/offline";
import { signInThroughApi } from "./support/session";
import { OwnerApi } from "./support/team-api";
import { randomUUID } from "node:crypto";

/** The client deadline of the create request (`CREATE_API_KEY_DEADLINE_MS`), in milliseconds. */
const CREATE_DEADLINE_MS = 15_000;

/** What the page receives and shows in place of a full key. */
const REDACTED_KEY = "redacted-by-the-e2e-test";

/** The full keys the page's creates returned, by key id, kept out of the page. */
const createdKeys = new Map<string, string>();

/** Answers the page's create requests with the API's response, the full key replaced. */
async function redactCreatedKeys(page: Page): Promise<void> {
  await page.route("**/v1/api-keys", async (route) => {
    if (route.request().method() !== "POST") {
      await route.fallback();
      return;
    }
    const response = await route.fetch();
    if (response.status() !== 201) {
      await route.fulfill({ response });
      return;
    }
    const body = (await response.json()) as CreatedKeyBody;
    createdKeys.set(body.api_key.id, body.key);
    await route.fulfill({ response, json: { ...body, key: REDACTED_KEY } });
  });
}

/** Arranges and reads keys through the API, as the owner, in an API context of its own. */
class KeysApi {
  private constructor(private readonly context: APIRequestContext) {}

  static async signIn(app: AppDriver): Promise<KeysApi> {
    const origin = app.monitor.appOrigin;
    const context = await request.newContext({ baseURL: origin, extraHTTPHeaders: { Origin: origin } });
    const { organizationSlug, email, password } = app.account;
    const response = await context.post("/v1/auth/sessions", {
      data: { organization_slug: organizationSlug, email, password },
    });
    expect(response.status(), "owner sign-in through the API").toBe(200);
    return new KeysApi(context);
  }

  async dispose(): Promise<void> {
    await this.context.dispose();
  }

  /** Every key of the organization, without secrets. */
  async list(): Promise<{ id: string; name: string; revoked_at?: string | null }[]> {
    const response = await this.context.get("/v1/api-keys");
    expect(response.status(), "list the keys").toBe(200);
    const body = (await response.json()) as { api_keys: { id: string; name: string; revoked_at?: string | null }[] };
    return body.api_keys;
  }

  /** Revokes a key (idempotent). A refusal fails the test without hiding an earlier failure. */
  async revoke(apiKeyId: string): Promise<void> {
    expect.soft((await this.context.delete(`/v1/api-keys/${apiKeyId}`)).status(), "revoke the key").toBe(204);
  }

  /** Revokes every earlier scenario key of this file, so a rerun starts from the same state. */
  async revokeScenarioKeys(): Promise<void> {
    for (const key of await this.list()) {
      if (key.name.startsWith("E2E key") && key.revoked_at == null) {
        await this.revoke(key.id);
      }
    }
  }

  /** `revokeScenarioKeys` in a `finally`: a failure is reported without hiding an earlier one. */
  async revokeInCleanup(): Promise<void> {
    const failure = await this.revokeScenarioKeys().then(
      () => null,
      (error: unknown) => String(error),
    );
    expect.soft(failure, "revoke the scenario keys").toBeNull();
  }

  /** The signed-in owner's readable units, for the grant's unit select. */
  async units(): Promise<{ id: string; name: string; archived: boolean }[]> {
    const response = await this.context.get("/v1/me");
    expect(response.status(), "read the owner").toBe(200);
    const me = (await response.json()) as { business_units: { id: string; name: string; archived: boolean }[] };
    return me.business_units.filter((unit) => !unit.archived);
  }
}

type CreatedKeyBody = {
  api_key: {
    id: string;
    name: string;
    display_prefix: string;
    grant: { role: string; business_unit_id?: string | null };
    expires_at?: string | null;
    revoked_at?: string | null;
  };
  key: string;
};

const LOOPBACK_HOSTS = new Set(["127.0.0.1", "[::1]", "localhost"]);

/**
 * Uses a created key with a plain HTTP request to `GET /v1/me`, in a context of its own (no
 * cookies). The request carries the key in clear text, so it goes only to a loopback address and
 * follows no redirect. The key is used here and nowhere else: never printed, never asserted on.
 */
async function meWithKey(apiBase: string, key: string): Promise<{ status: number; body: Record<string, unknown> }> {
  const url = new URL("v1/me", apiBase);
  if (url.protocol !== "http:" || !LOOPBACK_HOSTS.has(url.hostname)) {
    throw new Error("the plain HTTP key check needs a loopback API address");
  }
  const context = await request.newContext({
    extraHTTPHeaders: { Authorization: `Bearer ${key}` },
  });
  try {
    const response = await context.get(url.toString(), { maxRedirects: 0 }).catch(() => {
      // A transport error's call log holds the request headers, so it is replaced.
      throw new Error("GET /v1/me with a key did not complete");
    });
    return { status: response.status(), body: (await response.json()) as Record<string, unknown> };
  } finally {
    await context.dispose();
  }
}

async function screenshot(page: Page, name: string, outputPath: (name: string) => string): Promise<void> {
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.screenshot({ path: outputPath(name), fullPage: true });
}

/** Picks an option of a Radix select by its test ID. */
async function choose(page: Page, triggerTestId: string, optionTestId: string): Promise<void> {
  await page.getByTestId(triggerTestId).click();
  const option = page.getByTestId(optionTestId);
  await option.scrollIntoViewIfNeeded();
  await option.click();
  await expect(option).toBeHidden();
}

/** The API URLs a scenario makes the page call. */
function apiUrls(app: AppDriver, createdId?: string): string[] {
  const urls = [new URL("v1/api-keys", app.monitor.apiBase).toString()];
  if (createdId) {
    urls.push(new URL(`v1/api-keys/${createdId}`, app.monitor.apiBase).toString());
  }
  return urls;
}

/** The row of the key named `name`. */
function rowNamed(page: Page, name: string): Locator {
  return page
    .getByTestId(/^api-key-row-[0-9a-f-]{36}$/)
    .filter({ has: page.getByTestId("api-key-row-name").getByText(name, { exact: true }) });
}

/** Submits the create form and waits for the API's answer, returning its body. */
async function submitCreate(app: AppDriver): Promise<CreatedKeyBody> {
  const { page } = app;
  const url = new URL("v1/api-keys", app.monitor.apiBase).toString();
  const answer = page.waitForResponse((response) => response.url() === url && response.request().method() === "POST");
  await page.getByTestId("api-key-create-submit").click();
  const response = await answer;
  expect(response.status(), "create the key").toBe(201);
  const body = (await response.json()) as CreatedKeyBody;
  const key = createdKeys.get(body.api_key.id);
  expect(key !== undefined, "the full key was taken from the create response").toBe(true);
  return { ...body, key: key as string };
}

/** A gate a route handler holds a request at until the test releases it explicitly. */
function routeGate() {
  let release: () => void = () => undefined;
  const promise = new Promise<void>((resolve) => {
    release = () => resolve();
  });
  return { promise, release: () => release() };
}

/** Copies the revealed key and closes the dialog. */
async function copyAndClose(app: AppDriver): Promise<void> {
  const { page } = app;
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.getByTestId("api-key-created-copy").click();
  await expect(page.getByTestId("api-key-created-copy")).toContainText(app.t("settings.apiKeys.created.copied"));
  await page.getByTestId("api-key-created-done").click();
  await expect(page.getByTestId("api-key-created-value")).toHaveCount(0);
}

/** Revokes the named key through its row dialog and waits for the API's answer. */
async function revokeByUi(app: AppDriver, name: string): Promise<void> {
  const { page } = app;
  const row = rowNamed(page, name);
  await row.getByTestId("api-key-revoke").click();
  const dialog = page.getByTestId("api-key-revoke-dialog");
  await expect(dialog).toBeVisible();
  await expect(
    page.getByRole("heading", { name: app.t("settings.apiKeys.revokeDialog.title", { name }) }),
  ).toBeVisible();
  const id = ((await row.getAttribute("data-testid")) ?? "").replace("api-key-row-", "");
  const url = new URL(`v1/api-keys/${id}`, app.monitor.apiBase).toString();
  app.monitor.expectFailedRequest(url);
  await loseAnswer(page, {
    url: url,
    method: "DELETE",
    act: () => page.getByTestId("api-key-revoke-confirm").click(),
    message: page.getByTestId("api-key-revoke-error"),
    text: app.t("errors.unconfirmed"),
  });
  const answer = page.waitForResponse((response) => response.url() === url && response.request().method() === "DELETE");
  await page.getByTestId("api-key-revoke-confirm").click();
  expect((await answer).status(), "revoke the key").toBe(204);
  await expect(dialog).toBeHidden();
  await expect(row.getByTestId("api-key-row-status")).toHaveAttribute("data-status", "revoked");
  await expect(row.getByTestId("api-key-row-status")).toHaveText(app.t("settings.apiKeys.status.revoked"));
  await expect(row.getByTestId("api-key-revoke")).toHaveCount(0);
}

test.use({ trace: "off" });

test.describe("API keys page", () => {
  // One shared key list per organization: the scenarios must not change it at the same time.
  test.describe.configure({ mode: "serial" });
  test.beforeEach(async ({ page }) => {
    await redactCreatedKeys(page);
  });

  test("the plain HTTP key check refuses an address that is not loopback", async () => {
    for (const apiBase of ["http://api.example.test/", "http://127.0.0.1.example.test/", "http://10.0.0.1/"]) {
      await expect(meWithKey(apiBase, "not-a-key")).rejects.toThrow("needs a loopback API address");
    }
  });

  test("creates an organization-wide admin key, uses it on GET /v1/me, revokes it, and the next request fails", async ({
    app,
    page,
  }, testInfo) => {
    const api = await KeysApi.signIn(app);
    const name = `E2E key admin ${randomUUID().slice(0, 8)}`;
    let createdId: string | undefined;

    try {
      await api.revokeScenarioKeys();
      await app.open("/settings/api-keys");
      const root = page.getByTestId("page-settings-api-keys");
      await expect(root.getByRole("heading", { level: 1 })).toHaveText(app.t("nav.settingsApiKeys"));
      await expect(page.getByTestId("nav-settings-api-keys")).toHaveAttribute("aria-current", "page");
      await expect(rowNamed(page, name)).toHaveCount(0);
      await app.expectGlobalCriteria("nav.settingsApiKeys", { apiRequests: apiUrls(app) });
      await screenshot(page, `api-keys-list-${testInfo.project.name}.png`, (n) => testInfo.outputPath(n));

      // Create an organization-wide admin key; the full key is shown once, with a copy button.
      await page.getByTestId("api-keys-create-open").click();
      const dialog = page.getByTestId("api-key-create-dialog");
      await expect(dialog.getByRole("heading")).toHaveText(app.t("settings.apiKeys.form.title"));
      await expect(page.getByTestId("field-role")).toHaveText(app.t("settings.roles.roleNames.admin"));
      await expect(page.getByTestId("field-business-unit")).toHaveCount(0);
      await expect(dialog).toHaveCSS("row-gap", "16px");
      await screenshot(page, `api-keys-form-${testInfo.project.name}.png`, (n) => testInfo.outputPath(n));
      await page.getByTestId("field-name").fill(name);
      const created = await submitCreate(app);
      createdId = created.api_key.id;
      expect(created.api_key.name).toBe(name);
      expect(created.api_key.grant.role).toBe("admin");
      expect(created.api_key.grant.business_unit_id ?? null).toBeNull();
      expect(created.api_key.display_prefix.startsWith("tlv_")).toBe(true);
      expect(created.api_key.expires_at ?? null).toBeNull();
      await expect(page.getByTestId("api-key-created")).toBeVisible();
      await expect(page.getByRole("heading", { name: app.t("settings.apiKeys.created.title") })).toBeVisible();
      // The reveal field shows the key of the create response, which the test replaced.
      await expect(page.getByTestId("api-key-created-value")).toHaveValue(REDACTED_KEY);
      await expect(page.getByTestId("api-key-create-dialog")).toHaveCSS("row-gap", "16px");
      await screenshot(page, `api-keys-created-${testInfo.project.name}.png`, (n) => testInfo.outputPath(n));

      // The key authenticates a plain HTTP request to GET /v1/me as the organization-wide admin.
      const used = await meWithKey(app.monitor.apiBase, created.key);
      expect(used.status, "GET /v1/me with the new key").toBe(200);
      expect(used.body.api_key).toMatchObject({ name, grant: { role: "admin" } });
      expect(used.body.organization).toMatchObject({ slug: app.account.organizationSlug });

      await copyAndClose(app);
      await app.expectGlobalCriteria("nav.settingsApiKeys", { apiRequests: apiUrls(app, createdId) });

      // The list recognizes the key by its public prefix, active, with its use recorded.
      await page.reload();
      await expect(page.getByTestId("api-keys-table")).toBeVisible();
      const row = rowNamed(page, name);
      await expect(row.getByTestId("api-key-row-prefix")).toHaveText(created.api_key.display_prefix);
      await expect(row.getByTestId("api-key-row-grant")).toContainText(app.t("settings.roles.roleNames.admin"));
      await expect(row.getByTestId("api-key-row-status")).toHaveAttribute("data-status", "active");
      await expect(row.getByTestId("api-key-row-status")).toHaveText(app.t("settings.apiKeys.status.active"));
      await expect(row.getByTestId("api-key-row-last-used")).not.toHaveText(app.t("settings.apiKeys.neverUsed"));
      await expect(row.getByTestId("api-key-row-expires")).toHaveText(app.t("settings.apiKeys.noExpiry"));

      // Revoking needs a confirmation; afterwards the key no longer authenticates.
      await revokeByUi(app, name);
      const after = await meWithKey(app.monitor.apiBase, created.key);
      expect(after.status, "GET /v1/me with the revoked key").toBe(401);
      expect(after.body.type).toBe("urn:talvoro:problem:unauthenticated");

      await app.expectGlobalCriteria("nav.settingsApiKeys", { apiRequests: apiUrls(app, createdId) });
      await screenshot(page, `api-keys-revoked-${testInfo.project.name}.png`, (n) => testInfo.outputPath(n));
    } finally {
      if (createdId) {
        await api.revoke(createdId);
      }
      await api.dispose();
    }
  });

  test("another organization's session in a second tab clears this tab's keys and its revealed key", async ({
    app,
    page,
  }, testInfo) => {
    const api = await KeysApi.signIn(app);
    const name = `E2E key identity ${randomUUID().slice(0, 8)}`;
    let createdId: string | undefined;

    try {
      await api.revokeScenarioKeys();
      await app.open("/settings/api-keys");
      await page.getByTestId("api-keys-create-open").click();
      await page.getByTestId("field-name").fill(name);
      const created = await submitCreate(app);
      createdId = created.api_key.id;
      await expect(page.getByTestId("api-key-created-value")).toBeVisible();
      await expect(rowNamed(page, name)).toBeVisible();

      // In the same browser, another tab signs in as the owner of a second organization. This tab
      // gets no 401: it learns of the change when it checks the session again.
      const second = await page.context().newPage();
      await signInThroughApi(second, app.monitor.appOrigin, otherAccountFor(testInfo.project.name));
      await second.close();
      // The synthetic visibilitychange triggers the window-focus refetch of the session query,
      // which is how a tab learns of the change without a 401.
      await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange", { bubbles: true })));

      await expect(page.getByTestId("api-key-create-dialog")).toHaveCount(0);
      await expect(page.getByTestId("api-key-created-value")).toHaveCount(0);
      await expect(rowNamed(page, name)).toHaveCount(0);
      await expect(page.getByText(created.api_key.display_prefix)).toHaveCount(0);
      await expect(page.getByTestId("page-settings-api-keys")).toBeVisible();
    } finally {
      if (createdId) {
        await api.revoke(createdId);
      }
      await api.dispose();
    }
  });

  test("another organization's session in a second tab closes an open revoke dialog", async ({
    app,
    page,
  }, testInfo) => {
    const api = await KeysApi.signIn(app);
    const name = `E2E key identity revoke ${randomUUID().slice(0, 8)}`;
    let createdId: string | undefined;

    try {
      await api.revokeScenarioKeys();
      await app.open("/settings/api-keys");
      await page.getByTestId("api-keys-create-open").click();
      await page.getByTestId("field-name").fill(name);
      const created = await submitCreate(app);
      createdId = created.api_key.id;
      await page.getByTestId("api-key-created-done").click();

      const row = rowNamed(page, name);
      await row.getByTestId("api-key-revoke").click();
      const dialog = page.getByTestId("api-key-revoke-dialog");
      await expect(dialog).toBeVisible();
      await expect(dialog.getByText(name)).toBeVisible();

      const second = await page.context().newPage();
      await signInThroughApi(second, app.monitor.appOrigin, otherAccountFor(testInfo.project.name));
      await second.close();
      // The synthetic visibilitychange triggers the window-focus refetch of the session query.
      await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange", { bubbles: true })));

      await expect(dialog).toHaveCount(0);
      await expect(page.getByText(name)).toHaveCount(0);
      await expect(page.getByTestId("page-settings-api-keys")).toBeVisible();
    } finally {
      if (createdId) {
        await api.revoke(createdId);
      }
      await api.dispose();
    }
  });

  test("creates a recruiter key for one business unit with an expiry, uses it, and revokes it", async ({
    app,
    page,
  }, testInfo) => {
    const api = await KeysApi.signIn(app);
    const name = `E2E key recruiter ${randomUUID().slice(0, 8)}`;
    let createdId: string | undefined;
    let owner: OwnerApi | undefined;
    let unitId: string | undefined;

    try {
      // A unit of this scenario's own: other files archive theirs in the same organization.
      // Named to sort after the organization's own unit, so the owner's default unit never changes.
      owner = await OwnerApi.signIn(app.monitor.appOrigin, app.account);
      const unit = { id: "", name: `E2E key unit ${randomUUID().slice(0, 8)}` };
      unitId = await owner.createUnit(unit.name);
      unit.id = unitId;

      await app.open("/settings/api-keys");
      await page.getByTestId("api-keys-create-open").click();
      await expect(page.getByTestId("api-key-create-dialog")).toBeVisible();
      await page.getByTestId("field-name").fill(name);
      await choose(page, "field-role", "role-option-recruiter");
      await expect(page.getByTestId("field-role")).toHaveText(app.t("settings.roles.roleNames.recruiter"));
      await choose(page, "field-business-unit", `business-unit-option-${unit.id}`);
      await expect(page.getByTestId("field-business-unit")).toHaveText(unit.name);
      // Half a year ahead, as the field takes it (the browser runs in UTC).
      const expiresAt = new Date(Date.now() + 180 * 24 * 60 * 60 * 1000).toISOString().slice(0, 16);
      await page.getByTestId("field-expires-at").fill(expiresAt);

      const created = await submitCreate(app);
      createdId = created.api_key.id;
      expect(created.api_key.grant).toEqual({ role: "recruiter", business_unit_id: unit.id });
      expect(created.api_key.expires_at ?? null).not.toBeNull();

      const used = await meWithKey(app.monitor.apiBase, created.key);
      expect(used.status, "GET /v1/me with the unit key").toBe(200);
      expect(used.body.api_key).toMatchObject({ name, grant: { role: "recruiter", business_unit_id: unit.id } });

      await copyAndClose(app);
      await page.reload();
      await expect(page.getByTestId("api-keys-table")).toBeVisible();
      const row = rowNamed(page, name);
      await expect(row.getByTestId("api-key-row-grant")).toContainText(app.t("settings.roles.roleNames.recruiter"));
      await expect(row.getByTestId("api-key-row-grant")).toContainText(unit.name);
      await expect(row.getByTestId("api-key-row-expires")).not.toHaveText(app.t("settings.apiKeys.noExpiry"));
      await expect(row.getByTestId("api-key-row-status")).toHaveAttribute("data-status", "active");

      await revokeByUi(app, name);
      const after = await meWithKey(app.monitor.apiBase, created.key);
      expect(after.status, "GET /v1/me with the revoked unit key").toBe(401);
      expect(after.body.type).toBe("urn:talvoro:problem:unauthenticated");

      await app.expectGlobalCriteria("nav.settingsApiKeys", { apiRequests: apiUrls(app, createdId) });
      await screenshot(page, `api-keys-unit-revoked-${testInfo.project.name}.png`, (n) => testInfo.outputPath(n));
    } finally {
      if (createdId) {
        await api.revoke(createdId);
      }
      if (unitId) {
        await owner?.archiveUnit(unitId);
      }
      await owner?.dispose();
      await api.dispose();
    }
  });

  test("refuses dismissal while the create is pending and while the key is revealed, and reveals before the list refresh", async ({
    app,
    page,
  }, testInfo) => {
    const api = await KeysApi.signIn(app);
    const name = `E2E key dismissal ${randomUUID().slice(0, 8)}`;
    let createdId: string | undefined;
    const postGate = routeGate();
    const listGate = routeGate();
    const postHeld = routeGate();
    const listHeld = routeGate();
    let holdingPosts = false;
    let holdingLists = false;
    const listUrl = new URL("v1/api-keys", app.monitor.apiBase).toString();

    try {
      await app.open("/settings/api-keys");
      await expect(page.getByTestId("api-keys-table")).toBeVisible();
      await page.route("**/v1/api-keys", async (route) => {
        const method = route.request().method();
        if (method === "POST" && holdingPosts) {
          postHeld.release();
          await postGate.promise;
        } else if (method === "GET" && holdingLists) {
          listHeld.release();
          await listGate.promise;
        }
        await route.fallback();
      });

      await page.getByTestId("api-keys-create-open").click();
      await expect(page.getByTestId("api-key-create-dialog")).toBeVisible();
      await page.getByTestId("field-name").fill(name);
      holdingPosts = true;
      holdingLists = true;
      await page.getByTestId("api-key-create-submit").click();
      await postHeld.promise;
      await expect(page.getByTestId("api-key-create-submit")).toBeDisabled();
      await expect(page.getByTestId("api-key-create-cancel")).toBeDisabled();
      await expect(page.getByTestId("api-key-created")).toHaveCount(0);

      // Neither Escape nor an outside click dismisses the dialog while the create is in flight.
      await page.keyboard.press("Escape");
      await expect(page.getByTestId("api-key-create-dialog")).toBeVisible();
      await page.mouse.click(10, 10);
      await expect(page.getByTestId("api-key-create-dialog")).toBeVisible();
      await expect(page.getByTestId("api-key-created")).toHaveCount(0);
      await expect(page.getByTestId("api-key-create-cancel")).toBeDisabled();

      const answer = page.waitForResponse(
        (response) => response.url() === listUrl && response.request().method() === "POST",
      );
      postGate.release();
      const response = await answer;
      expect(response.status(), "create the key").toBe(201);
      const created = (await response.json()) as CreatedKeyBody;
      createdId = created.api_key.id;

      // The list refresh runs in the background: it is held here, and the reveal still appears.
      await listHeld.promise;
      await expect(page.getByTestId("api-key-created")).toBeVisible();
      await expect(page.getByRole("heading", { name: app.t("settings.apiKeys.created.title") })).toBeVisible();
      await screenshot(page, `api-keys-created-dismissal-${testInfo.project.name}.png`, (n) => testInfo.outputPath(n));

      // While the one-time key is visible, Escape and an outside click do not close the dialog.
      await page.keyboard.press("Escape");
      await expect(page.getByTestId("api-key-created")).toBeVisible();
      await page.mouse.click(10, 10);
      await expect(page.getByTestId("api-key-created")).toBeVisible();

      listGate.release();
      await page.getByTestId("api-key-created-done").click();
      await expect(page.getByTestId("api-key-created-value")).toHaveCount(0);
      await expect(rowNamed(page, name).getByTestId("api-key-row-prefix")).toHaveText(created.api_key.display_prefix);
      await app.expectGlobalCriteria("nav.settingsApiKeys", { apiRequests: apiUrls(app) });
    } finally {
      postGate.release();
      listGate.release();
      await page.unrouteAll({ behavior: "ignoreErrors" }).catch(() => undefined);
      if (createdId) {
        await api.revoke(createdId);
      }
      await api.dispose();
    }
  });

  for (const committed of [true, false]) {
    test(`releases the dismissal lock and shows a recoverable state when the create outlives its deadline (key ${committed ? "committed" : "not committed"} on the server)`, async ({
      app,
      page,
    }, testInfo) => {
      const api = await KeysApi.signIn(app);
      const name = `E2E key deadline ${committed ? "kept" : "lost"} ${randomUUID().slice(0, 8)}`;
      const postGate = routeGate();
      const postHeld = routeGate();
      let holdingPosts = false;

      try {
        await page.clock.install();
        await app.open("/settings/api-keys");
        await expect(page.getByTestId("api-keys-table")).toBeVisible();
        await page.route("**/v1/api-keys", async (route) => {
          if (route.request().method() === "POST" && holdingPosts) {
            // The server may commit the key; the answer is held past the client deadline.
            if (committed) {
              await route.fetch();
            }
            postHeld.release();
            await postGate.promise;
            await route.abort().catch(() => undefined);
            return;
          }
          await route.fallback();
        });

        await page.getByTestId("api-keys-create-open").click();
        await expect(page.getByTestId("api-key-create-dialog")).toBeVisible();
        await page.getByTestId("field-name").fill(name);
        const create = () => page.getByTestId("api-key-create-submit").click();
        await actOffline(page, create, page.getByTestId("api-key-form-error"), app.t("errors.notSent"));
        await expect(page.getByTestId("api-key-unknown-outcome")).toHaveCount(0);
        holdingPosts = true;
        await page.getByTestId("api-key-create-submit").click();
        await postHeld.promise;
        await expect(page.getByTestId("api-key-create-cancel")).toBeDisabled();
        await page.keyboard.press("Escape");
        await expect(page.getByTestId("api-key-create-dialog")).toBeVisible();

        // The deadline passes: the lock is released and the recovery state replaces the form.
        await page.clock.fastForward(CREATE_DEADLINE_MS + 1_000);
        await expect(page.getByTestId("api-key-unknown-outcome")).toBeVisible();
        await expect(page.getByTestId("api-key-created")).toHaveCount(0);
        await expect(page.getByTestId("api-key-create-dialog")).toHaveCSS("row-gap", "16px");
        await screenshot(page, `api-keys-unknown-outcome-${testInfo.project.name}.png`, (n) => testInfo.outputPath(n));

        const listed = (await api.list()).some((key) => key.name === name);
        expect(listed, "the key exists on the server exactly when it was committed").toBe(committed);

        await page.keyboard.press("Escape");
        await expect(page.getByTestId("api-key-create-dialog")).toBeHidden();
        if (committed) {
          await expect(rowNamed(page, name)).toBeVisible();
        } else {
          await expect(rowNamed(page, name)).toHaveCount(0);
        }
      } finally {
        postGate.release();
        await page.unrouteAll({ behavior: "ignoreErrors" }).catch(() => undefined);
        await api.revokeInCleanup();
        await api.dispose();
      }
    });
  }
  for (const refreshedBy of ["button", "close"] as const) {
    const lateTitle =
      refreshedBy === "button"
        ? "shows a key that commits after the first list refresh once the recovery state refreshes the list again"
        : "shows a key that commits after the first list refresh once the recovery state closes";
    test(lateTitle, async ({ app, page }, testInfo) => {
      const api = await KeysApi.signIn(app);
      const name = `E2E key late commit ${randomUUID().slice(0, 8)}`;
      const postHeld = routeGate();
      const commitGate = routeGate();
      const committed = routeGate();
      let holdingPosts = false;

      try {
        await page.clock.install();
        await app.open("/settings/api-keys");
        await expect(page.getByTestId("api-keys-table")).toBeVisible();
        await page.route("**/v1/api-keys", async (route) => {
          if (route.request().method() === "POST" && holdingPosts) {
            // The server commits only after the client deadline and the first list refresh.
            postHeld.release();
            await commitGate.promise;
            await route.fetch();
            committed.release();
            await route.abort().catch(() => undefined);
            return;
          }
          await route.fallback();
        });

        await page.getByTestId("api-keys-create-open").click();
        await page.getByTestId("field-name").fill(name);
        holdingPosts = true;
        await page.getByTestId("api-key-create-submit").click();
        await postHeld.promise;

        const firstRefresh = page.waitForResponse(
          (response) => response.url().endsWith("/v1/api-keys") && response.request().method() === "GET",
        );
        await page.clock.fastForward(CREATE_DEADLINE_MS + 1_000);
        await expect(page.getByTestId("api-key-unknown-outcome")).toBeVisible();
        await firstRefresh;
        await expect(rowNamed(page, name)).toHaveCount(0);

        // The create commits after that refresh.
        commitGate.release();
        await committed.promise;
        await expect(rowNamed(page, name)).toHaveCount(0);

        // The list GET that this click starts, awaited to its answer.
        const clickRefresh = async (testId: string) => {
          const listUrl = new URL("v1/api-keys", app.monitor.apiBase).toString();
          const started = page.waitForRequest((sent) => sent.url() === listUrl && sent.method() === "GET");
          await page.getByTestId(testId).click();
          expect((await (await started).response())?.status(), "the refreshed list").toBe(200);
        };
        if (refreshedBy === "button") {
          // The row appears while the dialog is still open, so closing did not bring it.
          await clickRefresh("api-key-unknown-refresh");
          await expect(rowNamed(page, name)).toBeVisible();
          await expect(page.getByTestId("api-key-unknown-refresh")).toBeEnabled();
          await screenshot(page, `api-keys-late-commit-${testInfo.project.name}.png`, (n) => testInfo.outputPath(n));
          await page.getByTestId("api-key-unknown-close").click();
        } else {
          await clickRefresh("api-key-unknown-close");
        }
        await expect(page.getByTestId("api-key-create-dialog")).toBeHidden();
        await expect(rowNamed(page, name)).toBeVisible();
        await expect(page.getByTestId("api-key-created")).toHaveCount(0);
      } finally {
        postHeld.release();
        commitGate.release();
        await page.unrouteAll({ behavior: "ignoreErrors" }).catch(() => undefined);
        await api.revokeInCleanup();
        await api.dispose();
      }
    });
  }
});
