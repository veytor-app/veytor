import type { components } from "../src/lib/api-types.gen";
import { accountFor, otherAccountFor } from "./support/accounts";
import { type AppDriver, expect, test } from "./support/app-test";
import { useOwnClientAddress } from "./support/client-address";
import { actOffline } from "./support/offline";
import { openCandidate } from "./support/open-candidate";
import { phoneDeliveries } from "./support/phone-delivery";
import { answerTo, apiUrl } from "./support/portal";
import { OwnerApi, signInAs, uniqueEmail } from "./support/team-api";
import { randomInt } from "node:crypto";

test.describe("daily ceiling", () => {
  // Other parallel journeys send codes between the two snapshots of the lane counters.
  test.use({
    account: async ({ browserName: _browserName }, use, info) => use(accountFor(`ceiling-${info.project.name}`)),
  });

  test("raising today's limit only increases the recovery allowance", async ({ page, app }) => {
    await useOwnClientAddress(page);
    const url = new URL("v1/privacy/code-channel", app.monitor.apiBase).href;
    const initial = page.waitForResponse(url);
    await app.open("/settings/privacy");
    const before: components["schemas"]["CodeChannelStatus"] = await (await initial).json();
    await expect(page.getByTestId("channel-deferred")).toHaveText(
      app.t("privacy.channel.pendingTotal", { total: String(before.deferred_privacy_notices) }),
    );
    const lanes = ["public", "confirm", "notice", "recovery"] as const;
    for (const lane of lanes) {
      await expect(page.getByTestId(`channel-${lane}`)).toHaveText(
        app.t("privacy.channel.usage", {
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
    await expect(page.getByTestId("channel-saved")).toHaveText(app.t("privacy.channel.saved"));
    for (const lane of lanes) {
      const { sent, allowance } = before.lanes[lane];
      await expect(page.getByTestId(`channel-${lane}`)).toHaveText(
        app.t("privacy.channel.usage", {
          sent: String(sent),
          allowance: String(lane === "recovery" ? allowance + 1 : allowance),
        }),
      );
    }
    await app.expectGlobalCriteria("nav.settingsPrivacy", {
      apiRequests: [url, `${url}/today`, new URL("v1/privacy-requests", app.monitor.apiBase).href],
    });
  });
});

async function recoverPhone(
  app: AppDriver,
  owner: OwnerApi,
  slug: string,
  organization_id: string,
  unit: string,
  id: string,
  destination: string,
  checkStale: boolean,
) {
  const { page } = app;
  const field = (key: string) => page.getByTestId(`staff-phone-${key}`);
  const attest = async (action: "confirm" | "recover", stale = false) => {
    await field(action).click();
    await expect(field("via")).toHaveAccessibleName(app.t("privacy.staffPhone.via"));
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
      await expect(field("result")).toHaveText(app.t("privacy.staffPhone.changed"));
      return;
    }
    if (action === "confirm") {
      await actOffline(page, () => field("submit").click(), field("error"), app.t("errors.notSent"));
      await expect(field("submit")).toBeEnabled();
    }
    expect(await answerTo(page, "POST", url, () => field("submit").click())).toBe(action === "confirm" ? 200 : 202);
    await expect(field("result")).toHaveText(
      app.t(action === "confirm" ? "privacy.staffPhone.confirmed" : "privacy.staffPhone.queued"),
    );
  };
  if (checkStale) {
    await attest("confirm");
    await phoneDeliveries({ organization_id, destination, kind: "recovery" }, () => attest("recover", true), 0);
  }
  const delivery = await phoneDeliveries(
    { organization_id, destination, kind: "recovery" },
    () => attest("recover"),
    1,
  );
  if (!delivery?.link) throw new Error("Missing recovery link");
  const link = new URL(delivery.link);
  expect(link.origin).toBe(app.monitor.appOrigin);
  expect(link.pathname).toBe(`/privacy/${slug}/recover`);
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
}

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
    await recoverPhone(app, owner, account.organizationSlug, organization_id, unit, id, destination, true);
  } finally {
    await owner.dispose();
  }
});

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
    await actOffline(
      page,
      () => field("submit").click(),
      page.getByTestId("staff-record-error"),
      app.t("errors.notSent"),
    );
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
    await expect(field("result")).toHaveText(app.t("privacy.staffRecord.saved"));
    await app.open("/settings/privacy");
    const row = page.getByTestId(`privacy-register-row-${entry.id}`);
    await expect(row).toHaveAttribute("data-status", "open");
    await expect(row.getByTestId("privacy-register-origin")).toHaveText(
      `${app.t("privacy.staffRecord.byStaff")} · ${app.t("candidates.notice.methods.phone_call")}`,
    );
    await expect(row.getByTestId("privacy-register-due")).toHaveText(
      new Intl.DateTimeFormat(app.locale, { dateStyle: "medium", timeZone: "UTC" }).format(new Date(entry.due_at)),
    );
    await app.open(`/candidates/${id}`);
    await page.getByTestId("request-complete").click();
    await expect(page.getByRole("dialog")).toContainText(entry.id);
    await expect(page.getByTestId("request-complete-name")).toHaveText("Ada Candidate");
    await page.getByTestId("request-complete-cancel").click();
    await expect(page.getByTestId("request-complete-confirm")).toHaveCount(0);
    await page.getByTestId("request-complete").click();
    await expect(page.getByRole("dialog")).toContainText(entry.id);
    await expect(page.getByRole("dialog")).toHaveCSS("padding", "24px");
    await expect(page.getByRole("dialog")).toHaveCSS("row-gap", "16px");
    await page.screenshot({ path: test.info().outputPath("erasure-dialog.png"), animations: "disabled" });
    const erase = () => page.getByTestId("request-complete-confirm").click();
    await actOffline(page, erase, page.getByTestId("request-completion-result"), app.t("errors.notSent"));
    await expect(page.getByRole("dialog")).toHaveCount(0);
    const candidateUrl = apiUrl(app, `v1/business-units/${unit}/candidates/${id}`);
    await page.route(candidateUrl, async (route) => {
      const response = await route.fetch();
      await route.fulfill({ response, json: { ...(await response.json()), full_name: null } });
    });
    await app.open(`/candidates/${id}`);
    await page.getByTestId("request-complete").click();
    await expect(page.getByTestId("request-complete-reference")).toHaveText(entry.id);
    await expect(page.getByTestId("request-complete-name")).toHaveCount(0);
    await page.getByTestId("request-complete-cancel").click();
    await page.unroute(candidateUrl);
    await app.open(`/candidates/${id}`);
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

test.describe("public allowance", () => {
  test.use({ account: async ({ browserName: _browserName }, use, info) => use(otherAccountFor(info.project.name)) });

  test("staff see public warnings while exhausted requests still show the code form", async ({
    app,
    account,
    page,
  }) => {
    const address = await useOwnClientAddress(page);
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    try {
      const organization_id = await owner.organizationId();
      const unit = await owner.createUnit("Allowance");
      const headers = { Origin: app.monitor.appOrigin, "x-forwarded-for": address };
      await app.signIn();
      const ceiling = await page.request.put("/v1/privacy/code-channel", { headers, data: { daily_ceiling: 40 } });
      expect(ceiling.status()).toBe(200);
      expect((await ceiling.json()).lanes.public).toEqual({ sent: 0, allowance: 10 });
      const prefix = `+55119${randomInt(100000, 1000000)}`;
      for (let index = 0; index <= 10; index++) {
        const destination = prefix + String(index).padStart(2, "0");
        const id = await owner.createCandidate(unit, {
          fullName: "Allowance Candidate",
          phone: destination,
          locale: app.locale,
          email: uniqueEmail(account, "allowance"),
        });
        const target = { organization_id, destination, kind: "code" } as const;
        if (index === 10) {
          app.monitor.expectErrorResponse({ url: apiUrl(app, "v1/portal/me"), status: 401 });
          await app.open(`/privacy/${account.organizationSlug}`, { layout: "auth" });
          await page.getByTestId("portal-phone-option").click();
          await page.getByTestId("portal-phone").fill(destination);
          const help = page.getByTestId("portal-code-help");
          await expect(help).toBeVisible();
          const before = (await help.textContent()) ?? "";
          expect(before.trim()).not.toBe("");
          await phoneDeliveries(
            target,
            async () => {
              expect(
                await answerTo(page, "POST", apiUrl(app, "v1/portal/codes"), () =>
                  page.getByTestId("portal-code-request").click(),
                ),
              ).toBe(202);
            },
            0,
          );
          await expect(page.getByTestId("portal-code")).toBeVisible();
          await expect(help).toHaveText(before);
          await openCandidate(page, app, unit, "Allowance", id);
          await recoverPhone(app, owner, account.organizationSlug, organization_id, unit, id, destination, false);
          const channel = apiUrl(app, "v1/privacy/code-channel");
          const read = page.waitForResponse(channel);
          await app.open("/settings/privacy");
          const status: components["schemas"]["CodeChannelStatus"] = await (await read).json();
          expect(status.lanes.public).toEqual({ sent: 10, allowance: 10 });
          expect(status.lanes.recovery.sent).toBe(1);
          await page.getByTestId("channel-today").fill(String(status.today_ceiling + 1));
          const raised = page.waitForResponse(`${channel}/today`);
          await page.getByTestId("channel-today-save").click();
          const response = await raised;
          expect(response.status()).toBe(200);
          const updated = await response.json();
          expect(updated.lanes.public).toEqual(status.lanes.public);
          expect(updated.lanes.recovery.allowance).toBe(status.lanes.recovery.allowance + 1);
          await expect(page.getByTestId("channel-saved")).toBeVisible();
          await expect(page.getByTestId("channel-public")).toHaveText(
            app.t("privacy.channel.usage", { sent: "10", allowance: "10" }),
          );
          return;
        }
        await phoneDeliveries(
          target,
          async () => {
            const response = await page.request.post("/v1/portal/codes", {
              headers,
              data: { organization_slug: account.organizationSlug, phone: destination, locale: app.locale },
            });
            expect(response.status()).toBe(202);
          },
          1,
        );
        const sent = index + 1;
        if (![4, 5, 8, 10].includes(sent)) continue;
        if (sent === 4) await app.open("/settings/privacy");
        else await page.reload();
        await expect(page.getByTestId("channel-public")).toHaveText(
          app.t("privacy.channel.usage", { sent: String(sent), allowance: "10" }),
        );
        const warning = page.getByTestId("channel-warning");
        if (sent === 4) await expect(warning).toHaveCount(0);
        else
          await expect(warning).toHaveText(
            app.t(
              sent === 5 ? "privacy.channel.half" : sent === 8 ? "privacy.channel.critical" : "privacy.channel.spent",
            ),
          );
      }
    } finally {
      await owner.dispose();
    }
  });
});
