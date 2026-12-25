/**
 * The candidate privacy portal's rights pages (consent, privacy, and AI audit spec §7.5, §9 R1 and
 * R3): the data export and the human review and dispute request with its answer view, against the
 * real API through the one-origin static server. Every sign-in goes through the magic link emailed
 * to the local Mailpit (`support/mailpit.ts`). Each scenario creates its own candidate through the
 * staff API, never the database, and sends its link requests from a client address of its own. Runs
 * in every project: `en-US` and `pt-BR`, Light and Dark.
 */

import type { Page, Request } from "@playwright/test";

import { expect, test } from "./support/app-test";
import { useOwnClientAddress } from "./support/client-address";
import { messageCount, waitForMessages } from "./support/mailpit";
import { actOffline } from "./support/offline";
import {
  answerTo,
  apiUrl,
  applicationsUrl,
  capabilitiesUrl,
  type PortalMe,
  replacePortalSession,
  screenshot,
  signInToPortal,
  signOutElsewhere,
  submissionsUrl,
} from "./support/portal";
import { OwnerApi } from "./support/team-api";
import { randomUUID } from "node:crypto";
import { readFile } from "node:fs/promises";

const EXPORT_HEADER = "talvoro-portal-session-reference";

type CandidateExport = {
  format: string;
  version: number;
  candidate: { full_name: string; email: string };
  consents: { purpose: string; action: string; notice: { version: number; sha256: string } }[];
};

/** A promise the test resolves itself: `opened` settles once `open` is called. */
function latch(): { opened: Promise<void>; open: () => void } {
  let open: () => void = () => undefined;
  const opened = new Promise<void>((resolve) => {
    open = resolve;
  });
  return { opened, open };
}

/** Records the session reference of every export request the page sends, and every download it starts. */
function watchExports(page: Page, exportUrl: string): { references: (string | undefined)[]; downloads: string[] } {
  const watched = { references: [] as (string | undefined)[], downloads: [] as string[] };
  page.on("request", (request) => {
    if (request.url() === exportUrl) watched.references.push(request.headers()[EXPORT_HEADER]);
  });
  page.on("download", (download) => watched.downloads.push(download.suggestedFilename()));
  return watched;
}

/**
 * Holds the export's answer: the API answers at once (so the session was valid when it answered),
 * and the page receives the answer only when the test opens the latch.
 */
async function holdExportAnswer(page: Page, exportUrl: string) {
  const sent = latch();
  const held = latch();
  const delivered = latch();
  await page.route(exportUrl, async (route) => {
    const response = await route.fetch();
    sent.open();
    await held.opened;
    await route.fulfill({ response });
    delivered.open();
  });
  return {
    sent: sent.opened,
    release: async () => {
      held.open();
      await delivered.opened;
      await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve())));
    },
  };
}

test.describe("Privacy portal export", () => {
  test("a candidate downloads their data, with their consent, under the file name the API gives", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(180_000);
    await useOwnClientAddress(page);
    const meUrl = apiUrl(app, "v1/portal/me");
    const consentUrl = apiUrl(app, "v1/portal/consents/ai_scoring");
    const exportUrl = apiUrl(app, "v1/portal/export");
    const baseRequests = [
      capabilitiesUrl(app, account.organizationSlug),
      submissionsUrl(app),
      applicationsUrl(app),
      meUrl,
      apiUrl(app, "v1/portal/links"),
      apiUrl(app, "v1/portal/sessions"),
    ];
    const shown = await signInToPortal(app, account);
    const watched = watchExports(page, exportUrl);

    // A grant first, so the export has a consent to show.
    const card = page.getByTestId("consent-card-ai_scoring");
    expect(await answerTo(page, "PUT", consentUrl, () => card.getByTestId("consent-grant-ai_scoring").click())).toBe(
      200,
    );
    await expect(card).toHaveAttribute("data-status", "active");

    const rights = page.getByTestId("privacy-rights");
    await expect(rights.getByTestId("privacy-right-erasure")).toBeVisible();
    const section = rights.getByTestId("privacy-export");
    await page.route(exportUrl, async (route) => {
      const response = await route.fetch();
      await route.fulfill({
        response,
        headers: { ...response.headers(), "content-disposition": 'attachment; filename="my-portal-data.json"' },
      });
    });
    await expect(section.getByRole("heading", { level: 3 })).toHaveText(app.t("privacy.export.title"));
    await expect(page.getByTestId("privacy-export-download")).toHaveText(app.t("privacy.export.download"));
    const download = page.waitForEvent("download");
    expect(await answerTo(page, "GET", exportUrl, () => page.getByTestId("privacy-export-download").click())).toBe(200);
    const file = await download;
    expect(file.suggestedFilename()).toBe("my-portal-data.json");
    const exported = JSON.parse(await readFile((await file.path()) ?? "", "utf8")) as CandidateExport;
    expect(exported).toMatchObject({ format: "talvoro.candidate-export", version: 1 });
    expect(exported.candidate).toMatchObject({ full_name: shown.fullName, email: shown.email });
    expect(exported.consents).toEqual([
      expect.objectContaining({
        purpose: "ai_scoring",
        action: "granted",
        notice: expect.objectContaining({
          version: shown.me.notices.ai_scoring.version,
          sha256: shown.me.notices.ai_scoring.sha256,
        }),
      }),
    ]);
    await expect(page.getByTestId("privacy-export-done")).toHaveText(
      app.t("privacy.export.done", { file: "my-portal-data.json" }),
    );
    // The request carried the reference of the displayed overview, and the page stays signed in.
    expect(watched.references).toEqual([shown.me.session_reference]);
    await expect(page.getByTestId("privacy-portal")).toBeVisible();
    await app.expectGlobalCriteria("privacy.home.title", { apiRequests: [...baseRequests, consentUrl, exportUrl] });
    await screenshot(page, "privacy-export-downloaded");
  });

  test("a portal link asked for offline fails at once and can be asked again", async ({ app, page, account }) => {
    await useOwnClientAddress(page);
    app.monitor.expectErrorResponse({ url: apiUrl(app, "v1/portal/me"), status: 401 });
    await app.open(`/privacy/${account.organizationSlug}`, { layout: "auth" });
    await page.getByTestId("field-email").fill("nobody@example.test");
    await page.context().setOffline(true);
    await page.getByTestId("privacy-request-submit").click();
    await expect(page.getByTestId("privacy-request-offline")).toHaveText(app.t("privacy.request.offline"));
    await screenshot(page, "privacy-request-offline");
    // Reconnecting reads the overview again; the form keeps what was typed.
    const reread = page.waitForResponse(apiUrl(app, "v1/portal/me"));
    await page.context().setOffline(false);
    await reread;
    await expect(page.getByTestId("field-email")).toHaveValue("nobody@example.test");
    await page.getByTestId("privacy-request-submit").click();
    await expect(page.getByTestId("privacy-request-confirmation")).toBeVisible();
  });

  test("an offline export cannot start after leaving the overview and reconnecting", async ({ app, page, account }) => {
    await useOwnClientAddress(page);
    await signInToPortal(app, account);
    const watched = watchExports(page, apiUrl(app, "v1/portal/export"));
    const review = page.getByTestId("privacy-review-new");
    // Load the route chunk before disconnecting so navigation stays inside this document.
    await review.click();
    await expect(page.getByTestId("privacy-review-form")).toBeVisible();
    await page.getByTestId("privacy-review-back").click();
    const download = page.getByTestId("privacy-export-download");
    await expect(download).toBeEnabled();

    await page.context().setOffline(true);
    await download.click();
    await expect(page.getByTestId("privacy-export-error")).toHaveText(app.t("errors.notSent"));
    await screenshot(page, "privacy-export-offline");
    // The browser reports the attempt that failed offline; nothing else may follow it.
    const attempted = [...watched.references];
    await review.click();
    await expect(download).toHaveCount(0);
    const overview = page.waitForResponse(apiUrl(app, "v1/portal/me"));
    await page.context().setOffline(false);
    expect((await overview).status()).toBe(200);
    await expect(page.getByTestId("privacy-review-form")).toBeVisible();
    expect(watched.references).toEqual(attempted);
    expect(watched.downloads).toEqual([]);
  });

  test("an export on its way when the page unmounts and another tab signs out saves nothing, with storage refused", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(180_000);
    await useOwnClientAddress(page);
    // The browser refuses every kind of storage and cross-tab channel to this page.
    await page.addInitScript(() => {
      const refuse = () => {
        throw new DOMException("Storage is refused.", "SecurityError");
      };
      Object.defineProperty(window, "localStorage", { configurable: true, get: refuse });
      Object.defineProperty(window, "sessionStorage", { configurable: true, get: refuse });
      Object.defineProperty(window, "BroadcastChannel", { configurable: true, value: undefined });
    });
    const consentUrl = apiUrl(app, "v1/portal/consents/ai_scoring");
    const exportUrl = apiUrl(app, "v1/portal/export");
    await signInToPortal(app, account);
    const watched = watchExports(page, exportUrl);

    // A receipt link to leave the portal home through, inside the app.
    const card = page.getByTestId("consent-card-ai_scoring");
    expect(await answerTo(page, "PUT", consentUrl, () => card.getByTestId("consent-grant-ai_scoring").click())).toBe(
      200,
    );
    const receiptLink = card.getByTestId("consent-receipt-link-ai_scoring");
    await expect(receiptLink).toBeVisible();

    const answer = await holdExportAnswer(page, exportUrl);
    await page.getByTestId("privacy-export-download").click();
    await answer.sent;
    // Storage is refused, so the page cannot read the app's locale: the button is checked by its state.
    await expect(page.getByTestId("privacy-export-download")).toBeDisabled();

    // The page unmounts; another tab signs the candidate out; then the answer arrives.
    const cancelled = page.waitForEvent("requestfailed", (request) => request.url() === exportUrl);
    await receiptLink.click();
    await expect(page.getByTestId("consent-receipt")).toBeVisible();
    await cancelled;
    await signOutElsewhere(app);
    await answer.release();
    expect(watched.downloads, "downloads after the page unmounted").toEqual([]);
    await expect(page.getByTestId("privacy-export-done")).toHaveCount(0);
    // No global criteria here: with storage refused the page cannot read the app's locale, so its
    // strings are English in every project.
  });

  test("a held successful answer released after a session change starts no download and offers no retry", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(180_000);
    await useOwnClientAddress(page);
    const meUrl = apiUrl(app, "v1/portal/me");
    const exportUrl = apiUrl(app, "v1/portal/export");
    const baseRequests = [
      capabilitiesUrl(app, account.organizationSlug),
      submissionsUrl(app),
      applicationsUrl(app),
      meUrl,
      apiUrl(app, "v1/portal/links"),
      apiUrl(app, "v1/portal/sessions"),
    ];
    const shown = await signInToPortal(app, account);
    const watched = watchExports(page, exportUrl);

    const answer = await holdExportAnswer(page, exportUrl);
    await page.getByTestId("privacy-export-download").click();
    await answer.sent;

    // A new sign-in of the same candidate replaces the session while the page waits.
    const replacement: PortalMe = await replacePortalSession(app, account, shown.email, 3);
    expect(replacement.session_reference).not.toBe(shown.me.session_reference);
    await answer.release();

    await expect(page.getByTestId("privacy-session-changed")).toHaveText(app.t("privacy.request.sessionChanged"));
    await expect(page.getByTestId("privacy-portal")).toHaveCount(0);
    await expect(page.getByTestId("privacy-export-done")).toHaveCount(0);
    await expect(page.getByTestId("privacy-export-download")).toHaveCount(0);
    expect(watched.downloads, "downloads after the session changed").toEqual([]);
    expect(watched.references).toEqual([shown.me.session_reference]);
    await app.expectGlobalCriteria("privacy.home.title", { apiRequests: [...baseRequests, exportUrl] });
    await screenshot(page, "privacy-export-session-changed-held");
  });

  test("an export from a replaced session sends the displayed reference, shows the changed-session state, and needs a new action", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(180_000);
    await useOwnClientAddress(page);
    const meUrl = apiUrl(app, "v1/portal/me");
    const exportUrl = apiUrl(app, "v1/portal/export");
    const baseRequests = [
      capabilitiesUrl(app, account.organizationSlug),
      submissionsUrl(app),
      applicationsUrl(app),
      meUrl,
      apiUrl(app, "v1/portal/links"),
      apiUrl(app, "v1/portal/sessions"),
    ];
    const shown = await signInToPortal(app, account);
    const watched = watchExports(page, exportUrl);

    const replacement = await replacePortalSession(app, account, shown.email, 3);
    expect(replacement.session_reference).not.toBe(shown.me.session_reference);

    // The server refuses the displayed reference; nothing is retried, saved, or shown as done.
    app.monitor.expectErrorResponse({ url: exportUrl, status: 409 });
    expect(await answerTo(page, "GET", exportUrl, () => page.getByTestId("privacy-export-download").click())).toBe(409);
    await expect(page.getByTestId("privacy-session-changed")).toHaveText(app.t("privacy.request.sessionChanged"));
    await expect(page.getByTestId("privacy-portal")).toHaveCount(0);
    await expect(page.getByTestId("privacy-export-done")).toHaveCount(0);
    expect(watched.references).toEqual([shown.me.session_reference]);
    expect(watched.downloads).toEqual([]);
    await app.expectGlobalCriteria("privacy.home.title", { apiRequests: [...baseRequests, exportUrl] });
    await screenshot(page, "privacy-export-session-changed");

    // A fresh overview and a new action: the new request carries the replacement's reference.
    await page.getByTestId("privacy-refresh-overview").click();
    await expect(page.getByTestId("privacy-export-download")).toBeVisible();
    expect(watched.references).toHaveLength(1);
    const download = page.waitForEvent("download");
    expect(await answerTo(page, "GET", exportUrl, () => page.getByTestId("privacy-export-download").click())).toBe(200);
    expect((await download).suggestedFilename()).toBe("veytor-candidate-export.json");
    expect(watched.references).toEqual([shown.me.session_reference, replacement.session_reference]);
    await expect(page.getByTestId("privacy-export-done")).toBeVisible();
  });
});

type RequestEntry = { id: string; kind: string; status: string; due_at: string };

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

/** The date as the portal shows it. */
function portalDate(locale: string, iso: string): string {
  return new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeZone: "UTC" }).format(new Date(iso));
}

/** Records every submission the page sends to `requestsUrl`: its body and its idempotency key. */
function watchSubmissions(
  page: Page,
  requestsUrl: string,
): { body: Record<string, unknown>; key: string | undefined }[] {
  const submitted: { body: Record<string, unknown>; key: string | undefined }[] = [];
  page.on("request", (request: Request) => {
    if (request.url() === requestsUrl && request.method() === "POST") {
      submitted.push({
        body: (request.postDataJSON() ?? {}) as Record<string, unknown>,
        key: request.headers()["idempotency-key"],
      });
    }
  });
  return submitted;
}

test.describe("Privacy portal rights: review and dispute", () => {
  test("a candidate asks for a human review, sees it open, and reads the answer", async ({ app, page, account }) => {
    test.setTimeout(240_000);
    await useOwnClientAddress(page);
    const meUrl = apiUrl(app, "v1/portal/me");
    const requestsUrl = apiUrl(app, "v1/portal/requests");
    const baseRequests = [
      capabilitiesUrl(app, account.organizationSlug),
      submissionsUrl(app),
      applicationsUrl(app),
      meUrl,
      apiUrl(app, "v1/portal/links"),
      apiUrl(app, "v1/portal/sessions"),
    ];
    const { unitId, email, me } = await signInToPortal(app, account);
    const submitted = watchSubmissions(page, requestsUrl);

    // The home lists the requests (none yet) and offers the form.
    await expect(page.getByTestId("privacy-requests-empty")).toHaveText(app.t("privacy.requests.empty"));
    await expect(page.getByTestId("privacy-review-new")).toHaveText(app.t("privacy.requests.new"));
    await page.getByTestId("privacy-review-new").click();
    const form = page.getByTestId("privacy-review-form");
    await expect(page.getByTestId("privacy-review").getByRole("heading", { level: 1 })).toHaveText(
      app.t("privacy.review.title"),
    );
    await expect(page.getByTestId("field-review-kind")).toHaveText(app.t("candidates.requests.kinds.human_review"));
    await expect(page.getByTestId("field-review-evaluation")).toHaveCount(0);
    await expect(page.getByTestId("privacy-review-no-evaluations")).toHaveText(app.t("privacy.review.noEvaluations"));

    // A message is required, and nothing is sent without one.
    await page.getByTestId("privacy-review-submit").click();
    await expect(page.getByTestId("field-review-message-error")).toHaveText(
      app.t("privacy.review.validation.messageRequired"),
    );
    expect(submitted).toEqual([]);
    await app.expectGlobalCriteria("privacy.review.title", { apiRequests: baseRequests });
    await screenshot(page, "privacy-review-form");

    const message = `Please have a person look at my application ${randomUUID().slice(0, 8)}.`;
    await form.getByTestId("field-review-message").fill(message);
    // Offline, nothing is sent and the form stays open.
    const send = () => page.getByTestId("privacy-review-submit").click();
    await actOffline(page, send, page.getByTestId("privacy-review-error"), app.t("errors.notSent"));
    await expect(form).not.toHaveAttribute("data-locked", "true");
    const created = page.waitForResponse((response) => response.url() === requestsUrl);
    await page.getByTestId("privacy-review-submit").click();
    const createdResponse = await created;
    expect(createdResponse.status()).toBe(201);
    const request = (await createdResponse.json()) as RequestEntry;
    expect(request).toMatchObject({ kind: "human_review", status: "open" });
    // The request carries the reference of the overview the form opened with, and a fresh key.
    expect(submitted).toHaveLength(1);
    expect(submitted[0]?.body).toEqual({
      session_reference: me.session_reference,
      kind: "human_review",
      message,
      ai_audit_entry_id: null,
    });
    expect(submitted[0]?.key).toMatch(UUID);

    // The request's page: open, with the message, and no answer yet.
    const requestUrl = apiUrl(app, `v1/portal/requests/${request.id}`);
    const detail = page.getByTestId("privacy-request-detail");
    await expect(detail).toHaveAttribute("data-status", "open");
    await expect(page).toHaveURL(
      new URL(
        `/privacy/${account.organizationSlug}/requests/${request.id}?sent=true`,
        app.monitor.appOrigin,
      ).toString(),
    );
    await expect(page.getByTestId("privacy-request-sent")).toContainText(app.t("privacy.requestPage.sentTitle"));
    await expect(detail.getByRole("heading", { level: 1 })).toHaveText(app.t("candidates.requests.kinds.human_review"));
    await expect(page.getByTestId("privacy-request-detail-status-badge")).toHaveText(
      app.t("candidates.requests.statuses.open"),
    );
    await expect(page.getByTestId("privacy-request-detail-due")).toHaveText(portalDate(app.locale, request.due_at));
    await expect(page.getByTestId("privacy-request-detail-message")).toHaveText(message);
    await expect(page.getByTestId("privacy-request-detail-no-answer")).toBeVisible();
    await expect(page.getByTestId("privacy-request-detail-response")).toHaveCount(0);
    // The API emails the candidate a confirmation (the third email, after the notice and the link).
    await waitForMessages(email, 3);
    await app.expectGlobalCriteria("privacy.requestPage.title", {
      apiRequests: [...baseRequests, requestsUrl, requestUrl],
    });
    await screenshot(page, "privacy-review-open");

    // Back home, the request is listed as open with its due date.
    await page.getByTestId("privacy-request-back").click();
    const row = page.getByTestId(`privacy-request-${request.id}`);
    await expect(row).toHaveAttribute("data-status", "open");
    await expect(page.getByTestId(`privacy-request-due-${request.id}`)).toHaveText(
      portalDate(app.locale, request.due_at),
    );
    await expect(page.getByTestId(`privacy-request-answered-${request.id}`)).toHaveCount(0);

    // A person at the organization answers through the staff API; the answer is read in the portal.
    const answer = `We reviewed your application by hand ${randomUUID().slice(0, 8)}.`;
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    await owner.resolveReview(unitId, request.id, { resolution: "confirmed", response: answer });
    await owner.dispose();
    expect(
      await answerTo(page, "GET", requestUrl, () => page.getByTestId(`privacy-request-link-${request.id}`).click()),
    ).toBe(200);
    await expect(detail).toHaveAttribute("data-status", "completed");
    await expect(page.getByTestId("privacy-request-detail-resolution")).toContainText(
      app.t("candidates.requests.resolutions.confirmed"),
    );
    await expect(page.getByTestId("privacy-request-detail-response")).toHaveText(answer);
    await expect(page.getByTestId("privacy-request-detail-no-answer")).toHaveCount(0);
    await app.expectGlobalCriteria("privacy.requestPage.title", {
      apiRequests: [...baseRequests, requestsUrl, requestUrl],
    });
    await screenshot(page, "privacy-review-answered");
  });

  test("a committed review whose reply is lost, then retried, leaves one request and one email", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(240_000);
    await useOwnClientAddress(page);
    const meUrl = apiUrl(app, "v1/portal/me");
    const requestsUrl = apiUrl(app, "v1/portal/requests");
    const baseRequests = [
      capabilitiesUrl(app, account.organizationSlug),
      submissionsUrl(app),
      applicationsUrl(app),
      meUrl,
      apiUrl(app, "v1/portal/links"),
      apiUrl(app, "v1/portal/sessions"),
    ];
    const { email, me } = await signInToPortal(app, account);
    const submitted = watchSubmissions(page, requestsUrl);
    const message = "Please review how my application was handled.";
    await page.getByTestId("privacy-review-new").click();
    const field = page.getByTestId("field-review-message");
    await field.fill(message);

    // The API creates the review, but its response never reaches the browser.
    app.monitor.expectFailedRequest(requestsUrl);
    let release: () => void = () => undefined;
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    await page.route(requestsUrl, async (route) => {
      const response = await route.fetch();
      expect(response.status()).toBe(201);
      await held;
      await route.abort("connectionclosed");
    });
    const lost = page.waitForEvent("requestfailed", (request) => request.url() === requestsUrl);
    const submit = page.getByTestId("privacy-review-submit");
    await submit.click();
    // While the submission is in flight, the form cannot change.
    await expect(field).toBeDisabled();
    await expect(page.getByTestId("field-review-kind")).toBeDisabled();
    release();
    await lost;
    await page.unroute(requestsUrl);

    // The form is locked behind "check your requests", with what the candidate wrote kept.
    const notice = page.getByTestId("privacy-review-error");
    await expect(notice).toContainText(app.t("privacy.review.unconfirmed"));
    await expect(notice).not.toContainText(app.t("privacy.review.failed"));
    await expect(page.getByTestId("privacy-review-form")).toHaveAttribute("data-locked", "true");
    await expect(field).toBeDisabled();
    await expect(field).toHaveValue(message);
    await expect(page.getByTestId("privacy-review-unconfirmed-check")).toHaveText(
      app.t("privacy.review.checkRequests"),
    );
    await app.expectGlobalCriteria("privacy.review.title", { apiRequests: [...baseRequests, requestsUrl] });
    await screenshot(page, "privacy-review-unconfirmed");
    await actOffline(page, () => submit.click(), notice, app.t("privacy.review.unconfirmed"));

    // The same submission again: the API answers `200` with the request it stored the first time.
    const replay = page.waitForResponse((response) => response.url() === requestsUrl);
    await submit.click();
    const replayed = await replay;
    expect(replayed.status()).toBe(200);
    const request = (await replayed.json()) as RequestEntry;
    expect(submitted).toHaveLength(2);
    expect(submitted[1]?.key).toBe(submitted[0]?.key);
    expect(submitted[1]?.body).toEqual(submitted[0]?.body);
    expect(submitted[0]?.body).toMatchObject({ session_reference: me.session_reference, message });
    await expect(page.getByTestId("privacy-request-detail")).toHaveAttribute("data-status", "open");

    // One request on the overview, and one confirmation email (the third, after the notice and the link).
    await page.getByTestId("privacy-request-back").click();
    await expect(page.getByTestId(`privacy-request-${request.id}`)).toBeVisible();
    await expect(page.locator('[data-testid^="privacy-request-"][data-kind="human_review"]')).toHaveCount(1);
    await waitForMessages(email, 3);
    expect(await messageCount(email)).toBe(3);
    // One audit row names the request.
    const auditor = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const audit = await auditor.readAudit("privacy_request.created");
    await auditor.dispose();
    const rows = audit.items.filter((row) => JSON.stringify(row).includes(request.id));
    expect(rows).toHaveLength(1);
  });

  for (const trigger of ["visibilitychange", "online"] as const) {
    test(`a locked review survives a failed overview refetch on ${trigger} and sends its submission again once`, async ({
      app,
      page,
      account,
    }) => {
      test.setTimeout(240_000);
      await useOwnClientAddress(page);
      const meUrl = apiUrl(app, "v1/portal/me");
      const requestsUrl = apiUrl(app, "v1/portal/requests");
      await signInToPortal(app, account);
      const submitted = watchSubmissions(page, requestsUrl);
      const message = "Please review how my application was handled.";
      await page.getByTestId("privacy-review-new").click();
      const field = page.getByTestId("field-review-message");
      await field.fill(message);

      // The API creates the review, but its response never reaches the browser.
      app.monitor.expectFailedRequest(requestsUrl);
      await page.route(requestsUrl, async (route) => {
        const response = await route.fetch();
        expect(response.status()).toBe(201);
        await route.abort("connectionclosed");
      });
      const lost = page.waitForEvent("requestfailed", (request) => request.url() === requestsUrl);
      await page.getByTestId("privacy-review-submit").click();
      await lost;
      await page.unroute(requestsUrl);
      await expect(page.getByTestId("privacy-review-form")).toHaveAttribute("data-locked", "true");

      // The overview refetches and fails: the form stays mounted with its lock and its key.
      app.monitor.expectErrorResponse({ url: meUrl, status: 503 });
      let failures = 0;
      let failedAll: () => void = () => undefined;
      const answered = new Promise<void>((resolve) => {
        failedAll = resolve;
      });
      await page.route(meUrl, async (route) => {
        failures += 1;
        await route.fulfill({
          status: 503,
          contentType: "application/problem+json",
          body: JSON.stringify({
            type: "urn:talvoro:problem:service-unavailable",
            title: "Service unavailable",
            status: 503,
          }),
        });
        if (failures === 3) failedAll();
      });
      await page.evaluate((event) => {
        if (event === "online") window.dispatchEvent(new Event("offline"));
        window.dispatchEvent(new Event(event));
      }, trigger);
      // The query retries twice after the first failure.
      await answered;
      await page.unroute(meUrl);
      await page.evaluate(
        () => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))),
      );
      await expect(page.getByTestId("privacy-review-form")).toHaveAttribute("data-locked", "true");
      await expect(page.getByTestId("page-privacy-review-error")).toHaveCount(0);
      await expect(field).toHaveValue(message);

      // Send again: the same key, so the API answers with the request it stored the first time.
      const replay = page.waitForResponse((response) => response.url() === requestsUrl);
      await page.getByTestId("privacy-review-submit").click();
      expect((await replay).status()).toBe(200);
      expect(submitted).toHaveLength(2);
      expect(submitted[0]?.key).toBeTruthy();
      expect(submitted[1]?.key).toBe(submitted[0]?.key);
      expect(submitted[1]?.body).toEqual(submitted[0]?.body);

      // One request on the overview.
      await page.getByTestId("privacy-request-back").click();
      await expect(page.locator('[data-testid^="privacy-request-"][data-kind="human_review"]')).toHaveCount(1);
    });
  }
  test("returning to review after sign-out shows no previous evaluation or form", async ({ app, page, account }) => {
    await useOwnClientAddress(page);
    await signInToPortal(app, account);
    await page.getByTestId("privacy-review-new").click();
    await expect(page.getByTestId("privacy-review-form")).toBeVisible();
    await signOutElsewhere(app);
    const url = apiUrl(app, "v1/portal/me");
    app.monitor.expectErrorResponse({ url, status: 401 });
    expect(await answerTo(page, "GET", url, () => page.getByTestId("privacy-review-back").click())).toBe(401);
    await expect(page.getByTestId("privacy-request-form")).toBeVisible();
    expect(await answerTo(page, "GET", url, () => page.goBack())).toBe(401);
    await expect(page.getByTestId("privacy-session-ended")).toBeVisible();
    await expect(page.getByTestId("privacy-review-form")).toHaveCount(0);
    await expect(page.getByTestId("field-review-evaluation")).toHaveCount(0);
    await expect(page.locator('[data-testid^="review-evaluation-option-"]')).toHaveCount(0);
  });

  test("a server length refusal explains how to shorten the message", async ({ app, page, account }) => {
    await useOwnClientAddress(page);
    await signInToPortal(app, account);
    await page.getByTestId("privacy-review-new").click();
    await page.getByTestId("field-review-message").fill("Please review my application.");
    const url = apiUrl(app, "v1/portal/requests");
    app.monitor.expectErrorResponse({ url, status: 422 });
    await page.route(url, (route) =>
      route.fulfill({
        status: 422,
        contentType: "application/problem+json",
        json: {
          type: "urn:talvoro:problem:validation-failed",
          title: "Validation failed",
          status: 422,
          errors: [{ pointer: "/message", code: "message.too_long", message: "Too long" }],
        },
      }),
    );
    await page.getByTestId("privacy-review-submit").click();
    await expect(page.getByText(app.t("privacy.review.validation.messageTooLong"), { exact: true })).toBeVisible();
  });

  test("a request page does not keep a signed-out candidate's message or answer on a refetch", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(240_000);
    await useOwnClientAddress(page);
    await signInToPortal(app, account);
    await page.getByTestId("privacy-review-new").click();
    await page.getByTestId("field-review-message").fill("A private message of this candidate.");
    await page.getByTestId("privacy-review-submit").click();
    await expect(page.getByTestId("privacy-request-detail-message")).toBeVisible();

    await signOutElsewhere(app);
    app.monitor.expectErrorResponse({ url: /\/v1\/portal\/requests\//, status: 401 });
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    await expect(page.getByTestId("privacy-session-ended")).toBeVisible();
    await expect(page.getByTestId("privacy-request-detail-message")).toHaveCount(0);
    await expect(page.getByTestId("privacy-request-detail-response")).toHaveCount(0);
    await expect(page.getByTestId("privacy-request-detail")).toHaveCount(0);
  });

  for (const kind of ["human_review", "dispute"] as const) {
    test(`a ${kind} from a replaced session sends the displayed reference, shows the changed-session state, and needs a new action`, async ({
      app,
      page,
      account,
    }) => {
      test.setTimeout(240_000);
      await useOwnClientAddress(page);
      const meUrl = apiUrl(app, "v1/portal/me");
      const requestsUrl = apiUrl(app, "v1/portal/requests");
      const baseRequests = [
        capabilitiesUrl(app, account.organizationSlug),
        submissionsUrl(app),
        applicationsUrl(app),
        meUrl,
        apiUrl(app, "v1/portal/links"),
        apiUrl(app, "v1/portal/sessions"),
      ];
      const shown = await signInToPortal(app, account);
      const submitted = watchSubmissions(page, requestsUrl);
      await page.getByTestId("privacy-review-new").click();
      if (kind === "dispute") {
        await page.getByTestId("field-review-kind").click();
        await page.getByTestId("review-kind-option-dispute").click();
        await expect(page.getByTestId("field-review-kind")).toHaveText(app.t("candidates.requests.kinds.dispute"));
      }
      const message = `My record is wrong ${randomUUID().slice(0, 8)}.`;
      await page.getByTestId("field-review-message").fill(message);

      // The cookie now names a new session of the same candidate; the form stays open.
      const replacement = await replacePortalSession(app, account, shown.email, 3);
      expect(replacement.session_reference).not.toBe(shown.me.session_reference);

      app.monitor.expectErrorResponse({ url: requestsUrl, status: 409 });
      expect(await answerTo(page, "POST", requestsUrl, () => page.getByTestId("privacy-review-submit").click())).toBe(
        409,
      );
      await expect(page.getByTestId("privacy-session-changed")).toHaveText(app.t("privacy.request.sessionChanged"));
      await expect(page.getByTestId("privacy-portal")).toHaveCount(0);
      await expect(page.getByTestId("privacy-review")).toHaveCount(0);
      await expect(page.getByTestId("privacy-request-detail")).toHaveCount(0);
      expect(submitted).toHaveLength(1);
      expect(submitted[0]?.body).toMatchObject({ kind, session_reference: shown.me.session_reference });
      await app.expectGlobalCriteria("privacy.home.title", { apiRequests: [...baseRequests, requestsUrl] });
      await screenshot(page, `privacy-${kind}-session-changed`);

      // A fresh overview and a new action: the new request carries the replacement's reference and its own key.
      await page.getByTestId("privacy-refresh-overview").click();
      await expect(page.getByTestId("privacy-requests-empty")).toBeVisible();
      expect(submitted).toHaveLength(1);
      await page.getByTestId("privacy-review-new").click();
      if (kind === "dispute") {
        await page.getByTestId("field-review-kind").click();
        await page.getByTestId("review-kind-option-dispute").click();
      }
      await page.getByTestId("field-review-message").fill(message);
      expect(await answerTo(page, "POST", requestsUrl, () => page.getByTestId("privacy-review-submit").click())).toBe(
        201,
      );
      expect(submitted).toHaveLength(2);
      expect(submitted[1]?.body).toMatchObject({ kind, session_reference: replacement.session_reference });
      expect(submitted[1]?.key).toMatch(UUID);
      expect(submitted[1]?.key).not.toBe(submitted[0]?.key);
      await expect(page.getByTestId("privacy-request-detail")).toHaveAttribute("data-kind", kind);
    });
  }

  test("a committed review whose reply is lost, then a new sign-in and a retry, shows no success and needs a new action", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(240_000);
    await useOwnClientAddress(page);
    const meUrl = apiUrl(app, "v1/portal/me");
    const requestsUrl = apiUrl(app, "v1/portal/requests");
    const baseRequests = [
      capabilitiesUrl(app, account.organizationSlug),
      submissionsUrl(app),
      applicationsUrl(app),
      meUrl,
      apiUrl(app, "v1/portal/links"),
      apiUrl(app, "v1/portal/sessions"),
    ];
    const shown = await signInToPortal(app, account);
    const submitted = watchSubmissions(page, requestsUrl);
    const message = "Please review how my application was handled.";
    await page.getByTestId("privacy-review-new").click();
    await page.getByTestId("field-review-message").fill(message);

    app.monitor.expectFailedRequest(requestsUrl);
    await page.route(requestsUrl, async (route) => {
      const response = await route.fetch();
      expect(response.status()).toBe(201);
      await route.abort("connectionclosed");
    });
    const lost = page.waitForEvent("requestfailed", (request) => request.url() === requestsUrl);
    await page.getByTestId("privacy-review-submit").click();
    await lost;
    await page.unroute(requestsUrl);
    await expect(page.getByTestId("privacy-review-form")).toHaveAttribute("data-locked", "true");

    // The same candidate signs in again; the retry names the old reference and is refused.
    const replacement = await replacePortalSession(app, account, shown.email, 3);
    expect(replacement.session_reference).not.toBe(shown.me.session_reference);
    app.monitor.expectErrorResponse({ url: requestsUrl, status: 409 });
    expect(await answerTo(page, "POST", requestsUrl, () => page.getByTestId("privacy-review-submit").click())).toBe(
      409,
    );
    await expect(page.getByTestId("privacy-session-changed")).toHaveText(app.t("privacy.request.sessionChanged"));
    await expect(page.getByTestId("privacy-request-detail")).toHaveCount(0);
    await expect(page.getByTestId("privacy-request-sent")).toHaveCount(0);
    expect(submitted).toHaveLength(2);
    expect(submitted[1]?.key).toBe(submitted[0]?.key);
    expect(submitted[1]?.body).toMatchObject({ session_reference: shown.me.session_reference });
    await app.expectGlobalCriteria("privacy.home.title", { apiRequests: [...baseRequests, requestsUrl] });

    // A fresh overview shows the committed request once; sending needs a new action.
    await page.getByTestId("privacy-refresh-overview").click();
    await expect(page.locator('[data-testid^="privacy-request-"][data-kind="human_review"]')).toHaveCount(1);
    expect(submitted).toHaveLength(2);
  });
});

test("a US candidate sees why the earliest erasure date can move after re-entry", async ({ app, page, account }) => {
  test.setTimeout(180_000);
  await useOwnClientAddress(page);
  const { me } = await signInToPortal(app, account, { countryCode: "US" });
  const hold = me.profile.legal_hold_until;
  if (!hold) throw new Error("Expected a US legal hold");
  await page.getByTestId("privacy-erase-open").click();
  await page.getByTestId("privacy-erase-start").click();
  await page.getByTestId("privacy-erase-confirm").click();
  const view = page.getByTestId("privacy-erasure-scheduled");
  await expect(view).toBeVisible();
  await page.reload();
  await expect(view.getByTestId("privacy-erasure-scheduled-date")).toHaveText(portalDate(app.locale, hold));
  await expect(view).toContainText(app.t("privacy.erase.scheduledDescription"));
  await expect(view).toContainText(app.t("privacy.erase.scheduledFor"));
  if (app.locale === "en-US") {
    await expect(view).toContainText(/at least.*next daily run.*within one day.*activity.*rules.*later/i);
  }
  await screenshot(page, "privacy-erasure-earliest-date");
});
