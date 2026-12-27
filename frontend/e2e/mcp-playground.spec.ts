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
  return app.monitor
    .apiRequests()
    .filter((url) => /\/(v1\/me\/mcp-keys|v1\/me\/gate-proposals|mcp)(\/[0-9a-f-]{36})?$/.test(url));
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
      const docs = "settings.mcp.playground.toolDocs.ats_list_open_jobs";
      await expect(page.getByTestId("mcp-tool-ats_list_open_jobs")).toContainText(app.t(`${docs}.description`));
      await expect(page.getByTestId("mcp-arg-limit").and(page.locator("input"))).toHaveAccessibleDescription(
        app.t(`${docs}.args.limit`),
      );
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

test("a proposed job approval waits for the person, who confirms or cancels it", async ({
  account,
  app,
  page,
}, testInfo) => {
  test.setTimeout(180_000);
  const origin = app.monitor.appOrigin;
  const owner = await OwnerApi.signIn(origin, account);
  try {
    const unit = await owner.createUnit(`MCP gate ${randomUUID().slice(0, 8)}`);
    const member = (name: string, role: "recruiter" | "hiring_manager") =>
      owner.createUser(name, "member", [{ business_unit_id: unit, role }]);
    const recruiter = await member("gate-recruiter", "recruiter");
    const manager = await member("gate-manager", "hiring_manager");
    const headers = { Origin: origin };
    const jobs = new URL(`v1/business-units/${unit}/jobs`, app.monitor.apiBase).toString();

    await signInAs(page, origin, recruiter);
    app.signedIn();
    const submit = async (title: string) => {
      const created = await page.request.post(jobs, {
        headers,
        data: {
          title,
          contract_type: "clt",
          location_city: "Campinas",
          location_subdivision_code: "BR-SP",
          description: "Build reliable software for the recruiting team.",
          requirements_json: { criteria: [{ name: "Software development", weight: 100 }] },
        },
      });
      expect(created.status()).toBe(201);
      const url = `${jobs}/${(await created.json()).id}`;
      const submitted = await page.request.post(`${url}/submit`, { headers });
      expect(submitted.status()).toBe(200);
      const job = await submitted.json();
      return { title, url, id: job.id as string, approvalId: job.pending_approval.id as string };
    };
    const confirmed = await submit(`Confirmed role ${randomUUID().slice(0, 8)}`);
    const cancelled = await submit(`Cancelled role ${randomUUID().slice(0, 8)}`);
    const withdrawn = await submit(`Withdrawn role ${randomUUID().slice(0, 8)}`);

    await signInAs(page, origin, manager);
    await app.open("/settings/mcp-and-webhooks");
    const section = page.getByTestId("mcp-decisions");
    const rows = section.getByTestId("mcp-decision-row");
    const row = (title: string) => rows.filter({ hasText: title });
    const status = async (url: string) => (await (await page.request.get(url)).json()).status as string;
    const comment = "<b>Plain text</b> from an agent";

    await test.step("nothing waits at first", async () => {
      await expect(page.getByTestId("mcp-decisions-empty")).toHaveText(app.t("settings.mcp.decisions.empty"));
      // The live region is there before anything is announced in it.
      await expect(page.getByTestId("mcp-decision-notices")).toHaveAttribute("aria-live", "polite");
    });

    await test.step("a playground call proposes and decides nothing", async () => {
      await page.getByTestId("mcp-tool-ats_submit_human_gate_decision").click();
      await page.getByTestId("mcp-raw-toggle").click();
      for (const job of [confirmed, cancelled, withdrawn]) {
        await page.getByTestId("mcp-raw").fill(
          JSON.stringify({
            business_unit_id: unit,
            gate: "job_approval",
            job_id: job.id,
            approval_id: job.approvalId,
            decision: "approve",
            comment,
          }),
        );
        await page.getByTestId("mcp-run").click();
        await page.getByTestId("mcp-run-dialog-confirm").click();
        await expect(row(job.title)).toBeVisible();
      }
      await expect(page.getByTestId("mcp-result")).toContainText("pending_confirmation");
      await expect(row(confirmed.title)).toContainText(app.t("settings.mcp.decisions.playground"));
      await expect(row(confirmed.title).getByTestId("mcp-decision-comment")).toHaveText(comment);
      expect(await status(confirmed.url)).toBe("pending_approval");
      await section.screenshot({ path: testInfo.outputPath("decisions.png") });
      for (const width of [1024, 768, 390]) {
        await page.setViewportSize({ width, height: 900 });
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
        await section.screenshot({ path: testInfo.outputPath(`decisions-${width}.png`) });
      }
      await page.setViewportSize({ width: 1440, height: 900 });
    });

    await test.step("cancel removes the proposal and leaves the job pending", async () => {
      const cancel = () => row(cancelled.title).getByTestId("mcp-decision-cancel").click();
      const notice = page.getByTestId("mcp-decision-notice");
      await actOffline(page, cancel, notice, app.t("errors.notSent"));
      await cancel();
      await expect(rows).toHaveCount(2);
      await expect(notice).toHaveText(app.t("settings.mcp.decisions.noLongerWaiting", { name: cancelled.title }));
      // The list is newest first, so the row that took its place is the one before it.
      await expect(row(confirmed.title)).toBeFocused();
      await notice.getByRole("button").click();
      expect(await status(cancelled.url)).toBe("pending_approval");
    });

    await test.step("a confirmation with no answer is not confirmed", async () => {
      const url = `**/v1/me/gate-proposals/*/confirm`;
      const id = await row(confirmed.title).getAttribute("data-proposal");
      app.monitor.expectFailedRequest(new URL(`v1/me/gate-proposals/${id}/confirm`, app.monitor.apiBase).toString());
      await page.route(url, (route) => route.abort("connectionreset"), { times: 1 });
      await row(confirmed.title).getByTestId("mcp-decision-confirm").click();
      await page.getByTestId("mcp-decision-dialog-confirm").click();
      await expect(page.getByTestId("mcp-decision-notice")).toHaveText(
        app.t("settings.mcp.decisions.unconfirmed", { name: confirmed.title }),
      );
      await expect(rows).toHaveCount(2);
    });

    await test.step("a job that is not ready says what is missing", async () => {
      const id = await row(confirmed.title).getAttribute("data-proposal");
      const url = new URL(`v1/me/gate-proposals/${id}/confirm`, app.monitor.apiBase).toString();
      app.monitor.expectErrorResponse({ url, status: 422 });
      await page.route(
        url,
        (route) =>
          route.fulfill({
            status: 422,
            contentType: "application/problem+json",
            json: {
              type: "urn:talvoro:problem:job-not-ready",
              title: "Job Not Ready",
              status: 422,
              errors: [{ pointer: "/description", code: "required", message: "is required" }],
            },
          }),
        { times: 1 },
      );
      await row(confirmed.title).getByTestId("mcp-decision-confirm").click();
      await page.getByTestId("mcp-decision-dialog-confirm").click();
      const notReady = page.getByTestId("mcp-decision-dialog").getByTestId("job-not-ready");
      await expect(notReady).toContainText(app.t("settings.mcp.decisions.notReady"));
      await expect(notReady.getByRole("listitem")).toContainText(app.t("jobs.editor.fields.description"));
      await expect(page.getByTestId("mcp-decision-dialog-error")).toHaveCount(0);
      await page.screenshot({ path: testInfo.outputPath("decision-not-ready.png"), animations: "disabled" });
      // On a very short screen the dialog scrolls, and both answers stay reachable.
      await page.setViewportSize({ width: 390, height: 320 });
      for (const button of ["mcp-decision-dialog-confirm", "mcp-decision-dialog-cancel"]) {
        await page.getByTestId(button).scrollIntoViewIfNeeded();
        await expect(page.getByTestId(button)).toBeInViewport({ ratio: 1 });
      }
      await page.screenshot({ path: testInfo.outputPath("decision-not-ready-short.png"), animations: "disabled" });
      await page.getByTestId("mcp-decision-dialog-cancel").click();
      await page.setViewportSize({ width: 1440, height: 900 });
    });

    await test.step("a job that cannot be read cannot be confirmed until a retry reads it", async () => {
      app.monitor.expectErrorResponse({ url: confirmed.url, status: 422 });
      await page.route(confirmed.url, (route) => route.fulfill({ status: 422, json: { status: 422 } }), { times: 1 });
      // The row holds the job already: the dialog reads it again.
      await row(confirmed.title).getByTestId("mcp-decision-confirm").click();
      const dialog = page.getByTestId("mcp-decision-dialog");
      const failed = dialog.getByTestId("mcp-decision-dialog-job-error");
      await expect(failed).toContainText(app.t("settings.mcp.decisions.jobFailed"));
      await expect(dialog.getByTestId("mcp-decision-dialog-confirm")).toBeDisabled();
      // Nothing names the job by a title this dialog has not read.
      await expect(dialog.getByTestId("mcp-decision-dialog-job-title")).toHaveCount(0);
      await expect(dialog).not.toContainText(confirmed.title);
      await failed.getByRole("button", { name: app.t("settings.mcp.retry") }).click();
      await expect(dialog.getByTestId("job-details-description-text")).toBeVisible();
      await expect(dialog.getByTestId("mcp-decision-dialog-confirm")).toBeEnabled();
      await dialog.getByTestId("mcp-decision-dialog-cancel").click();
      await expect(dialog).toHaveCount(0);
    });

    await test.step("the dialog names the job as its own read returns it", async () => {
      const renamed = `Renamed role ${randomUUID().slice(0, 8)}`;
      await page.route(
        confirmed.url,
        async (route) => {
          const response = await route.fetch();
          await route.fulfill({ response, json: { ...(await response.json()), title: renamed } });
        },
        { times: 1 },
      );
      const dialog = page.getByTestId("mcp-decision-dialog");
      const heading = dialog.getByTestId("mcp-decision-dialog-job-title");
      await row(confirmed.title).getByTestId("mcp-decision-confirm").click();
      await expect(heading).toHaveText(renamed);
      await expect(dialog).not.toContainText(confirmed.title);
      await expect(dialog.getByTestId("mcp-decision-dialog-body")).toHaveAccessibleName(
        app.t("settings.mcp.decisions.jobContent"),
      );
      await dialog.getByTestId("mcp-decision-dialog-cancel").click();
      await expect(dialog).toHaveCount(0);
      // Open it once more, so the page holds the real title again.
      await row(renamed).getByTestId("mcp-decision-confirm").click();
      await expect(heading).toHaveText(confirmed.title);
      await dialog.getByTestId("mcp-decision-dialog-cancel").click();
      await expect(dialog).toHaveCount(0);
    });

    await test.step("confirm asks first, then approves the job", async () => {
      await row(confirmed.title).getByTestId("mcp-decision-confirm").focus();
      await page.keyboard.press("Enter");
      const dialog = page.getByTestId("mcp-decision-dialog");
      await expect(dialog).toContainText(app.t("settings.mcp.decisions.dialog.approve.jobTitle"));
      await expect(dialog).toContainText(app.t("settings.mcp.decisions.dialog.approve.jobDescription"));
      await expect(dialog.getByTestId("mcp-decision-dialog-job-title")).toHaveText(confirmed.title);
      // The person reads the job's content, not only its title, before confirming.
      const content = dialog.getByTestId("mcp-decision-dialog-body");
      await expect(content.getByTestId("job-details-description-text")).toHaveText(
        "Build reliable software for the recruiting team.",
      );
      await expect(content.getByTestId("job-details-criterion-0-name")).toHaveText("Software development");
      await expect(content.getByTestId("job-details-salary")).toBeVisible();
      await expect(content.getByTestId("mcp-decision-dialog-comment")).toHaveText(comment);
      // The title comes first, so a long comment cannot push it out of view.
      await expect(
        content.getByTestId("mcp-decision-dialog-job-title").locator("~ *").getByTestId("mcp-decision-dialog-comment"),
      ).toHaveCount(1);
      await page.screenshot({ path: testInfo.outputPath("decision-dialog.png"), animations: "disabled" });
      for (const width of [1024, 768, 390]) {
        await page.setViewportSize({ width, height: 900 });
        await expect(page.getByTestId("mcp-decision-dialog-confirm")).toBeInViewport();
        await page.screenshot({ path: testInfo.outputPath(`decision-dialog-${width}.png`), animations: "disabled" });
      }
      await page.setViewportSize({ width: 1440, height: 900 });
      await page.getByTestId("mcp-decision-dialog-confirm").click();
      await expect(dialog).toHaveCount(0);
      await expect(
        page.getByText(app.t("settings.mcp.decisions.done.approve", { name: confirmed.title })),
      ).toBeVisible();
      await expect(rows).toHaveCount(1);
      await expect(row(withdrawn.title)).toBeFocused();
      expect(await status(confirmed.url)).toBe("open");
    });

    await test.step("the row links to the job's page", async () => {
      await row(withdrawn.title).getByTestId("mcp-decision-job-link").click();
      await expect(page.getByTestId("job-heading")).toHaveText(withdrawn.title);
      await app.open("/settings/mcp-and-webhooks");
      await expect(row(withdrawn.title)).toBeVisible();
    });

    await test.step("a stale proposal says so after it leaves the list", async () => {
      const id = await row(withdrawn.title).getAttribute("data-proposal");
      await signInAs(page, origin, recruiter);
      const result = await page.request.post(`${withdrawn.url}/withdraw`, {
        headers,
        data: { approval_id: withdrawn.approvalId },
      });
      expect(result.status()).toBe(200);
      await signInAs(page, origin, manager);
      app.monitor.expectErrorResponse({
        url: new URL(`v1/me/gate-proposals/${id}/confirm`, app.monitor.apiBase).toString(),
        status: 409,
      });
      await row(withdrawn.title).getByTestId("mcp-decision-confirm").click();
      await page.getByTestId("mcp-decision-dialog-confirm").click();
      await expect(rows).toHaveCount(0);
      await expect(
        page.getByTestId("mcp-decision-notice").filter({
          hasText: app.t("settings.mcp.decisions.refusals.stale", {
            proposal: app.t("settings.mcp.decisions.proposal.approve", { name: withdrawn.title }),
          }),
        }),
      ).toBeVisible();
      await section.screenshot({ path: testInfo.outputPath("decisions-stale.png") });
    });

    // Expiry, a second page and a failed read cannot be made on demand against the real API. The
    // page's clock is the test's to move, and the server drops a row only when the test says so.
    const listed = /\/v1\/me\/gate-proposals(\?.*)?$/;
    const proposal = (expiresAt: number) => ({
      id: randomUUID(),
      gate: "job_approval",
      subject_id: confirmed.id,
      business_unit_id: unit,
      decision: "reject",
      comment: null,
      via_key_prefix: "tlv_abc123",
      expires_at: new Date(expiresAt).toISOString(),
      status: "pending",
    });
    const left = app.t("settings.mcp.decisions.left", {
      proposal: app.t("settings.mcp.decisions.proposal.reject", { name: confirmed.title }),
    });
    const expiredText = app.t("settings.mcp.decisions.refusals.expired", {
      proposal: app.t("settings.mcp.decisions.proposal.reject", { name: confirmed.title }),
    });
    const notices = page.getByTestId("mcp-decision-notice");
    const asksExpired = (url: string) => new URL(url).searchParams.get("status") === "expired";
    await page.clock.install();

    await test.step("a second page is offered, and an expiry on screen stays said", async () => {
      const expiring = proposal(Date.now() + 600_000);
      const later = proposal(Date.now() + 3_600_000);
      let expired = false;
      const readsAfterExpiry: (string | undefined)[] = [];
      const expiredReads: (string | undefined)[] = [];
      await page.route(listed, async (route) => {
        if (asksExpired(route.request().url())) {
          expiredReads.push(route.request().headers()["x-talvoro-background"]);
          return route.fulfill({ json: { items: [expiring], next_cursor: null } });
        }
        const second = route.request().url().includes("cursor=next");
        if (expired && !second) readsAfterExpiry.push(route.request().headers()["x-talvoro-background"]);
        await route.fulfill({
          json: second
            ? { items: [later], next_cursor: null }
            : { items: expired ? [] : [expiring], next_cursor: "next" },
        });
      });
      await page.reload();
      await page.getByTestId("mcp-decisions-more").click();
      await expect(rows).toHaveCount(2);
      await expect(rows.first().getByTestId("mcp-decision-key")).toHaveText("tlv_abc123");
      expired = true;
      await page.clock.fastForward(601_000);
      await expect(notices).toHaveText(expiredText);
      await expect(rows).toHaveCount(1);
      // Nobody asked for these reads, so they do not extend the session.
      expect(readsAfterExpiry).toEqual(["1"]);
      expect(expiredReads).toEqual(["1"]);
    });

    await test.step("a clock ahead of the server does not keep an expired row", async () => {
      await page.unrouteAll({ behavior: "wait" });
      // Expired for this page from the start, and still pending for the server.
      const ahead = proposal(Date.now() - 3_600_000);
      let expired = false;
      const reads: (string | undefined)[] = [];
      await page.route(listed, async (route) => {
        const why = asksExpired(route.request().url());
        if (!why) reads.push(route.request().headers()["x-talvoro-background"]);
        await route.fulfill({ json: { items: expired || why ? [] : [ahead], next_cursor: null } });
      });
      await page.reload();
      await expect(rows).toHaveCount(1);
      const before = reads.length;
      expired = true;
      await page.clock.fastForward(61_000);
      await expect(rows).toHaveCount(0);
      await expect(notices).toHaveText(left);
      expect(reads.slice(before)).toEqual(["1"]);
    });

    await test.step("a row that another answer removes is said, whatever this clock says", async () => {
      await page.unrouteAll({ behavior: "wait" });
      // Not expired for this page: its clock is behind the server's.
      const gone = proposal(Date.now() + 86_400_000);
      const mine = proposal(Date.now() + 86_400_000);
      let items = [mine, gone];
      await page.route(listed, (route) => route.fulfill({ json: { items, next_cursor: null } }));
      await page.route(`**/v1/me/gate-proposals/${mine.id}`, async (route) => {
        items = [];
        await route.fulfill({ status: 204 });
      });
      await page.reload();
      await rows.first().getByTestId("mcp-decision-cancel").click();
      await expect(rows).toHaveCount(0);
      await expect(notices.filter({ hasText: left })).toHaveCount(1);
      await expect(section).toBeFocused();
    });

    await test.step("an expiry after a lost confirmation does not say that nothing was decided", async () => {
      await page.unrouteAll({ behavior: "wait" });
      // By the page's clock, which the steps above moved ahead: a proposal that already looks
      // expired there is read again every few seconds, and such a read can cancel another one.
      const expiresAt = (await page.evaluate(() => Date.now())) + 600_000;
      const lost = { ...proposal(expiresAt), decision: "approve", via_key_prefix: null };
      // Expires in the same answer: its notice shows that the page has dealt with both.
      const other = proposal(expiresAt);
      const rereadComment = "Read again after the confirmation";
      let confirmLost = false;
      let expired = false;
      await page.route(listed, (route) => {
        const pending = { ...lost, comment: confirmLost ? rereadComment : null };
        const items = asksExpired(route.request().url()) || !expired ? [pending, other] : [];
        return route.fulfill({ json: { items, next_cursor: null } });
      });
      const url = new URL(`v1/me/gate-proposals/${lost.id}/confirm`, app.monitor.apiBase).toString();
      app.monitor.expectFailedRequest(url);
      await page.route(
        url,
        (route) => {
          confirmLost = true;
          return route.abort("connectionreset");
        },
        { times: 1 },
      );
      await page.reload();
      const lostRow = page.locator(`[data-testid="mcp-decision-row"][data-proposal="${lost.id}"]`);
      await lostRow.getByTestId("mcp-decision-confirm").click();
      await page.getByTestId("mcp-decision-dialog-confirm").click();
      // The list was read again, and the row stayed.
      await expect(lostRow.getByTestId("mcp-decision-comment")).toHaveText(rereadComment);
      await expect(page.getByTestId("mcp-decision-dialog")).toHaveCount(0);
      const unconfirmed = app.t("settings.mcp.decisions.unconfirmed", { name: confirmed.title });
      await expect(notices).toHaveText(unconfirmed);
      // The person is no longer on the row when it leaves, much later.
      await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
      expired = true;
      await page.clock.fastForward(601_000);
      await expect(rows).toHaveCount(0);
      await expect(page.getByTestId("mcp-decisions-empty")).toBeVisible();
      await expect(notices).toHaveText([unconfirmed, expiredText]);
      await expect(section).not.toBeFocused();
    });

    await test.step("a failed read after an answer does not lose the focus that follows the row", async () => {
      await page.unrouteAll({ behavior: "wait" });
      const mine = proposal((await page.evaluate(() => Date.now())) + 86_400_000);
      const other = proposal((await page.evaluate(() => Date.now())) + 86_400_000);
      let removed = false;
      let failures = 1;
      await page.route(listed, (route) => {
        if (removed && failures > 0) {
          failures -= 1;
          return route.fulfill({ status: 422, json: { status: 422 } });
        }
        return route.fulfill({ json: { items: removed ? [other] : [mine, other], next_cursor: null } });
      });
      await page.route(`**/v1/me/gate-proposals/${mine.id}`, async (route) => {
        removed = true;
        await route.fulfill({ status: 204 });
      });
      app.monitor.expectErrorResponse({
        url: new URL("v1/me/gate-proposals", app.monitor.apiBase).toString(),
        status: 422,
      });
      await page.reload();
      await expect(rows).toHaveCount(2);
      await rows.first().getByTestId("mcp-decision-cancel").press("Enter");
      await expect(page.getByTestId("mcp-decisions-error")).toBeVisible();
      await expect(rows).toHaveCount(2);
      await page.getByTestId("mcp-decisions-error-retry").press("Enter");
      await expect(rows).toHaveCount(1);
      await expect(rows.first()).toBeFocused();
    });

    await test.step('"Load more" after a failed read does not lose the focus that follows the row', async () => {
      await page.unrouteAll({ behavior: "wait" });
      const now = await page.evaluate(() => Date.now());
      const mine = proposal(now + 86_400_000);
      const other = proposal(now + 86_400_000);
      // On the second page, and the first to expire: its expiry is what reads the list again.
      const later = proposal(now + 600_000);
      let removed = false;
      let failures = 1;
      await page.route(listed, (route) => {
        if (asksExpired(route.request().url())) return route.fulfill({ json: { items: [], next_cursor: null } });
        if (route.request().url().includes("cursor=next"))
          return route.fulfill({ json: { items: [later], next_cursor: null } });
        if (removed && failures > 0) {
          failures -= 1;
          return route.fulfill({ status: 422, json: { status: 422 } });
        }
        return route.fulfill({ json: { items: removed ? [other] : [mine, other], next_cursor: "next" } });
      });
      await page.route(`**/v1/me/gate-proposals/${mine.id}`, async (route) => {
        removed = true;
        await route.fulfill({ status: 204 });
      });
      app.monitor.expectErrorResponse({
        url: new URL("v1/me/gate-proposals", app.monitor.apiBase).toString(),
        status: 422,
      });
      await page.reload();
      await expect(rows).toHaveCount(2);
      await rows.first().getByTestId("mcp-decision-cancel").press("Enter");
      await expect(page.getByTestId("mcp-decisions-error")).toBeVisible();
      await page.getByTestId("mcp-decisions-more").press("Enter");
      await expect(rows).toHaveCount(3);
      await expect(page.getByTestId("mcp-decisions-error")).toHaveCount(0);
      failures = 1;
      await page.clock.fastForward(601_000);
      await expect(page.getByTestId("mcp-decisions-error")).toBeVisible();
      await page.getByTestId("mcp-decisions-error-retry").press("Enter");
      await expect(rows).toHaveCount(2);
      await expect(rows.first()).toBeFocused();
    });

    await test.step("a failed read at an expiry is followed by another one", async () => {
      await page.unrouteAll({ behavior: "wait" });
      const expiring = proposal((await page.evaluate(() => Date.now())) + 600_000);
      let expired = false;
      let failures = 1;
      await page.route(listed, (route) => {
        if (asksExpired(route.request().url()))
          return route.fulfill({ json: { items: [expiring], next_cursor: null } });
        if (expired && failures > 0) {
          failures -= 1;
          return route.fulfill({ status: 422, json: { status: 422 } });
        }
        return route.fulfill({ json: { items: expired ? [] : [expiring], next_cursor: null } });
      });
      app.monitor.expectErrorResponse({
        url: new URL("v1/me/gate-proposals", app.monitor.apiBase).toString(),
        status: 422,
      });
      await page.reload();
      await expect(rows).toHaveCount(1);
      expired = true;
      await page.clock.fastForward(601_000);
      await expect(page.getByTestId("mcp-decisions-error")).toBeVisible();
      // Nobody retries: the page reads again by itself.
      await expect(async () => {
        await page.clock.fastForward(61_000);
        await expect(rows).toHaveCount(0, { timeout: 1_000 });
      }).toPass({ timeout: 20_000 });
      await expect(notices).toHaveText(expiredText);
      await expect(page.getByTestId("mcp-decisions-error")).toHaveCount(0);
    });

    await test.step("a gate this version does not know cannot be confirmed, and says why", async () => {
      await page.unrouteAll({ behavior: "wait" });
      const unknown = { ...proposal(Date.now() + 86_400_000), gate: "offer_release" };
      await page.route(listed, (route) => route.fulfill({ json: { items: [unknown], next_cursor: null } }));
      await page.reload();
      const note = rows.first().getByTestId("mcp-decision-unknown-gate");
      await expect(note).toHaveText(app.t("settings.mcp.decisions.unknownGate"));
      const confirm = rows.first().getByTestId("mcp-decision-confirm");
      await expect(confirm).toBeDisabled();
      await expect(confirm).toHaveAccessibleDescription(app.t("settings.mcp.decisions.unknownGate"));
      await expect(rows.first().getByTestId("mcp-decision-cancel")).toBeEnabled();
      await section.screenshot({ path: testInfo.outputPath("decisions-unknown-gate.png") });
    });

    await test.step("a list that cannot be read offers to retry", async () => {
      await page.unrouteAll({ behavior: "wait" });
      const url = new URL("v1/me/gate-proposals", app.monitor.apiBase).toString();
      app.monitor.expectErrorResponse({ url, status: 422 });
      await page.route(url, (route) => route.fulfill({ status: 422, json: { status: 422 } }), { times: 1 });
      await page.reload();
      await page.getByTestId("mcp-decisions-error-retry").click();
      await expect(page.getByTestId("mcp-decisions-empty")).toBeVisible();
    });
  } finally {
    await owner.dispose();
  }
});
