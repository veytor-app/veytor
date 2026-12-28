/**
 * The Team page, invitation acceptance, and password reset (multi-tenant workspaces spec §11 S7),
 * against the real API through the one-origin static server, with the emailed links read from the
 * local Mailpit (`support/mailpit.ts`). Each project works in its own organization
 * (`support/global-setup.ts`), and every scenario creates the users and units it needs, so the
 * password reset limits (3 per address per hour) and the sign-in limits never cross scenarios or
 * projects. Runs in every project: `en-US` and `pt-BR`, Light and Dark.
 *
 * The tokens of emailed links travel only in the URL fragment and in request bodies (spec §4):
 * every scenario that opens a link checks that the token leaves the address bar and the history
 * entry at once, and never reaches a request URL or the console.
 */
import type { Locator, Page, Request, Route } from "@playwright/test";

import { type AppDriver, expect, test } from "./support/app-test";
import { useOwnClientAddress } from "./support/client-address";
import { emailedLink, linkToken, messageCount } from "./support/mailpit";
import { overviewRequests } from "./support/overview";
import { MEMBER_PASSWORD, OwnerApi, signInAs, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";

const NEW_PASSWORD = "e2e-new-password-0002";

function apiUrl(app: AppDriver, path: string): string {
  return new URL(path, app.monitor.apiBase).toString();
}

async function screenshot(page: Page, name: string, outputPath: (name: string) => string): Promise<void> {
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.screenshot({ path: outputPath(name), fullPage: true });
}

/** Picks an option of a Radix select by its test ID. */
async function choose(page: Page, triggerTestId: string, optionTestId: string): Promise<void> {
  await page.getByTestId(triggerTestId).click();
  const option = page.getByTestId(optionTestId);
  await option.scrollIntoViewIfNeeded();
  await option.click();
  await expect(option).toBeHidden();
}

/** Clicks `target` and waits for the API's answer to `method url`. */
async function answerTo(page: Page, method: string, url: string, action: () => Promise<void>): Promise<number> {
  // The memberships write carries the version it was made from in its query.
  const answer = page.waitForResponse(
    (response) => response.url().split("?")[0] === url && response.request().method() === method,
  );
  await action();
  return (await answer).status();
}

function userRow(page: Page, email: string): Locator {
  return page
    .getByTestId(/^user-row-[0-9a-f-]{36}$/)
    .filter({ has: page.getByTestId("user-row-email").getByText(email, { exact: true }) });
}

function invitationRow(page: Page, email: string): Locator {
  return page
    .getByTestId(/^invitation-row-[0-9a-f-]{36}$/)
    .filter({ has: page.getByTestId("invitation-row-email").getByText(email, { exact: true }) });
}

async function rowId(row: Locator, prefix: string): Promise<string> {
  return ((await row.getAttribute("data-testid")) ?? "").replace(prefix, "");
}

/** Opens the row's action menu and picks `action`. */
async function userAction(page: Page, row: Locator, action: "edit" | "deactivate" | "reactivate"): Promise<void> {
  await row.getByTestId("user-actions").click();
  // A menu that just closed may still be fading out: only the open one counts.
  const menu = page.locator('[data-testid="user-actions-menu"][data-state="open"]');
  await expect(menu).toBeVisible();
  await menu.getByTestId(`user-action-${action}`).click();
  await expect(menu).toHaveCount(0);
}

/** Collects every console line of the page, to prove a token never reaches one. */
function consoleLines(page: Page): string[] {
  const lines: string[] = [];
  page.on("console", (message) => lines.push(message.text()));
  return lines;
}

/**
 * The token of an opened link is gone from the address bar, the history entry, every request URL,
 * and every console line (spec §4 "Links with tokens"); it was sent only in a request body.
 */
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

/** The request's JSON body. */
function body(request: Request): Record<string, unknown> {
  return (request.postDataJSON() ?? {}) as Record<string, unknown>;
}

test.describe("Team page", () => {
  test("an owner invites a recruiter to one unit and resends the link; the recruiter accepts, signs in, and sees only that unit", async ({
    app,
    page,
    account,
  }, testInfo) => {
    test.setTimeout(180_000);
    const console = consoleLines(page);
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const suffix = randomUUID().slice(0, 8);
    const unitName = `Recife ${suffix}`;
    const unitA = await owner.createUnit(unitName);
    const unitB = await owner.createUnit(`Client ${suffix}`, { externalClient: true });
    const email = uniqueEmail(account, "recruiter");
    const displayName = `Rita Recruiter ${suffix}`;
    const usersUrl = apiUrl(app, "v1/users");
    const invitationsUrl = apiUrl(app, "v1/invitations");
    const lookupUrl = apiUrl(app, "v1/invitations/lookup");
    const acceptUrl = apiUrl(app, "v1/invitations/accept");
    // Every API URL the page calls in this scenario, in order (AC-G6 checks the whole scenario).
    const calls = [usersUrl, invitationsUrl];

    try {
      // AC 1: the page lists the users, the signed-in owner marked as "you", and the invitations.
      await app.open("/settings/team");
      const root = page.getByTestId("page-settings-team");
      await expect(root.getByRole("heading", { level: 1 })).toHaveText(app.t("nav.settingsTeam"));
      await expect(page.getByTestId("nav-settings-team")).toHaveAttribute("aria-current", "page");
      await expect(page.getByTestId("team-users-table").getByRole("columnheader")).toHaveText([
        app.t("settings.team.columns.person"),
        app.t("settings.team.columns.role"),
        app.t("settings.team.columns.access"),
        app.t("settings.team.columns.status"),
        app.t("settings.team.columns.actions"),
      ]);
      const self = userRow(page, account.email);
      await expect(self.getByTestId("user-row-self")).toHaveText(app.t("settings.team.users.you"));
      await expect(self.getByTestId("user-row-role")).toHaveText(app.t("settings.roles.roleNames.owner"));
      await expect(self.getByTestId("user-row-access")).toHaveText(app.t("settings.team.access.allUnits"));
      await expect(self.getByTestId("user-row-status")).toHaveText(app.t("settings.team.status.active"));
      await expect(
        page.getByRole("heading", { level: 2, name: app.t("settings.team.invitations.title") }),
      ).toBeVisible();
      await app.expectGlobalCriteria("nav.settingsTeam", { apiRequests: [usersUrl, invitationsUrl] });
      await screenshot(page, `team-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

      // AC 1: invite a member who is a recruiter in one unit. An owner may also invite owners.
      await page.getByTestId("team-invite").click();
      const dialog = page.getByTestId("invite-dialog");
      await expect(dialog.getByRole("heading")).toHaveText(app.t("settings.team.invite.title"));
      await page.getByTestId("field-invite-email").fill(email);
      await expect(page.getByTestId("field-org-role")).toHaveText(app.t("settings.roles.roleNames.member"));
      await page.getByTestId("field-org-role").click();
      await expect(page.getByTestId("org-role-options").getByRole("option")).toHaveText(
        ["owner", "admin", "member"].map((role) => app.t(`settings.roles.roleNames.${role}`)),
      );
      await page.getByTestId("org-role-option-member").click();
      // The Community build never offers client reviewer, not even in an external-client unit.
      await page.getByTestId(`membership-role-${unitB}`).click();
      await expect(page.getByTestId(`membership-options-${unitB}`).getByRole("option")).toHaveText([
        app.t("settings.team.memberships.noAccess"),
        ...["recruiter", "hiring_manager", "interviewer"].map((role) => app.t(`settings.roles.roleNames.${role}`)),
      ]);
      await expect(page.getByTestId(`membership-option-${unitB}-client_reviewer`)).toHaveCount(0);
      await page.keyboard.press("Escape");
      await choose(page, `membership-role-${unitA}`, `membership-option-${unitA}-recruiter`);
      await expect(page.getByTestId(`membership-role-${unitA}`)).toHaveText(
        app.t("settings.roles.roleNames.recruiter"),
      );
      await app.expectGlobalCriteria("nav.settingsTeam", { apiRequests: [usersUrl, invitationsUrl] });
      await screenshot(page, `team-invite-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
      const created = page.waitForRequest((request) => request.url() === invitationsUrl && request.method() === "POST");
      expect(await answerTo(page, "POST", invitationsUrl, () => page.getByTestId("invite-submit").click())).toBe(201);
      expect(body(await created)).toEqual({
        email,
        org_role: "member",
        memberships: [{ business_unit_id: unitA, role: "recruiter" }],
        locale: app.locale,
      });
      await expect(dialog).toBeHidden();
      await expect(page.getByTestId("team-notice")).toHaveText(app.t("settings.team.notices.invited", { email }));
      const invitation = invitationRow(page, email);
      await expect(invitation.getByTestId("invitation-row-role")).toHaveText(app.t("settings.roles.roleNames.member"));
      await expect(invitation.getByTestId(`access-${unitA}`)).toHaveAttribute("data-role", "recruiter");
      await expect(invitation.getByTestId(`access-${unitA}`)).toContainText(unitName);
      await expect(invitation.getByTestId("invitation-row-status")).toContainText(
        app.t("settings.team.invitations.pending"),
      );

      // AC 1: resending sends a new link; the first one stops working.
      const firstLink = await emailedLink(email, "accept-invitation", 1);
      const invitationId = await rowId(invitation, "invitation-row-");
      const resendUrl = apiUrl(app, `v1/invitations/${invitationId}/resend`);
      const resent = page.waitForRequest((request) => request.url() === resendUrl && request.method() === "POST");
      expect(await answerTo(page, "POST", resendUrl, () => invitation.getByTestId("invitation-resend").click())).toBe(
        200,
      );
      expect(body(await resent)).toEqual({ locale: app.locale });
      await expect(page.getByTestId("team-notice")).toHaveText(app.t("settings.team.notices.resent", { email }));
      const link = await emailedLink(email, "accept-invitation", 2);
      expect(linkToken(link)).not.toBe(linkToken(firstLink));
      calls.push(resendUrl, lookupUrl, acceptUrl);
      await app.expectGlobalCriteria("nav.settingsTeam", { apiRequests: calls });

      // AC 2: the replaced link shows the translated invalid-link message with a link to sign-in.
      app.monitor.expectErrorResponse({ url: lookupUrl, status: 400 });
      expect(await answerTo(page, "POST", lookupUrl, () => page.goto(firstLink.toString()).then(() => undefined))).toBe(
        400,
      );
      const invalid = page.getByTestId("page-auth-invalid-link");
      await expect(invalid.getByRole("heading", { level: 1 })).toHaveText(app.t("auth.invalidLink.invitationTitle"));
      await expect(page.getByTestId("invalid-link")).toHaveText(app.t("auth.invalidLink.message"));
      await expect(invalid.getByTestId("auth-link-sign-in")).toHaveText(app.t("auth.invalidLink.signIn"));
      await expectTokenKeptOutOfUrls(app, "/auth/accept-invitation", linkToken(firstLink), console);
      await app.expectGlobalCriteria("auth.acceptInvitation.title", { apiRequests: calls });

      // AC 2: the current link. The token is read from the fragment and sent only in the body of
      // `POST /v1/invitations/lookup`; the page shows the organization and the email.
      const token = linkToken(link);
      const lookup = page.waitForRequest((request) => request.url() === lookupUrl);
      await page.goto(link.toString());
      expect(body(await lookup)).toEqual({ token });
      const card = page.getByTestId("page-auth-accept-invitation");
      await expect(card.getByRole("heading", { level: 1 })).toHaveText(app.t("auth.acceptInvitation.title"));
      await expect(page.getByTestId("invitation-organization-name")).toHaveText(account.organizationName ?? "");
      await expect(page.getByTestId("invitation-organization-slug")).toHaveText(account.organizationSlug);
      await expect(page.getByTestId("invitation-email")).toHaveText(email);
      await expectTokenKeptOutOfUrls(app, "/auth/accept-invitation", token, console);
      await app.expectGlobalCriteria("auth.acceptInvitation.title", { apiRequests: calls });
      await screenshot(page, `accept-invitation-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

      // A reload has no token: it is stored nowhere, and the page says to open the link again.
      await page.reload();
      await expect(page.getByTestId("invalid-link")).toHaveText(app.t("auth.missingLink.message"));
      expect(await page.evaluate(() => JSON.stringify([{ ...localStorage }, { ...sessionStorage }]))).not.toContain(
        token,
      );
      await screenshot(page, `invitation-missing-link-${testInfo.project.name}.png`, (name) =>
        testInfo.outputPath(name),
      );
      await page.goto(link.toString());
      await expect(page.getByTestId("invitation-email")).toHaveText(email);

      // A password the API refuses is caught in the browser first.
      await page.getByTestId("field-display-name").fill(displayName);
      await page.getByTestId("field-password").fill("too short");
      await page.getByTestId("auth-submit").click();
      await expect(page.getByTestId("field-password-error")).toHaveText(app.t("auth.validation.passwordTooShort"));

      // Accepting signs the recruiter in and opens the Overview.
      await page.getByTestId("field-password").fill(MEMBER_PASSWORD);
      const accept = page.waitForRequest((request) => request.url() === acceptUrl);
      expect(await answerTo(page, "POST", acceptUrl, () => page.getByTestId("auth-submit").click())).toBe(200);
      expect(body(await accept)).toEqual({ token, display_name: displayName, password: MEMBER_PASSWORD });
      await expect(page).toHaveURL("/");
      await expect(page.getByTestId("page-overview")).toBeVisible();

      // AC 4: the recruiter sees only that unit: the switcher shows it without a menu.
      await expect(page.getByTestId("business-unit-switcher-trigger")).toHaveCount(0);
      await expect(page.getByTestId("business-unit-current-name")).toHaveText(unitName);
      await expect(page.getByTestId("active-unit-name")).toHaveText(unitName);
      await expectTokenKeptOutOfUrls(app, "/", token, console);
      await app.expectGlobalCriteria("nav.overview", { apiRequests: [...calls, ...overviewRequests(app.monitor)] });
      await screenshot(page, `recruiter-overview-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

      // AC 4: the recruiter signs out and signs in again with the password they chose.
      await page.getByTestId("user-menu").click();
      await expect(page.getByTestId("user-menu-name")).toHaveText(displayName);
      await page.getByTestId("sign-out").click();
      app.signedOut();
      await expect(page.getByTestId("page-auth-sign-in")).toBeVisible();
      // The organization is remembered from the invitation.
      await expect(page.getByTestId("field-organization")).toHaveValue(account.organizationSlug);
      await page.getByTestId("field-email").fill(email);
      await page.getByTestId("field-password").fill(MEMBER_PASSWORD);
      expect(
        await answerTo(page, "POST", apiUrl(app, "v1/auth/sessions"), () => page.getByTestId("auth-submit").click()),
      ).toBe(200);
      app.signedIn();
      await expect(page.getByTestId("page-overview")).toBeVisible();
      await expect(page.getByTestId("business-unit-switcher-trigger")).toHaveCount(0);
      await expect(page.getByTestId("business-unit-current-name")).toHaveText(unitName);
    } finally {
      await owner.archiveUnit(unitA);
      await owner.archiveUnit(unitB);
      await owner.dispose();
    }
  });

  test("an owner changes a member's role and business units, deactivates and reactivates them, and revokes an invitation", async ({
    app,
    page,
    account,
  }, testInfo) => {
    test.setTimeout(120_000);
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const suffix = randomUUID().slice(0, 8);
    const unitName = `Porto ${suffix}`;
    const unitA = await owner.createUnit(unitName);
    const member = await owner.createUser("member", "member", [{ business_unit_id: unitA, role: "recruiter" }]);
    const revokedEmail = uniqueEmail(account, "revoked");
    await owner.invite(revokedEmail, "member");
    const usersUrl = apiUrl(app, "v1/users");
    const invitationsUrl = apiUrl(app, "v1/invitations");
    const userUrl = apiUrl(app, `v1/users/${member.id}`);
    const membershipsUrl = apiUrl(app, `v1/users/${member.id}/memberships`);
    const calls = [usersUrl, invitationsUrl, userUrl, membershipsUrl];
    page.on("request", (request) => {
      if (request.url().startsWith(`${membershipsUrl}?`)) calls.push(request.url());
    });

    try {
      await app.open("/settings/team");
      const row = userRow(page, member.email);
      await expect(row.getByTestId("user-row-name")).toHaveText(member.displayName);
      await expect(row.getByTestId(`access-${unitA}`)).toHaveAttribute("data-role", "recruiter");

      // The signed-in owner cannot deactivate themselves: the menu does not offer it.
      await userRow(page, account.email).getByTestId("user-actions").click();
      await expect(page.getByTestId("user-action-edit")).toBeVisible();
      await expect(page.getByTestId("user-action-deactivate")).toHaveCount(0);
      await page.keyboard.press("Escape");

      // AC 1: change the member's role in the unit. Only the memberships are sent.
      await userAction(page, row, "edit");
      const dialog = page.getByTestId("edit-access-dialog");
      await expect(dialog.getByRole("heading")).toHaveText(
        app.t("settings.team.editAccess.title", { name: member.displayName }),
      );
      await expect(page.getByTestId(`membership-role-${unitA}`)).toHaveText(
        app.t("settings.roles.roleNames.recruiter"),
      );
      await choose(page, `membership-role-${unitA}`, `membership-option-${unitA}-hiring_manager`);
      await app.expectGlobalCriteria("nav.settingsTeam", { apiRequests: calls });
      await screenshot(page, `team-edit-access-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
      expect(await answerTo(page, "PUT", membershipsUrl, () => page.getByTestId("edit-access-submit").click())).toBe(
        200,
      );
      await expect(dialog).toBeHidden();
      await expect(row.getByTestId(`access-${unitA}`)).toHaveAttribute("data-role", "hiring_manager");

      // Promoting to admin removes the memberships: they act in every unit.
      await userAction(page, row, "edit");
      await choose(page, "field-org-role", "org-role-option-admin");
      await expect(page.getByTestId("memberships-field")).toHaveCount(0);
      expect(await answerTo(page, "PATCH", userUrl, () => page.getByTestId("edit-access-submit").click())).toBe(200);
      await expect(row.getByTestId("user-row-role")).toHaveText(app.t("settings.roles.roleNames.admin"));
      await expect(row.getByTestId("user-row-access")).toHaveText(app.t("settings.team.access.allUnits"));

      // Back to member, with a role in the unit again: the role, then the memberships.
      await userAction(page, row, "edit");
      await choose(page, "field-org-role", "org-role-option-member");
      await expect(page.getByTestId(`membership-role-${unitA}`)).toHaveText(
        app.t("settings.team.memberships.noAccess"),
      );
      await choose(page, `membership-role-${unitA}`, `membership-option-${unitA}-interviewer`);
      const memberships = page.waitForResponse((response) => response.url().startsWith(`${membershipsUrl}?`));
      expect(await answerTo(page, "PATCH", userUrl, () => page.getByTestId("edit-access-submit").click())).toBe(200);
      expect((await memberships).status()).toBe(200);
      await expect(dialog).toBeHidden();
      await expect(row.getByTestId("user-row-role")).toHaveText(app.t("settings.roles.roleNames.member"));
      await expect(row.getByTestId(`access-${unitA}`)).toHaveAttribute("data-role", "interviewer");

      // AC 1: deactivate, after a confirmation, then reactivate.
      const deactivateUrl = apiUrl(app, `v1/users/${member.id}/deactivate`);
      const reactivateUrl = apiUrl(app, `v1/users/${member.id}/reactivate`);
      calls.push(deactivateUrl, reactivateUrl);
      await userAction(page, row, "deactivate");
      const confirm = page.getByTestId("team-confirm-dialog");
      await expect(confirm.getByRole("heading")).toHaveText(
        app.t("settings.team.deactivateDialog.title", { name: member.displayName }),
      );
      await app.expectGlobalCriteria("nav.settingsTeam", { apiRequests: calls });
      await screenshot(page, `team-deactivate-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
      expect(await answerTo(page, "POST", deactivateUrl, () => page.getByTestId("team-confirm-submit").click())).toBe(
        200,
      );
      await expect(confirm).toBeHidden();
      await expect(row).toHaveAttribute("data-status", "deactivated");
      await expect(row.getByTestId("user-row-status")).toHaveText(app.t("settings.team.status.deactivated"));
      await userAction(page, row, "reactivate");
      await expect(confirm.getByRole("heading")).toHaveText(
        app.t("settings.team.reactivateDialog.title", { name: member.displayName }),
      );
      expect(await answerTo(page, "POST", reactivateUrl, () => page.getByTestId("team-confirm-submit").click())).toBe(
        200,
      );
      await expect(row.getByTestId("user-row-status")).toHaveText(app.t("settings.team.status.active"));

      // AC 1: revoke an invitation, after a confirmation. Its link stops working.
      const invitation = invitationRow(page, revokedEmail);
      const revokeUrl = apiUrl(app, `v1/invitations/${await rowId(invitation, "invitation-row-")}`);
      calls.push(revokeUrl);
      await invitation.getByTestId("invitation-revoke").click();
      await expect(confirm.getByRole("heading")).toHaveText(
        app.t("settings.team.revokeDialog.title", { email: revokedEmail }),
      );
      expect(await answerTo(page, "DELETE", revokeUrl, () => page.getByTestId("team-confirm-submit").click())).toBe(
        204,
      );
      await expect(invitation).toHaveCount(0);
      await app.expectGlobalCriteria("nav.settingsTeam", { apiRequests: calls });
      await screenshot(page, `team-after-changes-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
    } finally {
      await owner.archiveUnit(unitA);
      await owner.dispose();
    }
  });

  test("empty pages name no action to someone who may not take it", async ({ app, page, account }, testInfo) => {
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const unit = await owner.createUnit(`Recife ${randomUUID().slice(0, 8)}`);
    const manager = await owner.createUser("manager", "member", [{ business_unit_id: unit, role: "hiring_manager" }]);
    await owner.dispose();
    await signInAs(page, app.monitor.appOrigin, manager);
    app.signedIn();

    for (const list of ["jobs", "candidates"] as const) {
      await app.open(`/${list}`);
      const empty = page.getByTestId("empty-state");
      await expect(empty.getByText(app.t(`${list}.empty.description`))).toBeVisible();
      await screenshot(page, `${list}-empty-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
    }
    await app.open("/pipeline");
    await expect(page.getByTestId("pipeline-no-jobs")).toHaveText(app.t("pipeline.noJobs"));
    await expect(page.getByTestId("pipeline-no-jobs-action")).toHaveCount(0);
  });

  test("an admin is not offered what only an owner may do", async ({ app, page, account }) => {
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const admin = await owner.createUser("admin", "admin");
    const ownerInvitation = uniqueEmail(account, "next-owner");
    await owner.invite(ownerInvitation, "owner");
    await owner.dispose();

    await signInAs(page, app.monitor.appOrigin, admin);
    app.signedIn();
    await app.open("/settings/team");

    // The owner's row has no actions; the admin's own row may change its access, never deactivate it.
    await expect(userRow(page, account.email).getByTestId("user-row-role")).toHaveText(
      app.t("settings.roles.roleNames.owner"),
    );
    await expect(userRow(page, account.email).getByTestId("user-actions")).toHaveCount(0);
    await userRow(page, admin.email).getByTestId("user-actions").click();
    await expect(page.getByTestId("user-action-edit")).toBeVisible();
    await expect(page.getByTestId("user-action-deactivate")).toHaveCount(0);
    await page.keyboard.press("Escape");

    // An owner's invitation can be neither resent nor revoked by an admin.
    const invitation = invitationRow(page, ownerInvitation);
    await expect(invitation.getByTestId("invitation-row-role")).toHaveText(app.t("settings.roles.roleNames.owner"));
    await expect(invitation.getByTestId("invitation-resend")).toHaveCount(0);
    await expect(invitation.getByTestId("invitation-revoke")).toHaveCount(0);

    // An admin may invite admins and members, never owners.
    await page.getByTestId("team-invite").click();
    await page.getByTestId("field-org-role").click();
    await expect(page.getByTestId("org-role-options").getByRole("option")).toHaveText(
      ["admin", "member"].map((role) => app.t(`settings.roles.roleNames.${role}`)),
    );
    await expect(page.getByTestId("org-role-option-owner")).toHaveCount(0);
    await page.keyboard.press("Escape");
    await app.expectGlobalCriteria("nav.settingsTeam", {
      apiRequests: [apiUrl(app, "v1/users"), apiUrl(app, "v1/invitations")],
    });
  });
});

test.describe("Password reset", () => {
  test("a user asks for a reset link, sets a new password with it, and signs in with that password", async ({
    app,
    page,
    account,
  }, testInfo) => {
    test.setTimeout(120_000);
    const console = consoleLines(page);
    await useOwnClientAddress(page);
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const user = await owner.createUser("reset", "member");
    await owner.dispose();
    const resetUrl = apiUrl(app, "v1/auth/password-reset");
    const confirmUrl = apiUrl(app, "v1/auth/password-reset/confirm");

    // AC 3: organization and email, then the confirmation.
    await app.open("/auth/forgot-password", { layout: "auth" });
    await page.getByTestId("field-organization").fill(account.organizationSlug);
    await page.getByTestId("field-email").fill(user.email);
    // The invitation that created the user is already in the mailbox: the reset email comes after it.
    const sentBefore = await messageCount(user.email);
    const request = page.waitForRequest((candidate) => candidate.url() === resetUrl);
    expect(await answerTo(page, "POST", resetUrl, () => page.getByTestId("auth-submit").click())).toBe(202);
    expect(body(await request)).toEqual({
      organization_slug: account.organizationSlug,
      email: user.email,
      locale: app.locale,
    });
    const confirmation = page.getByTestId("forgot-password-confirmation");
    await expect(confirmation).toContainText(app.t("auth.forgotPassword.sentTitle"));
    await expect(confirmation).toContainText(app.t("auth.forgotPassword.sentDescription"));
    await expect(page.getByTestId("auth-form")).toHaveCount(0);
    await app.expectGlobalCriteria("auth.forgotPassword.title", { apiRequests: [resetUrl] });
    await screenshot(page, `forgot-password-sent-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

    // The emailed link opens the reset page; the token leaves the address bar at once.
    const link = await emailedLink(user.email, "reset-password", sentBefore + 1);
    const token = linkToken(link);
    await page.goto(link.toString());
    const card = page.getByTestId("page-auth-reset-password");
    await expect(card.getByRole("heading", { level: 1 })).toHaveText(app.t("auth.resetPassword.title"));
    await expectTokenKeptOutOfUrls(app, "/auth/reset-password", token, console);
    await app.expectGlobalCriteria("auth.resetPassword.title", { apiRequests: [resetUrl] });
    await screenshot(page, `reset-password-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

    // The API's own refusal, translated from its code: the password may not be the email.
    app.monitor.expectErrorResponse({ url: confirmUrl, status: 422 });
    await page.getByTestId("field-password").fill(user.email);
    expect(await answerTo(page, "POST", confirmUrl, () => page.getByTestId("auth-submit").click())).toBe(422);
    await expect(page.getByTestId("field-password-error")).toHaveText(app.t("errors.fields.new_password.equals_email"));
    await expect(page.getByTestId("field-password")).toBeFocused();

    // AC 3: the new password is set, sent with the token in the body only, and sign-in opens.
    await page.getByTestId("field-password").fill(NEW_PASSWORD);
    const confirm = page.waitForRequest(
      (candidate) => candidate.url() === confirmUrl && body(candidate).new_password === NEW_PASSWORD,
    );
    expect(await answerTo(page, "POST", confirmUrl, () => page.getByTestId("auth-submit").click())).toBe(204);
    expect(body(await confirm)).toEqual({ token, new_password: NEW_PASSWORD });
    await expect(page).toHaveURL("/auth/sign-in?notice=password-reset");
    await expect(page.getByTestId("sign-in-notice")).toHaveText(app.t("auth.signIn.passwordResetNotice"));
    await expectTokenKeptOutOfUrls(app, "/auth/sign-in?notice=password-reset", token, console);
    await app.expectGlobalCriteria("auth.signIn.title", { apiRequests: [resetUrl, confirmUrl] });
    await screenshot(page, `sign-in-after-reset-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

    // The link works once: opened again, it is refused and the page says so.
    app.monitor.expectErrorResponse({ url: confirmUrl, status: 400 });
    await page.goto(link.toString());
    await page.getByTestId("field-password").fill(`${NEW_PASSWORD}-again`);
    expect(await answerTo(page, "POST", confirmUrl, () => page.getByTestId("auth-submit").click())).toBe(400);
    const invalid = page.getByTestId("page-auth-invalid-link");
    await expect(invalid.getByRole("heading", { level: 1 })).toHaveText(app.t("auth.invalidLink.resetTitle"));
    await expect(invalid.getByTestId("auth-link-forgot-password")).toHaveText(app.t("auth.invalidLink.requestNewLink"));

    // Sign-in works with the new password.
    await invalid.getByTestId("auth-link-sign-in").click();
    await page.getByTestId("field-organization").fill(account.organizationSlug);
    await page.getByTestId("field-email").fill(user.email);
    await page.getByTestId("field-password").fill(NEW_PASSWORD);
    expect(
      await answerTo(page, "POST", apiUrl(app, "v1/auth/sessions"), () => page.getByTestId("auth-submit").click()),
    ).toBe(200);
    app.signedIn();
    await expect(page.getByTestId("page-overview")).toBeVisible();
  });

  test("a reset link asked for offline fails at once and is not sent on reconnect", async ({ app, page }) => {
    await useOwnClientAddress(page);
    await app.open("/auth/forgot-password", { layout: "auth" });
    await page.getByTestId("field-organization").fill("example");
    await page.getByTestId("field-email").fill("nobody@example.test");
    let sent = 0;
    page.on("request", (request) => {
      if (request.method() === "POST" && request.url().includes("password-reset")) sent += 1;
    });
    await page.context().setOffline(true);
    await page.getByTestId("auth-submit").click();
    await expect(page.getByTestId("forgot-password-offline")).toHaveText(app.t("auth.forgotPassword.offline"));
    await expect(page.getByTestId("forgot-password-confirmation")).toHaveCount(0);
    await page.context().setOffline(false);
    await page.getByTestId("auth-submit").click();
    await expect(page.getByTestId("forgot-password-confirmation")).toBeVisible();
    expect(sent).toBe(1);
  });

  test("forgot password always shows the same confirmation: for an unknown account, and when the API refuses", async ({
    app,
    page,
    account,
  }) => {
    await useOwnClientAddress(page);
    const resetUrl = apiUrl(app, "v1/auth/password-reset");
    const unknown = uniqueEmail(account, "nobody");

    // AC 3: an address with no account gets the same `202` and the same confirmation; nothing is sent.
    await app.open("/auth/forgot-password", { layout: "auth" });
    await page.getByTestId("field-organization").fill(account.organizationSlug);
    await page.getByTestId("field-email").fill(unknown);
    expect(await answerTo(page, "POST", resetUrl, () => page.getByTestId("auth-submit").click())).toBe(202);
    const confirmation = page.getByTestId("forgot-password-confirmation");
    await expect(confirmation).toBeVisible();
    const shown = await confirmation.textContent();
    expect(await messageCount(unknown)).toBe(0);
    await app.expectGlobalCriteria("auth.forgotPassword.title", { apiRequests: [resetUrl] });

    // AC 3: a refusal (`429`, the API's documented body) shows exactly the same confirmation.
    await page.route(resetUrl, (route: Route) =>
      route.fulfill({
        status: 429,
        headers: { "content-type": "application/problem+json", "retry-after": "3600" },
        body: JSON.stringify({
          type: "urn:talvoro:problem:rate-limited",
          title: "Too Many Requests",
          status: 429,
          detail: "Too many requests. Try again later.",
        }),
      }),
    );
    app.monitor.expectErrorResponse({ url: resetUrl, status: 429 });
    await page.reload();
    await page.getByTestId("field-organization").fill(account.organizationSlug);
    await page.getByTestId("field-email").fill(unknown);
    expect(await answerTo(page, "POST", resetUrl, () => page.getByTestId("auth-submit").click())).toBe(429);
    await expect(confirmation).toBeVisible();
    expect(await confirmation.textContent()).toBe(shown);
    await expect(page.getByTestId("auth-error")).toHaveCount(0);
    await app.expectGlobalCriteria("auth.forgotPassword.title", { apiRequests: [resetUrl] });
  });

  test("links without a token, or with one the API does not know, show the invalid-link message", async ({
    app,
    page,
  }) => {
    const lookupUrl = apiUrl(app, "v1/invitations/lookup");

    // No token: the page says so at once and asks the API nothing.
    await app.open("/auth/accept-invitation", { layout: "auth" });
    await expect(page.getByTestId("page-auth-invalid-link").getByRole("heading", { level: 1 })).toHaveText(
      app.t("auth.missingLink.invitationTitle"),
    );
    await expect(page.getByTestId("invalid-link")).toHaveText(app.t("auth.missingLink.message"));
    await app.expectGlobalCriteria("auth.acceptInvitation.title");
    await page.getByTestId("auth-link-sign-in").click();
    await expect(page).toHaveURL("/auth/sign-in");

    // An unknown token: the API refuses it with `400 invalid-token`. (Opened from another path, so
    // the browser loads the page instead of only changing the fragment.)
    app.monitor.expectErrorResponse({ url: lookupUrl, status: 400 });
    const lookup = page.waitForResponse((response) => response.url() === lookupUrl);
    await page.goto("/auth/accept-invitation#token=not-a-real-token");
    expect((await lookup).status()).toBe(400);
    await expect(page.getByTestId("invalid-link")).toHaveText(app.t("auth.invalidLink.message"));
    await expect(page).toHaveURL("/auth/accept-invitation");
    await app.expectGlobalCriteria("auth.acceptInvitation.title", { apiRequests: [lookupUrl] });

    // A reset page without a token offers a new link.
    await page.goto("/auth/reset-password");
    const invalid = page.getByTestId("page-auth-invalid-link");
    await expect(invalid.getByRole("heading", { level: 1 })).toHaveText(app.t("auth.missingLink.resetTitle"));
    await expect(page.getByTestId("invalid-link")).toHaveText(app.t("auth.missingLink.message"));
    await page.screenshot({ path: test.info().outputPath("reset-password-missing-link.png") });
    await invalid.getByTestId("auth-link-forgot-password").click();
    await expect(page).toHaveURL("/auth/forgot-password");
    await app.expectGlobalCriteria("auth.forgotPassword.title", { apiRequests: [lookupUrl] });
  });
});
