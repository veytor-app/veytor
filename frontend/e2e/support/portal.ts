/**
 * Helpers for the candidate privacy portal scenarios (consent, privacy, and AI audit spec §7.3):
 * a candidate created through the staff API, and a sign-in through the emailed magic link read from
 * the local Mailpit (`mailpit.ts`).
 */
import type { Page, Response } from "@playwright/test";

import type { E2eAccount } from "./accounts";
import { type AppDriver, expect, test } from "./app-test";
import { testClientAddress } from "./client-address";
import { emailedPortalLink, linkToken } from "./mailpit";
import { OwnerApi, uniqueEmail } from "./team-api";
import { randomUUID } from "node:crypto";

export type PortalNotice = { version: number; sha256: string; text: string };

/** The parts of `PortalMe` the scenarios read. */
export type PortalMe = {
  consents: Record<string, { status: string; receipt_id: string | null }>;
  session_reference: string;
  candidate: { full_name: string; email: string; locale: string };
  controller: { organization_name: string; business_unit_name: string };
  profile: { retention_until: string; legal_hold_until?: string | null };
  notices: Record<"privacy" | "ai_scoring" | "interview_recording" | "talent_pool", PortalNotice>;
  ai_evaluations: {
    id: string;
    occurred_at: string;
    purpose: string;
    feature: string;
    provider: string;
    model: string;
  }[];
  requests: { id: string; kind: string; status: string; due_at: string }[];
};

/** A candidate signed in to the portal: their unit, email, name, and the overview they opened with. */
export type PortalCandidate = { unitId: string; email: string; fullName: string; me: PortalMe };

export function apiUrl(app: AppDriver, path: string): string {
  return new URL(path, app.monitor.apiBase).toString();
}

/**
 * What the portal home reads besides the overview in an email-link session: "Applications to
 * confirm" (career site spec §7.6) and "Your applications" (resume parsing and matching spec §7.10).
 */
export function portalHomeUrls(app: AppDriver): string[] {
  return [submissionsUrl(app), applicationsUrl(app)];
}

/** "Your applications". */
function applicationsUrl(app: AppDriver): string {
  return apiUrl(app, "v1/portal/applications");
}

/** "Applications to confirm". */
export function submissionsUrl(app: AppDriver): string {
  return apiUrl(app, "v1/portal/application-submissions");
}

/** What the request page asks, to offer sign-in by phone code where the deployment sends codes. */
export function capabilitiesUrl(app: AppDriver, organizationSlug: string): string {
  return apiUrl(app, `v1/portal/capabilities?organization_slug=${organizationSlug}`);
}

/** Saves a full-page screenshot with no focus ring, under the test's output folder. */
export async function screenshot(page: Page, name: string): Promise<void> {
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.screenshot({ path: test.info().outputPath(`${name}-${test.info().project.name}.png`), fullPage: true });
}

/** Runs `action` and returns the status of the API's answer to `method url`. */
export async function answerTo(
  page: Page,
  method: string,
  url: string,
  action: () => Promise<unknown>,
): Promise<number> {
  const answer = page.waitForResponse((response) => response.url() === url && response.request().method() === method);
  await action();
  return (await answer).status();
}

/** Asks for a link, checks the generic confirmation, and returns the API response. */
export async function requestPortalLinkOnPage(app: AppDriver, email: string): Promise<Response> {
  const { page } = app;
  const url = apiUrl(app, "v1/portal/links");
  await page.getByTestId("field-email").fill(email);
  const answer = page.waitForResponse((response) => response.url() === url && response.request().method() === "POST");
  await page.getByTestId("privacy-request-submit").click();
  const response = await answer;
  expect(response.status()).toBe(202);
  await expect(page.getByTestId("privacy-request-confirmation")).toContainText(app.t("privacy.request.sentTitle"));
  return response;
}

/**
 * Creates a candidate in a unit of their own through the staff API (which emails the privacy
 * notice, the first email), then asks for a link on the request page and opens it: the page shows
 * the portal home. The caller gives the page its own client address first (`useOwnClientAddress`).
 */
export async function signInToPortal(
  app: AppDriver,
  account: E2eAccount,
  { countryCode }: { countryCode?: string } = {},
): Promise<PortalCandidate> {
  const { page } = app;
  const slug = account.organizationSlug;
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  // A unit of its own, named to sort after the organization's own unit, so the candidates pages of
  // the owner's default unit stay empty for the route shell scenarios.
  const unitId = await owner.createUnit(`Workforce Rights ${randomUUID().slice(0, 8)}`);
  const email = uniqueEmail(account, "candidate");
  const fullName = `Ada Candidate ${randomUUID().slice(0, 8)}`;
  await owner.createCandidate(unitId, { fullName, email, locale: app.locale, countryCode });
  await owner.dispose();
  await emailedPortalLink(email, slug, 1);

  app.monitor.expectErrorResponse({ url: apiUrl(app, "v1/portal/me"), status: 401 });
  await app.open(`/privacy/${slug}`, { layout: "auth" });
  await requestPortalLinkOnPage(app, email);
  const link = await emailedPortalLink(email, slug, 2);
  const sessionsUrl = apiUrl(app, "v1/portal/sessions");
  const opened = page.waitForResponse((response) => response.url() === sessionsUrl);
  await page.goto(link.toString());
  const sessionResponse = await opened;
  expect(sessionResponse.status()).toBe(200);
  await expect(page.getByTestId("privacy-portal")).toBeVisible();
  return { unitId, email, fullName, me: (await sessionResponse.json()) as PortalMe };
}

/**
 * Signs another candidate in, in a second tab of the same browser context: the portal cookie is
 * shared by every tab, so the first tab's session is replaced. The candidate is created through the
 * staff API and opens the link of the privacy notice their creation emailed. Returns the tab, open
 * on that candidate's portal home, and the candidate's email.
 */
export async function signInInOtherTab(
  app: AppDriver,
  account: E2eAccount,
  name: string,
): Promise<{ tab: Page; email: string }> {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  const unitId = await owner.createUnit(`Workforce Other ${randomUUID().slice(0, 8)}`);
  const email = uniqueEmail(account, name);
  await owner.createCandidate(unitId, {
    fullName: `Other ${name} ${randomUUID().slice(0, 8)}`,
    email,
    locale: app.locale,
  });
  await owner.dispose();
  const link = await emailedPortalLink(email, account.organizationSlug, 1);
  const tab = await app.page.context().newPage();
  await tab.setExtraHTTPHeaders({ "x-forwarded-for": testClientAddress() });
  const opened = tab.waitForResponse((response) => response.url() === apiUrl(app, "v1/portal/sessions"));
  await tab.goto(link.toString());
  expect((await opened).status()).toBe(200);
  await expect(tab.getByTestId("privacy-portal")).toBeVisible();
  return { tab, email };
}

/** A date as the portal shows it: the app's locale, medium style, in the browser's UTC zone. */
export function portalDate(locale: string, iso: string): string {
  return new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeZone: "UTC" }).format(new Date(iso));
}

/**
 * Replaces the browser's portal session while its pages stay open: asks for a new link through the
 * real endpoints and opens it, so the cookie now names a new session of the same candidate. Returns
 * the overview of the new session. `linkNumber` is the position of the new link's email.
 */
export async function replacePortalSession(
  app: AppDriver,
  account: E2eAccount,
  email: string,
  linkNumber: number,
): Promise<PortalMe> {
  const headers = { Origin: app.monitor.appOrigin, "x-forwarded-for": testClientAddress() };
  const request = app.page.request;
  const asked = await request.post(apiUrl(app, "v1/portal/links"), {
    headers,
    data: { organization_slug: account.organizationSlug, email },
  });
  expect(asked.status()).toBe(202);
  const link = await emailedPortalLink(email, account.organizationSlug, linkNumber);
  const opened = await request.post(apiUrl(app, "v1/portal/sessions"), {
    headers,
    data: { token: linkToken(link) },
  });
  expect(opened.status()).toBe(200);
  return (await opened.json()) as PortalMe;
}

/** Ends the browser's portal session from "another tab": the cookie is shared by the whole context. */
export async function signOutElsewhere(app: AppDriver): Promise<void> {
  const ended = await app.page.request.delete(apiUrl(app, "v1/portal/sessions/current"), {
    headers: { Origin: app.monitor.appOrigin, "x-forwarded-for": testClientAddress() },
  });
  expect(ended.status()).toBe(204);
}
