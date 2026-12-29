import type { Page, Route } from "@playwright/test";

import type { ApiPortalMe } from "../src/lib/portal";
import { type AppDriver, expect, test } from "./support/app-test";
import { CandidatePortalApi } from "./support/candidates";
import { testClientAddress, useOwnClientAddress } from "./support/client-address";
import { translate } from "./support/locale-bundles";
import { emailedPortalLink, messageCount } from "./support/mailpit";
import { actOffline } from "./support/offline";
import { openCandidate } from "./support/open-candidate";
import { phoneDeliveries } from "./support/phone-delivery";
import { answerTo, apiUrl, type PortalMe, replacePortalSession, requestPortalLinkOnPage } from "./support/portal";
import { OwnerApi, uniqueEmail } from "./support/team-api";
import { randomInt } from "node:crypto";
import { readFile } from "node:fs/promises";

test.beforeEach(async ({ page }) => {
  await useOwnClientAddress(page);
});

test("recovery clears the fragment and masks the code", async ({ app, account, page }) => {
  await app.open(`/privacy/${account.organizationSlug}/recover#fixture-handle`, { layout: "auth" });
  await expect(page.getByTestId("page-privacy-recover")).toBeVisible();
  await expect.poll(() => new URL(page.url()).hash.length).toBe(0);
  await expect(page.getByTestId("portal-code")).toHaveAttribute("type", "password");
  await expect(page.getByTestId("portal-phone")).toHaveCount(0);
});

function latch(): { opened: Promise<void>; open: () => void } {
  let open!: () => void;
  const opened = new Promise<void>((resolve) => {
    open = resolve;
  });
  return { opened, open };
}

async function rejectWrongCode(app: AppDriver, page: Page, code: string) {
  const url = apiUrl(app, "v1/portal/codes/verify");
  app.monitor.expectErrorResponse({ url, status: 422 });
  await page.getByTestId("portal-code").fill(code);
  expect(await answerTo(page, "POST", url, () => page.getByTestId("portal-code-verify").click())).toBe(422);
  await expect(page.getByTestId("portal-code-error")).toHaveText(app.t("privacy.phone.error"));
  await expect(page.getByTestId("portal-phone-overview")).toHaveCount(0);
  await expect(page.getByTestId("portal-unit-0")).toHaveCount(0);
}

for (const phoneSignIn of [false, true]) {
  test(`the sign-in page help with phone_sign_in ${phoneSignIn}`, async ({ app, account, page }) => {
    // The E2E server always has a code channel, so the answer of a server without one is set here.
    await page.route(
      (url) => url.pathname.endsWith("/v1/portal/capabilities"),
      async (route) => {
        const response = await route.fetch();
        await route.fulfill({ response, json: { ...(await response.json()), phone_sign_in: phoneSignIn } });
      },
    );
    app.monitor.expectErrorResponse({ url: apiUrl(app, "v1/portal/me"), status: 401 });
    await app.open(`/privacy/${account.organizationSlug}`, { layout: "auth" });
    await expect(page.getByTestId(phoneSignIn ? "portal-phone-option" : "portal-phone-unavailable")).toBeVisible();
    const help = page.getByTestId("portal-code-help");
    await expect(help.getByRole("heading")).toHaveText(app.t("privacy.phone.otherHelp"));
    await expect(help.getByRole("listitem")).toHaveText([
      app.t("privacy.phone.requestHelp"),
      ...(phoneSignIn ? [app.t("privacy.phone.recoveryHelp")] : []),
    ]);
  });
}

for (const lostAnswer of ["no answer", "503"] as const) {
  test(`a code whose answer was ${lostAnswer} stays unconfirmed until a new one`, async ({
    app,
    account,
    page,
  }, testInfo) => {
    // The real server cannot lose an answer, so both calls are answered here.
    const verify = apiUrl(app, "v1/portal/codes/verify");
    const refuse = (route: Route, status: number, type: string) =>
      route.fulfill({
        status,
        contentType: "application/problem+json",
        json: { type: `urn:talvoro:problem:${type}`, title: type, status },
      });
    let answers = 0;
    let lose = true;
    await page.route(
      (url) => url.pathname.endsWith("/v1/portal/codes"),
      (route) => route.fulfill({ status: 202, json: { challenge_token: "fixture-challenge" } }),
    );
    await page.route(
      (url) => url.pathname.endsWith("/v1/portal/codes/verify"),
      (route) => {
        answers += 1;
        if (!lose) return refuse(route, 422, "portal-code-invalid");
        lose = false;
        return lostAnswer === "503" ? refuse(route, 503, "service-unavailable") : route.abort();
      },
    );
    app.monitor.expectErrorResponse({ url: apiUrl(app, "v1/portal/me"), status: 401 });
    if (lostAnswer === "503") app.monitor.expectErrorResponse({ url: verify, status: 503 });
    else app.monitor.expectFailedRequest(verify);
    await app.open(`/privacy/${account.organizationSlug}`, { layout: "auth" });
    await page.getByTestId("portal-phone-option").click();
    const askAndSend = async () => {
      await page.getByTestId("portal-phone").fill("+5511912345678");
      await page.getByTestId("portal-code-request").click();
      await page.getByTestId("portal-code").fill("123456");
      await page.getByTestId("portal-code-verify").click();
    };
    await askAndSend();
    const error = page.getByTestId("portal-code-error");
    await expect(error).toHaveText(app.t("privacy.phone.unconfirmed"));
    await page.screenshot({ path: testInfo.outputPath("code-unconfirmed.png"), animations: "disabled" });

    app.monitor.expectErrorResponse({ url: verify, status: 422 });
    expect(await answerTo(page, "POST", verify, () => page.getByTestId("portal-code-verify").click())).toBe(422);
    await expect(page.getByTestId("portal-code-verify")).toBeEnabled();
    await expect(error).toHaveText(app.t("privacy.phone.unconfirmed"));
    await page.getByTestId("portal-code-again").click();
    // The button is gone, so the keyboard focus moves to where the person goes on.
    await expect(page.getByTestId("portal-phone")).toBeFocused();
    await expect(error).toHaveCount(0);

    app.monitor.expectErrorResponse({ url: verify, status: 422 });
    await askAndSend();
    await expect(error).toHaveText(app.t("privacy.phone.error"));
    await expect(page.getByTestId("portal-code-again")).toHaveCount(0);
    expect(answers).toBe(3);
  });
}

test("a recovery code whose answer was lost stays unconfirmed", async ({ app, account, page }) => {
  const recover = apiUrl(app, "v1/portal/codes/recover");
  let lose = true;
  await page.route(
    (url) => url.pathname.endsWith("/v1/portal/codes/recover"),
    (route) => {
      if (!lose) {
        return route.fulfill({
          status: 422,
          contentType: "application/problem+json",
          json: { type: "urn:talvoro:problem:portal-code-invalid", title: "invalid", status: 422 },
        });
      }
      lose = false;
      return route.abort();
    },
  );
  app.monitor.expectFailedRequest(recover);
  app.monitor.expectErrorResponse({ url: recover, status: 422 });
  await app.open(`/privacy/${account.organizationSlug}/recover#fixture-handle`, { layout: "auth" });
  await page.getByTestId("portal-code").fill("123456");
  const send = () => page.getByTestId("portal-code-verify").click();
  const error = page.getByTestId("portal-code-error");
  await send();
  await expect(error).toHaveText(app.t("privacy.phone.recoveryUnconfirmed"));
  expect(await answerTo(page, "POST", recover, send)).toBe(422);
  await expect(page.getByTestId("portal-code-verify")).toBeEnabled();
  await expect(error).toHaveText(app.t("privacy.phone.recoveryUnconfirmed"));
});

test("a unit choice whose answer was lost stays unconfirmed, and a code sent offline was not sent", async ({
  app,
  account,
  page,
}) => {
  const select = apiUrl(app, "v1/portal/codes/select");
  await page.route(
    (url) => url.pathname.endsWith("/v1/portal/codes"),
    (route) => route.fulfill({ status: 202, json: { challenge_token: "fixture-challenge" } }),
  );
  await page.route(
    (url) => url.pathname.endsWith("/v1/portal/codes/verify"),
    (route) => route.fulfill({ json: { units: [{ business_unit_name: "North", selection_token: "fixture" }] } }),
  );
  await page.route(
    (url) => url.pathname.endsWith("/v1/portal/codes/select"),
    (route) => route.abort(),
  );
  app.monitor.expectErrorResponse({ url: apiUrl(app, "v1/portal/me"), status: 401 });
  app.monitor.expectFailedRequest(select);
  await app.open(`/privacy/${account.organizationSlug}`, { layout: "auth" });
  await page.getByTestId("portal-phone-option").click();
  await page.getByTestId("portal-phone").fill("+5511912345678");
  await page.getByTestId("portal-code-request").click();
  await page.getByTestId("portal-code").fill("123456");
  const verify = () => page.getByTestId("portal-code-verify").click();
  const error = page.getByTestId("portal-code-error");
  await actOffline(page, verify, error, app.t("errors.notSent"));
  await verify();
  await page.getByTestId("portal-unit-0").click();
  await expect(error).toHaveText(app.t("privacy.phone.unconfirmed"));
  await page.getByTestId("portal-code-again").click();
  await expect(page.getByTestId("portal-phone")).toBeFocused();
});

test("an unknown phone receives no message and sees the same code form and help", async ({ app, account, page }) => {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    const organization_id = await owner.organizationId();
    const destination = `+55119${randomInt(10000000, 100000000)}`;
    app.monitor.expectErrorResponse({ url: new URL("v1/portal/me", app.monitor.apiBase).href, status: 401 });
    await app.open(`/privacy/${account.organizationSlug}`, { layout: "auth" });
    await page.getByTestId("portal-phone-option").click();
    await page.getByTestId("portal-phone").fill(destination);
    const help = page.getByTestId("portal-code-help");
    await expect(help).toBeVisible();
    const before = (await help.textContent()) ?? "";
    expect(before.trim()).not.toBe("");
    await phoneDeliveries(
      { organization_id, destination, kind: "code" },
      async () => {
        const accepted = page.waitForResponse(
          (response) =>
            response.request().method() === "POST" &&
            response.url() === new URL("v1/portal/codes", app.monitor.apiBase).href,
        );
        await page.getByTestId("portal-code-request").click();
        const response = await accepted;
        expect(response.status()).toBe(202);
        expect(response.request().postDataJSON()).toEqual({
          organization_slug: account.organizationSlug,
          phone: destination,
          locale: app.locale,
        });
      },
      0,
    );
    await expect(page.getByTestId("portal-code")).toBeVisible();
    await expect(help).toHaveText(before);
    await expect(page.getByTestId("portal-code")).toHaveAttribute("type", "password");
    await rejectWrongCode(app, page, "123456");
    await expect(help).toHaveText(before);
    await expect(page.getByTestId("page-privacy-recover")).toHaveCount(0);
  } finally {
    await owner.dispose();
  }
});

test("a phone-only candidate can correct a wrong code and choose their unit", async ({ app, account, page }) => {
  const destination = `+55119${randomInt(10000000, 100000000)}`;
  const names = ["North", "South"].map((region) => `${region} ${destination.slice(-8)}`);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  let organization_id: string;
  try {
    organization_id = await owner.organizationId();
    for (const name of names) {
      const unit = await owner.createUnit(name);
      const id = await owner.createCandidate(unit, {
        fullName: "Ada Candidate",
        phone: destination,
        locale: app.locale,
      });
      if (name === names[1]) await owner.enrollCandidatePhone(unit, id);
    }
  } finally {
    await owner.dispose();
  }
  app.monitor.expectErrorResponse({ url: apiUrl(app, "v1/portal/me"), status: 401 });
  await app.open(`/privacy/${account.organizationSlug}`, { layout: "auth" });
  await page.getByTestId("portal-phone-option").click();
  const help = page.getByTestId("portal-code-help");
  const before = (await help.textContent()) ?? "";
  expect(before.trim()).not.toBe("");
  await page.getByTestId("portal-phone").fill(destination);
  const delivery = await phoneDeliveries(
    { organization_id, destination, kind: "code" },
    async () => {
      expect(
        await answerTo(page, "POST", apiUrl(app, "v1/portal/codes"), () =>
          page.getByTestId("portal-code-request").click(),
        ),
      ).toBe(202);
    },
    1,
  );
  if (!delivery) throw new Error("Missing phone delivery");
  await rejectWrongCode(app, page, delivery.code === "123456" ? "654321" : "123456");
  await page.getByTestId("portal-code").fill(delivery.code);
  await page.getByTestId("portal-code-verify").click();
  for (const name of names) await expect(page.getByRole("button", { name, exact: true })).toBeVisible();
  await expect(help).toHaveText(before);
  await expect(page.getByTestId("portal-phone-overview")).toHaveCount(0);
  const overview = page.waitForResponse(apiUrl(app, `v1/portal/me?locale=${app.locale}`));
  await page.getByRole("button", { name: names[1], exact: true }).click();
  const phone = (await (await overview).json()) as ApiPortalMe;
  expect(phone.controller.business_unit_name).toBe(names[1]);
  await expect(page.getByTestId("portal-phone-overview")).toBeVisible();
  expect(phone.grant_blocked_reason).toBe("shared_number");
  await expect(page.getByTestId("phone-grant-blocked")).toHaveText(app.t("privacy.phone.sharedNumber"));
  // Signed in: the help offers no sign-in code.
  await expect(help.getByRole("heading")).toHaveText(app.t("privacy.phone.otherHelp"));
  await expect(help.getByRole("listitem")).toHaveText([app.t("privacy.phone.requestHelp")]);
  await help.screenshot({ path: test.info().outputPath("signed-in-help.png"), animations: "disabled" });
  await expect(page.getByTestId("privacy-candidate-phone")).toHaveText(destination);
  await expect(page.getByTestId("privacy-candidate-email")).toHaveCount(0);
  await expect(page.getByTestId(/^consent-grant-/)).toHaveCount(0);
  await expect(page.getByTestId("privacy-evaluations")).toHaveCount(0);
  await expect(page.getByTestId("privacy-export-download")).toHaveCount(0);
  const days = phone.profile.response_days;
  await expect(page.getByTestId("privacy-requests")).toContainText(
    app.t("privacy.phone.policy", {
      exportDays: String(days.export),
      erasureDays: String(days.erasure),
      reviewDays: String(days.review),
    }),
  );
  const downloads: string[] = [];
  page.on("download", (file) => downloads.push(file.suggestedFilename()));
  const fileExport = () => page.getByTestId("phone-file-export").click();
  await actOffline(page, fileExport, page.getByTestId("phone-file-error"), app.t("errors.notSent"));
  const filing = page.waitForResponse(
    (r) => r.url() === apiUrl(app, "v1/portal/requests") && r.request().method() === "POST",
  );
  await page.getByTestId("phone-file-export").click();
  const response = await filing;
  expect(response.status()).toBe(201);
  const request = await response.json();
  expect(request).toMatchObject({ kind: "export", status: "awaiting_identity_check", due_at: null });
  await expect(page.getByTestId(`privacy-request-status-${request.id}`)).toHaveText(
    app.t("candidates.requests.statuses.awaiting_identity_check"),
  );
  const card = page.getByTestId(`privacy-request-${request.id}`);
  await expect(card.getByRole("definition")).toHaveCount(2);
  await expect(card.getByTestId(/due|overdue/)).toHaveCount(0);
  await expect(page.getByTestId(`privacy-confirm-${request.id}`)).toHaveCount(0);
  expect(downloads).toEqual([]);

  // A phone session is not told how complete an export was: the API leaves `completeness` out.
  await page.route(apiUrl(app, `v1/portal/me?locale=${app.locale}`), async (route) => {
    const answered = await route.fetch();
    const me: ApiPortalMe = await answered.json();
    const requests = me.requests.map(({ completeness: _, ...entry }) => ({ ...entry, status: "completed" }));
    await route.fulfill({ response: answered, json: { ...me, requests } });
  });
  await page.reload();
  await expect(page.getByTestId(`privacy-request-status-${request.id}`)).toHaveText(
    app.t("candidates.requests.statuses.completed"),
  );
  await expect(page.getByTestId("export-incomplete")).toHaveCount(0);
});

for (const scenario of [
  "export",
  "erasure",
  "replaced",
  "consent",
  "receipt-retry",
  "staff",
  "review",
  "stale-export",
  "stale-erasure",
  "held-completed",
  "held-lost",
  "held-scheduled",
  "held-retried",
] as const) {
  const consentScenario = scenario === "consent" || scenario === "receipt-retry";
  const staleFiling = scenario === "stale-export" || scenario === "stale-erasure";
  // The confirmation from the request list, while its session ends or changes under it.
  const held = scenario.startsWith("held-");
  const kind = consentScenario
    ? "consent"
    : scenario === "erasure" || scenario === "stale-erasure" || held
      ? "erasure"
      : "export";
  const title = held
    ? `an erasure confirmed from the request list outlives its overview: ${scenario.slice("held-".length)}`
    : staleFiling
      ? `refresh a stale phone session before filing ${kind}`
      : scenario === "review"
        ? "a completed human review reveals its answer only after email sign-in"
        : scenario === "staff"
          ? "staff check identity and complete a waiting phone export"
          : scenario === "receipt-retry"
            ? "a phone grant receipt survives a failed overview only in its original session"
            : consentScenario
              ? "a fresh code after staff verification allows consent, a receipt and withdrawal"
              : scenario === "replaced"
                ? "a delayed phone request export cannot download after the email session changes"
                : `file ${kind} by phone and confirm from the emailed link`;
  test(title, async ({ app, account, page }) => {
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const destination = `+55119${randomInt(10000000, 100000000)}`;
    const otherPhone = `+55219${randomInt(10000000, 100000000)}`;
    const email = uniqueEmail(account, "candidate");
    const slug = account.organizationSlug;
    const url = (path: string) => apiUrl(app, `v1/portal/${path}`);
    async function switchDuringWrite(endpoint: string, button: string, target: typeof app.locale) {
      let release!: () => void;
      const held = new Promise<void>((resolve) => {
        release = resolve;
      });
      await page.route(
        endpoint,
        async (route) => {
          await held;
          await route.continue();
        },
        { times: 1 },
      );
      const outgoing = page.waitForRequest(endpoint);
      try {
        await page.getByTestId(button).click();
        await outgoing;
        const read = page.waitForResponse(url(`me?locale=${target}`));
        await app.switchLocale(target);
        const before: ApiPortalMe = await (await read).json();
        await expect(page.getByTestId("privacy-notice-text")).toHaveAttribute("lang", target);
        await expect(page.getByTestId(button)).toBeVisible();
        await expect(page.getByTestId(button)).toBeDisabled();
        return before;
      } finally {
        release();
      }
    }
    const post = (path: string) =>
      page.waitForResponse((response) => response.url() === url(path) && response.request().method() === "POST");
    const name = `Workforce Rights ${destination.slice(-8)}`;
    let unit: string;
    let id: string;
    let organization_id: string;
    try {
      organization_id = await owner.organizationId();
      unit = await owner.createUnit(name, { countryCode: scenario === "review" ? "US" : "BR" });
      id = await owner.createCandidate(unit, {
        fullName: "Ada Candidate",
        ...(scenario === "review" ? { countryCode: "BR" } : {}),
        email,
        phone: destination,
        locale: app.locale,
      });
      if (staleFiling)
        await owner.createCandidate(unit, {
          fullName: "Second Candidate",
          phone: otherPhone,
          locale: app.locale,
        });
      if (consentScenario) await owner.setPrivacyContact(unit, "rights@example.org");
    } finally {
      await owner.dispose();
    }
    const link = await emailedPortalLink(email, slug);
    const answer = "We reviewed your application by hand.";
    let reviewId = "";
    if (scenario === "review") {
      const candidate = await CandidatePortalApi.signIn(app.monitor.appOrigin, link);
      try {
        reviewId = await candidate.requestReview("human_review", "Please review my application.");
      } finally {
        await candidate.dispose();
      }
      const reviewer = await OwnerApi.signIn(app.monitor.appOrigin, account);
      try {
        await reviewer.resolveReview(unit, reviewId, { resolution: "confirmed", response: answer });
      } finally {
        await reviewer.dispose();
      }
    }
    app.monitor.expectErrorResponse({ url: url("me"), status: 401 });
    await app.open(`/privacy/${slug}`, { layout: "auth" });
    await page.getByTestId("portal-phone-option").click();
    await page.getByTestId("portal-phone").fill(destination);
    const delivery = await phoneDeliveries(
      { organization_id, destination, kind: "code" },
      async () => {
        expect(await answerTo(page, "POST", url("codes"), () => page.getByTestId("portal-code-request").click())).toBe(
          202,
        );
      },
      1,
    );
    if (!delivery) throw new Error("Missing phone delivery");
    const input = page.getByTestId("portal-code");
    await expect(input).toHaveAttribute("type", "password");
    await input.fill(delivery.code);
    const overview = page.waitForResponse(
      (response) => response.url() === url(`me?locale=${app.locale}`) && response.status() === 200,
    );
    await page.getByTestId("portal-code-verify").click();
    const phone = (await (await overview).json()) as ApiPortalMe;
    await expect(page.getByTestId("portal-phone-overview")).toBeVisible();
    if (scenario === "review") {
      // The US unit has 45 days, but the Brazilian resident's review is due in 15.
      expect(phone.profile.response_days.review).toBe(45);
      const review = phone.requests.find((request) => request.id === reviewId);
      if (!review) throw new Error("Missing completed review");
      expect(review.due_at).toBeNull();
      const due = new Date(review.created_at);
      due.setUTCDate(due.getUTCDate() + 15);
      const date = new Intl.DateTimeFormat(app.locale, { dateStyle: "medium", timeZone: "UTC" }).format(due);
      await expect(page.getByTestId("privacy-requests")).not.toContainText(date);
      await expect(page.getByTestId(`privacy-request-status-${reviewId}`)).toHaveText(
        app.t("candidates.requests.statuses.completed"),
      );
      expect(JSON.stringify(phone)).not.toContain(answer);
      await expect(page.locator("body")).not.toContainText(answer);
      const detail = page.getByTestId(`privacy-request-link-${reviewId}`);
      await expect(detail).toHaveCount(0);
      await page.getByTestId("privacy-sign-out").click();
      await expect(page.getByTestId("privacy-signed-out")).toBeVisible();
      const next = (await messageCount(email)) + 1;
      await requestPortalLinkOnPage(app, email);
      const fresh = await emailedPortalLink(email, slug, next);
      await page.goto(fresh.toString());
      await detail.click();
      await expect(page.getByTestId("privacy-request-detail-due")).toHaveText(date);
      await expect(page.getByTestId("privacy-request-detail-response")).toHaveText(answer);
      return;
    }
    expect(phone.candidate).toBeNull();
    await expect(page.getByTestId("privacy-candidate")).toHaveCount(0);
    const privacy = page.getByTestId("privacy-notice-text");
    await expect(privacy).toHaveAttribute("lang", app.locale);
    const recipient = consentScenario ? "rights@example.org" : phone.controller.organization_name;
    const retention = phone.notices.privacy.text.split("\n").find((line) => line.endsWith(`${recipient}.`));
    expect(retention).toBeTruthy();
    await expect(privacy).toContainText((retention ?? "").replaceAll("**", ""));
    await expect(privacy).not.toContainText("mailto:");
    if (consentScenario) {
      expect(phone.can_grant_consent).toBe(false);
      await expect(page.getByTestId(/^consent-grant-/)).toHaveCount(0);
      const filing = post("requests");
      await page.getByTestId("phone-file-export").click();
      const entry = await (await filing).json();
      expect(entry).toMatchObject({ kind: "export", status: "awaiting_identity_check" });
      await expect(page.getByTestId(`privacy-request-${entry.id}`)).toBeVisible();
      await openCandidate(page, app, unit, name, id);
      await page.getByTestId("request-identity").click();
      await page.getByTestId("request-via").selectOption("in_person");
      await page.getByTestId("request-identity-checked").click();
      await page.getByTestId("request-phone-checked").click();
      const attest = () => page.getByTestId("request-check-submit").click();
      await actOffline(page, attest, page.getByTestId("request-check-error"), app.t("errors.notSent"));
      const checked = page.waitForResponse(
        apiUrl(app, `v1/business-units/${unit}/privacy-requests/${entry.id}/identity-check`),
      );
      await page.getByTestId("request-check-submit").click();
      const check = await checked;
      expect(check.ok()).toBe(true);
      expect(check.request().postDataJSON()).toMatchObject({ phone_checked: true, phone_revision: expect.any(Number) });
      const old = page.waitForResponse(url(`me?locale=${app.locale}`));
      await page.goto(`/privacy/${slug}`);
      expect(await (await old).json()).toMatchObject({
        session_reference: phone.session_reference,
        can_grant_consent: false,
        grant_blocked_reason: "sign_in_again",
      });
      await expect(page.getByTestId("phone-grant-blocked")).toHaveText(app.t("privacy.phone.newCode"));
      await expect(page.getByTestId(/^consent-grant-/)).toHaveCount(0);
      await page.getByTestId("privacy-sign-out").click();
      await expect(page.getByTestId("privacy-signed-out")).toBeVisible();
      await page.getByTestId("portal-phone-option").click();
      await page.getByTestId("portal-phone").fill(destination);
      const freshCode = await phoneDeliveries(
        { organization_id, destination, kind: "code" },
        async () => {
          expect(
            await answerTo(page, "POST", url("codes"), () => page.getByTestId("portal-code-request").click()),
          ).toBe(202);
        },
        1,
      );
      if (!freshCode) throw new Error("Missing fresh sign-in code");
      await input.fill(freshCode.code);
      const freshRead = page.waitForResponse(url(`me?locale=${app.locale}`));
      await page.getByTestId("portal-code-verify").click();
      const fresh: ApiPortalMe = await (await freshRead).json();
      expect(fresh.session_reference).not.toBe(phone.session_reference);
      expect(fresh.can_grant_consent).toBe(true);
      await expect(page.getByTestId("privacy-candidate-phone")).toHaveText(destination);
      await expect(page.getByTestId("privacy-candidate-email")).toHaveText(email);
      await expect(page.getByTestId("phone-grant-blocked")).toHaveCount(0);
      const locale = app.locale === "en-US" ? "pt-BR" : "en-US";
      const switched = page.waitForResponse(url(`me?locale=${locale}`));
      await app.switchLocale(locale);
      const localized: ApiPortalMe = await (await switched).json();
      expect(localized.notices.ai_scoring.sha256).not.toBe(fresh.notices.ai_scoring.sha256);
      for (const purpose of ["privacy", "ai_scoring"] as const) {
        const region = purpose === "privacy" ? privacy : page.getByTestId("consent-notice-ai_scoring");
        await expect(region).toHaveAttribute("lang", locale);
        const heading = localized.notices[purpose].text.split("\n")[0]?.replace(/^#+\s*/, "");
        if (!heading) throw new Error("Missing notice heading");
        await expect(region.getByRole("heading").first()).toHaveText(heading);
      }
      const endpoint = url("consents/ai_scoring");
      if (scenario === "receipt-retry") {
        const overview = url(`me?locale=${locale}`);
        app.monitor.expectErrorResponse({ url: overview, status: 503 });
        let failures = 0;
        await page.route(
          overview,
          (route) => {
            failures++;
            return route.fulfill({ status: 503, json: { status: 503, title: "Service Unavailable" } });
          },
          { times: 3 },
        );
        const grant = page.waitForResponse((r) => r.url() === endpoint && r.request().method() === "PUT");
        await page.getByTestId("consent-grant-ai_scoring").click();
        expect((await grant).status()).toBe(200);
        const { receipt } = await (await grant).json();
        const proof = page.getByTestId("phone-receipt-ai_scoring");
        await expect(page.getByTestId("privacy-portal-error")).toBeVisible({ timeout: 15000 });
        expect(failures).toBe(3);
        await expect(proof).toHaveCount(0);
        await page.getByTestId("privacy-portal-error-retry").click();
        await expect(proof.getByTestId("consent-receipt-id")).toHaveText(receipt.consent_id);
        await expect(proof.getByTestId("consent-receipt-expires-at")).toHaveCount(0);

        // Change just the session, leaving the same candidate and active ledger row.
        await page.route(url(`me?locale=${app.locale}`), async (route) => {
          const response = await route.fetch();
          const data: ApiPortalMe = await response.json();
          expect(data.consents.ai_scoring.receipt_id).toBe(receipt.consent_id);
          await route.fulfill({ response, json: { ...data, session_reference: phone.session_reference } });
        });
        await app.switchLocale(app.locale);
        await expect(page.getByTestId("privacy-notice-text")).toHaveAttribute("lang", app.locale);
        await expect(page.getByTestId("consent-withdraw-ai_scoring")).toBeVisible();
        await expect(proof).toHaveCount(0);
        return;
      }
      for (const action of ["grant", "withdraw"] as const) {
        const result = page.waitForResponse((r) => r.url() === endpoint && r.request().method() === "PUT");
        const request = page.waitForRequest((r) => r.url() === endpoint && r.method() === "PUT");
        const button = `consent-${action}-ai_scoring`;
        if (action === "grant") {
          const before = await switchDuringWrite(endpoint, button, app.locale);
          expect(before.session_reference).toBe(fresh.session_reference);
          expect(before.consents.ai_scoring.status).not.toBe("active");
        } else {
          await page.getByTestId(button).click();
        }
        expect((await result).status()).toBe(200);
        expect((await request).postDataJSON()).toMatchObject({
          action,
          session_reference: fresh.session_reference,
          notice_sha256: (action === "grant" ? localized : fresh).notices.ai_scoring.sha256,
        });
        const receipt = (await (await result).json()).receipt;
        if (action === "grant") {
          expect(receipt.notice.locale).toBe(locale);
          const proof = page.getByTestId("phone-receipt-ai_scoring");
          await expect(proof.getByTestId("consent-receipt-id")).toHaveText(receipt.consent_id);
          await expect(proof.getByTestId("consent-receipt-notice-hash")).toHaveText(
            localized.notices.ai_scoring.sha256,
          );
          await expect(proof.getByTestId("consent-receipt-expires-at")).toHaveCount(0);
        }
        if (action === "withdraw") await expect(page.getByTestId("phone-receipt-ai_scoring")).toHaveCount(0);
        await expect(page.getByTestId("consent-status-ai_scoring")).toHaveText(
          translate(
            app.locale,
            action === "grant" ? "privacy.consents.status.active" : "privacy.consents.status.withdrawn",
          ),
        );
        await expect(page.getByTestId(/^consent-expires-/)).toHaveCount(0);
        await expect(page.getByTestId(/^consent-receipt-link-/)).toHaveCount(0);
      }
      return;
    }
    expect(phone.can_grant_consent).toBe(false);
    await expect(page.getByTestId("phone-grant-blocked")).toBeVisible();
    await expect(page.getByTestId(/^consent-grant-/)).toHaveCount(0);
    await expect(page.getByTestId(/^consent-expires-/)).toHaveCount(0);
    await expect(page.getByTestId("consent-notice-ai_scoring")).toHaveAttribute("lang", app.locale);
    if (staleFiling) {
      const headers = { Origin: app.monitor.appOrigin, "x-forwarded-for": testClientAddress() };
      let challenge_token = "";
      const second = await phoneDeliveries(
        { organization_id, destination: otherPhone, kind: "code" },
        async () => {
          const asked = await page.request.post(url("codes"), {
            headers,
            data: { organization_slug: slug, phone: otherPhone, locale: app.locale },
          });
          expect(asked.status()).toBe(202);
          challenge_token = (await asked.json()).challenge_token;
        },
        1,
      );
      if (!second) throw new Error("Missing replacement delivery");
      const verified = await page.request.post(url("codes/verify"), {
        headers,
        data: { challenge_token, code: second.code },
      });
      expect(verified.status()).toBe(200);
      const fresh = (await verified.json()) as ApiPortalMe;
      expect(fresh.session_reference).not.toBe(phone.session_reference);
      const submissions: unknown[] = [];
      const downloads: string[] = [];
      page.on("request", (r) => {
        if (r.url() === url("requests") && r.method() === "POST") submissions.push(r.postDataJSON());
      });
      page.on("download", (file) => downloads.push(file.suggestedFilename()));
      const file = () => page.getByTestId(`phone-file-${kind}`).click();
      app.monitor.expectErrorResponse({ url: url("requests"), status: 409 });
      expect(await answerTo(page, "POST", url("requests"), file)).toBe(409);
      await expect(page.getByTestId("privacy-session-changed")).toHaveText(app.t("privacy.request.sessionChanged"));
      await expect(page.getByTestId("portal-phone-overview")).toHaveCount(0);
      await expect(page.getByTestId("privacy-erasure-receipt-id")).toHaveCount(0);
      await page.getByTestId("privacy-refresh-overview").click();
      await expect(page.getByTestId("portal-phone-overview")).toBeVisible();
      await expect(page.getByTestId("privacy-requests-empty")).toBeVisible();
      const previous = { kind, session_reference: phone.session_reference };
      expect(submissions).toEqual([previous]);
      const created = post("requests");
      await file();
      const result = await created;
      expect(result.status()).toBe(201);
      await expect(page.getByTestId(`privacy-request-${(await result.json()).id}`)).toBeVisible();
      expect(submissions).toEqual([previous, { kind, session_reference: fresh.session_reference }]);
      expect(downloads).toEqual([]);
      return;
    }
    if (scenario === "erasure") {
      // A lost erasure request stays unconfirmed after an export succeeds and the browser goes offline.
      const error = page.getByTestId("phone-file-error");
      app.monitor.expectFailedRequest(url("requests"));
      await page.route(url("requests"), (route) => route.abort("connectionreset"), { times: 1 });
      await page.getByTestId("phone-file-erasure").click();
      await expect(error).toHaveText(app.t("privacy.phone.fileError"));
      // Answered here, so the journey below still starts with no request.
      await page.route(url("requests"), (route) => route.fulfill({ status: 201, json: {} }), { times: 1 });
      await page.getByTestId("phone-file-export").click();
      await expect(error).toHaveCount(0);
      await expect(page.getByTestId("phone-file-erasure")).toBeEnabled();
      const erase = () => page.getByTestId("phone-file-erasure").click();
      await actOffline(page, erase, error, app.t("privacy.phone.fileError"));
    }
    const filed = post("requests");
    let filingCount = 0;
    page.on("request", (r) => {
      if (r.url() === url("requests") && r.method() === "POST") filingCount++;
    });
    const switchWhileFiling = scenario === "export" || scenario === "erasure";
    if (switchWhileFiling) {
      const target = app.locale === "en-US" ? "pt-BR" : "en-US";
      const before = await switchDuringWrite(url("requests"), `phone-file-${kind}`, target);
      expect(before.session_reference).toBe(phone.session_reference);
      expect(before.requests).toHaveLength(0);
    } else {
      await page.getByTestId(`phone-file-${kind}`).click();
    }
    const response = await filed;
    expect(response.status()).toBe(201);
    expect(response.request().postDataJSON()).toEqual({ kind, session_reference: phone.session_reference });
    const request = (await response.json()) as { id: string };
    expect(request).toMatchObject({ kind, status: "awaiting_identity_check" });
    await expect(page.getByTestId(`privacy-request-${request.id}`)).toBeVisible();
    await expect(page.getByTestId(`privacy-request-${request.id}`)).toHaveAttribute(
      "data-status",
      "awaiting_identity_check",
    );
    expect(filingCount).toBe(1);
    if (switchWhileFiling) {
      await app.switchLocale(app.locale);
      await expect(privacy).toHaveAttribute("lang", app.locale);
    }
    const confirm = page.getByTestId(`privacy-confirm-${request.id}`);
    await expect(confirm).toHaveCount(0);
    await page.getByTestId("privacy-sign-out").click();
    await expect(page.getByTestId("privacy-signed-out")).toBeVisible();
    if (scenario === "staff") {
      await openCandidate(page, app, unit, name, id);
      const complete = page.getByTestId("request-complete");
      await expect(page.getByTestId("request-identity")).toBeVisible();
      await expect(complete).toHaveCount(0);
      await page.getByTestId("request-identity").click();
      await expect(page.getByRole("dialog")).toContainText(request.id);
      await expect(page.getByRole("dialog")).toHaveCSS("padding", "24px");
      await expect(page.getByRole("dialog")).toHaveCSS("row-gap", "16px");
      await expect(page.getByTestId("request-via")).toHaveAccessibleName(app.t("privacy.staffPhone.via"));
      await page.screenshot({ path: test.info().outputPath("identity-check-dialog.png"), animations: "disabled" });
      await page.getByTestId("request-via").selectOption("in_person");
      await expect(page.getByTestId("request-identity-checked")).not.toBeChecked();
      await page.getByTestId("request-identity-checked").click();
      const checked = page.waitForResponse(
        apiUrl(app, `v1/business-units/${unit}/privacy-requests/${request.id}/identity-check`),
      );
      await page.getByTestId("request-check-submit").click();
      expect((await checked).ok()).toBe(true);
      await complete.click();
      await expect(page.getByRole("dialog")).toContainText(request.id);
      await expect(page.getByRole("dialog")).toHaveCSS("padding", "24px");
      await expect(page.getByRole("dialog")).toHaveCSS("row-gap", "16px");
      await page.screenshot({ path: test.info().outputPath("export-dialog.png"), animations: "disabled" });
      const downloaded = page.waitForEvent("download");
      await page.getByTestId("request-complete-confirm").click();
      expect(JSON.parse(await readFile(await (await downloaded).path(), "utf8")).candidate.email).toBe(email);
      await app.open("/settings/privacy");
      await expect(page.getByTestId(`privacy-register-row-${request.id}`)).toHaveAttribute("data-status", "completed");
      return;
    }
    const opened = post("sessions");
    await page.goto(link.toString());
    const session = (await (await opened).json()) as PortalMe;
    expect(session.session_reference).not.toBe(phone.session_reference);
    if (held) {
      const endpoint = url(`requests/${request.id}/confirm`);
      const problem = (status: number, type = "about:blank") => ({
        status,
        contentType: "application/problem+json",
        json: { type, title: "Problem", status },
      });
      const answerOnce = async (status: number, type?: string) => {
        app.monitor.expectErrorResponse({ url: endpoint, status });
        await page.route(endpoint, (route) => route.fulfill(problem(status, type)), { times: 1 });
      };
      const scheduledAnswer = {
        status: 200,
        json: {
          request_id: request.id,
          status: "scheduled",
          execute_after: "2031-01-01T00:00:00Z",
          notice: "Scheduled",
        },
      };
      const focusAgain = () => page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
      const erase = async () => {
        await confirm.click();
        await page.getByTestId("privacy-confirm-erase").click();
        await expect(page.getByRole("alertdialog")).toHaveCount(0);
      };
      // Nothing on the page may deny a change, or show the candidate of the overview that is gone.
      const expectNoOverview = async () => {
        await expect(page.getByText(app.t("privacy.request.sessionEnded"))).toHaveCount(0);
        await expect(page.getByText(email)).toHaveCount(0);
        await expect(page.getByTestId("privacy-portal")).toHaveCount(0);
      };
      await expect(confirm).toBeVisible();
      const failure = page.getByTestId("privacy-confirm-error");
      const loseAnswer = async () => {
        await answerOnce(500);
        await erase();
        await expect(failure).toHaveText(app.t("privacy.erase.unconfirmedDescription"));
      };

      if (scenario === "held-retried") {
        const signedOutForm = page.getByTestId("privacy-request-form");
        const unconfirmed = page.getByTestId("privacy-erase-unconfirmed");
        // A lost answer, then a scheduled erasure: the later answer settles the lost one, so the
        // session ending afterwards shows the request form.
        await loseAnswer();
        await page.route(endpoint, (route) => route.fulfill(scheduledAnswer), { times: 1 });
        expect(await answerTo(page, "GET", url("me"), erase)).toBe(200);
        await expect(confirm).toBeEnabled();
        app.monitor.expectErrorResponse({ url: url("me"), status: 401 });
        await page.route(url("me"), (route) => route.fulfill(problem(401)), { times: 1 });
        await focusAgain();
        await expect(signedOutForm).toBeVisible();
        await expect(unconfirmed).toHaveCount(0);
        // That 401 made the browser forget which organization its session is for, so signing in
        // again goes through an emailed link, as it does for a person.
        const signInAgain = async () => {
          const next = (await messageCount(email)) + 1;
          await requestPortalLinkOnPage(app, email);
          await page.goto((await emailedPortalLink(email, slug, next)).toString());
          await expect(confirm).toBeVisible();
        };
        await signInAgain();

        // A lost answer, then a read that answers: the session outlived the attempt, so signing
        // out shows the signed-out page.
        await loseAnswer();
        expect(await answerTo(page, "GET", url("me"), focusAgain)).toBe(200);
        app.monitor.expectErrorResponse({ url: url("me"), status: 401 });
        await page.getByTestId("privacy-sign-out").click();
        await expect(page.getByTestId("privacy-signed-out")).toBeVisible();
        await expect(unconfirmed).toHaveCount(0);
        await signInAgain();

        // The page is reached with a notice in its address.
        await page.goto(`${new URL(page.url()).pathname}?notice=session-ended`);
        await expect(confirm).toBeVisible();

        // A lost answer, then a completed erasure: the way out of the receipt is the request form.
        await loseAnswer();
        await erase();
        await expect(page.getByTestId("privacy-erasure-receipt")).toBeVisible();
        app.monitor.expectErrorResponse({ url: url("me"), status: 401 });
        await page.getByTestId("privacy-erasure-receipt-back").click();
        await expect(signedOutForm).toBeVisible();
        await expect(unconfirmed).toHaveCount(0);
        // The notice does not survive the erasure.
        await expect(page).not.toHaveURL(/notice=/);
        return;
      }

      if (scenario === "held-scheduled") {
        // Another session takes over: the confirmation is cancelled and its overview is gone.
        const release = latch();
        await page.route(
          endpoint,
          async (route) => {
            await release.opened;
            await route.abort("aborted");
          },
          { times: 1 },
        );
        const cancelled = page.waitForEvent("requestfailed", (r) => r.url() === endpoint);
        app.monitor.expectFailedRequest(endpoint);
        await erase();
        await replacePortalSession(app, account, email, (await messageCount(email)) + 1);
        await focusAgain();
        expect((await cancelled).failure()?.errorText).toContain("ABORTED");
        release.open();
        await expect(confirm).toBeEnabled();
        await expect(page.getByTestId("privacy-confirm-error")).toHaveCount(0);

        // A second attempt after a lost answer stays unconfirmed, whether it answers that the
        // session ended or that another one replaced it.
        for (const [status, type] of [
          [401, undefined],
          [409, "urn:talvoro:problem:portal-session-changed"],
        ] as const) {
          await loseAnswer();
          await answerOnce(status, type);
          await erase();
          await expect(page.getByTestId("privacy-erase-unconfirmed")).toBeVisible();
          await expectNoOverview();
          await page.getByTestId("privacy-erase-unconfirmed-check").click();
          await expect(confirm).toBeVisible();
        }

        // The next session knows nothing of a lost answer: offline, it only says nothing was sent.
        await loseAnswer();
        await replacePortalSession(app, account, email, (await messageCount(email)) + 1);
        await focusAgain();
        await expect(failure).toHaveCount(0);
        await actOffline(page, erase, failure, app.t("errors.notSent"));

        // The API accepts a scheduled erasure, and the overview read that follows answers 401.
        app.monitor.expectErrorResponse({ url: url("me"), status: 401 });
        await page.route(endpoint, async (route) => {
          await page.route(url("me"), (read) => read.fulfill(problem(401)));
          await route.fulfill(scheduledAnswer);
        });
        await erase();
        await expect(page.getByTestId("privacy-erasure-scheduled-id")).toHaveText(request.id);
        await expectNoOverview();
        return;
      }

      const proceed = latch();
      const committed = latch();
      const release = latch();
      await page.route(endpoint, async (route) => {
        await proceed.opened;
        const response = await route.fetch();
        expect(response.status()).toBe(200);
        committed.open();
        await release.opened;
        await (scenario === "held-lost" ? route.abort("connectionreset") : route.fulfill({ response }));
      });
      await erase();
      await expect(confirm).toBeDisabled();

      // A 401 of the applications read stays inside its own section.
      const applications = url("applications");
      app.monitor.expectErrorResponse({ url: applications, status: 401 });
      await page.route(applications, (route) => route.fulfill(problem(401)));
      await focusAgain();
      await expect(page.getByTestId("privacy-applications-error")).toBeVisible();
      await expect(confirm).toBeDisabled();
      await page.unroute(applications);

      proceed.open();
      await committed.opened;
      // The focus also reads the submissions to confirm, with the session the erasure ended.
      app.monitor.expectErrorResponse({ url: url("application-submissions"), status: 401 });
      app.monitor.expectErrorResponse({ url: url("me"), status: 401 });
      expect(await answerTo(page, "GET", url("me"), focusAgain)).toBe(401);
      await expect(page.getByTestId("privacy-erase-waiting")).toBeVisible();
      await expectNoOverview();

      // A page loaded afterwards knows nothing of the erasure: it must not say what changed.
      const expectNoClaimAfterReload = async () => {
        const home = new URL(page.url()).pathname;
        for (const [path, read] of [
          [`${home}/erase`, "me"],
          [`${home}/requests/${request.id}`, `requests/${request.id}`],
        ] as const) {
          app.monitor.expectErrorResponse({ url: url(read), status: 401 });
          await page.goto(path);
          await expect(page.getByText(app.t("privacy.request.sessionEnded"))).toBeVisible();
          await expect(page.getByText(/Nothing was changed|Nada foi alterado/)).toHaveCount(0);
        }
      };
      if (scenario === "held-completed") {
        release.open();
        await expect(page.getByTestId("privacy-erasure-receipt")).toBeVisible();
        await expectNoClaimAfterReload();
        return;
      }
      app.monitor.expectFailedRequest(endpoint);
      release.open();
      await expect(page.getByTestId("privacy-erase-unconfirmed")).toBeVisible();
      expect(await answerTo(page, "GET", url("me"), focusAgain)).toBe(401);
      await expect(page.getByTestId("privacy-erase-unconfirmed")).toBeVisible();
      await expectNoOverview();
      await expectNoClaimAfterReload();
      return;
    }
    if (scenario === "replaced") {
      const downloads: string[] = [];
      page.on("download", (file) => downloads.push(file.suggestedFilename()));
      const endpoint = url(`requests/${request.id}/confirm`);
      const cancelled = page.waitForEvent("requestfailed", (r) => r.url() === endpoint);
      let release!: () => void;
      const held = new Promise<void>((resolve) => {
        release = resolve;
      });
      let finished!: () => void;
      const settled = new Promise<void>((resolve) => {
        finished = resolve;
      });
      await page.route(
        endpoint,
        async (route) => {
          const answer = await route.fetch();
          expect(answer.status()).toBe(200);
          expect(route.request().postDataJSON()).toEqual({
            confirm: true,
            session_reference: session.session_reference,
          });
          const replacement = await replacePortalSession(app, account, email, (await messageCount(email)) + 1);
          expect(replacement.session_reference).not.toBe(session.session_reference);
          const read = page.waitForResponse(url("me"));
          await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
          expect((await (await read).json()).session_reference).toBe(replacement.session_reference);
          await held;
          try {
            await route.fulfill({ response: answer });
          } finally {
            finished();
          }
        },
        { times: 1 },
      );
      await confirm.click();
      try {
        await expect(confirm).toHaveCount(0);
        expect((await cancelled).failure()?.errorText).toContain("ABORTED");
      } finally {
        release();
      }
      await settled;
      await expect(page.getByTestId("privacy-export-done")).toHaveCount(0);
      await expect(page.getByTestId("privacy-erasure-receipt-id")).toHaveCount(0);
      expect(downloads).toEqual([]);
      return;
    }
    if (kind === "erasure") {
      const endpoint = url(`requests/${request.id}/confirm`);
      const error = page.getByTestId("privacy-confirm-error");
      const erase = async () => {
        await confirm.click();
        await page.getByTestId("privacy-confirm-erase").click();
        // A dialog opened again while it closes comes back under its own overlay.
        await expect(page.getByRole("alertdialog")).toHaveCount(0);
      };
      // Offline only once the button is there: the answer to the session read can arrive before the page shows it.
      await expect(confirm).toBeVisible();
      await actOffline(page, erase, error, app.t("errors.notSent"));
      app.monitor.expectFailedRequest(endpoint);
      await page.route(endpoint, (route) => route.abort("connectionreset"), { times: 1 });
      await erase();
      await expect(error).toHaveText(app.t("privacy.erase.unconfirmedDescription"));
      await actOffline(page, erase, error, app.t("privacy.erase.unconfirmedDescription"));
      // This page cannot tell whether that attempt ran, so it would not say that another session's
      // refusal changed nothing (the held scenarios). A page loaded afresh knows of no attempt.
      await page.reload();
    }
    const path = `requests/${request.id}/confirm`;
    const submissions: unknown[] = [];
    const downloads: string[] = [];
    page.on("request", (outgoing) => {
      if (outgoing.url() === url(path) && outgoing.method() === "POST") submissions.push(outgoing.postDataJSON());
    });
    page.on("download", (file) => downloads.push(file.suggestedFilename()));
    const submit = async () => {
      await confirm.click();
      if (kind === "erasure") await page.getByTestId("privacy-confirm-erase").click();
    };

    // A second tab replaces the cookie while the original overview stays on screen.
    await expect(confirm).toBeVisible();
    const replacement = await replacePortalSession(app, account, email, (await messageCount(email)) + 1);
    expect(replacement.session_reference).not.toBe(session.session_reference);
    app.monitor.expectErrorResponse({ url: url(path), status: 409 });
    expect(await answerTo(page, "POST", url(path), submit)).toBe(409);
    await expect(page.getByTestId("privacy-session-changed")).toHaveText(app.t("privacy.request.sessionChanged"));
    await expect(confirm).toHaveCount(0);
    await expect(page.getByTestId("privacy-erasure-receipt-id")).toHaveCount(0);
    await page.getByTestId("privacy-refresh-overview").click();
    await expect(confirm).toBeVisible();
    const stale = { confirm: true, session_reference: session.session_reference };
    expect(submissions).toEqual([stale]);
    expect(downloads).toEqual([]);

    // A partial file is the real one with its completeness members replaced.
    if (kind === "export") {
      await page.route(
        url(path),
        async (route) => {
          const response = await route.fetch();
          await route.fulfill({
            response,
            json: { ...(await response.json()), status: "partial", offers_status: "partial", omitted: [] },
          });
        },
        { times: 1 },
      );
    }
    const confirmed = post(path);
    const download = kind === "export" ? page.waitForEvent("download") : null;
    await submit();
    const result = await confirmed;
    expect(result.status()).toBe(200);
    expect(submissions).toEqual([stale, { confirm: true, session_reference: replacement.session_reference }]);
    if (download) {
      const file = await download;
      expect(JSON.parse(await readFile(await file.path(), "utf8")).candidate.email).toBe(email);
      await expect(page.getByTestId(`privacy-request-${request.id}`).getByTestId("export-incomplete")).toHaveText(
        [
          app.t("privacy.incomplete.candidate.uncounted"),
          app.t("privacy.incomplete.candidate.offers"),
          app.t("privacy.incomplete.candidate.rest"),
        ].join(" "),
      );
    } else {
      await expect(page.getByTestId("privacy-erasure-receipt-id")).toHaveText(request.id);
    }
  });
}
