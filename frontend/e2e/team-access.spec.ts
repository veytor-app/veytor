/**
 * The Edit access dialog with a second signed-in session (multi-tenant workspaces spec §7.5): an
 * out-of-date save is refused and the stored access is shown, and a lost answer is reported as
 * unconfirmed. A lost answer is one the server stored and the browser never got. Runs in every
 * project: `en-US` and `pt-BR`, Light and Dark.
 */
import type { Page, Route, TestInfo } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { type AppDriver, expect, test } from "./support/app-test";
import { OwnerApi } from "./support/team-api";
import { randomUUID } from "node:crypto";

type User = components["schemas"]["UserBody"];
type Membership = components["schemas"]["MembershipBody"];

const apiUrl = (app: AppDriver, path: string) => new URL(path, app.monitor.apiBase).toString();

/** The writes the page sends, as the method, the version they carry, and the body. */
function sentWrites(page: Page, userId: string) {
  const writes: { method: string; version: string | null | undefined; body: unknown }[] = [];
  page.on("request", (request) => {
    const url = new URL(request.url());
    if (!url.pathname.includes(`/v1/users/${userId}`) || !["PATCH", "PUT"].includes(request.method())) return;
    const body = request.postDataJSON();
    const version =
      request.method() === "PATCH" ? body.expected_access_version : url.searchParams.get("expected_access_version");
    writes.push({ method: request.method(), version, body });
  });
  return writes;
}

/** Lets the server take the next `method` to `path` and store it, then drops the answer. */
async function loseNextAnswer(app: AppDriver, path: string, method: "PATCH" | "PUT") {
  let lost = false;
  const matches = (url: URL) => url.pathname.endsWith(`/${path}`);
  app.monitor.expectFailedRequest(apiUrl(app, path));
  await app.page.route(matches, async (route) => {
    if (lost || route.request().method() !== method) {
      await route.fallback();
      return;
    }
    lost = true;
    app.monitor.expectFailedRequest(route.request().url());
    const response = await route.fetch();
    expect(response.ok(), "the server stored the write").toBe(true);
    await route.abort();
  });
}

async function screenshot(page: Page, testInfo: TestInfo, name: string) {
  await page.screenshot({ path: testInfo.outputPath(`${name}-${testInfo.project.name}.png`), animations: "disabled" });
}

async function choose(page: Page, triggerTestId: string, optionTestId: string) {
  await page.getByTestId(triggerTestId).click();
  const option = page.getByTestId(optionTestId);
  await option.scrollIntoViewIfNeeded();
  await option.click();
  await expect(option).toBeHidden();
}

type Scenario = {
  colleague: OwnerApi;
  member: { id: string };
  unitA: string;
  unitB: string;
  /** Opens the Team page and the member's Edit access dialog. */
  openDialog: () => Promise<void>;
  stored: () => Promise<User>;
  /** The colleague replaces the member's memberships. */
  colleagueSets: (memberships: Membership[]) => Promise<void>;
};

/** A recruiter in the first of two new units, edited by the browser's owner and a colleague. */
async function withMember(app: AppDriver, run: (scenario: Scenario) => Promise<void>) {
  const colleague = await OwnerApi.signIn(app.monitor.appOrigin, app.account);
  const suffix = randomUUID().slice(0, 8);
  const units: string[] = [];
  try {
    const unitA = await colleague.createUnit(`Access A ${suffix}`);
    units.push(unitA);
    const unitB = await colleague.createUnit(`Access B ${suffix}`);
    units.push(unitB);
    const member = await colleague.createUser("access", "member", [{ business_unit_id: unitA, role: "recruiter" }]);
    await run({
      colleague,
      member,
      unitA,
      unitB,
      async openDialog() {
        await app.open("/settings/team");
        const row = app.page
          .getByTestId(/^user-row-[0-9a-f-]{36}$/)
          .filter({ has: app.page.getByTestId("user-row-email").getByText(member.email, { exact: true }) });
        await row.getByTestId("user-actions").click();
        await app.page.getByTestId("user-action-edit").click();
        await expect(app.page.getByTestId("edit-access-dialog")).toBeVisible();
      },
      async stored() {
        const { users } = await colleague.read<components["schemas"]["UserList"]>("/v1/users");
        return users.find((user) => user.id === member.id) as User;
      },
      async colleagueSets(memberships) {
        await colleague.write("put", `/v1/users/${member.id}/memberships`, memberships);
      },
    });
  } finally {
    for (const unit of units) await colleague.archiveUnit(unit);
    await colleague.dispose();
  }
}

const units = (user: User) => user.memberships.map((m) => `${m.business_unit_id}:${m.role}`).sort();

test("an out-of-date save is refused and the stored access is shown", async ({ app, page }, testInfo) => {
  await withMember(app, async ({ member, unitA, unitB, openDialog, stored, colleagueSets }) => {
    const opened = (await stored()).access_version;
    const sent = sentWrites(page, member.id);
    app.monitor.expectErrorResponse({ url: /\/memberships\?expected_access_version=/, status: 409 });
    await page.clock.install();
    await openDialog();
    await colleagueSets([]);
    // A background read brings the newer version in while the dialog is open.
    await page.clock.fastForward("01:00");
    const reread = page.waitForResponse((response) => response.url() === apiUrl(app, "v1/users"));
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    await reread;

    await choose(page, `membership-role-${unitB}`, `membership-option-${unitB}-interviewer`);
    await page.getByTestId("edit-access-submit").click();
    await expect(page.getByTestId("edit-access-error")).toHaveText(
      `${app.t("settings.team.editAccess.changed")} ${app.t("settings.team.editAccess.shown")}`,
    );
    expect(sent).toHaveLength(1);
    expect(sent[0]?.version, "the version the dialog was opened with").toBe(opened);
    expect((await stored()).memberships).toEqual([]);
    // The form now holds the stored access.
    const noAccess = app.t("settings.team.memberships.noAccess");
    await expect(page.getByTestId(`membership-role-${unitA}`)).toHaveText(noAccess);
    await expect(page.getByTestId(`membership-role-${unitB}`)).toHaveText(noAccess);
    await screenshot(page, testInfo, "access-changed-meanwhile");

    const current = (await stored()).access_version;
    await choose(page, `membership-role-${unitB}`, `membership-option-${unitB}-interviewer`);
    await page.getByTestId("edit-access-submit").click();
    await expect(page.getByTestId("edit-access-dialog")).toHaveCount(0);
    expect(sent.at(-1)?.version).toBe(current);
    expect(units(await stored())).toEqual([`${unitB}:interviewer`]);
  });
});

test("a save after the refusal starts from the stored access", async ({ app, page }) => {
  await withMember(app, async ({ unitA, unitB, openDialog, stored, colleagueSets }) => {
    app.monitor.expectErrorResponse({ url: /\/memberships\?expected_access_version=/, status: 409 });
    await openDialog();
    await colleagueSets([
      { business_unit_id: unitA, role: "recruiter" },
      { business_unit_id: unitB, role: "interviewer" },
    ]);
    await choose(page, `membership-role-${unitA}`, `membership-option-${unitA}-hiring_manager`);
    await page.getByTestId("edit-access-submit").click();
    await expect(page.getByTestId("edit-access-error")).toContainText(app.t("settings.team.editAccess.changed"));
    await expect(page.getByTestId(`membership-role-${unitB}`)).toHaveText(
      app.t("settings.roles.roleNames.interviewer"),
    );
    await choose(page, `membership-role-${unitA}`, `membership-option-${unitA}-hiring_manager`);
    await page.getByTestId("edit-access-submit").click();
    await expect(page.getByTestId("edit-access-dialog")).toHaveCount(0);
    expect(units(await stored())).toEqual([`${unitA}:hiring_manager`, `${unitB}:interviewer`].sort());
  });
});

test("a lost answer to a save is unconfirmed, and the stored access is shown", async ({ app, page }, testInfo) => {
  await withMember(app, async ({ member, unitA, openDialog, stored }) => {
    const sent = sentWrites(page, member.id);
    const unconfirmed = `${app.t("settings.team.editAccess.unconfirmed")} ${app.t("settings.team.editAccess.shown")}`;
    await openDialog();

    await loseNextAnswer(app, `v1/users/${member.id}/memberships`, "PUT");
    await choose(page, `membership-role-${unitA}`, `membership-option-${unitA}-interviewer`);
    await page.getByTestId("edit-access-submit").click();
    await expect(page.getByTestId("edit-access-error")).toHaveText(unconfirmed);
    await expect(page.getByTestId(`membership-role-${unitA}`)).toHaveText(
      app.t("settings.roles.roleNames.interviewer"),
    );
    await screenshot(page, testInfo, "access-unconfirmed");
    expect(sent).toHaveLength(1);

    await loseNextAnswer(app, `v1/users/${member.id}`, "PATCH");
    await choose(page, "field-org-role", "org-role-option-admin");
    await page.getByTestId("edit-access-submit").click();
    await expect(page.getByTestId("edit-access-error")).toHaveText(unconfirmed);
    await expect(page.getByTestId("field-org-role")).toHaveText(app.t("settings.roles.roleNames.admin"));
    expect((await stored()).org_role).toBe("admin");
    expect(sent).toHaveLength(2);
  });
});

test("a person missing from the new read is reported as gone, and Save is off", async ({ app, page }, testInfo) => {
  await withMember(app, async ({ member, unitA, openDialog }) => {
    await openDialog();
    await page.route(
      (url) => url.pathname.endsWith("/v1/users"),
      async (route) => {
        const response = await route.fetch();
        const { users } = (await response.json()) as components["schemas"]["UserList"];
        await route.fulfill({ response, json: { users: users.filter((user) => user.id !== member.id) } });
      },
    );
    await loseNextAnswer(app, `v1/users/${member.id}/memberships`, "PUT");
    await choose(page, `membership-role-${unitA}`, `membership-option-${unitA}-interviewer`);
    await page.getByTestId("edit-access-submit").click();

    await expect(page.getByTestId("edit-access-error")).toHaveText(
      `${app.t("settings.team.editAccess.unconfirmed")} ${app.t("settings.team.editAccess.gone")}`,
    );
    await expect(page.getByTestId("edit-access-submit")).toBeDisabled();
    await screenshot(page, testInfo, "access-person-gone");
  });
});

test("offline after a lost answer, a save says that nothing was sent", async ({ app, page }) => {
  await withMember(app, async ({ member, unitA, openDialog }) => {
    const sent = sentWrites(page, member.id);
    await openDialog();
    await loseNextAnswer(app, `v1/users/${member.id}/memberships`, "PUT");
    await choose(page, `membership-role-${unitA}`, `membership-option-${unitA}-interviewer`);
    await page.getByTestId("edit-access-submit").click();
    await expect(page.getByTestId("edit-access-error")).toContainText(app.t("settings.team.editAccess.shown"));

    await choose(page, `membership-role-${unitA}`, `membership-option-${unitA}-hiring_manager`);
    await page.context().setOffline(true);
    await page.getByTestId("edit-access-submit").click();
    await expect(page.getByTestId("edit-access-error")).toHaveText(app.t("errors.notSent"));
    await expect(page.getByTestId(`membership-role-${unitA}`)).toHaveText(
      app.t("settings.roles.roleNames.hiring_manager"),
    );
    await expect(page.getByTestId("edit-access-submit")).toBeEnabled();
    expect(sent).toHaveLength(1);
    await page.context().setOffline(false);
  });
});

test("after a role change, the memberships carry the version of its answer", async ({ app, page }) => {
  await withMember(app, async ({ colleague, member, unitA, openDialog, stored }) => {
    await colleague.write("patch", `/v1/users/${member.id}`, { org_role: "admin" });
    const sent = sentWrites(page, member.id);
    await openDialog();
    await choose(page, "field-org-role", "org-role-option-member");
    await choose(page, `membership-role-${unitA}`, `membership-option-${unitA}-interviewer`);
    const patched = page.waitForResponse((response) => response.request().method() === "PATCH");
    await page.getByTestId("edit-access-submit").click();
    const answer = (await (await patched).json()) as User;
    await expect(page.getByTestId("edit-access-dialog")).toHaveCount(0);
    expect(sent.map((write) => write.method)).toEqual(["PATCH", "PUT"]);
    expect(sent[1]?.version).toBe(answer.access_version);
    expect(units(await stored())).toEqual([`${unitA}:interviewer`]);
  });
});

/** Fails every read of the users until the returned function is called. */
async function failUsersReads(app: AppDriver) {
  const url = apiUrl(app, "v1/users");
  const fail = async (route: Route) => {
    if (route.request().method() !== "GET") await route.fallback();
    else await route.abort();
  };
  app.monitor.expectFailedRequest(url);
  await app.page.route(url, fail);
  return () => app.page.unroute(url, fail);
}

for (const outcome of ["a refusal", "a lost answer"] as const) {
  test(`a failed read after ${outcome} turns Save off until Retry reads the access`, async ({ app, page }) => {
    await withMember(app, async ({ member, unitA, openDialog, colleagueSets }) => {
      await openDialog();
      if (outcome === "a refusal") {
        await colleagueSets([]);
        app.monitor.expectErrorResponse({ url: /\/memberships\?expected_access_version=/, status: 409 });
      } else {
        await loseNextAnswer(app, `v1/users/${member.id}/memberships`, "PUT");
      }
      const restore = await failUsersReads(app);
      await choose(page, `membership-role-${unitA}`, `membership-option-${unitA}-interviewer`);
      await page.getByTestId("edit-access-submit").click();
      await expect(page.getByTestId("edit-access-unread")).toBeVisible();
      await expect(page.getByTestId("edit-access-submit")).toBeDisabled();

      await restore();
      await page.getByTestId("edit-access-reload").click();
      await expect(page.getByTestId("edit-access-unread")).toHaveCount(0);
      await expect(page.getByTestId("edit-access-submit")).toBeEnabled();
      await expect(page.getByTestId(`membership-role-${unitA}`)).toHaveText(
        outcome === "a refusal"
          ? app.t("settings.team.memberships.noAccess")
          : app.t("settings.roles.roleNames.interviewer"),
      );
    });
  });
}

test("after memberships are refused for another reason, a save carries the version of the role change", async ({
  app,
  page,
}) => {
  await withMember(app, async ({ colleague, member, unitA, openDialog, stored }) => {
    await colleague.write("patch", `/v1/users/${member.id}`, { org_role: "admin" });
    const sent = sentWrites(page, member.id);
    await openDialog();

    const memberships = (url: URL) => url.pathname.endsWith(`/v1/users/${member.id}/memberships`);
    const refuse = async (route: Route) => {
      if (route.request().method() !== "PUT") await route.fallback();
      else {
        await route.fulfill({
          status: 403,
          contentType: "application/problem+json",
          body: JSON.stringify({ type: "urn:talvoro:problem:forbidden", title: "Forbidden", status: 403 }),
        });
      }
    };
    app.monitor.expectErrorResponse({ url: /\/memberships\?expected_access_version=/, status: 403 });
    await page.route(memberships, refuse);
    await choose(page, "field-org-role", "org-role-option-member");
    await choose(page, `membership-role-${unitA}`, `membership-option-${unitA}-interviewer`);
    const patched = page.waitForResponse((response) => response.request().method() === "PATCH");
    await page.getByTestId("edit-access-submit").click();
    const answer = (await (await patched).json()) as User;
    await expect(page.getByTestId("edit-access-error")).toBeVisible();

    await page.unroute(memberships, refuse);
    await page.getByTestId("edit-access-submit").click();
    await expect(page.getByTestId("edit-access-dialog")).toHaveCount(0);
    expect(sent.at(-1)).toMatchObject({ method: "PUT", version: answer.access_version });
    expect(units(await stored())).toEqual([`${unitA}:interviewer`]);
  });
});
