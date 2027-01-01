/**
 * The candidate privacy portal's overview and erasure page (consent, privacy, and AI audit spec
 * §7.6, §9 S8 AC 1 and 2, R2), against the real API through the one-origin static server. Every
 * sign-in goes through the magic link emailed to the local Mailpit (`support/mailpit.ts`). Each
 * scenario creates its own candidates through the staff API, never the database, and sends its link
 * requests from a client address of its own. Runs in every project: `en-US` and `pt-BR`, Light and
 * Dark.
 */

import type { Page, Route } from "@playwright/test";

import type { E2eAccount } from "./support/accounts";
import { type AppDriver, expect, test } from "./support/app-test";
import { animationsFinished, findContrastFailures } from "./support/audits";
import { useOwnClientAddress } from "./support/client-address";
import { emailedPortalLink, messageCount } from "./support/mailpit";
import { actOffline } from "./support/offline";
import {
  answerTo,
  apiUrl,
  capabilitiesUrl,
  type PortalMe,
  portalDate,
  portalHomeUrls,
  requestPortalLinkOnPage,
  screenshot,
  signInInOtherTab,
  signInToPortal,
} from "./support/portal";
import { randomUUID } from "node:crypto";
import { readFile } from "node:fs/promises";

type ErasureBody = { request_id: string; status: string; erased_at?: string | null; execute_after?: string | null };

/** A promise the test resolves itself: `opened` settles once `open` is called. */
function latch(): { opened: Promise<void>; open: () => void } {
  let open: () => void = () => undefined;
  const opened = new Promise<void>((resolve) => {
    open = resolve;
  });
  return { opened, open };
}

const RECENT_SIGN_IN_REQUIRED = {
  type: "urn:talvoro:problem:recent-sign-in-required",
  title: "Recent Sign-In Required",
  status: 403,
  detail: "Erasure needs a portal sign-in from the last 15 minutes.",
};

/** The name of the cookie that records which organization a portal session was opened for. */
const RECORD_COOKIE = "veytor_portal_org";

/** A window focus, on which the page reads the overview again. */
function focusAgain(page: Page): Promise<void> {
  return page.evaluate(() => {
    window.dispatchEvent(new Event("visibilitychange"));
  });
}

/** Signs a candidate in and opens the erasure confirmation. */
async function openErasureConfirmation(app: AppDriver, page: Page, account: E2eAccount) {
  const signedIn = await signInToPortal(app, account);
  await page.getByTestId("privacy-erase-open").click();
  await page.getByTestId("privacy-erase-start").click();
  return signedIn;
}

test.describe("Privacy portal overview and erasure", () => {
  test("the overview lists AI evaluations and requests with their status and due dates", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(180_000);
    await useOwnClientAddress(page);
    const meUrl = apiUrl(app, "v1/portal/me");
    await signInToPortal(app, account);
    const evaluation: PortalMe["ai_evaluations"][number] = {
      id: randomUUID(),
      occurred_at: "2026-11-30T14:03:00Z",
      purpose: "ai_scoring",
      feature: "candidate_match",
      provider: "fake",
      model: "fake-model-1",
    };
    const confirmed: PortalMe["ai_evaluations"][number] = {
      ...evaluation,
      id: randomUUID(),
      purpose: "interview_recording",
      feature: "screening.transcription",
    };
    const hidden = {
      id: randomUUID(),
      occurred_at: "2026-11-29T14:03:00Z",
      feature: "screening.transcription",
      recipient_unverified: true,
    };
    const request = {
      id: randomUUID(),
      kind: "human_review",
      status: "open",
      due_at: "2026-12-31T00:00:00Z",
      created_at: "2026-11-30T14:03:00Z",
      has_response: false,
    };
    const withMetadata = async (route: Route) => {
      const response = await route.fetch();
      const body = (await response.json()) as PortalMe;
      await route.fulfill({
        response,
        json: { ...body, ai_evaluations: [evaluation, confirmed, hidden], requests: [request] },
      });
    };
    await page.route(meUrl, withMetadata);
    await page.reload();

    await expect(page.getByTestId(`privacy-evaluation-purpose-${evaluation.id}`)).toHaveText(
      app.t("privacy.purposes.ai_scoring.title"),
    );
    await expect(page.getByTestId(`privacy-evaluation-model-${evaluation.id}`)).toContainText("candidate_match");
    await expect(page.getByTestId(`privacy-evaluation-warning-${hidden.id}`)).toHaveText(
      app.t("privacy.evaluations.recipientUnverified"),
    );
    await expect(page.getByTestId(`privacy-evaluation-purpose-${hidden.id}`)).toHaveCount(0);
    await expect(page.getByTestId(`privacy-evaluation-model-${hidden.id}`)).toHaveCount(0);
    const transcription = app.t("privacy.evaluations.screeningTranscription");
    await expect(page.getByTestId(`privacy-evaluation-${hidden.id}`)).toContainText(transcription);
    await expect(page.getByTestId(`privacy-evaluation-model-${confirmed.id}`)).toContainText(transcription);
    await expect(page.getByTestId(`privacy-evaluation-model-${confirmed.id}`)).toContainText("fake-model-1");
    const row = page.getByTestId(`privacy-request-${request.id}`);
    await expect(row).toHaveAttribute("data-kind", "human_review");
    await expect(row).toHaveAttribute("data-status", "open");
    await expect(page.getByTestId(`privacy-request-status-${request.id}`)).toHaveText(
      app.t("candidates.requests.statuses.open"),
    );
    await expect(page.getByTestId(`privacy-request-due-${request.id}`)).toHaveText(
      portalDate(app.locale, request.due_at),
    );
    await app.expectGlobalCriteria("privacy.home.title", {
      apiRequests: [
        capabilitiesUrl(app, account.organizationSlug),
        ...portalHomeUrls(app),
        meUrl,
        apiUrl(app, "v1/portal/links"),
        apiUrl(app, "v1/portal/sessions"),
      ],
    });
    await screenshot(page, "privacy-overview-lists");
  });

  test("evaluations older than the latest ones load on request and can be reviewed", async ({ app, page, account }) => {
    test.setTimeout(180_000);
    await useOwnClientAddress(page);
    const meUrl = apiUrl(app, "v1/portal/me");
    await signInToPortal(app, account);
    const evaluation = (occurredAt: string): PortalMe["ai_evaluations"][number] => ({
      id: randomUUID(),
      occurred_at: occurredAt,
      purpose: "ai_scoring",
      feature: "candidate_match",
      provider: "fake",
      model: "fake-model-1",
    });
    const latest = evaluation("2026-11-30T14:03:00Z");
    const older = evaluation("2026-10-30T14:03:00Z");
    const oldest = {
      id: randomUUID(),
      occurred_at: "2026-09-30T14:03:00Z",
      feature: "screening.transcription",
      recipient_unverified: true,
    };
    // The real overview of a new candidate holds nothing older, so there is no control.
    await expect(page.getByTestId("privacy-evaluations-empty")).toBeVisible();
    await expect(page.getByTestId("privacy-evaluations-older")).toHaveCount(0);
    await page.route(meUrl, async (route: Route) => {
      const response = await route.fetch();
      const body = (await response.json()) as PortalMe;
      await route.fulfill({
        response,
        json: { ...body, ai_evaluations: [latest], ai_evaluations_next_cursor: "first" },
      });
    });
    app.monitor.expectErrorResponse({ url: /\/v1\/portal\/ai-evaluations\?/, status: 503 });
    let failNext = true;
    // The first page that arrives waits for the test, so the loading state can be read.
    const held = latch();
    const cursors: (string | null)[] = [];
    await page.route(
      (url) => url.pathname.endsWith("/v1/portal/ai-evaluations"),
      async (route: Route) => {
        if (failNext) {
          failNext = false;
          await route.fulfill({ status: 503, json: {} });
          return;
        }
        const cursor = new URL(route.request().url()).searchParams.get("cursor");
        cursors.push(cursor);
        const first = cursor === "first";
        if (first) await held.opened;
        await route.fulfill({
          json: first ? { items: [older], next_cursor: "second" } : { items: [oldest], next_cursor: null },
        });
      },
    );
    await page.reload();

    const button = page.getByTestId("privacy-evaluations-older");
    const failure = page.getByTestId("privacy-evaluations-older-error");
    const status = page.getByTestId("privacy-evaluations-older-status");
    const loaded = app.t("privacy.evaluations.older.loaded_one").replace("{{count}}", "1");
    await expect(button).toHaveText(app.t("privacy.evaluations.older.load"));
    await button.press("Enter");
    await expect(failure).toHaveText(app.t("privacy.evaluations.older.failed"));
    await expect(button).toBeFocused();
    await screenshot(page, "privacy-evaluations-older-error");

    await button.press("Enter");
    await expect(button).toHaveText(app.t("privacy.evaluations.older.loading"));
    await expect(button).toHaveAttribute("aria-disabled", "true");
    await expect(button).toBeFocused();
    await button.press("Enter");
    held.open();
    await expect(page.getByTestId(`privacy-evaluation-${older.id}`)).toBeFocused();
    expect(cursors, "a press while loading reads nothing").toEqual(["first"]);
    await expect(failure).toHaveCount(0);
    await expect(status).toHaveText(loaded);
    await button.press("Enter");
    await expect(page.getByTestId(`privacy-evaluation-${oldest.id}`)).toBeFocused();
    await expect(button).toHaveCount(0);
    await screenshot(page, "privacy-evaluations-older-loaded");

    await page.getByTestId("privacy-review-new").click();
    const select = page.getByTestId("field-review-evaluation");
    await button.press("Enter");
    await expect(status).toHaveText(loaded);
    await button.press("Enter");
    await expect(button).toHaveCount(0);
    await expect(select).toBeFocused();
    await select.click();
    const option = page.getByTestId(`review-evaluation-option-${oldest.id}`);
    await expect(option).toContainText(app.t("privacy.review.unverifiedRecipient"));
    await option.click();
    await page.getByTestId("field-review-message").fill("Please review this evaluation.");
    const requestsUrl = apiUrl(app, "v1/portal/requests");
    // The evaluation exists only in this test's answers, so the request is read here and not sent on.
    app.monitor.expectErrorResponse({ url: requestsUrl, status: 503 });
    await page.route(requestsUrl, (route: Route) => route.fulfill({ status: 503, json: {} }));
    const sent = page.waitForResponse(
      (response) => response.url() === requestsUrl && response.request().method() === "POST",
    );
    await page.getByTestId("privacy-review-submit").click();
    expect((await sent).request().postDataJSON()).toMatchObject({ kind: "human_review", ai_audit_entry_id: oldest.id });
  });

  for (const { title, refusal } of [
    { title: "announces it", refusal: null },
    { title: "leaves the portal when the session has ended", refusal: { status: 401, notice: "session-ended" } },
    { title: "leaves the portal when the session was replaced", refusal: { status: 403, notice: "session-changed" } },
  ]) {
    test(`a failed sign-out reads the next page of older evaluations again, then ${title}`, async ({
      app,
      page,
      account,
    }) => {
      test.setTimeout(180_000);
      await useOwnClientAddress(page);
      const meUrl = apiUrl(app, "v1/portal/me");
      const signOutUrl = apiUrl(app, "v1/portal/sessions/current");
      await signInToPortal(app, account);
      const evaluation = (occurredAt: string): PortalMe["ai_evaluations"][number] => ({
        id: randomUUID(),
        occurred_at: occurredAt,
        purpose: "ai_scoring",
        feature: "candidate_match",
        provider: "fake",
        model: "fake-model-1",
      });
      const older = evaluation("2026-10-30T14:03:00Z");
      const oldest = evaluation("2026-09-30T14:03:00Z");
      await page.route(meUrl, async (route: Route) => {
        const response = await route.fetch();
        const body = (await response.json()) as PortalMe;
        await route.fulfill({
          response,
          json: {
            ...body,
            ai_evaluations: [evaluation("2026-11-30T14:03:00Z")],
            ai_evaluations_next_cursor: "first",
          },
        });
      });
      // The second page is held twice: the read the sign-out cancels, and the one that runs again.
      const cancelledRead = latch();
      const resumedRead = latch();
      let secondReads = 0;
      await page.route(
        (url) => url.pathname.endsWith("/v1/portal/ai-evaluations"),
        async (route: Route) => {
          if (new URL(route.request().url()).searchParams.get("cursor") === "first") {
            await route.fulfill({ json: { items: [older], next_cursor: "second" } });
            return;
          }
          secondReads += 1;
          const resumed = secondReads > 1;
          await (resumed ? resumedRead : cancelledRead).opened;
          if (resumed && refusal) {
            await route.fulfill({ status: refusal.status, json: {} });
            return;
          }
          await route.fulfill({ json: { items: [oldest], next_cursor: null } });
        },
      );
      if (refusal) {
        app.monitor.expectErrorResponse({
          url: apiUrl(app, "v1/portal/ai-evaluations?cursor=second"),
          status: refusal.status,
        });
      }
      const signOutAnswer = latch();
      app.monitor.expectErrorResponse({ url: signOutUrl, status: 503 });
      await page.route(signOutUrl, async (route: Route) => {
        await signOutAnswer.opened;
        await route.fulfill({ status: 503, json: {} });
      });
      await page.reload();

      const button = page.getByTestId("privacy-evaluations-older");
      const status = page.getByTestId("privacy-evaluations-older-status");
      await button.press("Enter");
      await expect(page.getByTestId(`privacy-evaluation-${older.id}`)).toBeFocused();
      await button.press("Enter");
      await expect.poll(() => secondReads).toBe(1);
      await page.getByTestId("privacy-sign-out").click();
      // The sign-out cancelled the read: the button is at rest, and nothing is announced.
      await expect(button).toHaveText(app.t("privacy.evaluations.older.load"));
      await expect(status).toHaveText("");
      await expect(page.getByTestId(`privacy-evaluation-${oldest.id}`)).toHaveCount(0);
      signOutAnswer.open();
      await expect(page.getByTestId("privacy-sign-out-error")).toBeVisible();
      await expect.poll(() => secondReads).toBe(2);
      cancelledRead.open();
      resumedRead.open();
      if (refusal) {
        await expect(page).toHaveURL(new RegExp(`notice=${refusal.notice}`));
      } else {
        await expect(page.getByTestId(`privacy-evaluation-${oldest.id}`)).toBeFocused();
        await expect(status).toHaveText(app.t("privacy.evaluations.older.loaded_one").replace("{{count}}", "1"));
      }
      // Leaving the portal reads the overview again. A handler that still holds that read finishes
      // before the page closes, or its response is disposed under it.
      await page.unrouteAll({ behavior: "wait" });
    });
  }

  test("a candidate erases their data and keeps the receipt; the session ends and a new link sends nothing", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(240_000);
    await useOwnClientAddress(page);
    const meUrl = apiUrl(app, "v1/portal/me");
    const linksUrl = apiUrl(app, "v1/portal/links");
    const erasureUrl = apiUrl(app, "v1/portal/erasure");
    const baseRequests = [
      capabilitiesUrl(app, account.organizationSlug),
      ...portalHomeUrls(app),
      meUrl,
      linksUrl,
      apiUrl(app, "v1/portal/sessions"),
    ];
    const { email, fullName, me } = await signInToPortal(app, account);
    expect(me.profile.legal_hold_until ?? null, "no legal hold for this candidate").toBeNull();

    // The record of the session's organization holds names of the organization, never the candidate.
    const [record] = (await page.context().cookies()).filter((cookie) => cookie.name === RECORD_COOKIE);
    expect(record, "the session's organization record").toBeDefined();
    expect(record?.sameSite).toBe("Strict");
    expect(record?.httpOnly).toBe(false);
    expect(decodeURIComponent(record?.value ?? "")).not.toContain(fullName);
    expect(decodeURIComponent(record?.value ?? "")).not.toContain(email);

    // The erasure page explains what is removed and what is kept, before anything happens.
    await page.getByTestId("privacy-erase-open").click();
    const erase = page.getByTestId("privacy-erase");
    await expect(erase.getByRole("heading", { level: 1 })).toHaveText(app.t("privacy.erase.title"));
    await expect(erase).toHaveAttribute("data-hold", "none");
    for (const item of ["record", "messages", "evaluations", "files", "sessions"]) {
      await expect(page.getByTestId(`privacy-erase-removed-${item}`)).toHaveText(
        app.t(`privacy.erase.removed.${item}`),
      );
    }
    for (const item of ["counts", "consents", "requests", "audit"]) {
      await expect(page.getByTestId(`privacy-erase-kept-${item}`)).toHaveText(app.t(`privacy.erase.kept.${item}`));
    }
    await expect(page.getByTestId("privacy-erase-recent-sign-in-rule")).toHaveText(
      app.t("privacy.erase.recentSignInRule"),
    );
    // No destructive action shows before the confirmation step.
    await expect(page.getByTestId("privacy-erase-confirm")).toHaveCount(0);
    await app.expectGlobalCriteria("privacy.erase.title", { apiRequests: baseRequests });
    await screenshot(page, "privacy-erase");

    // The confirmation step. Keeping the data closes it and erases nothing.
    await page.getByTestId("privacy-erase-start").click();
    const dialog = page.getByTestId("privacy-erase-dialog");
    await expect(dialog.getByRole("heading")).toHaveText(app.t("privacy.erase.confirmTitle"));
    await expect(dialog).toContainText(app.t("privacy.erase.confirmNow"));
    await app.expectGlobalCriteria("privacy.erase.title", { apiRequests: baseRequests });
    await screenshot(page, "privacy-erase-confirm");
    await page.getByTestId("privacy-erase-confirm").hover();
    await animationsFinished(page);
    expect(await findContrastFailures(page), "erasure confirmation hover contrast (REL-07)").toEqual([]);
    await screenshot(page, "privacy-erase-confirm-hover");
    await page.getByTestId("privacy-erase-cancel").click();
    await expect(dialog).toHaveCount(0);
    expect(app.monitor.apiRequests()).not.toContain(erasureUrl);

    // Erase: the request names the reference of the overview on screen, and the receipt shows.
    await page.getByTestId("privacy-erase-start").click();
    const sent = page.waitForRequest((request) => request.url() === erasureUrl);
    const answered = page.waitForResponse((response) => response.url() === erasureUrl);
    await page.getByTestId("privacy-erase-confirm").click();
    expect((await sent).postDataJSON()).toEqual({ confirm: true, session_reference: me.session_reference });
    const erasureResponse = await answered;
    expect(erasureResponse.status()).toBe(200);
    const erased = (await erasureResponse.json()) as ErasureBody;
    expect(erased.status).toBe("completed");
    const receipt = page.getByTestId("privacy-erasure-receipt");
    await expect(receipt).toHaveAttribute("data-status", "completed");
    await expect(receipt.getByRole("heading", { level: 1 })).toHaveText(app.t("privacy.erase.receiptTitle"));
    await expect(page.getByTestId("privacy-erasure-receipt-id")).toHaveText(erased.request_id);
    await expect(page.getByTestId("privacy-erasure-receipt-erased-at")).toBeVisible();
    await expect(page.getByTestId("privacy-erasure-receipt-organization")).toHaveText(me.controller.organization_name);
    await app.expectGlobalCriteria("privacy.erase.title", { apiRequests: [...baseRequests, erasureUrl] });
    await screenshot(page, "privacy-erasure-receipt");
    // The session ended, and its organization record went with it.
    expect((await page.context().cookies()).filter((cookie) => cookie.name === RECORD_COOKIE)).toEqual([]);

    // The old session gets `401`, and the portal shows the request form again.
    const stale = await page.request.get(meUrl);
    expect(stale.status()).toBe(401);
    expect(await answerTo(page, "GET", meUrl, () => page.getByTestId("privacy-erasure-receipt-back").click())).toBe(
      401,
    );
    await expect(page.getByTestId("privacy-request-form")).toBeVisible();
    await expect(page.getByTestId("privacy-portal")).toHaveCount(0);

    // A new link request for the erased email gets the same confirmation and sends no email.
    const before = await messageCount(email);
    const response = await requestPortalLinkOnPage(app, email);
    const traceId = await response.headerValue("x-request-id");
    expect(traceId).toBeTruthy();
    // The 202 precedes the account lookup. Wait for this request's background outcome before
    // checking Mailpit: the API logs not_sent once the lookup has found no links to send.
    const apiLog = new URL("../test-results/community-api.log", import.meta.url);
    await expect
      .poll(
        async () => {
          const log = await readFile(apiLog, "utf8");
          const outcome = log
            .split("\n")
            .find((line) => line.includes('event="portal.link.requested"') && line.includes(`trace_id="${traceId}"`));
          return outcome?.match(/outcome="([^"]+)"/)?.[1];
        },
        { message: "background outcome of the erased candidate's link request", timeout: 20_000 },
      )
      .toBe("not_sent");
    expect(await messageCount(email), "emails to the erased candidate after the erasure").toBe(before);
    await app.expectGlobalCriteria("privacy.home.title", { apiRequests: [...baseRequests, erasureUrl] });
  });

  test("a US candidate's erasure is scheduled for the end of the legal hold, with its date", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(180_000);
    await useOwnClientAddress(page);
    const erasureUrl = apiUrl(app, "v1/portal/erasure");
    const baseRequests = [
      capabilitiesUrl(app, account.organizationSlug),
      ...portalHomeUrls(app),
      apiUrl(app, "v1/portal/me"),
      apiUrl(app, "v1/portal/links"),
      apiUrl(app, "v1/portal/sessions"),
    ];
    // A US resident: the one-year legal hold schedules the erasure instead of running it.
    const { me } = await signInToPortal(app, account, { countryCode: "US" });
    const holdUntil = me.profile.legal_hold_until ?? "";
    expect(holdUntil, "a legal hold for a US candidate").not.toBe("");

    // The page says the erasure will be scheduled, and until when.
    await page.getByTestId("privacy-erase-open").click();
    await expect(page.getByTestId("privacy-erase")).toHaveAttribute("data-hold", "legal-hold");
    await expect(page.getByTestId("privacy-erase-hold")).toContainText(app.t("privacy.erase.holdTitle"));
    await expect(page.getByTestId("privacy-erase-hold-until")).toHaveText(portalDate(app.locale, holdUntil));
    await page.getByTestId("privacy-erase-start").click();
    await expect(page.getByTestId("privacy-erase-dialog")).toContainText(app.t("privacy.erase.confirmScheduled"));
    await app.expectGlobalCriteria("privacy.erase.title", { apiRequests: baseRequests });
    await screenshot(page, "privacy-erase-hold-confirm");

    const answered = page.waitForResponse((response) => response.url() === erasureUrl);
    await page.getByTestId("privacy-erase-confirm").click();
    const erasureResponse = await answered;
    expect(erasureResponse.status()).toBe(200);
    const scheduled = (await erasureResponse.json()) as ErasureBody;
    expect(scheduled.status).toBe("scheduled");
    const executeAfter = scheduled.execute_after ?? "";
    expect(executeAfter).not.toBe("");

    // The scheduled date, and the request in the list.
    const view = page.getByTestId("privacy-erasure-scheduled");
    await expect(view.getByRole("heading", { level: 1 })).toHaveText(app.t("privacy.erase.scheduledTitle"));
    await expect(page.getByTestId("privacy-erasure-scheduled-date")).toHaveText(portalDate(app.locale, executeAfter));
    await expect(page.getByTestId("privacy-erasure-scheduled-id")).toHaveText(scheduled.request_id);
    await app.expectGlobalCriteria("privacy.erase.title", { apiRequests: [...baseRequests, erasureUrl] });
    await screenshot(page, "privacy-erasure-scheduled");

    // The session stays open under the hold: the home lists the scheduled erasure, and every
    // consent was withdrawn.
    await page.getByTestId("privacy-erase-back").click();
    const row = page.getByTestId(`privacy-request-${scheduled.request_id}`);
    await expect(row).toHaveAttribute("data-kind", "erasure");
    await expect(page.getByTestId(`privacy-request-status-${scheduled.request_id}`)).toHaveText(
      app.t("candidates.requests.statuses.scheduled"),
    );

    // Coming back to the erasure page shows the date of the request, read from the request itself,
    // even when the overview's hold end moved (staff activity moves `legal_hold_until`, not the request).
    const meUrl = apiUrl(app, "v1/portal/me");
    await page.route(meUrl, async (route) => {
      const response = await route.fetch();
      const body = (await response.json()) as PortalMe;
      const moved = new Date(new Date(holdUntil).getTime() + 30 * 24 * 60 * 60 * 1000).toISOString();
      body.profile.legal_hold_until = moved;
      await route.fulfill({ response, json: body });
    });
    // A failed read of the request shows an error and a retry, never a blank date. The query
    // retries a 5xx twice, so the route fails all three attempts.
    const requestUrl = apiUrl(app, `v1/portal/requests/${scheduled.request_id}`);
    await page.route(
      requestUrl,
      (route) => route.fulfill({ status: 500, contentType: "application/json", body: "{}" }),
      {
        times: 3,
      },
    );
    app.monitor.expectErrorResponse({ url: requestUrl, status: 500 });
    await page.getByTestId("privacy-erase-open").click();
    await expect(page.getByTestId("privacy-erasure-scheduled-date-error")).toContainText(
      app.t("privacy.home.loadFailed"),
      { timeout: 20_000 },
    );
    await expect(page.getByTestId("privacy-erasure-scheduled-date")).not.toContainText(
      portalDate(app.locale, executeAfter),
    );
    const requestRead = page.waitForResponse((response) => response.url() === requestUrl);
    await page.getByTestId("privacy-erasure-scheduled-date-error-retry").click();
    expect((await requestRead).status()).toBe(200);
    await expect(page.getByTestId("privacy-erasure-scheduled-date-error")).toHaveCount(0);
    await expect(page.getByTestId("privacy-erasure-scheduled-date")).toHaveText(portalDate(app.locale, executeAfter));
    await expect(page.getByTestId("privacy-erase-start")).toHaveCount(0);
    await app.expectGlobalCriteria("privacy.erase.title", {
      apiRequests: [...baseRequests, erasureUrl, apiUrl(app, `v1/portal/requests/${scheduled.request_id}`)],
    });
  });

  test("an erasure from a sign-in older than 15 minutes asks for a new link and erases nothing", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(180_000);
    await useOwnClientAddress(page);
    const slug = account.organizationSlug;
    const linksUrl = apiUrl(app, "v1/portal/links");
    const erasureUrl = apiUrl(app, "v1/portal/erasure");
    const baseRequests = [
      capabilitiesUrl(app, account.organizationSlug),
      ...portalHomeUrls(app),
      apiUrl(app, "v1/portal/me"),
      linksUrl,
      apiUrl(app, "v1/portal/sessions"),
    ];
    const { email } = await signInToPortal(app, account);

    // A real session cannot age 15 minutes in a test, so the answer is the API's documented body.
    await page.route(erasureUrl, (route) =>
      route.fulfill({
        status: 403,
        contentType: "application/problem+json",
        body: JSON.stringify(RECENT_SIGN_IN_REQUIRED),
      }),
    );
    app.monitor.expectErrorResponse({ url: erasureUrl, status: 403 });
    await page.getByTestId("privacy-erase-open").click();
    await page.getByTestId("privacy-erase-start").click();
    expect(await answerTo(page, "POST", erasureUrl, () => page.getByTestId("privacy-erase-confirm").click())).toBe(403);

    // The page asks for a new link; the confirmation step is gone, and nothing was erased.
    await expect(page.getByTestId("privacy-erase-dialog")).toHaveCount(0);
    await expect(page.getByTestId("privacy-erase-recent-sign-in")).toContainText(
      app.t("privacy.erase.recentSignInTitle"),
    );
    await expect(page.getByTestId("privacy-erase-start")).toHaveCount(0);
    await expect(page.getByTestId("privacy-erasure-receipt")).toHaveCount(0);
    await app.expectGlobalCriteria("privacy.erase.title", { apiRequests: [...baseRequests, erasureUrl] });
    await screenshot(page, "privacy-erase-recent-sign-in");

    // Offline, no link is asked for: the page says so and keeps the button.
    let linkAttempts = 0;
    page.on("request", (request) => {
      if (request.url() === linksUrl && request.method() === "POST") linkAttempts += 1;
    });
    await page.context().setOffline(true);
    await page.getByTestId("privacy-erase-new-link").click();
    await expect(page.getByTestId("privacy-erase-link-offline")).toHaveText(app.t("privacy.request.offline"));
    await expect(page.getByTestId("privacy-erase-link-sent")).toHaveCount(0);
    await expect(page.getByTestId("privacy-erase-new-link")).toBeEnabled();
    await screenshot(page, "privacy-erase-link-offline");
    const reread = page.waitForResponse(apiUrl(app, "v1/portal/me"));
    await page.context().setOffline(false);
    await reread;
    expect(linkAttempts).toBe(0);

    const linkRequest = page.waitForRequest((request) => request.url() === linksUrl);
    expect(await answerTo(page, "POST", linksUrl, () => page.getByTestId("privacy-erase-new-link").click())).toBe(202);
    expect((await linkRequest).postDataJSON()).toEqual({ organization_slug: slug, email });
    expect(linkAttempts).toBe(1);
    await expect(page.getByTestId("privacy-erase-link-sent")).toContainText(app.t("privacy.erase.linkSentDescription"));
    // The new link arrives: the third email, after the notice and the first link.
    await emailedPortalLink(email, slug, 3);
    await app.expectGlobalCriteria("privacy.erase.title", { apiRequests: [...baseRequests, erasureUrl] });
  });

  test("returning to the erase page after a new sign-in shows none of the previous session's link or notice state", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(240_000);
    await useOwnClientAddress(page);
    const meUrl = apiUrl(app, "v1/portal/me");
    const linksUrl = apiUrl(app, "v1/portal/links");
    const erasureUrl = apiUrl(app, "v1/portal/erasure");
    const { email } = await signInToPortal(app, account);

    // The first session asks for a new link: the page shows the recent sign-in notice and "link sent".
    await page.route(erasureUrl, (route) =>
      route.fulfill({
        status: 403,
        contentType: "application/problem+json",
        body: JSON.stringify(RECENT_SIGN_IN_REQUIRED),
      }),
    );
    app.monitor.expectErrorResponse({ url: erasureUrl, status: 403 });
    await page.getByTestId("privacy-erase-open").click();
    await page.getByTestId("privacy-erase-start").click();
    expect(await answerTo(page, "POST", erasureUrl, () => page.getByTestId("privacy-erase-confirm").click())).toBe(403);
    expect(await answerTo(page, "POST", linksUrl, () => page.getByTestId("privacy-erase-new-link").click())).toBe(202);
    await expect(page.getByTestId("privacy-erase-link-sent")).toBeVisible();
    await page.unroute(erasureUrl);

    // Another candidate signs in through a link, in another tab; this tab comes back and reads its overview.
    const other = await signInInOtherTab(app, account, "returning");
    const refetched = page.waitForResponse(
      (response) => response.url() === meUrl && response.request().method() === "GET",
    );
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    expect((await refetched).status()).toBe(200);

    // Nothing of the previous candidate's page state carries over to the new session.
    await expect(page.getByTestId("privacy-erase-link-sent")).toHaveCount(0);
    await expect(page.getByTestId("privacy-erase-recent-sign-in")).toHaveCount(0);
    await expect(page.getByText(email)).toHaveCount(0);
    await other.tab.close();
  });

  test("a session replaced after an erasure was scheduled shows none of the previous candidate's result", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(240_000);
    await useOwnClientAddress(page);
    const meUrl = apiUrl(app, "v1/portal/me");
    const erasureUrl = apiUrl(app, "v1/portal/erasure");
    await signInToPortal(app, account, { countryCode: "US" });

    await page.getByTestId("privacy-erase-open").click();
    await page.getByTestId("privacy-erase-start").click();
    const answered = page.waitForResponse((response) => response.url() === erasureUrl);
    await page.getByTestId("privacy-erase-confirm").click();
    const scheduled = (await (await answered).json()) as ErasureBody;
    expect(scheduled.status).toBe("scheduled");
    await expect(page.getByTestId("privacy-erasure-scheduled")).toBeVisible();

    // Another candidate replaces the session; this tab reads its overview again.
    const other = await signInInOtherTab(app, account, "after-schedule");
    const refetched = page.waitForResponse(
      (response) => response.url() === meUrl && response.request().method() === "GET",
    );
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    expect((await refetched).status()).toBe(200);

    // The scheduled result and its request belong to the first candidate: the page shows the new session's.
    await expect(page.getByTestId("privacy-erasure-scheduled")).toHaveCount(0);
    await expect(page.getByText(scheduled.request_id)).toHaveCount(0);
    await expect(page.getByTestId("privacy-erase")).toBeVisible();
    await other.tab.close();
  });

  test("an erasure sent before the page notices a replaced session is refused and shows the changed-session state", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(240_000);
    await useOwnClientAddress(page);
    const meUrl = apiUrl(app, "v1/portal/me");
    const erasureUrl = apiUrl(app, "v1/portal/erasure");
    const baseRequests = [
      capabilitiesUrl(app, account.organizationSlug),
      ...portalHomeUrls(app),
      meUrl,
      apiUrl(app, "v1/portal/links"),
      apiUrl(app, "v1/portal/sessions"),
    ];
    const first = await signInToPortal(app, account);

    // The original overview stays on screen while another tab replaces the session; no refetch.
    await page.getByTestId("privacy-erase-open").click();
    await page.getByTestId("privacy-erase-start").click();
    await expect(page.getByTestId("privacy-erase-confirm-name")).toContainText(first.fullName);
    const other = await signInInOtherTab(app, account, "second");
    const replacement = (await (await page.request.get(meUrl)).json()) as PortalMe;
    expect(replacement.session_reference).not.toBe(first.me.session_reference);

    // The one outgoing request names the reference of the overview that was displayed.
    const requests: string[] = [];
    page.on("request", (request) => {
      if (request.url() === erasureUrl) {
        requests.push(request.url());
      }
    });
    app.monitor.expectErrorResponse({ url: erasureUrl, status: 409 });
    const sent = page.waitForRequest((request) => request.url() === erasureUrl);
    expect(await answerTo(page, "POST", erasureUrl, () => page.getByTestId("privacy-erase-confirm").click())).toBe(409);
    expect((await sent).postDataJSON()).toEqual({ confirm: true, session_reference: first.me.session_reference });

    // The translated changed-session state: no receipt, no retry, nothing erased.
    await expect(page.getByTestId("privacy-session-changed")).toContainText(app.t("privacy.request.sessionChanged"));
    await expect(page.getByTestId("privacy-erasure-receipt")).toHaveCount(0);
    await expect(page.getByTestId("privacy-erase-confirm")).toHaveCount(0);
    await expect(page.getByText(app.t("privacy.erase.failed"))).toHaveCount(0);
    expect(requests).toHaveLength(1);
    await app.expectGlobalCriteria("privacy.home.title", { apiRequests: [...baseRequests, erasureUrl] });

    // A fresh overview shows the candidate now signed in; a new action sends its reference.
    await page.getByTestId("privacy-refresh-overview").click();
    await expect(page.getByTestId("privacy-candidate-email")).toHaveText(other.email);
    await page.getByTestId("privacy-erase-open").click();
    await page.getByTestId("privacy-erase-start").click();
    const resent = page.waitForRequest((request) => request.url() === erasureUrl);
    expect(await answerTo(page, "POST", erasureUrl, () => page.getByTestId("privacy-erase-confirm").click())).toBe(200);
    expect((await resent).postDataJSON()).toEqual({ confirm: true, session_reference: replacement.session_reference });
    await expect(page.getByTestId("privacy-erasure-receipt")).toBeVisible();
    await other.tab.close();
  });

  test("an erasure after another sign-in replaced the session erases nothing and needs a fresh overview", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(240_000);
    await useOwnClientAddress(page);
    const meUrl = apiUrl(app, "v1/portal/me");
    const erasureUrl = apiUrl(app, "v1/portal/erasure");
    const baseRequests = [
      capabilitiesUrl(app, account.organizationSlug),
      ...portalHomeUrls(app),
      meUrl,
      apiUrl(app, "v1/portal/links"),
      apiUrl(app, "v1/portal/sessions"),
    ];
    const first = await signInToPortal(app, account);

    // The original overview stays on screen while another tab replaces the session.
    await page.getByTestId("privacy-erase-open").click();
    await page.getByTestId("privacy-erase-start").click();
    await expect(page.getByTestId("privacy-erase-confirm-name")).toContainText(first.fullName);
    const other = await signInInOtherTab(app, account, "second");
    const replacement = (await (await page.request.get(meUrl)).json()) as PortalMe;
    expect(replacement.session_reference).not.toBe(first.me.session_reference);

    // The page reads its own overview again (the tab gets focus back): the open confirmation never
    // shows the other candidate, and the action started before the swap is dropped, never re-aimed.
    const sentReferences: string[] = [];
    page.on("request", (request) => {
      if (request.url() === erasureUrl) {
        sentReferences.push((request.postDataJSON() as { session_reference: string }).session_reference);
      }
    });
    const refetched = page.waitForResponse(
      (response) => response.url() === meUrl && response.request().method() === "GET",
    );
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    expect((await refetched).status()).toBe(200);
    await expect(page.getByTestId("privacy-session-changed")).toContainText(app.t("privacy.request.sessionChanged"));
    await expect(page.getByTestId("privacy-erase-dialog")).toHaveCount(0);
    await expect(page.getByText(other.email)).toHaveCount(0);
    expect(sentReferences).not.toContain(replacement.session_reference);
    expect(sentReferences).toHaveLength(0);
    await expect(page.getByTestId("privacy-erasure-receipt")).toHaveCount(0);
    await expect(page.getByText(app.t("privacy.erase.failed"))).toHaveCount(0);
    await app.expectGlobalCriteria("privacy.home.title", { apiRequests: [...baseRequests] });
    await screenshot(page, "privacy-erase-session-changed");

    // The translated changed-session state: no receipt, no retry, nothing erased.
    await expect(page.getByTestId("privacy-session-changed")).toContainText(app.t("privacy.request.sessionChanged"));
    await expect(page.getByTestId("privacy-erase-confirm")).toHaveCount(0);

    // A fresh overview shows the candidate now signed in; a new action sends its reference.
    await page.getByTestId("privacy-refresh-overview").click();
    await expect(page.getByTestId("privacy-candidate-email")).toHaveText(other.email);
    await page.getByTestId("privacy-erase-open").click();
    await page.getByTestId("privacy-erase-start").click();
    const resent = page.waitForRequest((request) => request.url() === erasureUrl);
    expect(await answerTo(page, "POST", erasureUrl, () => page.getByTestId("privacy-erase-confirm").click())).toBe(200);
    expect((await resent).postDataJSON()).toEqual({ confirm: true, session_reference: replacement.session_reference });
    await expect(page.getByTestId("privacy-erasure-receipt")).toBeVisible();
    await other.tab.close();
  });

  test("an erase page for a different organization offers the correct sign-in", async ({ app, page, account }) => {
    test.setTimeout(180_000);
    await useOwnClientAddress(page);
    await signInToPortal(app, account);
    const otherSlug = `other-${account.organizationSlug}`;
    await page.goto(`/privacy/${otherSlug}/erase`);
    await expect(page.getByTestId("privacy-organization-mismatch")).toHaveText(
      app.t("privacy.request.organizationMismatch"),
    );
    await expect(page.getByTestId("privacy-erase-start")).toHaveCount(0);

    // A stale record of another organization does not unlock the page either.
    await page.context().addCookies([
      {
        name: RECORD_COOKIE,
        value: encodeURIComponent(
          JSON.stringify({ organizationSlug: otherSlug, organizationName: "Other", businessUnitName: "Other" }),
        ),
        url: new URL("/privacy", app.monitor.appOrigin).toString(),
        sameSite: "Strict",
      },
    ]);
    await page.reload();
    await expect(page.getByTestId("privacy-organization-mismatch")).toBeVisible();
    await expect(page.getByTestId("privacy-erase-start")).toHaveCount(0);

    const linkUrl = apiUrl(app, "v1/portal/links");
    const requested = page.waitForRequest((request) => request.url() === linkUrl && request.method() === "POST");
    await requestPortalLinkOnPage(app, "candidate@example.test");
    expect((await requested).postDataJSON()).toEqual({ organization_slug: otherSlug, email: "candidate@example.test" });
    await app.expectGlobalCriteria("privacy.erase.title", {
      apiRequests: [
        capabilitiesUrl(app, account.organizationSlug),
        ...portalHomeUrls(app),
        apiUrl(app, "v1/portal/me"),
        linkUrl,
        capabilitiesUrl(app, otherSlug),
        apiUrl(app, "v1/portal/sessions"),
      ],
    });
  });

  test("re-entry after a session change while the page was gone shows none of the previous candidate's data", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(240_000);
    await useOwnClientAddress(page);
    const meUrl = apiUrl(app, "v1/portal/me");
    const first = await signInToPortal(app, account);
    await expect(page.getByTestId("privacy-candidate-name")).toHaveText(first.fullName);

    // Leave the overview, and let another tab sign in another candidate meanwhile.
    await page.getByTestId("privacy-erase-open").click();
    await expect(page.getByTestId("privacy-erase")).toBeVisible();
    const other = await signInInOtherTab(app, account, "while-away");

    // Back on the overview, the answer for the current session is held: nothing of the previous
    // candidate shows while the page waits for it, and the other candidate shows once it arrives.
    const held = latch();
    const release = latch();
    await page.route(meUrl, async (route) => {
      held.open();
      await release.opened;
      await route.continue();
    });
    await page.getByTestId("privacy-erase-back").click();
    await held.opened;
    await expect(page.getByTestId("privacy-portal-loading")).toBeVisible();
    await expect(page.getByTestId("privacy-candidate-name")).toHaveCount(0);
    await expect(page.getByText(first.fullName)).toHaveCount(0);
    release.open();
    await expect(page.getByTestId("privacy-candidate-email")).toHaveText(other.email);
    await expect(page.getByText(first.fullName)).toHaveCount(0);
    await other.tab.close();
  });

  test("a failed refresh on re-entry shows none of the previous candidate's data", async ({ app, page, account }) => {
    test.setTimeout(240_000);
    await useOwnClientAddress(page);
    const meUrl = apiUrl(app, "v1/portal/me");
    const first = await signInToPortal(app, account);
    await expect(page.getByTestId("privacy-candidate-name")).toHaveText(first.fullName);
    await page.getByTestId("privacy-erase-open").click();
    await expect(page.getByTestId("privacy-erase")).toBeVisible();

    app.monitor.expectErrorResponse({ url: meUrl, status: 500 });
    await page.route(meUrl, (route) =>
      route.fulfill({
        status: 500,
        contentType: "application/problem+json",
        json: { type: "about:blank", title: "Internal Server Error", status: 500 },
      }),
    );
    await page.getByTestId("privacy-erase-back").click();
    await expect(page.getByTestId("privacy-portal-error")).toBeVisible();
    await expect(page.getByTestId("privacy-portal")).toHaveCount(0);
    await expect(page.getByText(first.fullName)).toHaveCount(0);

    // A retry that succeeds shows the overview again.
    await page.unroute(meUrl);
    await page.getByRole("button", { name: app.t("privacy.home.retry") }).click();
    await expect(page.getByTestId("privacy-candidate-name")).toHaveText(first.fullName);
  });

  test("a home refresh that returns 401 removes the previous session's evaluation and requests", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(180_000);
    await useOwnClientAddress(page);
    await signInToPortal(app, account);
    const meUrl = apiUrl(app, "v1/portal/me");
    const evaluation: PortalMe["ai_evaluations"][number] = {
      id: randomUUID(),
      occurred_at: "2026-11-30T14:03:00Z",
      purpose: "ai_scoring",
      feature: "candidate_match",
      provider: "fake",
      model: "fake-model-1",
    };
    const request = {
      id: randomUUID(),
      kind: "human_review",
      status: "open",
      due_at: "2026-12-31T00:00:00Z",
      created_at: "2026-11-30T14:03:00Z",
      has_response: false,
    };
    const withMetadata = async (route: Route) => {
      const response = await route.fetch();
      const body = (await response.json()) as PortalMe;
      await route.fulfill({ response, json: { ...body, ai_evaluations: [evaluation], requests: [request] } });
    };
    await page.route(meUrl, withMetadata);
    await page.reload();
    const evaluationRow = page.getByTestId(`privacy-evaluation-${evaluation.id}`);
    const requestRow = page.getByTestId(`privacy-request-${request.id}`);
    await expect(evaluationRow).toBeVisible();
    await expect(requestRow).toBeVisible();
    await page.unroute(meUrl, withMetadata);
    app.monitor.expectErrorResponse({ url: meUrl, status: 401 });
    await page.route(meUrl, (route) =>
      route.fulfill({
        status: 401,
        contentType: "application/problem+json",
        json: { type: "about:blank", title: "Unauthorized", status: 401 },
      }),
    );
    expect(
      await answerTo(page, "GET", meUrl, () =>
        page.evaluate(() => window.dispatchEvent(new Event("visibilitychange"))),
      ),
    ).toBe(401);
    await expect(page.getByTestId("privacy-request-form")).toBeVisible();
    await expect(evaluationRow).toHaveCount(0);
    await expect(requestRow).toHaveCount(0);
    // The record of the session's organization ended with it.
    expect((await page.context().cookies()).filter((cookie) => cookie.name === RECORD_COOKIE)).toEqual([]);
    await app.expectGlobalCriteria("privacy.home.title", {
      apiRequests: [
        capabilitiesUrl(app, account.organizationSlug),
        ...portalHomeUrls(app),
        meUrl,
        apiUrl(app, "v1/portal/links"),
        apiUrl(app, "v1/portal/sessions"),
      ],
    });
  });

  test("an erasure whose answer is lost says the result is not confirmed, never that nothing was erased", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(180_000);
    await useOwnClientAddress(page);
    const erasureUrl = apiUrl(app, "v1/portal/erasure");
    const baseRequests = [
      capabilitiesUrl(app, account.organizationSlug),
      ...portalHomeUrls(app),
      apiUrl(app, "v1/portal/me"),
      apiUrl(app, "v1/portal/links"),
      apiUrl(app, "v1/portal/sessions"),
    ];
    await signInToPortal(app, account);
    await page.getByTestId("privacy-erase-open").click();
    await expect(page.getByTestId("privacy-erase")).toBeVisible();

    // The erasure ends the session, so any later overview read answers 401: each one is held until
    // the page has shown the lost answer.
    const meUrl = apiUrl(app, "v1/portal/me");
    const release = latch();
    await page.route(meUrl, async (route) => {
      await release.opened;
      await route.continue();
    });

    // The erasure reaches the API, which erases the data; its answer never reaches the page.
    app.monitor.expectFailedRequest(erasureUrl);
    await page.route(erasureUrl, async (route) => {
      const response = await route.fetch();
      expect(response.status()).toBe(200);
      await route.abort("connectionclosed");
    });
    await page.getByTestId("privacy-erase-start").click();
    // Started offline, the erasure sends nothing and says so.
    const confirm = () => page.getByTestId("privacy-erase-confirm").click();
    await actOffline(page, confirm, page.getByTestId("privacy-erase-dialog-error"), app.t("errors.notSent"));
    await expect(page.getByTestId("privacy-erase-unconfirmed")).toHaveCount(0);
    const lost = page.waitForEvent("requestfailed", (request) => request.url() === erasureUrl);
    await page.getByTestId("privacy-erase-confirm").click();
    await lost;

    const dialogError = page.getByTestId("privacy-erase-dialog-error");
    await expect(dialogError).toHaveAttribute("data-failure", "unconfirmed");
    await expect(dialogError).toHaveText(app.t("privacy.erase.unconfirmedDialog"));
    await expect(page.getByTestId("privacy-erase-unconfirmed")).toContainText(app.t("privacy.erase.unconfirmedTitle"));
    await expect(page.getByTestId("privacy-erase-unconfirmed")).toContainText(
      app.t("privacy.erase.unconfirmedDescription"),
    );
    await expect(page.getByTestId("privacy-erase-error")).toHaveCount(0);
    await expect(page.getByText(app.t("privacy.erase.failed"))).toHaveCount(0);
    await screenshot(page, "privacy-erase-unconfirmed");
    // A later offline attempt settles nothing about the lost one.
    await actOffline(page, confirm, dialogError, app.t("privacy.erase.unconfirmedDialog"));

    // The overview answers at last, without a session: the result stays unconfirmed.
    app.monitor.expectErrorResponse({ url: meUrl, status: 401 });
    expect(
      await answerTo(page, "GET", meUrl, async () => {
        release.open();
        await focusAgain(page);
      }),
    ).toBe(401);
    await expect(page.getByTestId("privacy-erase-dialog")).toHaveCount(0);
    await expect(page.getByTestId("privacy-erase-unconfirmed")).toContainText(app.t("privacy.erase.unconfirmedTitle"));
    await expect(page.getByText(app.t("privacy.request.sessionEnded"))).toHaveCount(0);
    // Checked here: the held overview read keeps the network busy until it is released.
    await app.expectGlobalCriteria("privacy.erase.title", { apiRequests: [...baseRequests, erasureUrl] });
  });

  for (const { outcome, trigger } of [
    { outcome: "completed", trigger: "reconnect" },
    { outcome: "lost", trigger: "focus" },
  ] as const) {
    test(`an overview 401 during a pending erasure leaves the page waiting for its ${outcome} answer (${trigger})`, async ({
      app,
      page,
      account,
    }) => {
      test.setTimeout(180_000);
      await useOwnClientAddress(page);
      const meUrl = apiUrl(app, "v1/portal/me");
      const erasureUrl = apiUrl(app, "v1/portal/erasure");
      const { email, fullName } = await openErasureConfirmation(app, page, account);

      // The API runs the erasure at once; its answer is held until the overview answered 401.
      const erased = latch();
      const release = latch();
      await page.route(erasureUrl, async (route) => {
        const response = await route.fetch();
        erased.open();
        await release.opened;
        await (outcome === "lost" ? route.abort("connectionclosed") : route.fulfill({ response }));
      });
      // A reconnect's read is sent before the erasure and answered after the API has run it.
      const answer = latch();
      if (trigger === "reconnect") {
        await page.route(meUrl, async (route) => {
          await answer.opened;
          await route.continue();
        });
        const read = page.waitForRequest(meUrl);
        await page.context().setOffline(true);
        await page.context().setOffline(false);
        await read;
      }
      await page.getByTestId("privacy-erase-confirm").click();
      await erased.opened;
      app.monitor.expectErrorResponse({ url: meUrl, status: 401 });
      const readAfterErasure = trigger === "reconnect" ? async () => answer.open() : () => focusAgain(page);
      expect(await answerTo(page, "GET", meUrl, readAfterErasure)).toBe(401);

      await expect(page.getByTestId("privacy-erase-waiting")).toContainText(app.t("privacy.erase.erasing"));
      await expect(page.getByText(app.t("privacy.request.sessionEnded"))).toHaveCount(0);
      await expect(page.getByText(email)).toHaveCount(0);
      await expect(page.getByText(fullName)).toHaveCount(0);

      if (outcome === "completed") {
        release.open();
        await expect(page.getByTestId("privacy-erasure-receipt")).toBeVisible();
        return;
      }
      app.monitor.expectFailedRequest(erasureUrl);
      release.open();
      const unconfirmed = page.getByTestId("privacy-erase-unconfirmed");
      await expect(unconfirmed).toContainText(app.t("privacy.erase.unconfirmedDescription"));
      expect(await answerTo(page, "GET", meUrl, () => focusAgain(page))).toBe(401);
      await expect(unconfirmed).toBeVisible();
      await expect(page.getByTestId("privacy-erase-unconfirmed-check")).toBeVisible();
      await expect(page.getByText(app.t("privacy.request.sessionEnded"))).toHaveCount(0);
      await expect(page.getByText(email)).toHaveCount(0);
      await screenshot(page, "privacy-erase-unconfirmed-session-ended");
    });
  }

  test("a second erasure attempt that answers 401 stays unconfirmed", async ({ app, page, account }) => {
    test.setTimeout(180_000);
    await useOwnClientAddress(page);
    const erasureUrl = apiUrl(app, "v1/portal/erasure");
    const { email } = await openErasureConfirmation(app, page, account);
    const problem = (status: number) => ({
      status,
      contentType: "application/problem+json",
      json: { type: "about:blank", title: "Problem", status },
    });

    app.monitor.expectErrorResponse({ url: erasureUrl, status: 500 });
    await page.route(erasureUrl, (route) => route.fulfill(problem(500)));
    await page.getByTestId("privacy-erase-confirm").click();
    await expect(page.getByTestId("privacy-erase-dialog-error")).toHaveAttribute("data-failure", "unconfirmed");

    await page.unroute(erasureUrl);
    app.monitor.expectErrorResponse({ url: erasureUrl, status: 401 });
    await page.route(erasureUrl, (route) => route.fulfill(problem(401)));
    await page.getByTestId("privacy-erase-confirm").click();

    await expect(page.getByTestId("privacy-erase-dialog")).toHaveCount(0);
    await expect(page.getByTestId("privacy-erase-unconfirmed")).toContainText(app.t("privacy.erase.unconfirmedTitle"));
    await expect(page.getByText(app.t("privacy.request.sessionEnded"))).toHaveCount(0);
    await expect(page.getByText(email)).toHaveCount(0);
  });

  test("another session during a pending erasure shows neither candidate until the answer arrives", async ({
    app,
    page,
    account,
  }) => {
    test.setTimeout(240_000);
    await useOwnClientAddress(page);
    const meUrl = apiUrl(app, "v1/portal/me");
    const erasureUrl = apiUrl(app, "v1/portal/erasure");
    const { email, fullName } = await openErasureConfirmation(app, page, account);

    const erased = latch();
    const release = latch();
    await page.route(erasureUrl, async (route) => {
      const response = await route.fetch();
      erased.open();
      await release.opened;
      await route.fulfill({ response });
    });
    await page.getByTestId("privacy-erase-confirm").click();
    await erased.opened;

    const other = await signInInOtherTab(app, account, "during-pending");
    expect(await answerTo(page, "GET", meUrl, () => focusAgain(page))).toBe(200);
    await expect(page.getByTestId("privacy-erase-waiting")).toContainText(app.t("privacy.erase.erasing"));
    await expect(page.getByText(email)).toHaveCount(0);
    await expect(page.getByText(fullName)).toHaveCount(0);
    await expect(page.getByText(other.email)).toHaveCount(0);
    await expect(page.getByText("Other during-pending")).toHaveCount(0);

    release.open();
    await expect(page.getByTestId("privacy-erasure-receipt")).toBeVisible();
    await other.tab.close();
  });
});
