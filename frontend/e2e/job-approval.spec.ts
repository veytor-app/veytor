import type { Page } from "@playwright/test";

import type { ComplianceFinding, Job } from "../src/lib/jobs/api";
import type { Approval } from "../src/lib/jobs/workflow";
import { STORAGE_KEYS } from "../src/lib/preferences";
import type { Me } from "../src/lib/session";
import { expect, test } from "./support/app-test";
import { animationsFinished, expectLocalizedStrings, findContrastFailures } from "./support/audits";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";

async function choose(page: Page, field: string, option: string) {
  await page.getByTestId(field).click();
  await page.getByTestId(option).click();
}

test("a compliant Colorado job goes live only after approval and disappears when filled", async ({
  account,
  app,
  browser,
  page,
  request,
}, testInfo) => {
  test.setTimeout(180_000);
  const origin = app.monitor.appOrigin;
  const owner = await OwnerApi.signIn(origin, account);
  const visitor = await browser.newContext({
    baseURL: origin,
    colorScheme: app.theme,
    recordVideo: { dir: testInfo.outputPath("visitor-video") },
  });
  try {
    await visitor.addInitScript(({ key, locale }) => localStorage.setItem(key, locale), {
      key: STORAGE_KEYS.locale,
      locale: app.locale,
    });
    const publicPage = await visitor.newPage();
    const unitId = await owner.createUnit(`Colorado ${randomUUID().slice(0, 8)}`, { countryCode: "US" });
    const recruiter = await owner.createUser("co-recruiter", "member", [
      { business_unit_id: unitId, role: "recruiter" },
    ]);
    const manager = await owner.createUser("co-manager", "member", [
      { business_unit_id: unitId, role: "hiring_manager" },
    ]);
    const admin = await owner.createUser("co-admin", "admin");
    const title = `Support Engineer ${randomUUID().slice(0, 8)}`;
    const description =
      "Support companies younger than 10 years. <strong>Plain text</strong>\r\r- Diagnose issues\r- Improve documentation";
    await signInAs(page, origin, recruiter);
    app.signedIn();
    await app.open("/jobs");
    await page.getByTestId("job-create").click();
    await page.getByTestId("field-job-create-title").fill(title);
    await page.getByTestId("job-create-submit").click();
    await expect(page.getByTestId("job-editor")).toBeVisible();
    const jobPath = new URL(page.url()).pathname;
    const jobUrl = new URL(`v1/business-units/${unitId}${jobPath}`, app.monitor.apiBase).toString();
    const careers = `/careers/${account.organizationSlug}`;
    const publicJob = `${careers}${jobPath}`;
    const revisedPay = new Intl.NumberFormat(app.locale, { style: "currency", currency: "USD" }).formatRange(
      80000,
      105000,
    );
    const revisedPayLabel = app.t("jobs.salaryPerPeriod.year", { amount: revisedPay });

    async function saveDescriptionThroughApi(value: string) {
      const response = await page.request.patch(jobUrl, { headers: { Origin: origin }, data: { description: value } });
      expect(response.status()).toBe(200);
      expect((await response.json()).description).toBe(value);
      await app.open(jobPath);
    }

    async function selectUnit() {
      const response = await page.request.get(new URL("v1/me", app.monitor.apiBase).toString());
      expect(response.status()).toBe(200);
      const me: Me = await response.json();
      expect(me.permissions.business_units[unitId]).toEqual(expect.arrayContaining(["jobs.manage", "jobs.approve"]));
      await page.evaluate(({ key, value }) => localStorage.setItem(key, value), {
        key: `${STORAGE_KEYS.activeBusinessUnit}.${me.user?.id}`,
        value: unitId,
      });
    }

    async function captureLayouts(surface: Page, name: string, fullPage = true) {
      const original = surface.viewportSize();
      await surface.evaluate(() => document.fonts.ready.then(() => undefined));
      for (const width of [1440, 1024, 768, 390]) {
        await surface.setViewportSize({ width, height: 1000 });
        await surface.evaluate(() => window.scrollTo(0, 0));
        await surface.screenshot({ path: testInfo.outputPath(`${name}-${width}.png`), fullPage });
      }
      if (original) await surface.setViewportSize(original);
    }

    await test.step("the legal guardrail identifies and selects blocked text", async () => {
      await choose(page, "field-job-language", "job-language-option-en-US");
      await choose(page, "field-job-contract-type", "job-contract-type-option-full_time");
      await choose(page, "field-job-subdivision", "job-subdivision-option-US-CO");
      await page.getByTestId("field-job-city").fill("Denver");
      const text = page.getByTestId("field-job-description");
      const blocks = page.getByTestId("job-findings-block");
      const submit = page.getByTestId("job-submit");
      await text.fill("Support our customers.\nHelp our team.\nmen only.");
      await page.getByTestId("job-save").click();
      await expect(page.getByTestId("job-save-status")).toBeVisible();
      await expect(blocks.getByRole("listitem")).toHaveCount(2);
      await expect(blocks).toContainText(app.t("jobs.workflow.rules.us.pay.range_required"));
      await expect(blocks.getByRole("button", { name: /men only/ })).toBeVisible();
      await expect(submit).toBeDisabled();

      await saveDescriptionThroughApi("Support our customers.\r\nHelp our team.\rmen only.");
      await captureLayouts(page, "editor");
      await blocks.getByRole("button", { name: /men only/ }).click();
      await expect(text).toBeFocused();
      expect(
        await text.evaluate((field: HTMLTextAreaElement) =>
          field.value.slice(field.selectionStart, field.selectionEnd),
        ),
      ).toBe("men only");

      await text.fill(description.replaceAll("\r", "\n"));
      await page.getByTestId("field-job-salary-min").fill("80000");
      await page.getByTestId("field-job-salary-max").fill("100000");
      await choose(page, "field-job-salary-period", "job-salary-period-option-year");
      await page.getByTestId("job-save").click();
      await expect(page.getByTestId("job-save-status")).toBeVisible();
      await expect(blocks).toHaveCount(0);
      await expect(submit).toBeEnabled();
      await saveDescriptionThroughApi(description);
      const submitUrl = new URL(`v1/business-units/${unitId}${jobPath}/submit`, app.monitor.apiBase).toString();
      app.monitor.expectErrorResponse({ url: submitUrl, status: 422 });
      await submit.click();
      await expect(page.getByTestId("job-not-ready")).toContainText(app.t("errors.fields.job.criteria_required"));
      await page.getByTestId("job-criterion-add").click();
      await page.getByTestId("field-job-criterion-0-name").fill("Customer support");
      await page.getByTestId("field-job-criterion-0-weight").fill("100");
      await page.getByTestId("job-save").click();
      await expect(submit).toBeEnabled();
      await submit.click();
    });

    const expectUnlisted = async (role: string) => {
      await publicPage.goto(careers);
      await expect(
        publicPage.getByTestId("careers-list").or(publicPage.getByTestId("careers-not-found")),
      ).toBeVisible();
      await expect(publicPage.getByRole("link", { name: role, exact: true })).toHaveCount(0);
    };

    // A job that was public and has closed answers 410 with the server's page, in the job's language.
    const expectClosed = async (role: string, path: string) => {
      await expectUnlisted(role);
      const response = await publicPage.goto(path);
      expect(response?.status()).toBe(410);
      await expect(publicPage.getByRole("heading", { name: "Job closed" })).toBeVisible();
      await expect(publicPage.getByText(role)).toHaveCount(0);
    };

    const expectUnavailable = async () => {
      await expectUnlisted(title);
      await publicPage.goto(publicJob);
      await expect(publicPage.getByTestId("careers-not-found")).toHaveText(app.t("jobs.careers.notFoundTitle"));
      await expect(publicPage.getByTestId("app-sidebar")).toHaveCount(0);
    };

    await test.step("a pending job stays private until another user approves it", async () => {
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.pending_approval"));
      await expect(page.getByTestId("job-withdraw")).toBeVisible();
      await expect(page.getByTestId("job-approve")).toHaveCount(0);
      await expectUnavailable();
      await signInAs(page, origin, manager);
      await app.open(jobPath);
      await expect(page.getByTestId("job-withdraw")).toHaveCount(0);
      await expect(page.getByTestId("job-approval-headcount")).toHaveText("1");
      await expect(page.getByTestId("job-findings-warn")).toContainText("younger than 10");
      await expect(page.getByTestId("job-findings-warn")).toContainText(app.t("jobs.workflow.rules.generic.age.range"));
      await captureLayouts(page, "approval");
      const approveUrl = `${jobUrl}/approve`;
      const missingRule = { pointer: "/description", code: "compliance.new_description_rule" };
      const refreshedRule: ComplianceFinding = {
        code: "compliance.generic.sex.preference",
        rule_id: "generic.sex.preference",
        pointer: "/title",
        severity: "block",
        category: "sex_or_gender",
        legal_reference: "Updated rules citation",
      };
      await expect(page.getByTestId("job-findings-block")).toHaveCount(0);
      await page.route(
        jobUrl,
        async (route) => {
          const response = await route.fetch();
          const job: Job = await response.json();
          job.compliance.blocking = true;
          job.compliance.findings.push(refreshedRule);
          await route.fulfill({ response, json: job });
        },
        { times: 1 },
      );
      app.monitor.expectErrorResponse({ url: approveUrl, status: 422 });
      await page.route(
        approveUrl,
        (route) =>
          route.fulfill({
            status: 422,
            contentType: "application/problem+json",
            json: {
              type: "urn:talvoro:problem:job-not-ready",
              title: "Job not ready",
              status: 422,
              errors: [missingRule, refreshedRule].map(({ pointer, code }) => ({
                pointer,
                code,
                message: "The text breaks a legal guardrail rule.",
              })),
            },
          }),
        { times: 1 },
      );
      const refresh = page.waitForResponse(
        (response) => response.url() === jobUrl && response.request().method() === "GET" && response.ok(),
      );
      await page.getByTestId("job-approve").click();
      await expect(page.getByTestId("job-not-ready")).toBeVisible();
      await refresh;
      await expect(page.getByTestId("job-findings-block")).toContainText(refreshedRule.legal_reference);
      const source = page.getByTestId("job-not-ready").getByRole("button", {
        name: app.t("jobs.editor.fields.description"),
      });
      await expect(source).toBeVisible();
      await source.click();
      await expect(page.getByTestId("job-details-description-text")).toBeFocused();

      const rejection = "Clarify which customers the team supports.";
      const rejectButton = page.getByTestId("job-reject");
      const reject = page.getByTestId("job-reject-confirm");
      const comment = page.getByTestId("job-reject-comment");
      const rejectDialog = page.getByTestId("job-reject-dialog");
      const rejectUrl = `${jobUrl}/reject`;

      await rejectButton.click();
      await expect(reject).toBeDisabled();
      await expect(rejectDialog.getByRole("alert")).toHaveCount(0);
      await comment.fill("Clarify\twhich customers the team supports.");
      app.monitor.expectErrorResponse({ url: rejectUrl, status: 422 });
      await reject.click();
      await expect(comment).toHaveAttribute("aria-invalid", "true");
      await expect(rejectDialog.getByRole("alert")).toBeVisible();
      await page.getByTestId("job-reject-cancel").click();
      await expect(rejectDialog).toBeHidden();
      await expect(page.getByTestId("job-workflow-error")).toHaveCount(0);
      await rejectButton.click();
      await expect(comment).toHaveValue("");
      await expect(comment).toHaveAttribute("aria-invalid", "false");
      await expect(rejectDialog.getByRole("alert")).toHaveCount(0);

      const initialJob = await page.request.get(jobUrl);
      expect(initialJob.status()).toBe(200);
      const initialApproval: string = (await initialJob.json()).pending_approval.id;
      const headers = { Origin: origin };
      const recruiterSession = await request.post(new URL("/v1/auth/sessions", origin).href, {
        headers,
        data: { organization_slug: account.organizationSlug, email: recruiter.email, password: recruiter.password },
      });
      expect(recruiterSession.status()).toBe(200);
      const withdrawn = await request.post(`${jobUrl}/withdraw`, { headers, data: { approval_id: initialApproval } });
      expect(withdrawn.status()).toBe(200);
      const changedPay = await request.patch(jobUrl, { headers, data: { salary_max_cents: 10500000 } });
      expect(changedPay.status()).toBe(200);
      const resubmitted = await request.post(`${jobUrl}/submit`, { headers });
      expect(resubmitted.status()).toBe(200);
      const replacementApproval: string = (await resubmitted.json()).pending_approval.id;
      expect(replacementApproval).not.toBe(initialApproval);

      await comment.fill(rejection);
      app.monitor.expectErrorResponse({ url: rejectUrl, status: 409 });
      const rejectionResponse = page.waitForResponse(
        (response) => response.url() === rejectUrl && response.request().method() === "POST",
      );
      await reject.click();
      const staleRejection = await rejectionResponse;
      expect(staleRejection.status()).toBe(409);
      expect(staleRejection.request().postDataJSON().approval_id).toBe(initialApproval);
      await expect(rejectDialog).toBeHidden();
      await expect(page.getByTestId("job-workflow-error")).toHaveText(app.t("jobs.workflow.conflict"));
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.pending_approval"));
      await expect(page.getByTestId("job-approval-pay")).toHaveText(revisedPayLabel);
      await captureLayouts(page, "approval-conflict", false);

      await rejectButton.click();
      await expect(comment).toHaveValue("");
      await expect(rejectDialog.getByRole("alert")).toHaveCount(0);
      await comment.fill(rejection);
      const dialog = '[data-testid="job-reject-dialog"]';
      await animationsFinished(page);
      expect(await findContrastFailures(page, dialog)).toEqual([]);
      await reject.hover();
      await animationsFinished(page);
      expect(await findContrastFailures(page, dialog)).toEqual([]);
      await captureLayouts(page, "reject-dialog", false);
      const freshRejectionResponse = page.waitForResponse(
        (response) => response.url() === rejectUrl && response.request().method() === "POST",
      );
      await reject.click();
      const freshRejection = await freshRejectionResponse;
      expect(freshRejection.status()).toBe(200);
      expect(freshRejection.request().postDataJSON().approval_id).toBe(replacementApproval);
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.draft"));
      await expect(page.getByTestId("job-approval-history")).toContainText(rejection);
      const rejected = page.getByTestId("job-approval-history-0");
      await expect(rejected).toContainText(app.t("jobs.workflow.submittedBy", { name: recruiter.displayName }));
      await expect(rejected).toContainText(app.t("jobs.workflow.decidedBy.rejected", { name: manager.displayName }));

      await signInAs(page, origin, recruiter);
      await app.open(jobPath);
      await page.getByTestId("job-submit").click();
      const withdraw = page.getByTestId("job-withdraw");
      await expect(withdraw).toBeVisible();
      const initial = await page.request.get(jobUrl);
      expect(initial.status()).toBe(200);
      const oldApproval: string = (await initial.json()).pending_approval.id;
      const withdrawUrl = `${jobUrl}/withdraw`;
      const withdraws: string[] = [];
      page.on("request", (request) => {
        if (request.url() === withdrawUrl && request.method() === "POST") {
          withdraws.push(request.postDataJSON().approval_id);
        }
      });
      let newApproval: string | undefined;
      await page.route(
        withdrawUrl,
        async (route) => {
          const headers = { Origin: origin };
          const withdrawn = await page.request.post(withdrawUrl, { headers, data: { approval_id: oldApproval } });
          expect(withdrawn.status()).toBe(200);
          const resubmitted = await page.request.post(`${jobUrl}/submit`, { headers });
          expect(resubmitted.status()).toBe(200);
          newApproval = (await resubmitted.json()).pending_approval.id;
          expect(newApproval).toEqual(expect.any(String));
          expect(newApproval).not.toBe(oldApproval);
          await route.continue();
        },
        { times: 1 },
      );
      app.monitor.expectErrorResponse({ url: withdrawUrl, status: 409 });
      await withdraw.click();
      await expect(page.getByTestId("job-workflow-error")).toHaveText(app.t("jobs.workflow.conflict"));
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.pending_approval"));
      await expect(page.getByTestId("job-approval-history")).toContainText(app.t("jobs.workflow.decisions.withdrawn"));
      expect(withdraws).toEqual([oldApproval]);

      await withdraw.click();
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.draft"));
      expect(withdraws).toEqual([oldApproval, newApproval]);
      await signInAs(page, origin, admin);
      await selectUnit();
      await app.open(jobPath);
      await page.getByTestId("job-submit").click();
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.pending_approval"));
      await expect(page.getByTestId("job-withdraw")).toBeVisible();
      await expect(page.getByTestId("job-approve")).toHaveCount(0);
      await expect(page.getByTestId("job-reject")).toHaveCount(0);

      await signInAs(page, origin, manager);
      await app.open(jobPath);
      await page.getByTestId("job-approve").click();
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.open"));
      await expect(page.getByTestId("job-approval-history")).toContainText(app.t("jobs.workflow.decisions.approved"));
      await expect(page.getByTestId("job-approval-history-0")).toContainText(
        app.t("jobs.workflow.decidedBy.approved", { name: manager.displayName }),
      );
    });

    await test.step("the history says when a principal is an API key or has no name", async () => {
      const approvalsUrl = `${jobUrl}/approvals`;
      await page.route(
        approvalsUrl,
        async (route) => {
          const response = await route.fetch();
          const list: { items: Approval[] } = await response.json();
          const [latest, previous] = list.items;
          if (!latest?.decided_by || !previous) throw new Error("expected two approvals");
          latest.submitted_by.kind = "api_key";
          latest.submitted_by_name = "Hiring integration";
          latest.decided_by_name = null;
          previous.submitted_by.kind = "api_key";
          previous.submitted_by_name = null;
          await route.fulfill({ response, json: list });
        },
        { times: 1 },
      );
      await app.open(jobPath);
      const latest = page.getByTestId("job-approval-history-0");
      await expect(latest).toContainText(
        app.t("jobs.workflow.submittedBy", {
          name: app.t("jobs.workflow.apiKeyName", { name: "Hiring integration" }),
        }),
      );
      await expect(latest).toContainText(
        app.t("jobs.workflow.decidedBy.approved", { name: app.t("jobs.workflow.unknownUser") }),
      );
      await expect(page.getByTestId("job-approval-history-1")).toContainText(
        app.t("jobs.workflow.submittedBy", { name: app.t("jobs.workflow.unknownApiKey") }),
      );
      // Only the principal's name is user content: the app copy around it stays translatable.
      await expect(latest.locator("[data-user-content]").filter({ hasText: "Hiring integration" })).toHaveText(
        "Hiring integration",
      );
      await captureLayouts(page, "approval-history");
    });

    await test.step("the public list and detail show pay and plain text", async () => {
      await publicPage.goto(careers);
      await expect(publicPage.locator("html")).toHaveAttribute("lang", app.locale);
      const listEntry = publicPage
        .getByRole("listitem")
        .filter({ has: publicPage.getByRole("link", { name: title, exact: true }) });
      await expect(listEntry.getByTestId("careers-job-pay")).toHaveText(revisedPayLabel);
      await captureLayouts(publicPage, "careers-list");
      const detailUrl = new URL(`v1/public/organizations/${account.organizationSlug}${jobPath}`, app.monitor.apiBase);
      const detailResponse = publicPage.waitForResponse(
        (response) => response.url() === detailUrl.href && response.request().method() === "GET" && response.ok(),
        { timeout: 10_000 },
      );
      await publicPage.getByRole("link", { name: title }).click();
      const detail = await detailResponse;
      expect((await detail.json()).description).toBe(description);
      await expect(publicPage).toHaveURL(new URL(publicJob, origin).toString());
      await expect(publicPage.getByTestId("careers-job-pay")).toHaveText(revisedPayLabel);
      await expect(publicPage.getByTestId("careers-contract-type")).toHaveText(
        app.t("jobs.contractTypes.us.full_time"),
      );
      const content = publicPage.getByTestId("careers-description");
      await expect(content).toHaveAttribute("lang", "en-US");
      await expect(content.getByRole("listitem")).toHaveCount(2);
      await expect(content.locator("p")).toContainText("<strong>Plain text</strong>");
      await expect(content.locator("strong")).toHaveCount(0);
      await expectLocalizedStrings(publicPage, app.locale);
      expect(await findContrastFailures(publicPage)).toEqual([]);
      await captureLayouts(publicPage, "careers-detail");
    });

    await test.step("filling the final opening removes the listing", async () => {
      await signInAs(page, origin, recruiter);
      await app.open(jobPath);
      await expect(page.getByTestId("job-public-link")).toHaveAttribute("href", publicJob);
      await page.getByTestId("job-opening-fill-0").click();
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.filled"));
      await expectClosed(title, publicJob);
      await page.getByTestId("job-opening-reopen-0").click();
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.open"));
      await publicPage.reload();
      await expect(publicPage.getByRole("heading", { name: title })).toBeVisible();
      await page.getByTestId("job-opening-cancel-0").click();
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.closed"));
      await expect(page.getByTestId("job-opening-reopen-0")).toHaveCount(0);
      await expectClosed(title, publicJob);
    });

    await test.step("unpublishing and closing hide roles and an owner can approve their own submission", async () => {
      await app.signIn();
      await selectUnit();
      await app.open("/jobs");
      await page.getByTestId("job-create").click();
      await page.getByTestId("field-job-create-title").fill(`${title} Lead`);
      await page.getByTestId("job-create-submit").click();
      await expect(page.getByTestId("job-editor")).toBeVisible();
      const ownerJobPath = new URL(page.url()).pathname;
      const ownerJobUrl = new URL(`v1/business-units/${unitId}${ownerJobPath}`, app.monitor.apiBase).toString();
      const ownerTitle = `${title} Lead`;
      const ownerPublicJob = `${careers}${ownerJobPath}`;
      const response = await page.request.patch(ownerJobUrl, {
        headers: { Origin: origin },
        data: {
          language: "en-US",
          description,
          contract_type: "full_time",
          location_subdivision_code: "US-CO",
          salary_min_cents: 8000000,
          salary_max_cents: 10000000,
          salary_period: "year",
          requirements_json: {
            criteria: [{ id: randomUUID(), name: "Customer support", weight: 100, must_have: false }],
          },
        },
      });
      expect(response.status()).toBe(200);
      await app.open(ownerJobPath);

      for (const action of ["unpublish", "close"] as const) {
        await page.getByTestId("job-submit").click();
        // The second iteration's history already holds the first self-approval, so wait for this
        // iteration's own answer and the open status before opening the careers pages.
        const approval = page.waitForResponse(
          (response) => response.url() === `${ownerJobUrl}/approve` && response.request().method() === "POST",
        );
        await page.getByTestId("job-approve").click();
        expect((await approval).status()).toBe(200);
        await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.open"));
        await expect(page.getByTestId("job-approval-history")).toContainText(app.t("jobs.workflow.selfApproved"));
        await publicPage.goto(careers);
        await expect(publicPage.getByRole("link", { name: ownerTitle, exact: true })).toHaveAttribute(
          "href",
          ownerPublicJob,
        );
        await publicPage.goto(ownerPublicJob);
        await expect(publicPage.getByRole("heading", { name: ownerTitle })).toBeVisible();
        await page.getByTestId(`job-${action}`).click();
        await expect(page.getByTestId("job-status")).toHaveText(
          app.t(action === "close" ? "jobs.statuses.closed" : "jobs.statuses.draft"),
        );
        if (action === "close") {
          await expectClosed(ownerTitle, ownerPublicJob);
        } else {
          await expectUnlisted(ownerTitle);
          await publicPage.goto(ownerPublicJob);
          await expect(publicPage.getByTestId("careers-not-found")).toHaveText(app.t("jobs.careers.notFoundTitle"));
        }
      }
    });
  } finally {
    await visitor.close();
    await owner.dispose();
  }
});
