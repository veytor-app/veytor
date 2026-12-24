import type { Page } from "@playwright/test";

import { STORAGE_KEYS } from "../src/lib/preferences";
import { AppDriver, expect, test } from "./support/app-test";
import { animationsFinished, findContrastFailures, PageMonitor } from "./support/audits";
import { openJob } from "./support/pipeline-job";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";

test("an offer needs the approver's decision on the revision they read", async ({
  account,
  app,
  browser,
  page,
}, testInfo) => {
  test.setTimeout(180_000);
  const origin = app.monitor.appOrigin;
  const owner = await OwnerApi.signIn(origin, account);
  const context = await browser.newContext({
    baseURL: origin,
    colorScheme: app.theme,
    recordVideo: { dir: testInfo.outputPath("approver-video") },
  });
  try {
    await context.addInitScript(({ key, locale }) => localStorage.setItem(key, locale), {
      key: STORAGE_KEYS.locale,
      locale: app.locale,
    });
    const unit = await owner.createUnit(`Offers ${randomUUID().slice(0, 8)}`);
    const recruiter = await owner.createUser("offer-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const otherUnit = await owner.createUnit(`Offers elsewhere ${randomUUID().slice(0, 8)}`);
    const manager = await owner.createUser("offer-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
      { business_unit_id: otherUnit, role: "interviewer" },
    ]);
    const candidate = `Offer Candidate ${randomUUID().slice(0, 8)}`;
    const candidateId = await owner.createCandidate(unit, {
      fullName: candidate,
      email: `offer-${randomUUID()}@example.com`,
      locale: app.locale,
    });
    const job = await openJob(app, unit, recruiter, manager);
    const added = await page.request.post(
      new URL(`v1/business-units/${unit}/jobs/${job.id}/applications`, app.monitor.apiBase).toString(),
      { headers: { Origin: origin }, data: { candidate_id: candidateId } },
    );
    expect(added.status(), "add the application").toBe(201);
    const { id: application }: { id: string } = await added.json();

    const approverPage = await context.newPage();
    const approver = new AppDriver(approverPage, app.locale, app.theme, new PageMonitor(approverPage, origin), account);
    await signInAs(approverPage, origin, manager);
    approver.signedIn();

    async function captureLayouts(surface: Page, name: string) {
      const original = surface.viewportSize();
      await surface.evaluate(() => document.fonts.ready.then(() => undefined));
      for (const width of [1440, 1024, 768, 390]) {
        await surface.setViewportSize({ width, height: 1000 });
        await animationsFinished(surface);
        await surface.screenshot({ path: testInfo.outputPath(`${name}-${width}.png`) });
      }
      if (original) await surface.setViewportSize(original);
    }

    const status = (surface: Page) => surface.getByTestId("offer-status");

    // The open drawer covers the locale switcher that `open` uses, so it is opened after the board.
    async function openDrawer() {
      await app.open(job.path);
      await page.goto(`${job.path}?application=${application}`);
    }

    async function openFromMyApprovals() {
      await approver.open("/offers?view=approvals");
      const row = approverPage.getByTestId("offers-row").filter({ hasText: candidate });
      await expect(row).toBeVisible();
      await captureLayouts(approverPage, "my-approvals");
      await row.getByRole("button", { name: candidate }).click();
      await expect(approverPage.getByTestId("offer-recipient")).toBeVisible();
    }

    await test.step("a recruiter creates, edits and submits an offer", async () => {
      await openDrawer();
      await page.getByTestId("offer-create").click();
      await expect(status(page)).toHaveAttribute("data-status", "draft");
      const members = new URL(`v1/business-units/${unit}/members`, app.monitor.apiBase).toString();
      let release = () => {};
      const held = new Promise<void>((resolve) => {
        release = resolve;
      });
      let failing = true;
      await page.route(members, async (route) => {
        if (!failing) return route.fallback();
        await held;
        // A 404 is not retried by the query client, so the error shows at once.
        await route.fulfill({ status: 404 });
      });
      app.monitor.expectErrorResponse({ url: members, status: 404 });
      await page.getByTestId("offer-edit").click();
      await expect(page.getByTestId("offer-approvers-loading")).toBeVisible();
      release();
      await expect(page.getByTestId("offer-approvers-error")).toContainText(app.t("offers.editor.approversError"));
      failing = false;
      await page.getByTestId("offer-approvers-error-retry").click();
      await expect(page.getByTestId(`offer-approver-${manager.id}`)).toBeVisible();
      await page.unroute(members);
      await page.getByTestId("field-offer-start_date").fill("2099-03-01");
      await page.getByTestId("field-offer-currency").click();
      await page.getByTestId("offer-currency-option-BRL").click();
      await page.getByTestId("field-offer-salary_period").click();
      await page.getByTestId("offer-salary_period-option-month").click();
      await page.getByTestId("field-offer-base_salary_cents").fill("12.000");
      await page.getByTestId("offer-editor-save").click();
      await expect(page.getByTestId("field-offer-base_salary_cents-error")).toHaveText(
        app.t("offers.editor.amount.too_many_decimals"),
      );
      await page.getByTestId("field-offer-base_salary_cents").fill("12000,50");
      await page.getByTestId(`offer-approver-${manager.id}`).click();
      await expect(page.getByTestId("offer-preview")).toContainText(candidate);
      await captureLayouts(page, "editor");
      await page.getByTestId("offer-editor-save").click();
      await expect(page.getByTestId("offer-editor")).toHaveCount(0);
      const salary = new Intl.NumberFormat(app.locale, { style: "currency", currency: "BRL" }).format(12000.5);
      await expect(page.getByTestId("offer-term-base-salary")).toContainText(salary);

      // A term added to an untouched default letter reaches the letter, so the offer can be submitted.
      await page.getByTestId("offer-edit").click();
      await page.getByTestId("field-offer-sign_on_bonus_cents").fill("500");
      await page.getByTestId("offer-editor-save").click();
      await expect(page.getByTestId("offer-editor")).toHaveCount(0);
      // A letter that lost its terms is refused with each missing one named.
      await page.getByTestId("offer-edit").click();
      const letter = page.getByTestId("field-offer-letter_body");
      const complete = await letter.inputValue();
      await letter.fill("Hello {candidate_name}");
      await page.getByTestId("offer-editor-save").click();
      await expect(page.getByTestId("offer-editor")).toHaveCount(0);
      const offer = await page.getByTestId("offer-summary").getAttribute("data-offer");
      app.monitor.expectErrorResponse({
        url: new URL(`v1/business-units/${unit}/offers/${offer}/submit`, app.monitor.apiBase).toString(),
        status: 422,
      });
      await page.getByTestId("offer-submit").click();
      const terms = [
        ["base_salary_cents", "{base_salary}"],
        ["start_date", "{start_date}"],
        ["sign_on_bonus_cents", "{sign_on_bonus}"],
      ] as const;
      await expect(page.getByTestId("offer-not-ready-item")).toHaveText(
        terms.map(([field, placeholder]) =>
          app
            .t("offers.errors.termMissing")
            .replace("{{term}}", app.t(`offers.fields.${field}`))
            .replace("{{placeholder}}", placeholder),
        ),
      );
      await captureLayouts(page, "not-ready");
      await page.getByTestId("offer-edit").click();
      await letter.fill(complete);
      await page.getByTestId("offer-editor-save").click();
      await expect(page.getByTestId("offer-editor")).toHaveCount(0);

      await page.getByTestId("offer-submit").click();
      await expect(status(page)).toHaveAttribute("data-status", "pending_approver");
      await expect(page.getByTestId("offer-approve")).toHaveCount(0);
      await expect(page.getByTestId("offer-send")).toHaveCount(0);
      await animationsFinished(page);
      expect(await findContrastFailures(page, '[data-testid="offer-section"]')).toEqual([]);
      await captureLayouts(page, "pending");
    });

    await test.step("an approver opens My approvals while another unit is active", async () => {
      // The stored choice needs a page of the app's origin first.
      await approver.open("/");
      await approverPage.evaluate(({ key, value }) => localStorage.setItem(key, value), {
        key: `${STORAGE_KEYS.activeBusinessUnit}.${manager.id}`,
        value: otherUnit,
      });
      await approver.open("/offers");
      await expect(approverPage.getByTestId("nav-offers")).toBeVisible();
      await expect(approverPage.getByTestId("offers-view-approvals")).toHaveAttribute("aria-pressed", "true");
      await expect(approverPage.getByTestId("offers-view-all")).toHaveCount(0);
      await expect(approverPage.getByTestId("offers-status-filters")).toHaveCount(0);
      await expect(approverPage.getByTestId("offers-row").filter({ hasText: candidate })).toBeVisible();
      await captureLayouts(approverPage, "my-approvals-other-unit");
    });

    await test.step("a rejection with a comment returns the offer to draft", async () => {
      await openFromMyApprovals();
      await captureLayouts(approverPage, "approval");
      await approverPage.getByTestId("offer-reject").click();
      await expect(approverPage.getByTestId("offer-confirm-submit")).toBeDisabled();
      await approverPage.getByTestId("offer-reject-comment").fill("The base salary needs another look.");
      await approverPage.getByTestId("offer-confirm-submit").click();
      await expect(status(approverPage)).toHaveAttribute("data-status", "draft");
    });

    await test.step("the hiring manager approves the new submission", async () => {
      await openDrawer();
      await expect(status(page)).toHaveAttribute("data-status", "draft");
      await page.getByTestId("offer-submit").click();
      await expect(status(page)).toHaveAttribute("data-status", "pending_approver");
      await openFromMyApprovals();

      // The contact changes after the approver loaded the page.
      await owner.changeCandidateEmail(unit, candidateId, `offer-${randomUUID()}@example.com`);
      const offer = await approverPage.getByTestId("offer-summary").getAttribute("data-offer");
      approver.monitor.expectErrorResponse({
        url: new URL(`v1/business-units/${unit}/offers/${offer}/approve`, app.monitor.apiBase).toString(),
        status: 409,
      });
      await approverPage.getByTestId("offer-approve").click();
      await expect(approverPage.getByTestId("offer-action-error")).toContainText(
        app.t("offers.errors.recipientChanged"),
      );
      await expect(approverPage.getByTestId("offer-recipient-changed")).toHaveText(app.t("offers.recipient.changed"));
      await expect(approverPage.getByTestId("offer-approve")).toHaveCount(0);

      await openDrawer();
      await page.getByTestId("offer-recall").click();
      await page.getByTestId("offer-confirm-submit").click();
      await expect(status(page)).toHaveAttribute("data-status", "draft");
      await page.getByTestId("offer-submit").click();
      await expect(status(page)).toHaveAttribute("data-status", "pending_approver");
      await openFromMyApprovals();
      await approverPage.getByTestId("offer-approve").click();
      await expect(status(approverPage)).toHaveAttribute("data-status", "approved");
      await animationsFinished(approverPage);
      expect(await findContrastFailures(approverPage, '[data-testid="offer-section"]')).toEqual([]);
    });

    await test.step("a stale editor names the current status, and an ineligible approver can be removed", async () => {
      await openDrawer();
      await page.getByTestId("offer-reopen").click();
      await page.getByTestId("offer-confirm-submit").click();
      await expect(status(page)).toHaveAttribute("data-status", "draft");
      const offer = await page.getByTestId("offer-summary").getAttribute("data-offer");
      const url = (path: string) =>
        new URL(`v1/business-units/${unit}/offers/${offer}${path}`, app.monitor.apiBase).toString();

      await page.getByTestId("offer-edit").click();
      await page.getByTestId("field-offer-additional_terms").fill("Laptop provided.");
      const submitted = await page.request.post(url("/submit"), { headers: { Origin: origin } });
      expect(submitted.status()).toBe(200);
      app.monitor.expectErrorResponse({ url: url(""), status: 409 });
      await page.getByTestId("offer-editor-save").click();
      await expect(page.getByTestId("offer-editor-error")).toContainText(app.t("offers.statuses.pending_approver"));
      await page.getByTestId("offer-editor-cancel").click();

      const recalled = await page.request.post(url("/recall"), { headers: { Origin: origin } });
      expect(recalled.status()).toBe(200);
      await owner.deactivateUser(manager.id);
      await openDrawer();
      await page.getByTestId("offer-edit").click();
      await expect(page.getByTestId("offer-approver-ineligible")).toBeVisible();
      await page.getByTestId("offer-approver-ineligible").scrollIntoViewIfNeeded();
      await captureLayouts(page, "ineligible-approver");
      await page.getByTestId(`offer-approver-${manager.id}`).click();
      await page.getByTestId("offer-editor-save").click();
      await expect(page.getByTestId("offer-editor")).toHaveCount(0);
      await expect(page.getByTestId("offer-approvers")).toHaveCount(0);

      // Leave an approved offer for the list below, decided by a replacement approver.
      const backup = await owner.createUser("offer-backup", "member", [
        { business_unit_id: unit, role: "hiring_manager" },
      ]);
      const patched = await page.request.patch(url(""), {
        headers: { Origin: origin },
        data: { approver_user_ids: [backup.id] },
      });
      expect(patched.status()).toBe(200);
      await openDrawer();
      await page.getByTestId("offer-submit").click();
      await expect(status(page)).toHaveAttribute("data-status", "pending_approver");
      await signInAs(approverPage, origin, backup);
      await openFromMyApprovals();
      await approverPage.getByTestId("offer-approve").click();
      await expect(status(approverPage)).toHaveAttribute("data-status", "approved");
    });

    await test.step("the offers list filters by status and a stale page shows the current one", async () => {
      await app.open("/offers?status=approved");
      await expect(page.getByTestId("offers-row").filter({ hasText: candidate })).toBeVisible();
      await captureLayouts(page, "offers");
      await page.getByTestId("offers-status-draft").click();
      await expect(page.getByTestId("offers-empty")).toBeVisible();
      await openDrawer();
      await expect(page.getByTestId("offer-reopen")).toBeVisible();
      const offer = await page.getByTestId("offer-summary").getAttribute("data-offer");
      const withdraw = new URL(`v1/business-units/${unit}/offers/${offer}/withdraw`, app.monitor.apiBase).toString();
      const reopen = new URL(`v1/business-units/${unit}/offers/${offer}/reopen`, app.monitor.apiBase).toString();
      const withdrawn = await page.request.post(withdraw, { headers: { Origin: origin } });
      expect(withdrawn.status()).toBe(200);
      app.monitor.expectErrorResponse({ url: reopen, status: 409 });
      await page.getByTestId("offer-reopen").click();
      await page.getByTestId("offer-confirm-submit").click();
      await expect(status(page)).toHaveAttribute("data-status", "withdrawn");
      await expect(page.getByTestId("offer-action-error")).toContainText(app.t("offers.statuses.withdrawn"));
    });
  } finally {
    await context.close();
    await owner.dispose();
  }
});
