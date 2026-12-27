/**
 * Two rules of a form that saves (multi-tenant workspaces and job requisitions pages), against the
 * real API: an edit sends only what the person changed, so an out-of-date page keeps a colleague's
 * change; and a write whose answer is lost is reported as unconfirmed, never as failed. The
 * colleague is a second signed-in session. A lost answer is one the server stored and the browser
 * never got. Runs in every project: `en-US` and `pt-BR`, Light and Dark.
 */
import type { Page, Route, TestInfo } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { type AppDriver, expect, test } from "./support/app-test";
import { useOwnClientAddress } from "./support/client-address";
import { emailedLink, messageCount } from "./support/mailpit";
import { actOffline } from "./support/offline";
import { MEMBER_PASSWORD, OwnerApi, signInAs, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";

type Schema = components["schemas"];

const NEW_PASSWORD = "e2e-new-password-0002";

const unique = (name: string) => `${name} ${randomUUID().slice(0, 8)}`;
const apiUrl = (app: AppDriver, path: string) => new URL(path, app.monitor.apiBase).toString();

/** The bodies of the writes the page sends to `url`. */
function sentBodies(page: Page, url: string, method: string): Record<string, unknown>[] {
  const bodies: Record<string, unknown>[] = [];
  page.on("request", (request) => {
    if (request.url() === url && request.method() === method) bodies.push(request.postDataJSON());
  });
  return bodies;
}

/** Lets the server take the next `POST` to `url` and store it, then drops the answer. */
async function loseNextAnswer(app: AppDriver, url: string, method = "POST") {
  let lost = false;
  app.monitor.expectFailedRequest(url);
  await app.page.route(url, async (route) => {
    if (lost || route.request().method() !== method) {
      await route.fallback();
      return;
    }
    lost = true;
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

/**
 * After a lost answer: the sign-in link stays while a retry waits for its answer, and after the
 * server refuses the password of that retry.
 */
async function expectSignInThroughRefusedRetry(app: AppDriver, page: Page, url: string, pointer: string) {
  let release = () => {};
  const released = new Promise<void>((resolve) => {
    release = resolve;
  });
  // Added last, so it takes the retry before the route that loses answers. The server never sees it.
  await page.route(url, async (route) => {
    if (route.request().method() !== "POST") {
      await route.fallback();
      return;
    }
    await released;
    await route.fulfill({
      status: 422,
      contentType: "application/problem+json",
      body: JSON.stringify({
        type: "urn:talvoro:problem:validation-failed",
        title: "Validation failed",
        status: 422,
        errors: [{ pointer, code: "too_short", message: "Too short." }],
      }),
    });
  });
  app.monitor.expectErrorResponse({ url, status: 422 });
  await page.getByTestId("field-password").fill(NEW_PASSWORD);
  await page.getByTestId("auth-submit").click();
  await expect(page.getByTestId("auth-submit")).toBeDisabled();
  await expect(page.getByTestId("auth-link-sign-in")).toBeVisible();
  release();
  await expect(page.getByTestId("auth-submit")).toBeEnabled();
  // The refusal shows on its field, so no notice is left to carry the link.
  await expect(page.getByTestId("field-password-error")).toBeVisible();
  await expect(page.getByTestId("auth-error")).toHaveCount(0);
  await expect(page.getByTestId("auth-link-sign-in")).toBeVisible();
}

/** An owner session besides the browser's, closed when the scenario ends. */
async function withColleague(app: AppDriver, run: (colleague: OwnerApi) => Promise<void>) {
  const colleague = await OwnerApi.signIn(app.monitor.appOrigin, app.account);
  try {
    await run(colleague);
  } finally {
    await colleague.dispose();
  }
}

/** A new unit and a recruiter who works only there, so it is the recruiter's active unit. */
async function recruiterUnit(app: AppDriver, colleague: OwnerApi) {
  const unit = await colleague.createUnit(unique("Saves"));
  const recruiter = await colleague.createUser("saves-recruiter", "member", [
    { business_unit_id: unit, role: "recruiter" },
  ]);
  await signInAs(app.page, app.monitor.appOrigin, recruiter);
  app.signedIn();
  return { unit, jobs: `v1/business-units/${unit}/jobs` };
}

test("a job edit keeps what a colleague changed meanwhile", async ({ app, page }, testInfo) => {
  await withColleague(app, async (colleague) => {
    const { jobs } = await recruiterUnit(app, colleague);
    const { id } = await colleague.write<Schema["JobBody"]>("post", `/${jobs}`, {
      title: "Data engineer",
      description: "Old description.",
    });
    const url = apiUrl(app, `${jobs}/${id}`);
    const sent = sentBodies(page, url, "PATCH");
    await page.clock.install();
    await app.open(`/jobs/${id}`);
    await expect(page.getByTestId("field-job-title")).toHaveValue("Data engineer");

    await colleague.write("patch", `/${jobs}/${id}`, { description: "The colleague's description." });
    // A background read brings the colleague's change in while the edit is open.
    await page.clock.fastForward("01:00");
    const reread = page.waitForResponse((response) => response.url() === url);
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    await reread;

    await page.getByTestId("field-job-title").fill("Senior data engineer");
    await page.getByTestId("job-save").click();
    await expect(page.getByTestId("job-save-status")).toBeVisible();
    expect(sent).toEqual([{ title: "Senior data engineer" }]);
    const stored = await colleague.read<Schema["JobBody"]>(`/${jobs}/${id}`);
    expect(stored).toMatchObject({ title: "Senior data engineer", description: "The colleague's description." });
    await expect(page.getByTestId("field-job-description")).toHaveValue("The colleague's description.");
    await screenshot(page, testInfo, "job-both-changes");

    // With no difference, nothing is sent.
    await page.getByTestId("job-save").click();
    await expect(page.getByTestId("job-save-status")).toBeVisible();
    expect(sent).toHaveLength(1);
  });
});

test("a webhook edit keeps the URL a colleague changed meanwhile", async ({ app, page }, testInfo) => {
  await withColleague(app, async (colleague) => {
    const run = randomUUID().slice(0, 8);
    const before = `http://127.0.0.1:9/before-${run}`;
    const after = `http://127.0.0.1:9/after-${run}`;
    await colleague.write("post", "/v1/webhook-endpoints", { url: before, events: ["job.approval_requested"] });
    const list = async () => (await colleague.read<Schema["WebhookEndpointList"]>("/v1/webhook-endpoints")).items;
    const { id } = (await list()).find((item) => item.url === before) as Schema["WebhookEndpoint"];
    const url = apiUrl(app, `v1/webhook-endpoints/${id}`);
    const sent = sentBodies(page, url, "PATCH");
    try {
      await app.open("/settings/mcp-and-webhooks");
      const row = page.getByTestId("webhook-endpoint").filter({ hasText: run });

      await row.getByTestId("webhook-edit").click();
      await page.getByTestId("webhook-submit").click();
      await expect(page.getByTestId("webhook-dialog")).toHaveCount(0);
      expect(sent, "nothing changed, nothing sent").toEqual([]);

      await row.getByTestId("webhook-edit").click();
      await colleague.write("patch", `/v1/webhook-endpoints/${id}`, { url: after });
      await page.getByTestId("webhook-description").fill("Hiring events");
      await page.getByTestId("webhook-submit").click();
      await expect(page.getByTestId("webhook-dialog")).toHaveCount(0);
      expect(sent).toEqual([{ description: "Hiring events" }]);
      expect((await list()).find((item) => item.id === id)).toMatchObject({
        url: after,
        description: "Hiring events",
      });
      await expect(row.getByTestId("webhook-url")).toContainText(after);
      await screenshot(page, testInfo, "webhook-both-changes");
    } finally {
      await colleague.write("delete", `/v1/webhook-endpoints/${id}`);
    }
  });
});

test("a lost answer to an invitation is not reported as a failure", async ({ account, app, page }, testInfo) => {
  const email = uniqueEmail(account, "lost-invite");
  const url = apiUrl(app, "v1/invitations");
  await app.open("/settings/team");
  await page.getByTestId("team-invite").click();
  await page.getByTestId("field-invite-email").fill(email);
  const error = page.getByTestId("invite-error");

  await actOffline(page, () => page.getByTestId("invite-submit").click(), error, app.t("errors.notSent"));
  await loseNextAnswer(app, url);
  await page.getByTestId("invite-submit").click();
  await expect(error).toHaveText(app.t("settings.team.errors.inviteUnconfirmed"));
  // The list behind the dialog was read again, and shows the invitation that was stored.
  await expect(page.getByTestId("page-settings-team")).toContainText(email);
  await screenshot(page, testInfo, "invite-unconfirmed");
});

test("a lost answer to a new business unit is not reported as a failure", async ({ app, page }, testInfo) => {
  const name = unique("Lost unit");
  const url = apiUrl(app, "v1/business-units");
  await app.open("/settings/business-units");
  await page.getByTestId("business-unit-create").click();
  await page.getByTestId("field-name").fill(name);
  await page.getByTestId("field-country").click();
  await page.getByTestId("country-option-BR").click();

  await loseNextAnswer(app, url);
  await page.getByTestId("business-unit-submit").click();
  const error = page.getByTestId("business-unit-form-error");
  await expect(error).toHaveText(app.t("settings.businessUnits.errors.unconfirmed"));
  await expect(page.getByTestId("page-settings-business-units")).toContainText(name);
  await screenshot(page, testInfo, "business-unit-unconfirmed");

  app.monitor.expectErrorResponse({ url, status: 409 });
  await page.getByTestId("business-unit-submit").click();
  await expect(error).toHaveText(app.t("settings.businessUnits.errors.unconfirmedRetry"));
  await expect(page.getByTestId("field-name-error")).toHaveCount(0);
});

test("a value put back after a lost openings save is sent again", async ({ app, page }) => {
  await withColleague(app, async (colleague) => {
    const { jobs } = await recruiterUnit(app, colleague);
    const { id } = await colleague.write<Schema["JobBody"]>("post", `/${jobs}`, { title: unique("Openings") });
    const openings = async () => (await colleague.read<Schema["JobBody"]>(`/${jobs}/${id}`)).openings;
    await app.open(`/jobs/${id}`);
    await page.getByTestId("job-opening-add").click();

    await loseNextAnswer(app, apiUrl(app, `${jobs}/${id}/openings`), "PUT");
    await page.getByTestId("job-save").click();
    await expect(page.getByTestId("job-save-error")).toBeVisible();
    expect(await openings()).toHaveLength(2);

    await page.getByTestId("job-opening-1-remove").click();
    await page.getByTestId("job-save").click();
    await expect(page.getByTestId("job-save-status")).toBeVisible();
    expect(await openings()).toHaveLength(1);
  });
});

test("a value put back after a lost business unit save is sent again", async ({ app, page }) => {
  await withColleague(app, async (colleague) => {
    const name = unique("Rename");
    const id = await colleague.createUnit(name);
    const url = apiUrl(app, `v1/business-units/${id}`);
    const stored = async () => (await colleague.read<Schema["BusinessUnitBody"]>(`/v1/business-units/${id}`)).name;
    try {
      await app.open("/settings/business-units");
      await page.getByTestId(`business-unit-row-${id}`).getByTestId("business-unit-edit").click();
      await page.getByTestId("field-name").fill(`${name} renamed`);

      await loseNextAnswer(app, url, "PATCH");
      await page.getByTestId("business-unit-submit").click();
      await expect(page.getByTestId("business-unit-form-error")).toHaveText(
        app.t("settings.businessUnits.errors.unconfirmed"),
      );
      expect(await stored()).toBe(`${name} renamed`);

      await page.getByTestId("field-name").fill(name);
      await page.getByTestId("business-unit-submit").click();
      await expect(page.getByTestId("business-unit-dialog")).toHaveCount(0);
      expect(await stored()).toBe(name);
    } finally {
      await colleague.archiveUnit(id);
    }
  });
});

test("a lost answer to a new job says that the job may already exist", async ({ app, page }, testInfo) => {
  await withColleague(app, async (colleague) => {
    const { jobs } = await recruiterUnit(app, colleague);
    const title = unique("Lost job");
    await app.open("/jobs");
    await page.getByTestId("job-create").first().click();
    await page.getByTestId("field-job-create-title").fill(title);

    await loseNextAnswer(app, apiUrl(app, jobs));
    await page.getByTestId("job-create-submit").click();
    await expect(page.getByTestId("job-create-error")).toHaveText(app.t("jobs.create.unconfirmed"));
    await expect(page.getByTestId("jobs-table")).toContainText(title);
    await screenshot(page, testInfo, "job-create-unconfirmed");
  });
});

test("a lost answer to an accepted invitation offers sign-in, also after a retry", async ({
  account,
  app,
  page,
}, testInfo) => {
  await withColleague(app, async (colleague) => {
    const email = uniqueEmail(account, "lost-accept");
    await colleague.invite(email, "admin");
    const link = await emailedLink(email, "accept-invitation");
    await app.open("/auth/accept-invitation", { layout: "auth" });
    await page.goto(link.toString());
    await page.getByTestId("field-display-name").fill("Lost Answer");
    await page.getByTestId("field-password").fill(MEMBER_PASSWORD);
    const url = apiUrl(app, "v1/invitations/accept");

    await loseNextAnswer(app, url);
    await page.getByTestId("auth-submit").click();
    await expect(page.getByTestId("auth-error")).toContainText(app.t("auth.acceptInvitation.unconfirmed"));
    await expect(page.getByTestId("auth-error").getByTestId("auth-link-sign-in")).toBeVisible();
    await expect(page.getByTestId("field-password")).toHaveValue("");
    await screenshot(page, testInfo, "accept-invitation-unconfirmed");

    await expectSignInThroughRefusedRetry(app, page, url, "/password");
    await page.unroute(url);

    app.monitor.expectErrorResponse({ url, status: 400 });
    await page.getByTestId("field-password").fill(MEMBER_PASSWORD);
    await page.getByTestId("auth-submit").click();
    const card = page.getByTestId("page-auth-invalid-link");
    await expect(card).toContainText(app.t("auth.acceptInvitation.unconfirmed"));
    await expect(card.getByTestId("auth-link-sign-in")).toBeVisible();
  });
});

test("a lost answer to a new password says it may already be set, also after a retry", async ({
  account,
  app,
  page,
}, testInfo) => {
  await withColleague(app, async (colleague) => {
    const user = await colleague.createUser("lost-reset", "admin");
    await useOwnClientAddress(page);
    await app.open("/auth/forgot-password", { layout: "auth" });
    await page.getByTestId("field-organization").fill(account.organizationSlug);
    await page.getByTestId("field-email").fill(user.email);
    const sentBefore = await messageCount(user.email);
    await page.getByTestId("auth-submit").click();
    const link = await emailedLink(user.email, "reset-password", sentBefore + 1);
    await page.goto(link.toString());
    await page.getByTestId("field-password").fill(NEW_PASSWORD);
    const url = apiUrl(app, "v1/auth/password-reset/confirm");
    const error = page.getByTestId("auth-error");

    await actOffline(page, () => page.getByTestId("auth-submit").click(), error, app.t("errors.notSent"));
    await page.getByTestId("field-password").fill(NEW_PASSWORD);
    await loseNextAnswer(app, url);
    await page.getByTestId("auth-submit").click();
    await expect(error).toContainText(app.t("auth.resetPassword.unconfirmed"));
    await expect(error.getByTestId("auth-link-sign-in")).toBeVisible();
    await expect(page.getByTestId("field-password")).toHaveValue("");
    await screenshot(page, testInfo, "reset-password-unconfirmed");

    await expectSignInThroughRefusedRetry(app, page, url, "/new_password");
    await page.unroute(url);

    app.monitor.expectErrorResponse({ url, status: 400 });
    await page.getByTestId("field-password").fill(NEW_PASSWORD);
    await page.getByTestId("auth-submit").click();
    const card = page.getByTestId("page-auth-invalid-link");
    await expect(card).toContainText(app.t("auth.resetPassword.unconfirmed"));
    await expect(card.getByTestId("auth-link-sign-in")).toBeVisible();
  });
});

test("a lost answer to a job edit is unconfirmed, and the job is read again", async ({ app, page }, testInfo) => {
  await withColleague(app, async (colleague) => {
    const { jobs } = await recruiterUnit(app, colleague);
    const { id } = await colleague.write<Schema["JobBody"]>("post", `/${jobs}`, { title: unique("Lost edit") });
    const url = apiUrl(app, `${jobs}/${id}`);
    await app.open(`/jobs/${id}`);
    await page.getByTestId("field-job-title").fill("Stored without an answer");

    await loseNextAnswer(app, url, "PATCH");
    const reread = page.waitForResponse((response) => response.url() === url && response.request().method() === "GET");
    await page.getByTestId("job-save").click();
    await expect(page.getByTestId("job-save-error")).toHaveText(app.t("jobs.editor.errors.unconfirmed"));
    expect((await (await reread).json()).title).toBe("Stored without an answer");
    await expect(page.getByTestId("job-save-status")).toHaveCount(0);
    await screenshot(page, testInfo, "job-edit-unconfirmed");
  });
});

test("a lost job edit whose read also fails keeps the editor and what was typed", async ({ app, page }) => {
  await withColleague(app, async (colleague) => {
    const { jobs } = await recruiterUnit(app, colleague);
    const { id } = await colleague.write<Schema["JobBody"]>("post", `/${jobs}`, { title: unique("Unread edit") });
    const url = apiUrl(app, `${jobs}/${id}`);
    await app.open(`/jobs/${id}`);
    await page.getByTestId("field-job-title").fill("Typed while the API is unreachable");

    let failedReads = 0;
    app.monitor.expectFailedRequest(url);
    await page.route(url, async (route) => {
      if (route.request().method() === "GET") failedReads += 1;
      await route.abort();
    });
    await page.getByTestId("job-save").click();

    await expect(page.getByTestId("job-save-error")).toHaveText(app.t("jobs.editor.errors.unconfirmed"));
    expect(failedReads).toBeGreaterThan(0);
    await expect(page.getByTestId("field-job-title")).toHaveValue("Typed while the API is unreachable");
    await expect(page.getByTestId("job-error")).toHaveCount(0);
  });
});

test("a currency chosen for a job without a salary is not reported as saved", async ({ app, page }, testInfo) => {
  await withColleague(app, async (colleague) => {
    const { jobs } = await recruiterUnit(app, colleague);
    const { id } = await colleague.write<Schema["JobBody"]>("post", `/${jobs}`, { title: unique("Currency") });
    const sent = sentBodies(page, apiUrl(app, `${jobs}/${id}`), "PATCH");
    await app.open(`/jobs/${id}`);
    await choose(page, "field-job-currency", "job-currency-option-EUR");
    await page.getByTestId("job-save").click();

    await expect(page.getByTestId("field-job-currency-error")).toHaveText(
      app.t("jobs.editor.errors.currencyNeedsSalary"),
    );
    await expect(page.getByTestId("field-job-currency")).toHaveText("EUR");
    await expect(page.getByTestId("job-save-status")).toHaveCount(0);
    expect(sent).toEqual([]);
    await screenshot(page, testInfo, "job-currency-without-salary");
  });
});

test("a currency saved with another change to a job without a salary is not reported as saved", async ({
  app,
  page,
}, testInfo) => {
  await withColleague(app, async (colleague) => {
    const { jobs } = await recruiterUnit(app, colleague);
    const { id } = await colleague.write<Schema["JobBody"]>("post", `/${jobs}`, {
      title: unique("Currency and title"),
    });
    await app.open(`/jobs/${id}`);
    await choose(page, "field-job-currency", "job-currency-option-EUR");
    const title = unique("Renamed");
    await page.getByTestId("field-job-title").fill(title);
    await page.getByTestId("job-save").click();

    await expect(page.getByTestId("field-job-currency-error")).toHaveText(
      app.t("jobs.editor.errors.currencyNeedsSalary"),
    );
    await expect(page.getByTestId("field-job-currency")).toHaveText("EUR");
    await expect(page.getByTestId("field-job-title")).toHaveValue(title);
    await expect(page.getByTestId("job-save-status")).toHaveCount(0);
    expect((await colleague.read<Schema["JobBody"]>(`/${jobs}/${id}`)).title).toBe(title);
    await screenshot(page, testInfo, "job-currency-with-other-change");
  });
});

test("a lost answer to a webhook edit is not reported as a failure", async ({ app, page }, testInfo) => {
  await withColleague(app, async (colleague) => {
    const run = randomUUID().slice(0, 8);
    const hook = `http://127.0.0.1:9/lost-${run}`;
    await colleague.write("post", "/v1/webhook-endpoints", { url: hook, events: ["job.approval_requested"] });
    const { items } = await colleague.read<Schema["WebhookEndpointList"]>("/v1/webhook-endpoints");
    const { id } = items.find((item) => item.url === hook) as Schema["WebhookEndpoint"];
    try {
      await app.open("/settings/mcp-and-webhooks");
      const row = page.getByTestId("webhook-endpoint").filter({ hasText: run });
      await row.getByTestId("webhook-edit").click();
      await page.getByTestId("webhook-description").fill("Stored without an answer");
      await loseNextAnswer(app, apiUrl(app, `v1/webhook-endpoints/${id}`), "PATCH");
      await page.getByTestId("webhook-submit").click();

      await expect(page.getByTestId("webhook-form-error")).toHaveText(app.t("settings.webhooks.errors.unconfirmed"));
      await screenshot(page, testInfo, "webhook-edit-unconfirmed");
    } finally {
      await colleague.write("delete", `/v1/webhook-endpoints/${id}`);
    }
  });
});

test("a job action whose answer is lost is unconfirmed, never failed, and offline it sends nothing", async ({
  app,
  page,
}, testInfo) => {
  test.setTimeout(120_000);
  await withColleague(app, async (colleague) => {
    const unit = await colleague.createUnit(unique("Actions"));
    const member = (role: "recruiter" | "hiring_manager") =>
      colleague.createUser(`actions-${role}`, "member", [{ business_unit_id: unit, role }]);
    const recruiter = await member("recruiter");
    const manager = await member("hiring_manager");
    const jobs = `v1/business-units/${unit}/jobs`;
    const { id } = await colleague.write<Schema["JobBody"]>("post", `/${jobs}`, {
      title: unique("Lost action"),
      contract_type: "clt",
      location_city: "Campinas",
      location_subdivision_code: "BR-SP",
      description: "Build reliable software for the recruiting team.",
      requirements_json: { criteria: [{ name: "Software development", weight: 100 }] },
    } satisfies Schema["CreateJob"]);
    const url = apiUrl(app, `${jobs}/${id}`);
    const origin = app.monitor.appOrigin;
    const status = page.getByTestId("job-status");
    const error = page.getByTestId("job-workflow-error");
    const unconfirmed = app.t("jobs.workflow.unconfirmed");
    const resubmit = () => colleague.write("post", `/${jobs}/${id}/submit`);
    await signInAs(page, origin, recruiter);
    app.signedIn();
    await app.open(`/jobs/${id}`);

    const submits = sentBodies(page, `${url}/submit`, "POST");
    await actOffline(page, () => page.getByTestId("job-submit").click(), error, app.t("errors.notSent"));
    await expect(page.getByTestId("job-submit")).toBeEnabled();
    expect(submits).toHaveLength(0);

    app.monitor.expectErrorResponse({ url: `${url}/submit`, status: 503 });
    await page.route(
      `${url}/submit`,
      (route) =>
        route.fulfill({
          status: 503,
          contentType: "application/problem+json",
          json: { type: "urn:talvoro:problem:service-unavailable", title: "Service unavailable", status: 503 },
        }),
      { times: 1 },
    );
    await page.getByTestId("job-submit").click();
    await expect(error).toHaveText(app.t("jobs.workflow.failed"));

    await loseNextAnswer(app, `${url}/submit`);
    await page.getByTestId("job-submit").click();
    await expect(error).toHaveText(unconfirmed);
    await expect(status).toHaveText(app.t("jobs.statuses.pending_approval"));
    await screenshot(page, testInfo, "job-submit-unconfirmed");

    await signInAs(page, origin, manager);
    await app.open(`/jobs/${id}`);
    const dialog = page.getByTestId("job-reject-dialog");
    const comment = page.getByTestId("job-reject-comment");
    const reject = async () => {
      await page.getByTestId("job-reject").click();
      await comment.fill("Describe the team.");
      await loseNextAnswer(app, `${url}/reject`);
      await page.getByTestId("job-reject-confirm").click();
    };
    await reject();
    await expect(dialog).toBeHidden();
    await expect(error).toHaveText(unconfirmed);
    await expect(status).toHaveText(app.t("jobs.statuses.draft"));

    await resubmit();
    await app.open(`/jobs/${id}`);
    app.monitor.expectFailedRequest(url);
    const dropReads = (route: Route) => route.abort();
    await page.route(url, dropReads);
    await reject();
    await expect(dialog.getByRole("alert")).toHaveText(unconfirmed);
    await expect(comment).toHaveValue("Describe the team.");
    await screenshot(page, testInfo, "job-reject-unconfirmed");
    await page.unroute(url, dropReads);

    await resubmit();
    await app.open(`/jobs/${id}`);
    await loseNextAnswer(app, `${url}/approve`);
    await page.getByTestId("job-approve").click();
    await expect(error).toHaveText(unconfirmed);
    await expect(status).toHaveText(app.t("jobs.statuses.open"));

    await signInAs(page, origin, recruiter);
    await app.open(`/jobs/${id}`);
    await loseNextAnswer(app, `${url}/unpublish`);
    await page.getByTestId("job-unpublish").click();
    await expect(error).toHaveText(unconfirmed);
    await expect(status).toHaveText(app.t("jobs.statuses.draft"));

    // Another action was never sent: the lost answer of the unpublish says nothing about it.
    await actOffline(page, () => page.getByTestId("job-submit").click(), error, app.t("errors.notSent"));
  });
});
