import type { BrowserContext, Page } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { STORAGE_KEYS } from "../src/lib/preferences";
import { AppDriver, expect, test } from "./support/app-test";
import { animationsFinished, findContrastFailures, PageMonitor } from "./support/audits";
import { emailedOfferLink, linkToken, messageCount } from "./support/mailpit";
import { openJob } from "./support/pipeline-job";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";

type Schema = components["schemas"];

type Staff = Awaited<ReturnType<OwnerApi["createUser"]>>;

/** An application of the candidate with an offer the manager approved, made through the API. */
async function approveThroughApi(
  page: Page,
  setup: {
    origin: string;
    api: (path: string) => string;
    job: string;
    recruiter: Staff;
    manager: Staff;
    held: Set<string>;
  },
  candidate: string,
) {
  const { origin, api, job, recruiter, manager, held } = setup;
  const headers = { Origin: origin };
  const added = await page.request.post(api(`/jobs/${job}/applications`), {
    headers,
    data: { candidate_id: candidate },
  });
  expect(added.status(), "add the application").toBe(201);
  const { id: application }: { id: string } = await added.json();
  const { openings }: Schema["JobBody"] = await (await page.request.get(api(`/jobs/${job}`))).json();
  // Each live offer holds one opening.
  const opening = openings.find((item) => item.status === "open" && !held.has(item.id));
  expect(opening, "a free opening").toBeTruthy();
  held.add(opening?.id ?? "");
  const created = await page.request.post(api(`/applications/${application}/offers`), {
    headers,
    data: { job_opening_id: opening?.id },
  });
  expect(created.status(), "create the offer").toBe(201);
  const { id }: Schema["Offer"] = await created.json();
  const patched = await page.request.patch(api(`/offers/${id}`), {
    headers,
    data: {
      start_date: "2099-03-01",
      currency: "BRL",
      salary_period: "month",
      base_salary_cents: 1200000,
      approver_user_ids: [manager.id],
    },
  });
  expect(patched.status(), "complete the offer").toBe(200);
  const submitted = await page.request.post(api(`/offers/${id}/submit`), { headers });
  expect(submitted.status(), "submit the offer").toBe(200);
  await signInAs(page, origin, manager);
  const read: Schema["Offer"] = (await (await page.request.get(api(`/applications/${application}/offers`))).json())
    .items[0];
  const approved = await page.request.post(api(`/offers/${id}/approve`), {
    headers,
    data: { revision: read.revision, recipient_tag: read.recipient.tag },
  });
  expect(approved.status(), "approve the offer").toBe(200);
  await signInAs(page, origin, recruiter);
  return { application, id };
}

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
      const create = new URL(
        `v1/business-units/${unit}/applications/${application}/offers`,
        app.monitor.apiBase,
      ).toString();
      await page.route(create, async (route) => {
        if (route.request().method() !== "POST") return route.fallback();
        // The offer is stored and its response never arrives.
        expect((await route.fetch()).status()).toBe(201);
        await route.abort("connectionreset");
      });
      app.monitor.expectFailedRequest(create);
      await page.getByTestId("offer-create").click();
      // The read shows the stored offer in place of the form, and the failure stays beside it.
      const createError = page.getByTestId("offer-create-error");
      await expect(status(page)).toHaveAttribute("data-status", "draft");
      await expect(createError).toHaveText(app.t("offers.errors.outcomeUnknown"));
      await expect(page.getByTestId("offer-create")).toHaveCount(0);
      await page.screenshot({ path: testInfo.outputPath("create-answer-lost.png") });
      await page.unroute(create);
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
        app.t("offers.editor.amount.format"),
      );
      await page.getByTestId("field-offer-base_salary_cents").fill("12000.005");
      await page.getByTestId("offer-editor-save").click();
      await expect(page.getByTestId("field-offer-base_salary_cents-error")).toHaveText(
        app.t("offers.editor.amount.too_many_decimals"),
      );
      await page.getByTestId("field-offer-base_salary_cents").fill("12000,50");
      await page.getByTestId(`offer-approver-${manager.id}`).click();
      await expect(page.getByTestId("offer-preview")).toContainText(candidate);
      await captureLayouts(page, "editor");
      await expect(createError).toBeVisible();
      await page.getByTestId("offer-editor-save").click();
      await expect(page.getByTestId("offer-editor")).toHaveCount(0);
      await expect(createError).toHaveCount(0);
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

      const submit = new URL(`v1/business-units/${unit}/offers/${offer}/submit`, app.monitor.apiBase).toString();
      await page.route(submit, async (route) => {
        // The submit is stored and its response never arrives.
        expect((await route.fetch()).status()).toBe(200);
        await route.abort("connectionreset");
      });
      app.monitor.expectFailedRequest(submit);
      await page.getByTestId("offer-submit").click();
      await expect(page.getByTestId("offer-action-error")).toHaveText(app.t("offers.errors.outcomeUnknown"));
      await expect(status(page)).toHaveAttribute("data-status", "pending_approver");
      await page.screenshot({ path: testInfo.outputPath("submit-answer-lost.png") });
      await page.unroute(submit);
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
      await expect(approverPage.getByTestId("offers-page")).toContainText(app.t("offers.page.mineDescription"));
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

      // The contact changes after the approver loaded the page. A live refresh would show that
      // before the click, so the approver's read of the offers is held until the server refused it.
      let release = () => {};
      const held = new Promise<void>((resolve) => {
        release = resolve;
      });
      await approverPage.route(
        new URL(`v1/business-units/${unit}/applications/${application}/offers`, app.monitor.apiBase).toString(),
        async (route) => {
          await held;
          await route.fallback();
        },
      );
      await owner.changeCandidateEmail(unit, candidateId, `offer-${randomUUID()}@example.com`);
      const offer = await approverPage.getByTestId("offer-summary").getAttribute("data-offer");
      approver.monitor.expectErrorResponse({
        url: new URL(`v1/business-units/${unit}/offers/${offer}/approve`, app.monitor.apiBase).toString(),
        status: 409,
      });
      const refused = approverPage.waitForResponse((response) => response.url().endsWith(`/offers/${offer}/approve`));
      await approverPage.getByTestId("offer-approve").click();
      expect((await refused).status()).toBe(409);
      release();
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

test("staff send, resend and share an approved offer from the drawer", async ({ account, app, page }, testInfo) => {
  test.setTimeout(180_000);
  const origin = app.monitor.appOrigin;
  const headers = { Origin: origin };
  const owner = await OwnerApi.signIn(origin, account);
  try {
    const unit = await owner.createUnit(`Offer sending ${randomUUID().slice(0, 8)}`);
    const recruiter = await owner.createUser("offer-sender", "member", [{ business_unit_id: unit, role: "recruiter" }]);
    const manager = await owner.createUser("offer-signer", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const email = `offer-${randomUUID()}@example.com`;
    const withEmail = await owner.createCandidate(unit, {
      fullName: `Mailed Candidate ${randomUUID().slice(0, 8)}`,
      email,
      locale: app.locale,
    });
    const withoutEmail = await owner.createCandidate(unit, {
      fullName: `Phone Candidate ${randomUUID().slice(0, 8)}`,
      phone: `+55119${String(Math.floor(Math.random() * 1e8)).padStart(8, "0")}`,
      locale: app.locale,
    });
    const job = await openJob(app, unit, recruiter, manager, [{}, {}]);
    const api = (path: string) => new URL(`v1/business-units/${unit}${path}`, app.monitor.apiBase).toString();

    const held = new Set<string>();
    const approvedOffer = (candidate: string) =>
      approveThroughApi(page, { origin, api, job: job.id, recruiter, manager, held }, candidate);

    const status = page.getByTestId("offer-status");
    const delivery = page.getByTestId("offer-delivery-link");
    async function openDrawer(application: string) {
      await app.open(job.path);
      await page.goto(`${job.path}?application=${application}`);
      await expect(page.getByTestId("offer-summary")).toBeVisible();
    }
    async function confirmAction(name: "send" | "resend" | "share") {
      await page.getByTestId(`offer-${name}`).click();
      await page.getByTestId("offer-confirm-submit").click();
    }
    async function captureLayouts(name: string) {
      const original = page.viewportSize();
      await page.evaluate(() => document.fonts.ready.then(() => undefined));
      for (const width of [1440, 1024, 768, 390]) {
        await page.setViewportSize({ width, height: 1000 });
        await animationsFinished(page);
        await page.screenshot({ path: testInfo.outputPath(`${name}-${width}.png`) });
      }
      if (original) await page.setViewportSize(original);
    }

    const mailed = await approvedOffer(withEmail);
    const shared = await approvedOffer(withoutEmail);

    await test.step("a send started offline fails at once and never goes out later", async () => {
      await openDrawer(mailed.application);
      await page.context().setOffline(true);
      await confirmAction("send");
      // A paused action would leave the confirmation open and send on reconnect.
      await expect(page.getByTestId("offer-confirm")).toHaveCount(0);
      await expect(page.getByTestId("offer-action-error")).toHaveText(app.t("offers.errors.generic"));
      await page.context().setOffline(false);
      await openDrawer(mailed.application);
      await expect(status).toHaveAttribute("data-status", "approved");
    });

    await test.step("an approved offer is sent and its link reaches the candidate's mailbox", async () => {
      await openDrawer(mailed.application);
      await expect(page.getByTestId("offer-share")).toHaveCount(0);
      await confirmAction("send");
      await expect(status).toHaveAttribute("data-status", "sent_to_candidate");
      await expect(page.getByTestId("offer-send")).toHaveCount(0);
      await expect(delivery).toHaveAttribute("data-delivery", "email");
      // The privacy notice of the new candidate is the first message.
      const first = await emailedOfferLink(email, 2);
      await confirmAction("resend");
      await expect(page.getByTestId("offer-confirm")).toHaveCount(0);
      const second = await emailedOfferLink(email, 3);
      expect(linkToken(second)).not.toBe(linkToken(first));
      await openDrawer(mailed.application);
      await expect(delivery).toHaveText(app.t("offers.delivery.email.sent"));
      await delivery.scrollIntoViewIfNeeded();
      await captureLayouts("sent");
    });

    await test.step("a stale page shows the current status, and the candidate has no email", async () => {
      await openDrawer(shared.application);
      await expect(page.getByTestId("offer-send")).toBeVisible();
      const sent = await page.request.post(api(`/offers/${shared.id}/send`), { headers, data: {} });
      expect(sent.status(), "send from elsewhere").toBe(200);
      app.monitor.expectErrorResponse({ url: api(`/offers/${shared.id}/send`), status: 409 });
      await page.getByTestId("offer-send").click();
      await expect(page.getByTestId("offer-confirm")).toContainText(app.t("offers.confirm.send.descriptionNoEmail"));
      await page.getByTestId("offer-confirm-submit").click();
      await expect(page.getByTestId("offer-action-error")).toContainText(app.t("offers.statuses.sent_to_candidate"));
      await expect(delivery).toHaveText(app.t("offers.delivery.noEmail"));
      await delivery.scrollIntoViewIfNeeded();
      await captureLayouts("no-email");
      await page.getByTestId("offer-resend").click();
      await expect(page.getByTestId("offer-confirm")).toContainText(app.t("offers.confirm.resend.descriptionNoEmail"));
      await captureLayouts("resend-no-email");
      await page.getByTestId("offer-confirm-cancel").click();
    });

    await test.step("a shared link is shown once, copied, and opens the offer", async () => {
      await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
      const request = page.waitForRequest(api(`/offers/${shared.id}/share`));
      await confirmAction("share");
      expect((await request).postDataJSON()).toEqual({});
      const url = page.getByTestId("offer-share-url");
      await expect(url).toHaveValue(/\/offer\/open#token=/);
      const link = await url.inputValue();
      await expect(page.getByTestId("offer-share-dialog")).toContainText(app.t("offers.share.description"));
      await page.getByTestId("offer-share-copy").click();
      await expect(page.getByTestId("offer-share-copy-status")).toHaveText(app.t("offers.share.copied"));
      expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(link);
      await animationsFinished(page);
      expect(await findContrastFailures(page, '[data-testid="offer-share-dialog"]')).toEqual([]);
      await captureLayouts("share-dialog");
      const read = await page.request.get(new URL("v1/offers/current", app.monitor.apiBase).toString(), {
        headers: { Authorization: `Offer ${linkToken(new URL(link))}` },
      });
      expect(read.status(), "the shared link reads the offer").toBe(200);
      await page.getByTestId("offer-share-close").click();
      await expect(url).toHaveCount(0);
      await expect(page.getByTestId("offer-share")).toBeFocused();
      await expect(delivery).toHaveText(app.t("offers.delivery.shared"));
      await animationsFinished(page);
      expect(await findContrastFailures(page, '[data-testid="offer-section"]')).toEqual([]);
    });

    // No user can be refused a changed contact, only an API key: a fixture.
    await test.step("a refused changed contact is translated", async () => {
      await openDrawer(mailed.application);
      const resend = api(`/offers/${mailed.id}/resend`);
      await page.route(resend, (route) =>
        route.fulfill({
          status: 403,
          contentType: "application/problem+json",
          json: { type: "urn:talvoro:problem:recipient-change-needs-user", title: "Forbidden", status: 403 },
        }),
      );
      app.monitor.expectErrorResponse({ url: resend, status: 403 });
      await confirmAction("resend");
      await expect(page.getByTestId("offer-action-error")).toHaveText(app.t("offers.errors.recipientChangeNeedsUser"));
    });

    await test.step("a sent offer shows its deadline, and reads as expired once it passes", async () => {
      const read: { items: Schema["Offer"][] } = await (
        await page.request.get(api(`/applications/${mailed.application}/offers`))
      ).json();
      const expiresAt = Date.parse(read.items[0]?.expires_at ?? "");
      // The page's clock starts a minute before the deadline, so it passes while the page is open.
      await page.clock.install({ time: expiresAt - 60_000 });
      const deadline = page.getByTestId("offer-deadline");
      const row = page.locator(`[data-testid="offers-row"][data-offer="${mailed.id}"]`);

      await openDrawer(mailed.application);
      await expect(deadline).toHaveAttribute("data-expired", "false");
      await expect(deadline).toContainText(app.t("offers.deadline.answerBy"));
      await page.clock.fastForward(120_000);
      await expect(deadline).toHaveAttribute("data-expired", "true");
      await expect(deadline).toContainText(app.t("offers.deadline.expired"));
      await expect(status).toHaveAttribute("data-status", "sent_to_candidate");
      await captureLayouts("expired");

      await app.open("/offers");
      await expect(row.getByTestId("offer-deadline")).toHaveAttribute("data-expired", "true");
      await expect(row.getByTestId("offers-row-status")).toHaveAttribute("data-status", "sent_to_candidate");

      const withdrawn = await page.request.post(api(`/offers/${mailed.id}/withdraw`), { headers });
      expect(withdrawn.status(), "withdraw the offer").toBe(200);
      await app.open("/offers");
      await expect(row.getByTestId("offers-row-status")).toHaveAttribute("data-status", "withdrawn");
      await expect(row.getByTestId("offer-deadline")).toHaveCount(0);
    });
  } finally {
    await owner.dispose();
  }
});

test("from the approval gate to the signed copy, with and without an emailed receipt", async ({
  account,
  app,
  browser,
  page,
}, testInfo) => {
  test.setTimeout(300_000);
  const origin = app.monitor.appOrigin;
  const headers = { Origin: origin };
  const owner = await OwnerApi.signIn(origin, account);
  const contexts: BrowserContext[] = [];

  /** A browser of its own, with no session: the approver's, or a candidate's. */
  async function otherBrowser(name: string) {
    const context = await browser.newContext({
      baseURL: origin,
      colorScheme: app.theme,
      locale: "en-US",
      timezoneId: "UTC",
      recordVideo: { dir: testInfo.outputPath(`${name}-video`) },
    });
    contexts.push(context);
    await context.addInitScript(({ key, locale }) => localStorage.setItem(key, locale), {
      key: STORAGE_KEYS.locale,
      locale: app.locale,
    });
    const surface = await context.newPage();
    return new AppDriver(surface, app.locale, app.theme, new PageMonitor(surface, origin), account);
  }

  async function expectClean(driver: AppDriver) {
    await driver.monitor.idle();
    expect(driver.monitor.consoleErrors).toEqual([]);
    expect(driver.monitor.pageErrors).toEqual([]);
    driver.monitor.expectNoErrorResponses();
  }

  async function sign(surface: Page) {
    await surface.getByTestId("offer-signature").fill("Alex Example");
    await surface.getByTestId("offer-agree").click();
  }

  async function expectSignedCopy(surface: Page) {
    await expect(surface.getByTestId("offer-accepted")).toBeVisible();
    await expect(surface.getByTestId("offer-signed-by")).toHaveText("Alex Example");
    await expect(surface.getByTestId("offer-answered-at")).toContainText("UTC");
    await expect(surface.getByTestId("offer-letter")).toContainText("Pipeline test role");
    await expect(surface.getByTestId("offer-base-salary")).toContainText(
      new Intl.NumberFormat(app.locale, { style: "currency", currency: "BRL" }).format(12000),
    );
    await expect(surface.getByTestId("offer-answer")).toHaveCount(0);
  }

  /** The candidate opens `link` in a browser of their own and signs. */
  async function signFrom(link: string, name: string) {
    const candidate = await otherBrowser(name);
    await candidate.page.goto(link);
    await sign(candidate.page);
    await candidate.page.getByTestId("offer-accept").click();
    await expectSignedCopy(candidate.page);
    return candidate;
  }

  try {
    const unit = await owner.createUnit(`Offer signing ${randomUUID().slice(0, 8)}`);
    const recruiter = await owner.createUser("offer-closer", "member", [{ business_unit_id: unit, role: "recruiter" }]);
    const manager = await owner.createUser("offer-gate", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const api = (path: string) => new URL(`v1/business-units/${unit}${path}`, app.monitor.apiBase).toString();
    const newCandidate = async (label: string) => {
      const email = `offer-${label}-${randomUUID()}@example.com`;
      const fullName = `Signing ${label} ${randomUUID().slice(0, 8)}`;
      const id = await owner.createCandidate(unit, { fullName, email, locale: app.locale });
      return { id, email, fullName };
    };
    const main = await newCandidate("main");
    // The candidate page is written in the job's language. One opening, so the accept fills the job.
    const job = await openJob(app, unit, recruiter, manager, undefined, app.locale);
    const added = await page.request.post(api(`/jobs/${job.id}/applications`), {
      headers,
      data: { candidate_id: main.id },
    });
    expect(added.status(), "add the application").toBe(201);
    const { id: application }: { id: string } = await added.json();

    const status = page.getByTestId("offer-status");
    const delivery = page.getByTestId("offer-delivery-link");
    const receipt = page.getByTestId("offer-delivery-receipt");
    async function openDrawer(path: string, id: string) {
      await app.open(path);
      await page.goto(`${path}?application=${id}`);
      await expect(page.getByTestId("pipeline-application-stage")).toBeVisible();
    }
    async function confirmAction(name: "send" | "share") {
      await page.getByTestId(`offer-${name}`).click();
      await page.getByTestId("offer-confirm-submit").click();
    }
    async function shareLink() {
      await confirmAction("share");
      const url = page.getByTestId("offer-share-url");
      await expect(url).toHaveValue(/\/offer\/open#token=/);
      const link = await url.inputValue();
      await page.getByTestId("offer-share-close").click();
      return link;
    }

    let offer = "";
    await test.step("a submitted offer cannot be sent before its approval", async () => {
      await openDrawer(job.path, application);
      await page.getByTestId("offer-create").click();
      await page.getByTestId("offer-edit").click();
      await page.getByTestId("field-offer-start_date").fill("2099-03-01");
      await page.getByTestId("field-offer-currency").click();
      await page.getByTestId("offer-currency-option-BRL").click();
      await page.getByTestId("field-offer-salary_period").click();
      await page.getByTestId("offer-salary_period-option-month").click();
      await page.getByTestId("field-offer-base_salary_cents").fill("12000");
      await page.getByTestId(`offer-approver-${manager.id}`).click();
      await page.getByTestId("offer-editor-save").click();
      await expect(page.getByTestId("offer-editor")).toHaveCount(0);
      await page.getByTestId("offer-submit").click();
      await expect(status).toHaveAttribute("data-status", "pending_approver");
      await expect(page.getByTestId("offer-send")).toHaveCount(0);
      offer = (await page.getByTestId("offer-summary").getAttribute("data-offer")) ?? "";
      const forced = await page.request.post(api(`/offers/${offer}/send`), { headers, data: {} });
      expect(forced.status(), "a forced send").toBe(409);
      expect(((await forced.json()) as Schema["ProblemDetails"]).type).toBe("urn:talvoro:problem:offer-state-conflict");
    });

    await test.step("the hiring manager approves from My approvals and the recruiter sends", async () => {
      const approver = await otherBrowser("approver");
      await signInAs(approver.page, origin, manager);
      approver.signedIn();
      await approver.open("/offers?view=approvals");
      const row = approver.page.getByTestId("offers-row").filter({ hasText: main.fullName });
      await row.getByRole("button", { name: main.fullName }).click();
      await approver.page.getByTestId("offer-approve").click();
      await expect(approver.page.getByTestId("offer-status")).toHaveAttribute("data-status", "approved");
      await expectClean(approver);

      await openDrawer(job.path, application);
      await confirmAction("send");
      await expect(status).toHaveAttribute("data-status", "sent_to_candidate");
    });

    // The first message to a new candidate is the privacy notice, then the offer, then the receipt.
    await test.step("the candidate signs from the email, over a double click and a lost answer", async () => {
      const link = await emailedOfferLink(main.email, 2);
      const candidate = await otherBrowser("candidate");
      const accept = new URL("v1/offers/current/accept", app.monitor.apiBase).toString();
      const bodies: string[] = [];
      await candidate.page.route(accept, async (route) => {
        bodies.push(route.request().postData() ?? "");
        if (bodies.length > 1) return route.continue();
        // The answer is stored and its response never arrives.
        expect((await route.fetch()).status()).toBe(200);
        await route.abort("connectionreset");
      });
      candidate.monitor.expectFailedRequest(accept);
      await candidate.page.goto(link.toString());
      await sign(candidate.page);
      await candidate.page.getByTestId("offer-accept").dblclick();
      await expectSignedCopy(candidate.page);
      await expect(candidate.page.getByTestId("offer-answer-error")).toHaveCount(0);
      await expect(candidate.page.getByTestId("offer-no-receipt")).toHaveCount(0);
      expect(bodies).toHaveLength(2);
      expect(bodies[1]).toBe(bodies[0]);
      await candidate.page.screenshot({ path: testInfo.outputPath("signed.png"), fullPage: true });
      await expectClean(candidate);
    });

    await test.step("the application is hired, and the opening and the job are filled", async () => {
      await openDrawer(job.path, application);
      await expect(status).toHaveAttribute("data-status", "accepted");
      await expect(page.getByTestId("offer-term-signed-by")).toContainText("Alex Example");
      await expect(page.getByTestId("offer-term-answered-at")).toContainText("UTC");
      await page.getByTestId("offer-answer-record").scrollIntoViewIfNeeded();
      await page.screenshot({ path: testInfo.outputPath("answer-in-drawer.png") });
      await expect(page.getByTestId("pipeline-application-stage")).toHaveText(
        app.t("pipeline.currentStage").replace("{{stage}}", app.t("pipeline.stages.hired")),
      );
      await app.open(`/jobs/${job.id}`);
      await expect(page.getByTestId("job-status")).toHaveAttribute("data-status", "filled");
      await expect(page.getByTestId("job-opening-status-0")).toHaveText(app.t("jobs.workflow.openingStatuses.filled"));
    });

    await test.step("the emailed receipt opens the signed copy, read only", async () => {
      const link = await emailedOfferLink(main.email, 3);
      const reader = await otherBrowser("receipt");
      await reader.page.goto(link.toString());
      await expectSignedCopy(reader.page);
      await reader.page.screenshot({ path: testInfo.outputPath("receipt-copy.png"), fullPage: true });
      await expectClean(reader);
    });

    const others = await openJob(app, unit, recruiter, manager, [{}, {}, {}, {}, {}], app.locale);
    const held = new Set<string>();
    const approved = (candidate: string) =>
      approveThroughApi(page, { origin, api, job: others.id, recruiter, manager, held }, candidate);

    /** Sends an offer, signs from its email, and returns the receipt's link. */
    async function receiptFor(label: string) {
      const person = await newCandidate(label);
      const made = await approved(person.id);
      const sent = await page.request.post(api(`/offers/${made.id}/send`), { headers, data: {} });
      expect(sent.status(), "send the offer").toBe(200);
      await signFrom((await emailedOfferLink(person.email, 2)).toString(), label);
      return { ...person, receiptLink: await emailedOfferLink(person.email, 3) };
    }

    /** The receipt's link shows the invalid-link state, and nothing that was signed. */
    async function expectRefused(link: URL, name: string) {
      const reader = await otherBrowser(name);
      reader.monitor.expectErrorResponse({
        url: new URL("v1/offers/current", app.monitor.apiBase).toString(),
        status: 400,
      });
      await reader.page.goto(link.toString());
      await expect(reader.page.getByTestId("offer-invalid")).toBeVisible();
      await expect(reader.page.getByTestId("offer-document")).toHaveCount(0);
      await expect(reader.page.getByText("Alex Example")).toHaveCount(0);
      await expectClean(reader);
    }

    await test.step("a corrected contact ends the receipt link", async () => {
      const corrected = await receiptFor("corrected");
      await owner.changeCandidateEmail(unit, corrected.id, `offer-${randomUUID()}@example.com`);
      await expectRefused(corrected.receiptLink, "after-correction");
    });

    await test.step("an erasure ends the receipt link", async () => {
      const erased = await receiptFor("erased");
      await owner.eraseCandidate(unit, erased.id);
      await expectRefused(erased.receiptLink, "after-erasure");
    });

    await test.step("a shared link with a mailbox on file sends no receipt", async () => {
      const person = await newCandidate("shared");
      const made = await approved(person.id);
      await openDrawer(others.path, made.application);
      await confirmAction("send");
      await emailedOfferLink(person.email, 2);
      const candidate = await signFrom(await shareLink(), "shared-candidate");
      await expect(candidate.page.getByTestId("offer-no-receipt")).toBeVisible();
      await openDrawer(others.path, made.application);
      await expect(receipt).toHaveText(app.t("offers.delivery.receipt.sharedRecord"));
      // The privacy notice and the offer: no receipt followed them.
      expect(await messageCount(person.email)).toBe(2);
    });

    await test.step("a declined offer shows its reason and note in the drawer", async () => {
      const person = await newCandidate("declined");
      const made = await approved(person.id);
      const sent = await page.request.post(api(`/offers/${made.id}/send`), { headers, data: {} });
      expect(sent.status(), "send the offer").toBe(200);
      const candidate = await otherBrowser("declining");
      await candidate.page.goto((await emailedOfferLink(person.email, 2)).toString());
      await candidate.page.getByTestId("offer-decline-toggle").click();
      await candidate.page.getByTestId("offer-decline-reason").click();
      await candidate.page.getByTestId("offer-reason-start_date").click();
      await candidate.page.getByTestId("offer-decline-note").fill("The start date is too early.");
      await candidate.page.getByTestId("offer-decline-confirm").click();
      await expect(candidate.page.getByTestId("offer-declined")).toBeVisible();
      await expectClean(candidate);
      await openDrawer(others.path, made.application);
      await expect(page.getByTestId("offer-term-decline-reason")).toContainText(app.t("offerPage.reasons.start_date"));
      await expect(page.getByTestId("offer-answer-note")).toHaveText("The start date is too early.");
      await expect(page.getByTestId("offer-term-signed-by")).toHaveCount(0);
    });

    await test.step("a candidate with only a phone signs through the shared link", async () => {
      const id = await owner.createCandidate(unit, {
        fullName: `Signing phone ${randomUUID().slice(0, 8)}`,
        phone: `+55119${String(Math.floor(Math.random() * 1e8)).padStart(8, "0")}`,
        locale: app.locale,
      });
      const made = await approved(id);
      await openDrawer(others.path, made.application);
      await confirmAction("send");
      await expect(delivery).toHaveText(app.t("offers.delivery.noEmail"));
      const candidate = await signFrom(await shareLink(), "phone-candidate");
      await expect(candidate.page.getByTestId("offer-no-receipt")).toHaveText(app.t("offerPage.accepted.noReceipt"));
      await openDrawer(others.path, made.application);
      await expect(receipt).toHaveText(app.t("offers.delivery.receipt.noEmail"));
      await receipt.scrollIntoViewIfNeeded();
      await page.screenshot({ path: testInfo.outputPath("receipt-not-sent.png") });
    });
  } finally {
    for (const context of contexts) await context.close();
    await owner.dispose();
  }
});
