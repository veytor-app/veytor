/**
 * The candidate privacy portal: sign-in by magic link and consent (consent, privacy, and AI audit
 * spec §7.3, §7.4, §9 S4), against the real API through the one-origin static server, with the
 * emailed links read from the local Mailpit (`support/mailpit.ts`). Each scenario creates its own
 * candidate through the staff API, never the database, and sends its link requests from a client
 * address of its own, so the link limits never cross scenarios or projects. Runs in every project:
 * `en-US` and `pt-BR`, Light and Dark.
 *
 * The magic link's token travels only in the URL fragment and in a request body (spec §4): the
 * scenario checks that it leaves the address bar and the history entry at once, and never reaches
 * a request URL or the console.
 */
import type { Page, Request } from "@playwright/test";

import type { E2eAccount } from "./support/accounts";
import { type AppDriver, expect, test } from "./support/app-test";
import { testClientAddress, useOwnClientAddress } from "./support/client-address";
import { emailedPortalLink, linkToken } from "./support/mailpit";
import { actOffline } from "./support/offline";
import {
  answerTo,
  apiUrl,
  capabilitiesUrl,
  type PortalMe,
  portalHomeUrls,
  screenshot,
  signInToPortal,
  submissionsUrl,
} from "./support/portal";
import { OwnerApi, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";

type ConsentReceipt = { notice: { pack: string; version: number; locale: string; sha256: string } };

const PURPOSES = ["ai_scoring", "interview_recording", "talent_pool"] as const;

/** Collects every console line of the page, to prove a token never reaches one. */
function consoleLines(page: Page): string[] {
  const lines: string[] = [];
  page.on("console", (message) => lines.push(message.text()));
  return lines;
}

/** The request's JSON body. */
function body(request: Request): Record<string, unknown> {
  return (request.postDataJSON() ?? {}) as Record<string, unknown>;
}

/** The token left the address bar and the history entry, and never reached a request URL or the console. */
async function expectTokenKeptOutOfUrls(app: AppDriver, path: string, token: string, console: string[]) {
  const { page } = app;
  await expect(page).toHaveURL(new URL(path, app.monitor.appOrigin).toString());
  expect(await page.evaluate(() => window.location.hash)).toBe("");
  expect(await page.evaluate(() => JSON.stringify(window.history.state) ?? "")).not.toContain(token);
  expect(
    app.monitor.requests.filter((url) => url.includes(token)),
    "request URLs with the token",
  ).toEqual([]);
  expect(
    console.filter((line) => line.includes(token)),
    "console lines with the token",
  ).toEqual([]);
}

/** Opens the portal's request page without a portal session: `GET /v1/portal/me` answers `401`. */
async function openRequestPage(app: AppDriver, organizationSlug: string): Promise<void> {
  app.monitor.expectErrorResponse({ url: apiUrl(app, "v1/portal/me"), status: 401 });
  await app.open(`/privacy/${organizationSlug}`, { layout: "auth" });
  const card = app.page.getByTestId("page-privacy-request");
  await expect(card.getByRole("heading", { level: 1 })).toHaveText(app.t("privacy.request.title"));
  // The portal is outside the app shell (AC 3).
  await expect(app.page.getByTestId("app-sidebar")).toHaveCount(0);
}

/** Asks for a link and checks the one confirmation every request gets (AC 1, decision B1). */
async function requestLink(app: AppDriver, organizationSlug: string, email: string): Promise<void> {
  const { page } = app;
  const linksUrl = apiUrl(app, "v1/portal/links");
  await page.getByTestId("field-email").fill(email);
  const request = page.waitForRequest((candidate) => candidate.url() === linksUrl);
  expect(await answerTo(page, "POST", linksUrl, () => page.getByTestId("privacy-request-submit").click())).toBe(202);
  expect(body(await request)).toEqual({ organization_slug: organizationSlug, email });
  const confirmation = page.getByTestId("privacy-request-confirmation");
  await expect(confirmation).toContainText(app.t("privacy.request.sentTitle"));
  await expect(confirmation).toContainText(app.t("privacy.request.sentDescription"));
  await expect(page.getByTestId("privacy-request-form")).toHaveCount(0);
}

/**
 * After a `401` on a consent decision, the page forgets the overview and shows the request form
 * with the session-ended reason, not a silent click.
 */
async function expectSessionEndedPage(app: AppDriver, slug: string, apiRequests: string[]): Promise<void> {
  const { page } = app;
  await expect(page.getByTestId("privacy-session-ended")).toHaveText(app.t("privacy.request.sessionEnded"));
  await expect(page.getByTestId("privacy-request-form")).toBeVisible();
  await expect(page.getByTestId("privacy-portal")).toHaveCount(0);
  await expect(page).toHaveURL(new URL(`/privacy/${slug}?notice=session-ended`, app.monitor.appOrigin).toString());
  await app.expectGlobalCriteria("privacy.home.title", { apiRequests });
}

/** A candidate's emailed notice link, which opens the portal like any link: works once. */
async function freshPortalLink(app: AppDriver, account: E2eAccount): Promise<{ link: URL; email: string }> {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  const unitId = await owner.createUnit(`Workforce Privacy ${randomUUID().slice(0, 8)}`);
  const email = uniqueEmail(account, "candidate");
  await owner.createCandidate(unitId, {
    fullName: `Ada Candidate ${randomUUID().slice(0, 8)}`,
    email,
    locale: app.locale,
  });
  await owner.dispose();
  return { link: await emailedPortalLink(email, account.organizationSlug, 1), email };
}

/** A `503` problem of the portal's sign-in, as the API sends it for the outcome `type`. */
function problem503(type: string, title: string) {
  return {
    status: 503,
    contentType: "application/problem+json",
    body: JSON.stringify({ type: `urn:talvoro:problem:${type}`, title, status: 503 }),
  };
}

test.describe("Privacy portal consent", () => {
  test("a candidate asks for a link, opens it, grants AI evaluation, sees the receipt, withdraws it, and signs out", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(180_000);
    const console = consoleLines(page);
    await useOwnClientAddress(page);
    const slug = account.organizationSlug;
    const meUrl = apiUrl(app, "v1/portal/me");
    const linksUrl = apiUrl(app, "v1/portal/links");
    const sessionsUrl = apiUrl(app, "v1/portal/sessions");
    const consentUrl = apiUrl(app, "v1/portal/consents/ai_scoring");
    const signOutUrl = apiUrl(app, "v1/portal/sessions/current");

    // Test data through the staff API: a candidate in the app's locale, so the notices and the
    // app speak the same language. Creating them emails the privacy notice (the first email).
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    // A unit of its own: the owner's default unit keeps no candidates (see `signInToPortal`).
    const unitId = await owner.createUnit(`Workforce Privacy ${randomUUID().slice(0, 8)}`);
    const email = uniqueEmail(account, "candidate");
    const fullName = `Grace Candidate ${randomUUID().slice(0, 8)}`;
    await owner.createCandidate(unitId, { fullName, email, locale: app.locale });
    await owner.dispose();
    const noticeLink = await emailedPortalLink(email, slug, 1);

    // AC 1: the request page asks for an email and shows the confirmation.
    await openRequestPage(app, slug);
    await requestLink(app, slug, email);
    await app.expectGlobalCriteria("privacy.home.title", {
      apiRequests: [capabilitiesUrl(app, account.organizationSlug), submissionsUrl(app), meUrl, linksUrl],
    });
    await screenshot(page, `privacy-request-sent`);

    // AC 1: the emailed link opens the portal; the token leaves the address bar at once and
    // travels only in the request body.
    const link = await emailedPortalLink(email, slug, 2);
    const token = linkToken(link);
    expect(token, "a new link, not the one of the notice email").not.toBe(linkToken(noticeLink));
    const redeem = page.waitForRequest((candidate) => candidate.url() === sessionsUrl);
    const opened = page.waitForResponse((response) => response.url() === sessionsUrl);
    await page.goto(link.toString());
    expect(body(await redeem)).toEqual({ token });
    const sessionResponse = await opened;
    expect(sessionResponse.status()).toBe(200);
    const me = (await sessionResponse.json()) as PortalMe;

    // AC 2: the portal home, with the controller, the privacy notice, and one card per purpose.
    const portal = page.getByTestId("privacy-portal");
    await expect(portal).toBeVisible();
    await expect(portal.getByRole("heading", { level: 1 })).toHaveText(app.t("privacy.home.title"));
    await expectTokenKeptOutOfUrls(app, `/privacy/${slug}`, token, console);
    await expect(page.getByTestId("app-sidebar")).toHaveCount(0);
    await expect(page.getByTestId("auth-layout")).toBeVisible();
    await expect(page.getByTestId("privacy-candidate-name")).toHaveText(fullName);
    await expect(page.getByTestId("privacy-candidate-email")).toHaveText(email);
    await expect(page.getByTestId("privacy-controller-organization")).toHaveText(account.organizationName ?? "");
    await expect(page.getByTestId("privacy-controller-business-unit")).toHaveText(me.controller.business_unit_name);
    await expect(page.getByTestId("privacy-notice-text")).toHaveAttribute("lang", app.locale);
    await expect(page.getByTestId("privacy-notice-text").getByRole("heading").first()).toBeVisible();
    for (const purpose of PURPOSES) {
      const card = page.getByTestId(`consent-card-${purpose}`);
      await expect(card.getByRole("heading", { level: 3 }).first()).toHaveText(
        app.t(`privacy.purposes.${purpose}.title`),
      );
      await expect(card.getByTestId(`consent-status-${purpose}`)).toHaveText(app.t("privacy.consents.status.none"));
      await expect(card.getByTestId(`consent-notice-version-${purpose}`)).toHaveText(
        String(me.notices[purpose].version),
      );
      await expect(card.getByTestId(`consent-notice-${purpose}`)).toBeVisible();
      await expect(card.getByTestId(`consent-grant-${purpose}`)).toHaveText(app.t("privacy.consents.grant"));
      await expect(card.getByTestId(`consent-receipt-link-${purpose}`)).toHaveCount(0);
    }
    await app.expectGlobalCriteria("privacy.home.title", {
      apiRequests: [
        capabilitiesUrl(app, account.organizationSlug),
        ...portalHomeUrls(app),
        meUrl,
        linksUrl,
        sessionsUrl,
      ],
    });
    await screenshot(page, `privacy-portal`);

    // AC 4: grant `ai_scoring`, naming the notice shown on the card.
    const aiCard = page.getByTestId("consent-card-ai_scoring");
    const offlineGrant = () => aiCard.getByTestId("consent-grant-ai_scoring").click();
    await actOffline(page, offlineGrant, page.getByTestId("consent-error-ai_scoring"), app.t("errors.notSent"));
    const grant = page.waitForRequest((candidate) => candidate.url() === consentUrl);
    expect(await answerTo(page, "PUT", consentUrl, () => aiCard.getByTestId("consent-grant-ai_scoring").click())).toBe(
      200,
    );
    expect(body(await grant)).toEqual({
      action: "grant",
      notice_version: me.notices.ai_scoring.version,
      notice_sha256: me.notices.ai_scoring.sha256,
      session_reference: me.session_reference,
    });
    await expect(aiCard.getByTestId("consent-status-ai_scoring")).toHaveText(app.t("privacy.consents.status.active"));
    await expect(aiCard).toHaveAttribute("data-status", "active");
    await expect(aiCard.getByTestId("consent-since-ai_scoring")).toBeVisible();
    await expect(aiCard.getByTestId("consent-withdraw-ai_scoring")).toHaveText(app.t("privacy.consents.withdraw"));
    // The other purposes are untouched.
    await expect(page.getByTestId("consent-status-interview_recording")).toHaveText(
      app.t("privacy.consents.status.none"),
    );
    await expect(page.getByTestId("consent-status-talent_pool")).toHaveText(app.t("privacy.consents.status.none"));
    await app.expectGlobalCriteria("privacy.home.title", {
      apiRequests: [
        capabilitiesUrl(app, account.organizationSlug),
        ...portalHomeUrls(app),
        meUrl,
        linksUrl,
        sessionsUrl,
        consentUrl,
      ],
    });
    await screenshot(page, `privacy-consent-granted`);

    // AC 2 and AC 4: the receipt of the grant, with the notice as shown and its hash. Loaded again
    // from the API, so the receipt comes from the ledger, not from the page's memory.
    await aiCard.getByTestId("consent-receipt-link-ai_scoring").click();
    const receipt = page.getByTestId("consent-receipt");
    await expect(receipt).toBeVisible();
    const consentId = page.url().split("/receipts/")[1] ?? "";
    expect(consentId).toMatch(/^[0-9a-f-]{36}$/);
    const receiptUrl = apiUrl(app, `v1/portal/consents/receipts/${consentId}`);
    const receiptAnswer = page.waitForResponse(
      (response) => response.url() === receiptUrl && response.request().method() === "GET",
    );
    await page.reload();
    const receiptResponse = await receiptAnswer;
    expect(receiptResponse.status()).toBe(200);
    const receiptNotice = ((await receiptResponse.json()) as ConsentReceipt).notice;
    // The receipt proves the notice the grant named, in the candidate's language.
    expect(receiptNotice).toMatchObject({
      version: me.notices.ai_scoring.version,
      sha256: me.notices.ai_scoring.sha256,
      locale: app.locale,
    });
    await expect(receipt).toHaveAttribute("data-action", "granted");
    await expect(receipt.getByRole("heading", { level: 1 })).toHaveText(app.t("privacy.receipt.title"));
    await expect(page.getByTestId("consent-receipt-purpose")).toHaveText(app.t("privacy.purposes.ai_scoring.title"));
    await expect(page.getByTestId("consent-receipt-action")).toHaveText(app.t("privacy.receipt.actions.granted"));
    await expect(page.getByTestId("consent-receipt-organization")).toHaveText(account.organizationName ?? "");
    // The notice version line (pack, version, language), worded by the page's own locale bundle,
    // never by a literal.
    await expect(page.getByTestId("consent-receipt-notice-version")).toHaveText(
      app.t("privacy.receipt.noticeVersionValue", {
        pack: receiptNotice.pack,
        version: String(receiptNotice.version),
        locale: receiptNotice.locale,
      }),
    );
    await expect(page.getByTestId("consent-receipt-notice-hash")).toHaveText(me.notices.ai_scoring.sha256);
    await expect(page.getByTestId("consent-receipt-id")).toHaveText(consentId);
    await expect(page.getByTestId("consent-receipt-notice-text")).toBeVisible();
    await expect(page.getByTestId("app-sidebar")).toHaveCount(0);
    await app.expectGlobalCriteria("privacy.receipt.title", {
      apiRequests: [
        capabilitiesUrl(app, account.organizationSlug),
        ...portalHomeUrls(app),
        meUrl,
        linksUrl,
        sessionsUrl,
        consentUrl,
        receiptUrl,
      ],
    });
    await screenshot(page, `privacy-receipt`);

    // AC 4: withdraw, one action with no reason asked, as easy as the grant.
    expect(await answerTo(page, "GET", meUrl, () => page.getByTestId("consent-receipt-back").click())).toBe(200);
    await expect(portal).toBeVisible();
    await expect(aiCard.getByTestId("consent-status-ai_scoring")).toHaveText(app.t("privacy.consents.status.active"));
    // A withdrawal whose answer is lost stays unconfirmed through a later offline attempt.
    app.monitor.expectFailedRequest(consentUrl);
    await page.route(consentUrl, (route) => route.abort("connectionclosed"), { times: 1 });
    const lostWithdraw = () => aiCard.getByTestId("consent-withdraw-ai_scoring").click();
    const consentError = page.getByTestId("consent-error-ai_scoring");
    await lostWithdraw();
    await expect(consentError).toContainText(app.t("privacy.consents.unconfirmed"));
    // The overview is read again before a decision is offered.
    await expect(aiCard.getByTestId("consent-withdraw-ai_scoring")).toBeEnabled();
    await actOffline(page, lostWithdraw, consentError, app.t("privacy.consents.unconfirmed"));
    // A decision that succeeds settles it: the next offline withdrawal was never sent.
    app.monitor.expectFailedRequest(consentUrl);
    await page.route(
      consentUrl,
      async (route) => {
        await route.fetch();
        await route.abort("connectionclosed");
      },
      { times: 1 },
    );
    // The read is held, so that the unconfirmed answer is on screen before it settles.
    let release!: () => void;
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    await page.route(meUrl, async (route) => {
      await held;
      await route.continue();
    });
    await lostWithdraw();
    await expect(consentError).toContainText(app.t("privacy.consents.unconfirmed"));
    // The read shows the withdrawal the server applied: nothing is left to send again.
    release();
    await expect(aiCard).toHaveAttribute("data-status", "withdrawn");
    await expect(consentError).toHaveCount(0);
    await page.unroute(meUrl);
    const grantAgain = aiCard.getByTestId("consent-grant-ai_scoring");
    expect(await answerTo(page, "PUT", consentUrl, () => grantAgain.click())).toBe(200);
    await expect(aiCard.getByTestId("consent-status-ai_scoring")).toHaveText(app.t("privacy.consents.status.active"));
    await actOffline(page, lostWithdraw, consentError, app.t("errors.notSent"));
    const withdraw = page.waitForRequest((candidate) => candidate.url() === consentUrl);
    expect(
      await answerTo(page, "PUT", consentUrl, () => aiCard.getByTestId("consent-withdraw-ai_scoring").click()),
    ).toBe(200);
    expect(body(await withdraw)).toMatchObject({ action: "withdraw", session_reference: me.session_reference });
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await expect(aiCard.getByTestId("consent-status-ai_scoring")).toHaveText(
      app.t("privacy.consents.status.withdrawn"),
    );
    await expect(aiCard.getByTestId("consent-grant-ai_scoring")).toHaveText(app.t("privacy.consents.grant"));
    // The withdrawal has a receipt of its own.
    await aiCard.getByTestId("consent-receipt-link-ai_scoring").click();
    await expect(receipt).toHaveAttribute("data-action", "withdrawn");
    await expect(page.getByTestId("consent-receipt-action")).toHaveText(app.t("privacy.receipt.actions.withdrawn"));
    expect(page.url()).not.toContain(consentId);
    await page.getByTestId("consent-receipt-back").click();
    await expect(aiCard.getByTestId("consent-status-ai_scoring")).toHaveText(
      app.t("privacy.consents.status.withdrawn"),
    );
    await app.expectGlobalCriteria("privacy.home.title", {
      apiRequests: [
        capabilitiesUrl(app, account.organizationSlug),
        ...portalHomeUrls(app),
        meUrl,
        linksUrl,
        sessionsUrl,
        consentUrl,
        receiptUrl,
      ],
    });
    await screenshot(page, `privacy-consent-withdrawn`);

    // AC 4: sign out. The session is gone on the server: the overview answers `401` and the
    // request form comes back with a confirmation.
    expect(await answerTo(page, "DELETE", signOutUrl, () => page.getByTestId("privacy-sign-out").click())).toBe(204);
    await expect(page.getByTestId("privacy-signed-out")).toHaveText(app.t("privacy.request.signedOut"));
    await expect(page.getByTestId("privacy-request-form")).toBeVisible();
    await expect(portal).toHaveCount(0);
    await expect(page).toHaveURL(new URL(`/privacy/${slug}?notice=signed-out`, app.monitor.appOrigin).toString());
    await app.expectGlobalCriteria("privacy.home.title", {
      apiRequests: [
        capabilitiesUrl(app, account.organizationSlug),
        ...portalHomeUrls(app),
        meUrl,
        linksUrl,
        sessionsUrl,
        consentUrl,
        receiptUrl,
        signOutUrl,
      ],
    });
    await screenshot(page, `privacy-signed-out`);

    // AC 1: the link works once. Opened again, it is refused and the page says so, with the
    // request form.
    app.monitor.expectErrorResponse({ url: sessionsUrl, status: 400 });
    expect(await answerTo(page, "POST", sessionsUrl, () => page.goto(link.toString()).then(() => undefined))).toBe(400);
    const invalid = page.getByTestId("privacy-invalid-link");
    await expect(invalid).toContainText(app.t("privacy.request.invalidLinkTitle"));
    await expect(invalid).toContainText(app.t("privacy.request.invalidLinkDescription"));
    await expect(page.getByTestId("privacy-request-form")).toBeVisible();
    await expectTokenKeptOutOfUrls(app, `/privacy/${slug}/open`, token, console);
    await app.expectGlobalCriteria("privacy.open.title", {
      apiRequests: [
        capabilitiesUrl(app, account.organizationSlug),
        ...portalHomeUrls(app),
        meUrl,
        linksUrl,
        sessionsUrl,
        consentUrl,
        receiptUrl,
        signOutUrl,
      ],
    });
    await screenshot(page, `privacy-invalid-link`);
  });

  test("a grant whose portal session ended shows the request form with the reason", async ({ app, page, account }) => {
    test.setTimeout(120_000);
    const slug = account.organizationSlug;
    const meUrl = apiUrl(app, "v1/portal/me");
    const consentUrl = apiUrl(app, "v1/portal/consents/ai_scoring");
    await useOwnClientAddress(page);
    await signInToPortal(app, account);

    // The session ends while the page is open: the portal cookie is gone, as after it expired.
    await page.context().clearCookies({ name: "__Host-talvoro_portal" });
    app.monitor.expectErrorResponse({ url: consentUrl, status: 401 });
    expect(await answerTo(page, "PUT", consentUrl, () => page.getByTestId("consent-grant-ai_scoring").click())).toBe(
      401,
    );

    await expectSessionEndedPage(app, slug, [
      capabilitiesUrl(app, account.organizationSlug),
      ...portalHomeUrls(app),
      meUrl,
      apiUrl(app, "v1/portal/links"),
      apiUrl(app, "v1/portal/sessions"),
      consentUrl,
    ]);
    await screenshot(page, `privacy-session-ended`);
  });

  test("a withdrawal whose portal session ended shows the request form with the reason", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(120_000);
    const slug = account.organizationSlug;
    const meUrl = apiUrl(app, "v1/portal/me");
    const consentUrl = apiUrl(app, "v1/portal/consents/ai_scoring");
    await useOwnClientAddress(page);
    await signInToPortal(app, account);

    // A grant while the session lives, so the card offers the withdrawal.
    const card = page.getByTestId("consent-card-ai_scoring");
    expect(await answerTo(page, "PUT", consentUrl, () => card.getByTestId("consent-grant-ai_scoring").click())).toBe(
      200,
    );
    await expect(card.getByTestId("consent-withdraw-ai_scoring")).toHaveText(app.t("privacy.consents.withdraw"));

    // The session ends while the page is open: the portal cookie is gone, as after it expired.
    await page.context().clearCookies({ name: "__Host-talvoro_portal" });
    app.monitor.expectErrorResponse({ url: consentUrl, status: 401 });
    const withdraw = page.waitForRequest((candidate) => candidate.url() === consentUrl);
    expect(await answerTo(page, "PUT", consentUrl, () => card.getByTestId("consent-withdraw-ai_scoring").click())).toBe(
      401,
    );
    expect(body(await withdraw)).toMatchObject({ action: "withdraw" });

    await expectSessionEndedPage(app, slug, [
      capabilitiesUrl(app, account.organizationSlug),
      ...portalHomeUrls(app),
      meUrl,
      apiUrl(app, "v1/portal/links"),
      apiUrl(app, "v1/portal/sessions"),
      consentUrl,
    ]);
    await screenshot(page, `privacy-withdraw-session-ended`);
  });

  for (const decision of ["grant", "withdraw"] as const) {
    test(`a ${decision} from a replaced session uses the displayed reference and requires a new action`, async ({
      app,
      page,
      account,
    }) => {
      test.setTimeout(120_000);
      await useOwnClientAddress(page);
      const { me: shown } = await signInToPortal(app, account);
      const consentUrl = apiUrl(app, "v1/portal/consents/ai_scoring");
      const meUrl = apiUrl(app, "v1/portal/me");
      const linksUrl = apiUrl(app, "v1/portal/links");
      const sessionsUrl = apiUrl(app, "v1/portal/sessions");
      const headers = { Origin: app.monitor.appOrigin, "x-forwarded-for": testClientAddress() };
      const card = page.getByTestId("consent-card-ai_scoring");
      if (decision === "withdraw") {
        expect(
          await answerTo(page, "PUT", consentUrl, () => card.getByTestId("consent-grant-ai_scoring").click()),
        ).toBe(200);
        await expect(card).toHaveAttribute("data-status", "active");
      }
      // Replace the cookie through the real link and session endpoints while the card stays open.
      expect(
        (
          await page.request.post(linksUrl, {
            headers,
            data: { organization_slug: account.organizationSlug, email: shown.candidate.email },
          })
        ).status(),
      ).toBe(202);
      const link = await emailedPortalLink(shown.candidate.email, account.organizationSlug, 3);
      const opened = await page.request.post(sessionsUrl, { headers, data: { token: linkToken(link) } });
      expect(opened.status()).toBe(200);
      const replacement = (await opened.json()) as PortalMe;
      expect(replacement.session_reference).not.toBe(shown.session_reference);
      const before = replacement.consents.ai_scoring;
      const submitted: Record<string, unknown>[] = [];
      page.on("request", (request) => {
        if (request.url() === consentUrl && request.method() === "PUT") submitted.push(body(request));
      });
      app.monitor.expectErrorResponse({ url: consentUrl, status: 409 });
      expect(
        await answerTo(page, "PUT", consentUrl, () => card.getByTestId(`consent-${decision}-ai_scoring`).click()),
      ).toBe(409);
      await expect(page.getByTestId("privacy-session-changed")).toHaveText(app.t("privacy.request.sessionChanged"));
      await expect(page.getByTestId("privacy-portal")).toHaveCount(0);
      await expect(page.getByTestId("consent-receipt-link-ai_scoring")).toHaveCount(0);
      expect(submitted).toHaveLength(1);
      expect(submitted[0]).toMatchObject({ action: decision, session_reference: shown.session_reference });
      const after = await page.request.get(meUrl, { headers });
      expect(after.status()).toBe(200);
      expect(((await after.json()) as PortalMe).consents.ai_scoring).toEqual(before);
      await app.expectGlobalCriteria("privacy.home.title", {
        apiRequests: [
          capabilitiesUrl(app, account.organizationSlug),
          ...portalHomeUrls(app),
          meUrl,
          linksUrl,
          sessionsUrl,
          consentUrl,
        ],
      });
      await screenshot(page, `privacy-${decision}-session-changed`);
      await page.getByTestId("privacy-refresh-overview").click();
      await expect(card).toBeVisible();
      expect(submitted).toHaveLength(1);
      expect(
        await answerTo(page, "PUT", consentUrl, () => card.getByTestId(`consent-${decision}-ai_scoring`).click()),
      ).toBe(200);
      expect(submitted).toHaveLength(2);
      expect(submitted[1]).toMatchObject({ action: decision, session_reference: replacement.session_reference });
      await expect(card).toHaveAttribute("data-status", decision === "grant" ? "active" : "withdrawn");
      await app.expectGlobalCriteria("privacy.home.title", {
        apiRequests: [
          capabilitiesUrl(app, account.organizationSlug),
          ...portalHomeUrls(app),
          meUrl,
          linksUrl,
          sessionsUrl,
          consentUrl,
        ],
      });
    });
  }

  test("a grant naming a notice that changed shows the message and reloads the notice", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(120_000);
    const meUrl = apiUrl(app, "v1/portal/me");
    const consentUrl = apiUrl(app, "v1/portal/consents/ai_scoring");
    await useOwnClientAddress(page);
    const { me } = await signInToPortal(app, account);
    const card = page.getByTestId("consent-card-ai_scoring");

    // The grant names a notice the API no longer serves, as when the notice changed after the
    // page loaded it: the real API answers `409 notice-changed`.
    await page.route(consentUrl, (route) =>
      route.continue({
        postData: JSON.stringify({ ...route.request().postDataJSON(), notice_sha256: "0".repeat(64) }),
      }),
    );
    app.monitor.expectErrorResponse({ url: consentUrl, status: 409 });
    const reloaded = page.waitForResponse((response) => response.url() === meUrl && response.status() === 200);
    expect(await answerTo(page, "PUT", consentUrl, () => card.getByTestId("consent-grant-ai_scoring").click())).toBe(
      409,
    );
    await reloaded;
    await expect(card.getByTestId("consent-notice-changed-ai_scoring")).toHaveText(
      app.t("privacy.consents.noticeChanged"),
    );
    await expect(card.getByTestId("consent-status-ai_scoring")).toHaveText(app.t("privacy.consents.status.none"));
    await expect(card.getByTestId("consent-notice-version-ai_scoring")).toHaveText(
      String(me.notices.ai_scoring.version),
    );

    // Granting again with the notice on the card works.
    await page.unroute(consentUrl);
    const grant = page.waitForRequest((candidate) => candidate.url() === consentUrl);
    expect(await answerTo(page, "PUT", consentUrl, () => card.getByTestId("consent-grant-ai_scoring").click())).toBe(
      200,
    );
    expect(body(await grant)).toEqual({
      action: "grant",
      notice_version: me.notices.ai_scoring.version,
      notice_sha256: me.notices.ai_scoring.sha256,
      session_reference: me.session_reference,
    });
    await expect(card.getByTestId("consent-status-ai_scoring")).toHaveText(app.t("privacy.consents.status.active"));
    await expect(card.getByTestId("consent-notice-changed-ai_scoring")).toHaveCount(0);
    await app.expectGlobalCriteria("privacy.home.title", {
      apiRequests: [
        capabilitiesUrl(app, account.organizationSlug),
        ...portalHomeUrls(app),
        meUrl,
        apiUrl(app, "v1/portal/links"),
        apiUrl(app, "v1/portal/sessions"),
        consentUrl,
      ],
    });
  });

  test("after a lost answer, a decision on another purpose does not offer the lost one before a read", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(120_000);
    const meUrl = apiUrl(app, "v1/portal/me");
    const consentUrl = apiUrl(app, "v1/portal/consents/ai_scoring");
    const otherUrl = apiUrl(app, "v1/portal/consents/talent_pool");
    await useOwnClientAddress(page);
    await signInToPortal(app, account);
    const card = page.getByTestId("consent-card-ai_scoring");
    const other = page.getByTestId("consent-card-talent_pool");

    // The read that follows the lost answer is held until the other decision is done.
    let release!: () => void;
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    await page.route(meUrl, async (route) => {
      await held;
      await route.continue();
    });
    app.monitor.expectFailedRequest(consentUrl);
    await page.route(consentUrl, (route) => route.abort("connectionclosed"), { times: 1 });
    const read = page.waitForRequest((candidate) => candidate.url() === meUrl);
    await card.getByTestId("consent-grant-ai_scoring").click();
    await expect(card.getByTestId("consent-error-ai_scoring")).toContainText(app.t("privacy.consents.unconfirmed"));
    await read;

    expect(await answerTo(page, "PUT", otherUrl, () => other.getByTestId("consent-grant-talent_pool").click())).toBe(
      200,
    );
    await expect(other).toHaveAttribute("data-status", "active");
    await expect(card.getByTestId("consent-grant-ai_scoring")).toBeDisabled();

    release();
    await expect(card.getByTestId("consent-grant-ai_scoring")).toBeEnabled();
    await app.expectGlobalCriteria("privacy.home.title", {
      apiRequests: [
        capabilitiesUrl(app, account.organizationSlug),
        ...portalHomeUrls(app),
        meUrl,
        apiUrl(app, "v1/portal/links"),
        apiUrl(app, "v1/portal/sessions"),
        consentUrl,
        otherUrl,
      ],
    });
  });

  test("a read that finishes before a slow decision commits does not show the old status", async ({
    app,
    page,
    account,
  }, testInfo) => {
    test.setTimeout(120_000);
    const meUrl = apiUrl(app, "v1/portal/me");
    const consentUrl = apiUrl(app, "v1/portal/consents/ai_scoring");
    await useOwnClientAddress(page);
    await signInToPortal(app, account);
    const card = page.getByTestId("consent-card-ai_scoring");
    const status = card.getByTestId("consent-status-ai_scoring");

    // The answer is lost before the server saves anything, so the read that follows is an old one.
    app.monitor.expectFailedRequest(consentUrl);
    await page.route(consentUrl, (route) => route.abort("connectionclosed"), { times: 1 });
    await card.getByTestId("consent-grant-ai_scoring").click();
    await expect(card.getByTestId("consent-grant-ai_scoring")).toBeEnabled();
    await expect(status).toHaveText(app.t("privacy.consents.statusUnconfirmed"));
    await expect(card).toHaveAttribute("data-status", "unconfirmed");
    await page.screenshot({ path: testInfo.outputPath("consent-unconfirmed.png"), animations: "disabled" });

    expect(await answerTo(page, "PUT", consentUrl, () => card.getByTestId("consent-grant-ai_scoring").click())).toBe(
      200,
    );
    await expect(status).toHaveText(app.t("privacy.consents.status.active"));
    await app.expectGlobalCriteria("privacy.home.title", {
      apiRequests: [
        capabilitiesUrl(app, account.organizationSlug),
        ...portalHomeUrls(app),
        meUrl,
        apiUrl(app, "v1/portal/links"),
        apiUrl(app, "v1/portal/sessions"),
        consentUrl,
      ],
    });
  });

  test("a grant while the erasure waits for a legal hold shows the message, and a withdrawal still works", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(120_000);
    const consentUrl = apiUrl(app, "v1/portal/consents/ai_scoring");
    const erasureUrl = apiUrl(app, "v1/portal/erasure");
    await useOwnClientAddress(page);
    // A US resident: the one-year legal hold schedules the erasure instead of running it.
    const { me } = await signInToPortal(app, account, { countryCode: "US" });
    const card = page.getByTestId("consent-card-ai_scoring");
    expect(await answerTo(page, "PUT", consentUrl, () => card.getByTestId("consent-grant-ai_scoring").click())).toBe(
      200,
    );
    await expect(card.getByTestId("consent-status-ai_scoring")).toHaveText(app.t("privacy.consents.status.active"));

    // The candidate asks for erasure in the same session (the portal has no erasure page yet).
    const erased = await page.request.post(erasureUrl, {
      data: { confirm: true, session_reference: me.session_reference },
      headers: { Origin: app.monitor.appOrigin },
    });
    expect(erased.status()).toBe(200);
    expect(((await erased.json()) as { status: string }).status).toBe("scheduled");

    // The card still shows the grant it loaded: withdrawing it works, and writes nothing more,
    // since the erasure already withdrew every consent.
    expect(await answerTo(page, "PUT", consentUrl, () => card.getByTestId("consent-withdraw-ai_scoring").click())).toBe(
      200,
    );
    await expect(card.getByTestId("consent-status-ai_scoring")).toHaveText(app.t("privacy.consents.status.withdrawn"));

    // A new grant is refused with its own message, and the consent stays withdrawn.
    app.monitor.expectErrorResponse({ url: consentUrl, status: 409 });
    expect(await answerTo(page, "PUT", consentUrl, () => card.getByTestId("consent-grant-ai_scoring").click())).toBe(
      409,
    );
    await expect(card.getByTestId("consent-erasure-scheduled-ai_scoring")).toHaveText(
      app.t("privacy.consents.erasureScheduled"),
    );
    await expect(card.getByTestId("consent-status-ai_scoring")).toHaveText(app.t("privacy.consents.status.withdrawn"));
    await screenshot(page, `privacy-grant-erasure-scheduled`);
    await app.expectGlobalCriteria("privacy.home.title", {
      apiRequests: [
        capabilitiesUrl(app, account.organizationSlug),
        ...portalHomeUrls(app),
        apiUrl(app, "v1/portal/me"),
        apiUrl(app, "v1/portal/links"),
        apiUrl(app, "v1/portal/sessions"),
        consentUrl,
        erasureUrl,
      ],
    });
  });

  test("the request page gives the same confirmation for an email that has no candidate", async ({
    app,
    page,
    account,
  }) => {
    await useOwnClientAddress(page);
    const email = uniqueEmail(account, "nobody");
    await openRequestPage(app, account.organizationSlug);
    await requestLink(app, account.organizationSlug, email);
    await app.expectGlobalCriteria("privacy.home.title", {
      apiRequests: [
        capabilitiesUrl(app, account.organizationSlug),
        submissionsUrl(app),
        apiUrl(app, "v1/portal/me"),
        apiUrl(app, "v1/portal/links"),
      ],
    });
  });

  test("a link opened without its token shows the translated message with the request form", async ({
    app,
    page,
    account,
  }) => {
    await app.open(`/privacy/${account.organizationSlug}/open`, { layout: "auth" });
    await expect(page.getByTestId("privacy-invalid-link")).toContainText(app.t("privacy.request.invalidLinkTitle"));
    await expect(page.getByTestId("privacy-request-form")).toBeVisible();
    await expect(page.getByTestId("app-sidebar")).toHaveCount(0);
    await app.expectGlobalCriteria("privacy.open.title", {
      apiRequests: [capabilitiesUrl(app, account.organizationSlug)],
    });
  });
  test("a retryable sign-in failure keeps the link usable and the retry opens the portal", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(120_000);
    await useOwnClientAddress(page);
    const sessionsUrl = apiUrl(app, "v1/portal/sessions");
    const { link } = await freshPortalLink(app, account);
    // Opening the app first applies the project's locale, which a full page load keeps.
    await openRequestPage(app, account.organizationSlug);

    // The API rolled sign-in back and did nothing: the link is still good.
    let refusals = 1;
    await page.route(sessionsUrl, (route) =>
      refusals-- > 0 ? route.fulfill(problem503("service-unavailable", "Service Unavailable")) : route.continue(),
    );
    app.monitor.expectErrorResponse({ url: sessionsUrl, status: 503 });
    await page.goto(link.toString());
    await expect(page.getByTestId("privacy-open-error")).toContainText(app.t("privacy.open.failed"));
    await app.expectGlobalCriteria("privacy.open.title", {
      apiRequests: [
        capabilitiesUrl(app, account.organizationSlug),
        ...portalHomeUrls(app),
        apiUrl(app, "v1/portal/me"),
        sessionsUrl,
      ],
    });
    await screenshot(page, `privacy-open-retry`);

    expect(await answerTo(page, "POST", sessionsUrl, () => page.getByTestId("privacy-open-retry").click())).toBe(200);
    await expect(page.getByTestId("privacy-portal")).toBeVisible();
  });

  test("a link spent by a failed sign-in leads to a request for a new link", async ({ app, page, account }) => {
    test.setTimeout(120_000);
    await useOwnClientAddress(page);
    const sessionsUrl = apiUrl(app, "v1/portal/sessions");
    const { link, email } = await freshPortalLink(app, account);
    await openRequestPage(app, account.organizationSlug);

    await page.route(sessionsUrl, (route) => route.fulfill(problem503("portal-link-consumed", "Portal Link Consumed")));
    app.monitor.expectErrorResponse({ url: sessionsUrl, status: 503 });
    await page.goto(link.toString());
    const consumed = page.getByTestId("privacy-link-consumed");
    await expect(consumed).toContainText(app.t("privacy.request.linkConsumedTitle"));
    await expect(consumed).toContainText(app.t("privacy.request.linkConsumedDescription"));
    await expect(page.getByTestId("privacy-open-retry")).toHaveCount(0);
    await expect(page.getByTestId("privacy-request-form")).toBeVisible();
    await app.expectGlobalCriteria("privacy.open.title", {
      apiRequests: [
        capabilitiesUrl(app, account.organizationSlug),
        ...portalHomeUrls(app),
        apiUrl(app, "v1/portal/me"),
        sessionsUrl,
      ],
    });
    await screenshot(page, `privacy-link-consumed`);

    await requestLink(app, account.organizationSlug, email);
  });

  /** Opens the portal home again with its applications read held until `release` runs. */
  async function holdApplicationsRead(app: AppDriver) {
    const { page } = app;
    const applicationsUrl = apiUrl(app, "v1/portal/applications");
    let release!: () => void;
    const released = new Promise<void>((resolve) => {
      release = resolve;
    });
    await page.route(
      applicationsUrl,
      async (route) => {
        await released;
        await route.continue();
      },
      { times: 1 },
    );
    const sent = page.waitForRequest(applicationsUrl);
    await page.reload();
    const held = await sent;
    await expect(page.getByTestId("privacy-applications-loading")).toBeVisible();
    return { held, release };
  }

  test("signing out cancels a read that is still running", async ({ app, page, account }) => {
    test.setTimeout(120_000);
    await useOwnClientAddress(page);
    await signInToPortal(app, account);
    const signOutUrl = apiUrl(app, "v1/portal/sessions/current");
    const read = await holdApplicationsRead(app);

    // The read goes on after the server ended the session and before the page hears of it: the
    // moment at which a read that was not cancelled answers `401`.
    let readAnswer: number | null | undefined;
    await page.route(signOutUrl, async (route) => {
      const response = await route.fetch();
      read.release();
      readAnswer = (await read.held.response())?.status() ?? null;
      await route.fulfill({ response });
    });

    expect(await answerTo(page, "DELETE", signOutUrl, () => page.getByTestId("privacy-sign-out").click())).toBe(204);
    expect(readAnswer, "the cancelled read gets no answer").toBeNull();
    // The overview read again after the sign-out answers `401`, which the sign-in declared.
    await expect(page.getByTestId("privacy-signed-out")).toHaveText(app.t("privacy.request.signedOut"));
    await expect(page.getByTestId("privacy-request-form")).toBeVisible();
  });

  test("a failed sign-out runs the cancelled reads again", async ({ app, page, account }) => {
    test.setTimeout(120_000);
    await useOwnClientAddress(page);
    await signInToPortal(app, account);
    const signOutUrl = apiUrl(app, "v1/portal/sessions/current");
    const read = await holdApplicationsRead(app);
    await page.route(signOutUrl, (route) => route.fulfill(problem503("service-unavailable", "Service Unavailable")));
    app.monitor.expectErrorResponse({ url: signOutUrl, status: 503 });

    await page.getByTestId("privacy-sign-out").click();
    await expect(page.getByTestId("privacy-sign-out-error")).toContainText(app.t("privacy.home.signOutFailed"));
    // The first read is still held, so only a new one can fill the section.
    await expect(page.getByTestId("privacy-applications-empty")).toBeVisible();
    await expect(page.getByTestId("privacy-applications-loading")).toHaveCount(0);
    read.release();
  });
});
