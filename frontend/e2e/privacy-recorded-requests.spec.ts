import type { Page } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { type AppDriver, expect, test } from "./support/app-test";
import { useOwnClientAddress } from "./support/client-address";
import { phoneDeliveries } from "./support/phone-delivery";
import { answerTo, apiUrl } from "./support/portal";
import { OwnerApi, signInAs, uniqueEmail } from "./support/team-api";
import { randomInt } from "node:crypto";

test("raising today's limit only increases the recovery allowance", async ({ page, app }) => {
  await useOwnClientAddress(page);
  const url = new URL("v1/privacy/code-channel", app.monitor.apiBase).href;
  const initial = page.waitForResponse(url);
  await app.open("/settings/privacy");
  const before: components["schemas"]["CodeChannelStatus"] = await (await initial).json();
  await expect(page.getByTestId("channel-deferred")).toHaveText(
    app.t("channel.pendingTotal", { total: String(before.deferred_privacy_notices) }),
  );
  const lanes = ["public", "confirm", "notice", "recovery"] as const;
  for (const lane of lanes) {
    await expect(page.getByTestId(`channel-${lane}`)).toHaveText(
      app.t("channel.usage", {
        sent: String(before.lanes[lane].sent),
        allowance: String(before.lanes[lane].allowance),
      }),
    );
  }
  const today = before.today_ceiling + 1;
  await page.getByTestId("channel-today").fill(String(today));
  const raised = page.waitForResponse(`${url}/today`);
  await page.getByTestId("channel-today-save").click();
  const response = await raised;
  expect(response.status()).toBe(200);
  expect(response.request().postDataJSON()).toEqual({ today_ceiling: today });
  await expect(page.getByTestId("channel-saved")).toHaveText(app.t("channel.saved"));
  for (const lane of lanes) {
    const { sent, allowance } = before.lanes[lane];
    await expect(page.getByTestId(`channel-${lane}`)).toHaveText(
      app.t("channel.usage", {
        sent: String(sent),
        allowance: String(lane === "recovery" ? allowance + 1 : allowance),
      }),
    );
  }
  await app.expectGlobalCriteria("nav.settingsPrivacy", {
    apiRequests: [url, `${url}/today`, new URL("v1/privacy-requests", app.monitor.apiBase).href],
  });
});

test("staff repeat both checks before recovery and the delivered code opens a phone session", async ({
  page,
  account,
  app,
}) => {
  await useOwnClientAddress(page);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  const destination = `+55119${randomInt(10000000, 100000000)}`;
  const name = `Recovery ${destination.slice(-8)}`;
  try {
    const organization_id = await owner.organizationId();
    const unit = await owner.createUnit(name);
    const id = await owner.createCandidate(unit, {
      fullName: "Ada Candidate",
      email: uniqueEmail(account, "candidate"),
      phone: destination,
      locale: app.locale,
    });
    await openCandidate(page, app, unit, name, id);
    const field = (key: string) => page.getByTestId(`staff-phone-${key}`);
    const attest = async (action: "confirm" | "recover", stale = false) => {
      await field(action).click();
      await field("via").selectOption("in_person");
      for (const key of ["identity", "phone"]) {
        await expect(field(key)).not.toBeChecked();
        await field(key).click();
      }
      const path = action === "confirm" ? "phone-enrollment" : "recovery-code";
      const url = apiUrl(app, `v1/business-units/${unit}/candidates/${id}/${path}`);
      if (stale) {
        // The same digits can represent a new revision. The original checks must expire.
        await owner.changeCandidatePhone(unit, id, null);
        await owner.changeCandidatePhone(unit, id, destination);
        app.monitor.expectErrorResponse({ url, status: 409 });
        expect(await answerTo(page, "POST", url, () => field("submit").click())).toBe(409);
        await expect(field("result")).toHaveText(app.t("staffPhone.changed"));
        return;
      }
      expect(await answerTo(page, "POST", url, () => field("submit").click())).toBe(action === "confirm" ? 200 : 202);
      await expect(field("result")).toHaveText(
        app.t(action === "confirm" ? "staffPhone.confirmed" : "staffPhone.queued"),
      );
    };
    await attest("confirm");
    await phoneDeliveries({ organization_id, destination, kind: "recovery" }, () => attest("recover", true), 0);
    const delivery = await phoneDeliveries(
      { organization_id, destination, kind: "recovery" },
      () => attest("recover"),
      1,
    );
    if (!delivery?.link) throw new Error("Missing recovery link");
    const link = new URL(delivery.link);
    expect(link.origin).toBe(app.monitor.appOrigin);
    expect(link.pathname).toBe(`/privacy/${account.organizationSlug}/recover`);
    expect(link.hash.length).toBeGreaterThan(1);
    await page.evaluate((href) => location.assign(href), link.href);
    const code = page.getByTestId("portal-code");
    await expect(code).toHaveAttribute("type", "password");
    await expect.poll(() => new URL(page.url()).hash.length).toBe(0);
    await code.fill(delivery.code);
    expect(
      await answerTo(page, "POST", apiUrl(app, "v1/portal/codes/recover"), () =>
        page.getByTestId("portal-code-verify").click(),
      ),
    ).toBe(200);
    await expect(page.getByTestId("portal-phone-overview")).toBeVisible();
  } finally {
    await owner.dispose();
  }
});

async function openCandidate(page: Page, app: AppDriver, unit: string, name: string, id: string) {
  await app.open("/candidates");
  const current = page.getByTestId("business-unit-current-name");
  await expect(current).toBeVisible();
  const currentText = await current.textContent();
  if (currentText !== name) {
    await page.getByTestId("business-unit-switcher-trigger").click();
    await page.getByTestId(`business-unit-option-${unit}`).click();
    await expect(current).toHaveText(name);
  }
  await app.open(`/candidates/${id}`);
}

test("staff record a phone erasure for a LinkedIn-only candidate and see its deadline", async ({
  page,
  account,
  app,
}) => {
  await useOwnClientAddress(page);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  const suffix = randomInt(10000000, 100000000);
  const name = `Erasure ${suffix}`;
  try {
    const unit = await owner.createUnit(name);
    const recruiter = await owner.createUser("record-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const admin = await owner.createUser("record-admin", "admin");
    await signInAs(page, app.monitor.appOrigin, recruiter);
    app.signedIn();
    await app.open("/candidates");
    await page.getByTestId("candidate-create").click();
    await page.getByTestId("field-candidate-full-name").fill("Ada Candidate");
    const linkedin = `https://www.linkedin.com/in/candidate-${suffix}`;
    await page.getByTestId("field-candidate-linkedin-url").fill(linkedin);
    await page.getByTestId("candidate-create-submit").click();
    await expect(page.getByTestId("candidate-linkedin_url")).toHaveText(linkedin);
    const id = await page.getByTestId("page-candidate").getAttribute("data-candidate-id");
    if (!id) throw new Error("Missing candidate ID");
    await signInAs(page, app.monitor.appOrigin, admin);
    app.signedIn();
    await openCandidate(page, app, unit, name, id);
    const field = (key: string) => page.getByTestId(`staff-record-${key}`);
    await field("request").click();
    await field("kind").selectOption("erasure");
    await field("via").selectOption("phone_call");
    const received_on = new Date().toISOString().slice(0, 10);
    await field("date").fill(received_on);
    await expect(field("phone")).toHaveCount(0);
    await expect(field("identity")).not.toBeChecked();
    await field("identity").click();
    const recorded = page.waitForResponse(apiUrl(app, `v1/business-units/${unit}/candidates/${id}/privacy-requests`));
    await field("submit").click();
    const response = await recorded;
    expect(response.status()).toBe(201);
    expect(response.request().postDataJSON()).toEqual({
      kind: "erasure",
      received_on,
      received_via: "phone_call",
      identity_checked: true,
    });
    const entry: components["schemas"]["RequestEntry"] = await response.json();
    expect(entry).toMatchObject({
      candidate_id: id,
      kind: "erasure",
      status: "open",
      requested_by: "staff",
      received_via: "phone_call",
    });
    await expect(field("result")).toHaveText(app.t("staffRecord.saved"));
    await app.open("/settings/privacy");
    const row = page.getByTestId(`privacy-register-row-${entry.id}`);
    await expect(row).toHaveAttribute("data-status", "open");
    await expect(row.getByTestId("privacy-register-origin")).toHaveText(
      `${app.t("staffRecord.byStaff")} · ${app.t("candidates.notice.methods.phone_call")}`,
    );
    await expect(row.getByTestId("privacy-register-due")).toHaveText(
      new Intl.DateTimeFormat(app.locale, { dateStyle: "medium", timeZone: "UTC" }).format(new Date(entry.due_at)),
    );
    await app.open(`/candidates/${id}`);
    await page.getByTestId("request-complete").click();
    await expect(page.getByRole("dialog")).toContainText(entry.id);
    await page.getByTestId("request-complete-cancel").click();
    await page.getByTestId("request-complete").click();
    const erased = page.waitForResponse(apiUrl(app, `v1/business-units/${unit}/candidates/${id}/erasure`));
    await page.getByTestId("request-complete-confirm").click();
    const receipt = await erased;
    expect(receipt.status()).toBe(200);
    expect(await receipt.json()).toMatchObject({ request_id: entry.id, status: "completed" });
    await app.open("/settings/privacy");
    await expect(row).toHaveAttribute("data-status", "completed");
  } finally {
    await owner.dispose();
  }
});
