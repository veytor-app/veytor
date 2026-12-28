/**
 * The signed webhook round-trip (MCP server and webhooks spec §9 S5, §10), against the real API and
 * worker: an admin creates an endpoint for a local receiver, which verifies every signature with its
 * own HMAC-SHA256. Runs in every project: `en-US` and `pt-BR`, Light and Dark.
 *
 * Videos and screenshots are uploaded as evidence, so the page never receives the signing secret:
 * the test keeps it and hands the page a placeholder.
 */
import { expect, test } from "./support/app-test";
import { holdRequest } from "./support/held-request";
import { openJob } from "./support/pipeline-job";
import { OwnerApi, signInAs } from "./support/team-api";
import { createHmac, randomUUID } from "node:crypto";
import { createServer, type IncomingHttpHeaders } from "node:http";
import type { AddressInfo } from "node:net";

const REDACTED_SECRET = "redacted-by-the-e2e-test";

type Received = { headers: IncomingHttpHeaders; body: string; event: { type: string; data: Record<string, string> } };

async function startReceiver() {
  const received: Received[] = [];
  const reply = { status: 200 };
  const server = createServer((request, response) => {
    const chunks: Buffer[] = [];
    request.on("data", (chunk: Buffer) => chunks.push(chunk));
    request.on("end", () => {
      const body = Buffer.concat(chunks).toString("utf8");
      received.push({ headers: request.headers, body, event: JSON.parse(body) });
      response.writeHead(reply.status).end();
    });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address() as AddressInfo;
  return {
    url: `http://127.0.0.1:${port}/hook`,
    received,
    reply,
    close: () =>
      new Promise<void>((resolve) => {
        server.closeAllConnections();
        server.close(() => resolve());
      }),
  };
}

/** Recomputes `t=<seconds>,v1=<hex>` over `<t>.<body>`, as a receiver does (spec §6.5). */
function verifies(secret: string, { headers, body }: Received): boolean {
  const match = /^t=(\d+),v1=([0-9a-f]{64})$/.exec(String(headers["x-veytor-signature"]));
  if (!match) return false;
  return createHmac("sha256", secret).update(`${match[1]}.${body}`).digest("hex") === match[2];
}

test("an admin receives signed webhook events and reads the delivery log", async ({ account, app, page }) => {
  test.setTimeout(180_000);
  const origin = app.monitor.appOrigin;
  const receiver = await startReceiver();
  const owner = await OwnerApi.signIn(origin, account);
  let secret = "";
  try {
    const unit = await owner.createUnit(`Hooks ${randomUUID().slice(0, 8)}`);
    const admin = await owner.createUser("hooks-admin", "admin");
    const recruiter = await owner.createUser("hooks-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const manager = await owner.createUser("hooks-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    await signInAs(page, origin, admin);
    await page.route(/\/v1\/webhook-endpoints(\/[0-9a-f-]{36}\/rotate-secret)?$/, async (route) => {
      if (route.request().method() !== "POST") {
        await route.fallback();
        return;
      }
      const response = await route.fetch();
      if (response.status() >= 300) {
        await route.fulfill({ response });
        return;
      }
      const json = await response.json();
      secret = json.secret;
      await route.fulfill({ response, json: { ...json, secret: REDACTED_SECRET } });
    });
    await app.open("/settings/mcp-and-webhooks");

    const endpoint = page.getByTestId("webhook-endpoint").filter({ hasText: receiver.url });
    const deliveries = endpoint.getByTestId("webhook-delivery");
    const refreshUntil = (assertion: () => Promise<void>) =>
      expect(async () => {
        await endpoint.getByTestId("webhook-log-refresh").click();
        await assertion();
      }).toPass();
    const sendTest = async () => {
      const before = receiver.received.length;
      await endpoint.getByTestId("webhook-test").click();
      await expect.poll(() => receiver.received.length).toBeGreaterThan(before);
      return receiver.received.at(-1) as Received;
    };

    await test.step("a refused URL is explained on its field", async () => {
      await page.getByTestId("webhook-create-open").click();
      await page.getByTestId("webhook-url-input").fill("http://10.0.0.1/hook");
      app.monitor.expectErrorResponse({
        url: new URL("v1/webhook-endpoints", app.monitor.apiBase).toString(),
        status: 422,
      });
      await page.getByTestId("webhook-submit").click();
      await expect(page.getByTestId("field-webhook-url-field-error")).toHaveText(
        app.t("settings.webhooks.urlRules.blocked_address"),
      );
    });

    await test.step("the secret is shown once", async () => {
      await page.getByTestId("webhook-url-input").fill(receiver.url);
      await page.getByTestId("webhook-submit").click();
      await expect(page.getByTestId("webhook-secret-value")).toHaveValue(REDACTED_SECRET);
      await page.keyboard.press("Escape");
      await page.mouse.click(5, 5);
      await expect(page.getByTestId("webhook-secret-value")).toHaveValue(REDACTED_SECRET);
      await page.getByTestId("webhook-secret-done").click();
      await expect(page.getByTestId("webhook-secret-value")).toHaveCount(0);
      expect(secret).not.toBe("");
    });

    await test.step("a test event arrives signed", async () => {
      const event = await sendTest();
      expect(event.event.type).toBe("webhook.test");
      expect(verifies(secret, event), "the signature verifies").toBe(true);
      expect(verifies(`${secret}x`, event), "a tampered secret fails").toBe(false);
      await refreshUntil(() => expect(deliveries.first()).toHaveAttribute("data-status", "succeeded"));
    });

    await test.step("the log that the test event opened stays open over a rotation, and its button says so", async () => {
      const toggle = endpoint.getByTestId("webhook-log-toggle");
      const refresh = endpoint.getByTestId("webhook-log-refresh");
      await endpoint.getByTestId("webhook-rotate").click();
      await page.getByTestId("webhook-rotate-dialog-confirm").click();
      await page.getByTestId("webhook-secret-done").click();
      await expect(page.getByTestId("webhook-secret-value")).toHaveCount(0);
      await expect(refresh).toBeVisible();
      await expect(toggle).toHaveAttribute("aria-expanded", "true");
      await expect(toggle).toHaveAttribute("data-variant", "secondary");
      await endpoint.screenshot({ path: test.info().outputPath("webhook-log-open.png"), animations: "disabled" });
      await toggle.click();
      await expect(refresh).toHaveCount(0);
      await expect(toggle).toHaveAttribute("aria-expanded", "false");
      await expect(toggle).toHaveAttribute("data-variant", "outline");
      await page.mouse.move(0, 0);
      await endpoint.screenshot({ path: test.info().outputPath("webhook-log-closed.png"), animations: "disabled" });
      await toggle.click();
      await expect(refresh).toBeVisible();
    });

    await test.step("starting one row action clears the error of the other", async () => {
      const rowError = endpoint.getByTestId("webhook-action-error");
      const toggle = endpoint.getByTestId("webhook-enabled");
      const refuse = async (path: RegExp, method: string, act: () => Promise<void>) => {
        await page.route(path, async (route) => {
          if (route.request().method() !== method) {
            await route.fallback();
            return;
          }
          app.monitor.expectFailedRequest(route.request().url());
          await route.abort();
        });
        await act();
        await expect(rowError).toBeVisible();
        await page.unroute(path);
      };

      await refuse(/\/v1\/webhook-endpoints\/[0-9a-f-]{36}$/, "PATCH", () => toggle.click());
      await sendTest();
      await expect(rowError).toHaveCount(0);
      await endpoint.screenshot({ path: test.info().outputPath("webhook-row.png"), animations: "disabled" });

      await refuse(/\/v1\/webhook-endpoints\/[0-9a-f-]{36}\/test$/, "POST", () =>
        endpoint.getByTestId("webhook-test").click(),
      );
      await toggle.click();
      await expect(toggle).not.toBeChecked();
      await expect(rowError).toHaveCount(0);
      await toggle.click();
      await expect(toggle).toBeChecked();
    });

    await test.step("a submitted job sends its approval request", async () => {
      const job = await openJob(app, unit, recruiter, manager);
      const forJob = () => receiver.received.find((item) => item.event.data.job_id === job.id);
      await expect.poll(forJob).toBeTruthy();
      const event = forJob() as Received;
      expect(event.event.type).toBe("job.approval_requested");
      expect(event.event.data.approval_id).toMatch(/^[0-9a-f-]{36}$/);
      expect(verifies(secret, event), "the signature verifies").toBe(true);
    });

    await test.step("a rotated secret signs the next delivery", async () => {
      await signInAs(page, origin, admin);
      await app.open("/settings/mcp-and-webhooks");
      const previous = secret;
      // The new secret cannot be read again, so a list that fails to reload must not take it away.
      const list = new URL("v1/webhook-endpoints", app.monitor.apiBase).toString();
      app.monitor.expectFailedRequest(list);
      await page.route(list, async (route) => {
        if (route.request().method() === "GET") await route.abort();
        else await route.fallback();
      });
      await endpoint.getByTestId("webhook-rotate").click();
      await page.getByTestId("webhook-rotate-dialog-confirm").click();
      // The alert dialog hides the page from the accessibility tree, not from a test id.
      await expect(page.getByTestId("webhooks-error")).toBeVisible();
      await expect(page.getByTestId("webhook-secret-value")).toHaveValue(REDACTED_SECRET);
      await expect(endpoint).toBeVisible();
      await page.getByTestId("webhook-secret-done").click();
      await page.unroute(list);
      const event = await sendTest();
      expect(verifies(secret, event)).toBe(true);
      expect(verifies(previous, event)).toBe(false);
    });

    await test.step("a 503 leaves the delivery pending with one attempt", async () => {
      receiver.reply.status = 503;
      await sendTest();
      // The attempt is counted when the worker claims the delivery, before the answer is recorded,
      // so the log is read again until the answer shows.
      await refreshUntil(async () => {
        await expect(deliveries.first()).toHaveAttribute("data-status", "pending", { timeout: 1000 });
        await expect(deliveries.first().getByTestId("webhook-delivery-attempts")).toHaveText("1", { timeout: 1000 });
        await expect(deliveries.first().getByTestId("webhook-delivery-code")).toHaveText("503", { timeout: 1000 });
      });
      await expect(deliveries.first().getByTestId("webhook-delivery-nextAttempt")).toBeVisible();
    });

    await test.step("a delivered event can be sent again", async () => {
      receiver.reply.status = 200;
      await endpoint.getByTestId("webhook-status-filter").click();
      await page.getByTestId("webhook-status-succeeded").click();
      const oldest = deliveries.last();
      await expect(oldest).toHaveAttribute("data-status", "succeeded");
      const before = receiver.received.length;
      await oldest.getByTestId("webhook-redeliver").click();
      await expect.poll(() => receiver.received.length).toBeGreaterThan(before);
    });

    await test.step("a disabled endpoint refuses to send an event again, and says why", async () => {
      const toggle = endpoint.getByTestId("webhook-enabled");
      await toggle.click();
      await expect(toggle).not.toBeChecked();
      // Other tests of the organization submit jobs too, so more than one of these can be listed.
      const approval = deliveries.filter({ hasText: "job.approval_requested" }).first();
      app.monitor.expectErrorResponse({ url: /\/deliveries\/[0-9a-f-]{36}\/redeliver$/, status: 409 });
      await approval.getByTestId("webhook-redeliver").click();
      await expect(approval.getByTestId("webhook-redeliver-error")).toHaveText(
        app.t("settings.webhooks.errors.disabled"),
      );
      await endpoint.screenshot({ path: test.info().outputPath("webhook-disabled.png"), animations: "disabled" });
      await toggle.click();
      await expect(toggle).toBeChecked();
    });

    await app.expectGlobalCriteria("nav.settingsMcp", {
      apiRequests: app.monitor
        .apiRequests()
        .filter((url) => /\/(v1\/(webhook-endpoints|me\/mcp-keys|me\/gate-proposals|mcp-keys)|mcp)\b/.test(url)),
    });

    await test.step("a write with no answer can be closed, and the list is read again", async () => {
      const unanswered = receiver.url.replace("/hook", "/unanswered");
      const created = await holdRequest(page, "**/v1/webhook-endpoints", (_body, method) => method === "POST", {
        secret: REDACTED_SECRET,
      });
      await page.getByTestId("webhook-create-open").click();
      await page.getByTestId("webhook-url-input").fill(unanswered);
      await page.getByTestId("webhook-submit").click();
      // The server has stored the endpoint; its answer has not reached the page.
      await created.answered;
      await page.keyboard.press("Escape");
      await expect(page.getByTestId("webhook-dialog")).toBeVisible();
      await page.getByTestId("webhook-cancel").click();
      await expect(page.getByTestId("webhook-dialog")).toHaveCount(0);
      await expect(page.getByTestId("webhook-unknown-outcome")).toHaveText(app.t("settings.webhooks.abandoned.create"));
      const added = page.getByTestId("webhook-endpoint").filter({ hasText: unanswered });
      await expect(added).toBeVisible();
      await created.release();
      await expect(page.getByTestId("webhook-secret-value")).toHaveCount(0);

      const saved = await holdRequest(page, /\/v1\/webhook-endpoints\/[0-9a-f-]{36}$/, (_body, method) => {
        return method === "PATCH";
      });
      await added.getByTestId("webhook-edit").click();
      await page.getByTestId("webhook-description").fill("Unanswered change");
      await page.getByTestId("webhook-submit").click();
      await saved.answered;
      await page.getByTestId("webhook-cancel").click();
      await expect(page.getByTestId("webhook-unknown-outcome")).toHaveText(app.t("settings.webhooks.abandoned.save"));
      await expect(added).toContainText("Unanswered change");
      await saved.release();
    });

    await test.step("deleting asks first", async () => {
      await endpoint.getByTestId("webhook-delete").click();
      await page.getByTestId("webhook-delete-dialog-confirm").click();
      await expect(endpoint).toHaveCount(0);
    });
  } finally {
    await owner.dispose();
    await receiver.close();
  }
});
