/**
 * The MCP playground journey (MCP server and webhooks spec §9 S5, §10), against the real API: a
 * recruiter creates an MCP key, runs the job tools with their session, and sees a tool error as
 * Problem Details. Runs in every project: `en-US` and `pt-BR`, Light and Dark.
 *
 * The full key is shown once. Videos and screenshots are uploaded as evidence, so the page never
 * receives it: the create response's key is replaced by a placeholder.
 */
import type { Page } from "@playwright/test";

import { type AppDriver, expect, test } from "./support/app-test";
import { holdRequest } from "./support/held-request";
import { actOffline } from "./support/offline";
import { openJob } from "./support/pipeline-job";
import { MEMBER_PASSWORD, OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";

const REDACTED_KEY = "redacted-by-the-e2e-test";

async function redactCreatedKeys(page: Page): Promise<void> {
  await page.route("**/v1/me/mcp-keys", async (route) => {
    if (route.request().method() !== "POST") {
      await route.fallback();
      return;
    }
    const response = await route.fetch();
    if (response.status() !== 201) {
      await route.fulfill({ response });
      return;
    }
    await route.fulfill({ response, json: { ...(await response.json()), key: REDACTED_KEY } });
  });
}

/** The API URLs this journey makes the page call. */
function apiRequests(app: AppDriver): string[] {
  return app.monitor.apiRequests().filter((url) => /\/(v1\/me\/mcp-keys|mcp)(\/[0-9a-f-]{36})?$/.test(url));
}

async function runTool(app: AppDriver, confirm: boolean): Promise<void> {
  const { page } = app;
  await page.getByTestId("mcp-run").click();
  if (confirm) {
    const dialog = page.getByTestId("mcp-run-dialog");
    await expect(dialog).toContainText(
      app.t("settings.mcp.playground.confirm.title", { tool: "ats_create_job_draft" }),
    );
    await page.getByTestId("mcp-run-dialog-confirm").click();
    await expect(dialog).toHaveCount(0);
  }
}

test("a recruiter creates an MCP key and runs the job tools in the playground", async ({
  account,
  app,
  page,
}, testInfo) => {
  test.setTimeout(180_000);
  const origin = app.monitor.appOrigin;
  const owner = await OwnerApi.signIn(origin, account);
  try {
    const unit = await owner.createUnit(`MCP ${randomUUID().slice(0, 8)}`);
    const recruiter = await owner.createUser("mcp-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const manager = await owner.createUser("mcp-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    await openJob(app, unit, recruiter, manager);
    await signInAs(page, origin, recruiter);
    await redactCreatedKeys(page);
    await app.open("/settings/mcp-and-webhooks");

    await test.step("the key is shown once, then only its prefix", async () => {
      await expect(page.getByTestId("mcp-all-keys")).toHaveCount(0);
      await page.getByTestId("mcp-key-create-open").click();
      await page.getByTestId("mcp-key-name").fill("E2E client");
      await page.getByTestId("mcp-key-password").fill(`${MEMBER_PASSWORD}-wrong`);
      app.monitor.expectErrorResponse({ url: new URL("v1/me/mcp-keys", app.monitor.apiBase).toString(), status: 401 });
      await page.getByTestId("mcp-key-create-submit").click();
      await expect(page.getByTestId("field-mcp-key-password-error")).toHaveText(
        app.t("settings.mcp.keys.errors.wrongPassword"),
      );
      const createKey = () => page.getByTestId("mcp-key-create-submit").click();
      await page.getByTestId("mcp-key-password").fill(MEMBER_PASSWORD);
      await actOffline(page, createKey, page.getByTestId("mcp-key-form-error"), app.t("errors.notSent"));
      await page.getByTestId("mcp-key-password").fill(MEMBER_PASSWORD);
      await page.getByTestId("mcp-key-create-submit").click();
      await expect(page.getByTestId("mcp-key-created-value")).toHaveValue(REDACTED_KEY);
      await page.getByTestId("mcp-key-created-done").click();
      await expect(page.getByTestId("mcp-key-created-value")).toHaveCount(0);
      await expect(page.getByTestId("mcp-key-row-prefix")).toHaveText(/^tlv_/);
      await expect(page.getByTestId("mcp-connect-url")).toHaveText(`${origin}/mcp`);
    });

    await test.step("a read-only tool runs without confirmation", async () => {
      await page.getByTestId("mcp-tool-ats_list_open_jobs").click();
      await runTool(app, false);
      await expect(page.getByTestId("mcp-result")).toContainText("Pipeline test role");
      await expect(page.getByTestId("mcp-rpc-request")).toContainText("tools/call");
      await expect(page.getByTestId("mcp-rpc-response")).toContainText('"jsonrpc": "2.0"');
    });

    await test.step("a lost call stays unknown through a refusal and an offline attempt", async () => {
      const url = new URL("mcp", app.monitor.apiBase).toString();
      const error = page.getByTestId("mcp-run-error");
      app.monitor.expectFailedRequest(url);
      await page.route(url, (route) => route.abort("connectionreset"), { times: 1 });
      await runTool(app, false);
      await expect(error).toHaveText(app.t("settings.mcp.playground.runFailed"));
      app.monitor.expectErrorResponse({ url, status: 429 });
      await page.route(url, (route) => route.fulfill({ status: 429, json: { status: 429 } }), { times: 1 });
      await runTool(app, false);
      await expect(error).not.toHaveText(app.t("settings.mcp.playground.runFailed"));
      await actOffline(page, () => runTool(app, false), error, app.t("settings.mcp.playground.runFailed"));
    });

    const title = `Playground role ${randomUUID().slice(0, 8)}`;
    await test.step("a tool that changes data asks first", async () => {
      await page.getByTestId("mcp-tool-ats_create_job_draft").click();
      await page.getByTestId("mcp-arg-business_unit_id").click();
      await page.getByTestId(`mcp-arg-business_unit_id-${unit}`).click();
      await page.getByTestId("mcp-arg-title").fill(title);
      await runTool(app, true);
      await expect(page.getByTestId("mcp-result")).toContainText(title);
      await expect(page.getByTestId("mcp-tool-error")).toHaveCount(0);
    });

    await test.step("a draft without a title is a tool error with its Problem Details", async () => {
      await page.getByTestId("mcp-arg-title").fill("");
      await runTool(app, true);
      const error = page.getByTestId("mcp-tool-error");
      await expect(error).toContainText(app.t("settings.mcp.playground.problems.validation-failed"));
      await expect(error).toContainText("urn:talvoro:problem:validation-failed");
    });

    await test.step("a pending write survives a switch to another tool and is sent once", async () => {
      const held = await holdRequest(page, "**/mcp", (body) => body.includes("ats_create_job_draft"));
      const pendingTitle = `Held role ${randomUUID().slice(0, 8)}`;
      await page.getByTestId("mcp-arg-title").fill(pendingTitle);
      await runTool(app, true);
      await held.answered;
      await page.getByTestId("mcp-tool-ats_list_open_jobs").click();
      await expect(page.getByTestId("mcp-run")).toBeEnabled();
      await page.getByTestId("mcp-tool-ats_create_job_draft").click();
      await expect(page.getByTestId("mcp-run")).toBeDisabled();
      await expect(page.getByTestId("mcp-run")).toHaveText(app.t("settings.mcp.playground.running"));
      await held.release();
      await expect(page.getByTestId("mcp-result")).toContainText(pendingTitle);
      await expect(page.getByTestId("mcp-run")).toBeEnabled();
      expect(held.count()).toBe(1);
    });

    await test.step("a create request with no answer can be closed, and the list is read again", async () => {
      const held = await holdRequest(page, "**/v1/me/mcp-keys", (_body, method) => method === "POST", {
        key: REDACTED_KEY,
      });
      const rows = page.getByTestId("mcp-key-row");
      await expect(rows).toHaveCount(1);
      await page.getByTestId("mcp-key-create-open").click();
      await page.getByTestId("mcp-key-name").fill("Unanswered client");
      await page.getByTestId("mcp-key-password").fill(MEMBER_PASSWORD);
      await page.getByTestId("mcp-key-create-submit").click();
      // The server has made the key; its answer has not reached the page.
      await held.answered;
      await page.keyboard.press("Escape");
      await expect(page.getByTestId("mcp-key-create-dialog")).toBeVisible();
      await page.getByTestId("mcp-key-create-cancel").click();
      await expect(page.getByTestId("mcp-key-create-dialog")).toHaveCount(0);
      await expect(page.getByTestId("mcp-key-unknown-outcome")).toHaveText(
        app.t("settings.mcp.keys.errors.closedBeforeAnswer"),
      );
      await expect(rows).toHaveCount(2);
      // The late answer must not reopen anything.
      await held.release();
      await expect(page.getByTestId("mcp-key-created-value")).toHaveCount(0);
    });

    await test.step("a shown key survives Escape and an outside click", async () => {
      await page.getByTestId("mcp-key-create-open").click();
      await expect(page.getByTestId("mcp-key-unknown-outcome")).toHaveCount(0);
      await page.getByTestId("mcp-key-name").fill("Kept client");
      await page.getByTestId("mcp-key-password").fill(MEMBER_PASSWORD);
      await page.getByTestId("mcp-key-create-submit").click();
      await expect(page.getByTestId("mcp-key-created-value")).toHaveValue(REDACTED_KEY);
      await page.keyboard.press("Escape");
      await page.mouse.click(5, 5);
      await expect(page.getByTestId("mcp-key-created-value")).toHaveValue(REDACTED_KEY);
      await page.getByTestId("mcp-key-created-done").click();
    });

    await test.step("the page at each width", async () => {
      await app.expectGlobalCriteria("nav.settingsMcp", { apiRequests: apiRequests(app) });
      await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
      for (const width of [1440, 1024, 768, 390]) {
        await page.setViewportSize({ width, height: 900 });
        expect(
          await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth),
          `no horizontal overflow at ${width}`,
        ).toBe(true);
        await page.screenshot({ path: testInfo.outputPath(`mcp-${width}.png`), fullPage: true });
      }
      await page.setViewportSize({ width: 1440, height: 900 });
    });

    await test.step("the draft is in the jobs list", async () => {
      await page.getByTestId("nav-jobs").click();
      await expect(page.getByRole("main")).toContainText(title);
    });
  } finally {
    await owner.dispose();
  }
});
