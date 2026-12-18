/**
 * The candidate privacy portal's rights pages (consent, privacy, and AI audit spec §7.5, §9 R1):
 * the data export, against the real API through the one-origin static server. Every sign-in goes
 * through the magic link emailed to the local Mailpit (`support/mailpit.ts`). Each scenario creates
 * its own candidate through the staff API, never the database, and sends its link requests from a
 * client address of its own. Runs in every project: `en-US` and `pt-BR`, Light and Dark.
 */
import type { Page } from "@playwright/test";

import { expect, test } from "./support/app-test";
import { useOwnClientAddress } from "./support/client-address";
import {
  answerTo,
  apiUrl,
  type PortalMe,
  replacePortalSession,
  screenshot,
  signInToPortal,
  signOutElsewhere,
} from "./support/portal";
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
  await page.route(exportUrl, async (route) => {
    const response = await route.fetch();
    sent.open();
    await held.opened;
    await route.fulfill({ response });
  });
  return { sent: sent.opened, release: held.open };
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
    const baseRequests = [meUrl, apiUrl(app, "v1/portal/links"), apiUrl(app, "v1/portal/sessions")];
    const shown = await signInToPortal(app, account);
    const watched = watchExports(page, exportUrl);

    // A grant first, so the export has a consent to show.
    const card = page.getByTestId("consent-card-ai_scoring");
    expect(await answerTo(page, "PUT", consentUrl, () => card.getByTestId("consent-grant-ai_scoring").click())).toBe(
      200,
    );
    await expect(card).toHaveAttribute("data-status", "active");

    const section = page.getByTestId("privacy-export");
    await expect(section.getByRole("heading", { level: 2 })).toHaveText(app.t("privacy.export.title"));
    await expect(page.getByTestId("privacy-export-download")).toHaveText(app.t("privacy.export.download"));
    const download = page.waitForEvent("download");
    expect(await answerTo(page, "GET", exportUrl, () => page.getByTestId("privacy-export-download").click())).toBe(200);
    const file = await download;
    expect(file.suggestedFilename()).toBe("veytor-candidate-export.json");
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
      app.t("privacy.export.done", { file: "veytor-candidate-export.json" }),
    );
    // The request carried the reference of the displayed overview, and the page stays signed in.
    expect(watched.references).toEqual([shown.me.session_reference]);
    await expect(page.getByTestId("privacy-portal")).toBeVisible();
    await app.expectGlobalCriteria("privacy.home.title", { apiRequests: [...baseRequests, consentUrl, exportUrl] });
    await screenshot(page, "privacy-export-downloaded");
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
    const meUrl = apiUrl(app, "v1/portal/me");
    const consentUrl = apiUrl(app, "v1/portal/consents/ai_scoring");
    const exportUrl = apiUrl(app, "v1/portal/export");
    const baseRequests = [meUrl, apiUrl(app, "v1/portal/links"), apiUrl(app, "v1/portal/sessions")];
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
    await expect(page.getByTestId("privacy-export-download")).toHaveText(app.t("privacy.export.downloading"));

    // The page unmounts; another tab signs the candidate out; then the answer arrives.
    const cancelled = page.waitForEvent("requestfailed", (request) => request.url() === exportUrl);
    await receiptLink.click();
    await expect(page.getByTestId("consent-receipt")).toBeVisible();
    await cancelled;
    await signOutElsewhere(app);
    answer.release();
    expect(watched.downloads, "downloads after the page unmounted").toEqual([]);
    await expect(page.getByTestId("privacy-export-done")).toHaveCount(0);
    app.monitor.expectErrorResponse({ url: apiUrl(app, "v1/portal/consents/receipts/*"), status: 401 });
    await app.expectGlobalCriteria("privacy.receipt.title", {
      apiRequests: [...baseRequests, consentUrl, exportUrl, apiUrl(app, "v1/portal/sessions/current")],
    });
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
    const baseRequests = [meUrl, apiUrl(app, "v1/portal/links"), apiUrl(app, "v1/portal/sessions")];
    const shown = await signInToPortal(app, account);
    const watched = watchExports(page, exportUrl);

    const answer = await holdExportAnswer(page, exportUrl);
    await page.getByTestId("privacy-export-download").click();
    await answer.sent;

    // A new sign-in of the same candidate replaces the session while the page waits.
    const replacement: PortalMe = await replacePortalSession(app, account, shown.email, 3);
    expect(replacement.session_reference).not.toBe(shown.me.session_reference);
    answer.release();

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
    const baseRequests = [meUrl, apiUrl(app, "v1/portal/links"), apiUrl(app, "v1/portal/sessions")];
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
