/**
 * Edge cases of the MCP and webhook settings page, against the real API: offline creates, two
 * rotations at once, raw arguments the form cannot hold or that meet another variant, offline
 * webhook actions, an offline confirm, an account switch, and an MCP key refused for a missing password.
 *
 * Videos are uploaded as evidence, so the page never receives a key or a secret.
 */
import type { Page } from "@playwright/test";

import { type AppDriver, expect, test } from "./support/app-test";
import { holdRequest } from "./support/held-request";
import { actOffline } from "./support/offline";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";

const REDACTED = "redacted-by-the-e2e-test";
const KEYS = "**/v1/me/mcp-keys";
const ENDPOINTS = "**/v1/webhook-endpoints";

/** Replaces `member` of every successful POST answer. */
async function redact(page: Page, url: string | RegExp, member: "key" | "secret"): Promise<void> {
  await page.route(url, async (route) => {
    if (route.request().method() !== "POST") {
      await route.fallback();
      return;
    }
    const response = await route.fetch();
    if (!response.ok()) {
      await route.fulfill({ response });
      return;
    }
    await route.fulfill({ response, json: { ...(await response.json()), [member]: REDACTED } });
  });
}

/** The statuses the API answered to POSTs of `path`. */
function createdAnswers(page: Page, path: string): number[] {
  const statuses: number[] = [];
  page.on("response", (response) => {
    if (response.request().method() === "POST" && new URL(response.url()).pathname.endsWith(path)) {
      statuses.push(response.status());
    }
  });
  return statuses;
}

async function openAsNewAdmin(app: AppDriver, owner: OwnerApi) {
  const admin = await owner.createUser("mcp-follow-up", "admin");
  // The driver signs the run's account in first, so that `open` keeps the admin's session.
  await app.signIn();
  await signInAs(app.page, app.monitor.appOrigin, admin);
  await app.open("/settings/mcp-and-webhooks");
  return admin;
}

async function createEndpoint(page: Page, url: string): Promise<void> {
  await page.getByTestId("webhook-create-open").click();
  await page.getByTestId("webhook-url-input").fill(url);
  await page.getByTestId("webhook-submit").click();
  await page.getByTestId("webhook-secret-done").click();
}

async function deleteEndpoint(page: Page, url: string): Promise<void> {
  const endpoint = page.getByTestId("webhook-endpoint").filter({ hasText: url });
  await endpoint.getByTestId("webhook-delete").click();
  await page.getByTestId("webhook-delete-dialog-confirm").click();
  await expect(endpoint).toHaveCount(0);
}

test("a delete whose answer was lost stays reported after its row is gone", async ({
  account,
  app,
  page,
}, testInfo) => {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    await openAsNewAdmin(app, owner);
    await redact(page, ENDPOINTS, "secret");
    const url = `http://127.0.0.1:9/lost-delete-${randomUUID()}`;
    await createEndpoint(page, url);
    const endpoint = page.getByTestId("webhook-endpoint").filter({ hasText: url });
    // The API stores the delete; its answer never reaches the page.
    await page.route(/\/v1\/webhook-endpoints\/[0-9a-f-]{36}$/, async (route) => {
      if (route.request().method() !== "DELETE") return route.fallback();
      app.monitor.expectFailedRequest(route.request().url());
      await route.fetch();
      await route.abort();
    });
    await endpoint.getByTestId("webhook-delete").click();
    await page.getByTestId("webhook-delete-dialog-confirm").click();
    await expect(endpoint).toHaveCount(0);
    await expect(page.getByTestId("webhook-delete-unconfirmed")).toBeVisible();
    await page.screenshot({ path: testInfo.outputPath("webhook-delete-unconfirmed.png") });
    const dismiss = page.getByRole("button", { name: app.t("settings.webhooks.delete.dismiss") });
    await dismiss.press("Enter");
    await expect(page.getByTestId("webhook-delete-unconfirmed")).toHaveCount(0);
    await expect(page.getByTestId("webhook-create-open")).toBeFocused();
  } finally {
    await owner.dispose();
  }
});

test("a create submitted offline is not sent again after reconnect", async ({ account, app, page, context }) => {
  const origin = app.monitor.appOrigin;
  const owner = await OwnerApi.signIn(origin, account);
  try {
    const admin = await openAsNewAdmin(app, owner);
    await expect(page.getByTestId("webhook-create-open")).toBeVisible();
    const url = `http://127.0.0.1:9/offline-${randomUUID()}`;

    await test.step("an MCP key", async () => {
      const answers = createdAnswers(page, "/v1/me/mcp-keys");
      const fill = async () => {
        await page.getByTestId("mcp-key-create-open").click();
        await page.getByTestId("mcp-key-name").fill("Offline client");
        await page.getByTestId("mcp-key-password").fill(admin.password);
      };
      await fill();
      await context.setOffline(true);
      await page.getByTestId("mcp-key-create-submit").click();
      await expect(page.getByTestId("mcp-key-form-error")).toHaveText(app.t("errors.notSent"));
      await page.getByTestId("mcp-key-create-cancel").click();
      await expect(page.getByTestId("mcp-key-create-dialog")).toHaveCount(0);
      await redact(page, KEYS, "key");
      await fill();
      await context.setOffline(false);
      await page.getByTestId("mcp-key-create-submit").click();
      await expect(page.getByTestId("mcp-key-created-value")).toHaveValue(REDACTED);
      await page.getByTestId("mcp-key-created-done").click();
      await expect(page.getByTestId("mcp-keys-table").getByTestId("mcp-key-row")).toHaveCount(1);
      expect(answers).toEqual([201]);
    });

    await test.step("a webhook endpoint", async () => {
      const answers = createdAnswers(page, "/v1/webhook-endpoints");
      await page.getByTestId("webhook-create-open").click();
      await page.getByTestId("webhook-url-input").fill(url);
      await context.setOffline(true);
      await page.getByTestId("webhook-submit").click();
      await expect(page.getByTestId("webhook-form-error")).toHaveText(app.t("errors.notSent"));
      await page.getByTestId("webhook-cancel").click();
      await expect(page.getByTestId("webhook-dialog")).toHaveCount(0);
      await redact(page, ENDPOINTS, "secret");
      await page.getByTestId("webhook-create-open").click();
      await page.getByTestId("webhook-url-input").fill(url);
      await context.setOffline(false);
      await page.getByTestId("webhook-submit").click();
      await page.getByTestId("webhook-secret-done").click();
      await expect(page.getByTestId("webhook-endpoint").filter({ hasText: url })).toHaveCount(1);
      expect(answers).toEqual([201]);
      const endpoint = page.getByTestId("webhook-endpoint").filter({ hasText: url });
      const testSend = () => endpoint.getByTestId("webhook-test").click();
      await actOffline(page, testSend, page.getByTestId("webhook-action-error"), app.t("errors.notSent"));
      await endpoint.getByTestId("webhook-delete").click();
      const remove = () => page.getByTestId("webhook-delete-dialog-confirm").click();
      await actOffline(page, remove, page.getByTestId("webhook-delete-dialog-error"), app.t("errors.notSent"));
      await page.getByTestId("webhook-delete-dialog-cancel").click();
      await deleteEndpoint(page, url);
    });
  } finally {
    await owner.dispose();
  }
});

test("two rotations in flight keep both secrets, and an account switch drops the notice", async ({
  account,
  app,
  page,
}, testInfo) => {
  const origin = app.monitor.appOrigin;
  const owner = await OwnerApi.signIn(origin, account);
  try {
    await openAsNewAdmin(app, owner);
    await redact(page, /\/v1\/webhook-endpoints(\/[0-9a-f-]{36}\/rotate-secret)?$/, "secret");
    const first = `http://127.0.0.1:9/first-${randomUUID()}`;
    const second = `http://127.0.0.1:9/second-${randomUUID()}`;
    await createEndpoint(page, first);
    await createEndpoint(page, second);
    const rotate = async (url: string) => {
      await page.getByTestId("webhook-endpoint").filter({ hasText: url }).getByTestId("webhook-rotate").click();
      await page.getByTestId("webhook-rotate-dialog-confirm").click();
    };
    const secret = page.getByTestId("webhook-secret-value");
    const secretUrl = page.getByTestId("webhook-secret-url");

    await test.step("the second answer arrives before the first", async () => {
      const held = await holdRequest(page, /\/rotate-secret$/, (_body, method) => method === "POST", {
        secret: "redacted-first",
      });
      await rotate(first);
      await held.answered;
      await page.getByTestId("webhook-rotate-dialog-cancel").click();
      await rotate(second);
      await expect(secretUrl).toHaveText(second);
      await held.release();
      // The first secret waits behind the second.
      await expect(secretUrl).toHaveText(second);
      await expect(secret).toHaveValue(REDACTED);
      await page.screenshot({ path: testInfo.outputPath("rotated-secret.png") });
      await page.setViewportSize({ width: 390, height: 844 });
      await page.screenshot({ path: testInfo.outputPath("rotated-secret-390.png") });
      await page.setViewportSize({ width: 1440, height: 900 });
      // The second click of a double click lands on the next secret's Done.
      await page.getByTestId("webhook-secret-done").dblclick();
      await expect(secretUrl).toHaveText(first);
      await expect(secret).toHaveValue("redacted-first");
      await page.getByTestId("webhook-secret-done").click();
      await expect(secret).toHaveCount(0);
    });

    await deleteEndpoint(page, first);
    await deleteEndpoint(page, second);

    await test.step("another account does not read the closed-before-the-answer notice", async () => {
      const url = `http://127.0.0.1:9/abandoned-${randomUUID()}`;
      const held = await holdRequest(page, ENDPOINTS, (_body, method) => method === "POST", { secret: REDACTED });
      await page.getByTestId("webhook-create-open").click();
      await page.getByTestId("webhook-url-input").fill(url);
      await page.getByTestId("webhook-submit").click();
      await held.answered;
      await page.getByTestId("webhook-cancel").click();
      await expect(page.getByTestId("webhook-unknown-outcome")).toBeVisible();
      await held.release();
      await deleteEndpoint(page, url);
      const next = await owner.createUser("mcp-next-account", "admin");
      await signInAs(page, origin, next);
      // The window-focus refetch of the session is how this tab learns of the change.
      await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange", { bubbles: true })));
      await expect(page.getByTestId("webhook-unknown-outcome")).toHaveCount(0);
      await expect(page.getByTestId("webhooks")).toBeVisible();
    });
  } finally {
    await owner.dispose();
  }
});

test("raw arguments the form cannot hold keep the editor open, and a password-less account is told why", async ({
  account,
  app,
  page,
}, testInfo) => {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    await openAsNewAdmin(app, owner);

    await test.step("an unknown member is named, not dropped", async () => {
      await page.getByTestId("mcp-tool-ats_list_open_jobs").click();
      await page.getByTestId("mcp-raw-toggle").click();
      const editor = page.getByTestId("mcp-raw").and(page.locator("textarea"));
      await editor.fill('{"unknown_member": 1}');
      await page.getByTestId("mcp-raw-toggle").click();
      await expect(page.getByTestId("mcp-raw-unheld")).toContainText("unknown_member");
      await expect(editor).toHaveValue('{"unknown_member": 1}');
      await page.getByTestId("mcp-playground").screenshot({ path: testInfo.outputPath("raw-unheld.png") });
      await page.setViewportSize({ width: 390, height: 844 });
      await page.getByTestId("mcp-playground").screenshot({ path: testInfo.outputPath("raw-unheld-390.png") });
      await page.setViewportSize({ width: 1440, height: 900 });
      await editor.fill("{}");
      await expect(page.getByTestId("mcp-raw-unheld")).toHaveCount(0);
      await page.getByTestId("mcp-raw-toggle").click();
      await expect(page.getByTestId("mcp-tool-form")).toBeVisible();
    });

    await test.step("password-required", async () => {
      // The seeded accounts all have a password, so the API's refusal is stood in for.
      await page.route(KEYS, async (route) => {
        if (route.request().method() !== "POST") {
          await route.fallback();
          return;
        }
        await route.fulfill({
          status: 403,
          contentType: "application/problem+json",
          json: { type: "urn:talvoro:problem:forbidden", title: "Forbidden", status: 403, code: "password-required" },
        });
      });
      app.monitor.expectErrorResponse({ url: new URL("v1/me/mcp-keys", app.monitor.apiBase).toString(), status: 403 });
      await page.getByTestId("mcp-key-create-open").click();
      await page.getByTestId("mcp-key-name").fill("No password");
      await page.getByTestId("mcp-key-password").fill("not-checked");
      await page.getByTestId("mcp-key-create-submit").click();
      await expect(page.getByTestId("mcp-key-form-error")).toHaveText(
        app.t("settings.mcp.keys.errors.passwordRequired"),
      );
    });
  } finally {
    await owner.dispose();
  }
});

/** A tool with two shapes by `gate`: no tool of the server has one yet. */
const GATED_TOOL = {
  name: "ats_e2e_gated",
  description: "Two shapes of arguments.",
  annotations: { readOnlyHint: true },
  inputSchema: {
    type: "object",
    oneOf: ["offer", "stage"].map((gate) => ({
      type: "object",
      properties: { gate: { const: gate }, [`${gate}_note`]: { type: "string" } },
    })),
  },
};

test("a variant change keeps the raw arguments", async ({ app, page }) => {
  await page.route("**/mcp", async (route) => {
    const body = route.request().postDataJSON() as { id: number; method: string };
    if (body.method !== "tools/list") {
      await route.fallback();
      return;
    }
    await route.fulfill({ json: { jsonrpc: "2.0", id: body.id, result: { tools: [GATED_TOOL] } } });
  });
  await app.open("/settings/mcp-and-webhooks");
  const editor = page.getByTestId("mcp-raw").and(page.locator("textarea"));
  const variant = page.getByTestId("mcp-variant").and(page.getByRole("combobox"));
  const choose = async (gate: string) => {
    await variant.click();
    await page.getByRole("option", { name: gate }).click();
  };
  // A tool the page has no translation of shows the server's text.
  await expect(page.getByTestId(`mcp-tool-${GATED_TOOL.name}`)).toContainText(GATED_TOOL.description);
  await page.getByTestId("mcp-raw-toggle").click();

  await test.step("the gate changes and every other member stays", async () => {
    await editor.fill('{"gate": "offer", "offer_note": "kept", "unknown_member": 1}');
    await choose("stage");
    await expect(variant).toHaveText("stage");
    expect(JSON.parse(await editor.inputValue())).toEqual({ gate: "stage", offer_note: "kept", unknown_member: 1 });
  });

  await test.step("text that is not JSON keeps its variant", async () => {
    await editor.fill('{"stage_note": "half');
    await choose("offer");
    await expect(variant).toHaveText("stage");
    await expect(editor).toHaveValue('{"stage_note": "half');
  });
});

test("an action confirmed while offline fails at once and is not sent later", async ({
  account,
  app,
  page,
  context,
}, testInfo) => {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    await openAsNewAdmin(app, owner);
    await redact(page, /\/v1\/webhook-endpoints(\/[0-9a-f-]{36}\/rotate-secret)?$/, "secret");
    const url = `http://127.0.0.1:9/offline-rotate-${randomUUID()}`;
    await createEndpoint(page, url);
    const rotations: string[] = [];
    page.on("request", (request) => {
      if (request.url().endsWith("/rotate-secret")) {
        rotations.push(request.url());
      }
    });
    const endpoint = page.getByTestId("webhook-endpoint").filter({ hasText: url });

    await test.step("a key rotation", async () => {
      await endpoint.getByTestId("webhook-rotate").click();
      // The redacting route sends from the test runner, which is never offline.
      await page.unrouteAll();
      await context.setOffline(true);
      await page.getByTestId("webhook-rotate-dialog-confirm").click();
      await expect(page.getByTestId("webhook-rotate-dialog-error")).toHaveText(app.t("errors.notSent"));
      await page.getByTestId("webhook-rotate-dialog").screenshot({ path: testInfo.outputPath("offline-rotate.png") });
      await page.getByTestId("webhook-rotate-dialog-cancel").click();
      await redact(page, /\/rotate-secret$/, "secret");
      await context.setOffline(false);
      // A later write is answered, so a paused rotation would have been sent by now.
      await deleteEndpoint(page, url);
      expect(rotations).toHaveLength(0);
    });

    await test.step("a playground call that writes", async () => {
      await page.getByTestId("mcp-tool-ats_create_job_draft").click();
      await page.getByTestId("mcp-run").click();
      await context.setOffline(true);
      await page.getByTestId("mcp-run-dialog-confirm").click();
      await expect(page.getByTestId("mcp-run-dialog-error")).toHaveText(app.t("errors.notSent"));
      await context.setOffline(false);
    });
  } finally {
    await owner.dispose();
  }
});

test("a webhook action started offline shows its error and is not sent later", async ({
  account,
  app,
  page,
  context,
}, testInfo) => {
  // Accepts every delivery, so that the log offers to send one again.
  const receiver = createServer((request, response) => {
    request.resume();
    request.on("end", () => response.writeHead(200).end());
  });
  await new Promise<void>((resolve) => receiver.listen(0, "127.0.0.1", resolve));
  const url = `http://127.0.0.1:${(receiver.address() as AddressInfo).port}/offline-${randomUUID()}`;
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    await openAsNewAdmin(app, owner);
    await redact(page, ENDPOINTS, "secret");
    const created = page.waitForResponse(
      (response) => response.request().method() === "POST" && response.url().endsWith("/v1/webhook-endpoints"),
    );
    await createEndpoint(page, url);
    const stored = (await (await created).json()) as { id: string };
    const endpoint = page.getByTestId("webhook-endpoint").filter({ hasText: url });

    /** Starts `act` offline, then again after the reconnect. Only the second one may reach the API. */
    const failsOffline = async (method: string, path: string, errorTestId: string, act: () => Promise<void>) => {
      const address = new URL(path, app.monitor.apiBase).toString();
      let sent = 0;
      let answered = 0;
      page.on("request", (request) => {
        if (request.method() === method && request.url() === address) sent += 1;
      });
      page.on("response", (response) => {
        if (response.request().method() === method && response.url() === address) answered += 1;
      });
      await context.setOffline(true);
      await act();
      const error = endpoint.getByTestId(errorTestId);
      await expect(error).toHaveText(app.t("errors.notSent"));
      await error.screenshot({ path: testInfo.outputPath(`${errorTestId}-${method}.png`) });
      await context.setOffline(false);
      const answer = page.waitForResponse(
        (response) => response.request().method() === method && response.url() === address,
      );
      await act();
      expect((await answer).ok()).toBe(true);
      await expect(error).toHaveCount(0);
      // Only the new attempt: the offline one sent nothing, and nothing followed on reconnect.
      expect({ sent, answered }).toEqual({ sent: 1, answered: 1 });
    };

    await test.step("switching the endpoint off", async () => {
      const toggle = endpoint.getByTestId("webhook-enabled");
      await failsOffline("PATCH", `v1/webhook-endpoints/${stored.id}`, "webhook-action-error", () => toggle.click());
      await expect(toggle).not.toBeChecked();
      await toggle.click();
      await expect(toggle).toBeChecked();
    });

    await test.step("sending a test", async () => {
      await failsOffline("POST", `v1/webhook-endpoints/${stored.id}/test`, "webhook-action-error", () =>
        endpoint.getByTestId("webhook-test").click(),
      );
    });

    await test.step("sending a delivery again", async () => {
      // Tests that run beside this one publish events to the same endpoint: take the test delivery.
      const delivery = endpoint.getByTestId("webhook-delivery").filter({ hasText: "webhook.test" });
      await expect(async () => {
        await endpoint.getByTestId("webhook-log-refresh").click();
        await expect(delivery.getByTestId("webhook-redeliver")).toBeVisible({ timeout: 1_000 });
      }).toPass();
      const listing = page.waitForResponse((response) => response.url().includes(`/${stored.id}/deliveries`));
      await endpoint.getByTestId("webhook-log-refresh").click();
      const { items } = (await (await listing).json()) as { items: { id: string; event: { type: string } }[] };
      const tests = items.filter((item) => item.event.type === "webhook.test");
      expect(tests).toHaveLength(1);
      await failsOffline(
        "POST",
        `v1/webhook-endpoints/${stored.id}/deliveries/${tests[0]?.id}/redeliver`,
        "webhook-redeliver-error",
        () => delivery.getByTestId("webhook-redeliver").click(),
      );
    });

    await deleteEndpoint(page, url);
  } finally {
    await owner.dispose();
    receiver.closeAllConnections();
    receiver.close();
  }
});
