import type { Candidate } from "../src/lib/candidates";
import { expect, test } from "./support/app-test";
import { animationsFinished, expectLocalizedStrings, findContrastFailures } from "./support/audits";
import { actOffline } from "./support/offline";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";

test("staff create candidates without email, resolve key conflicts, and record an overdue privacy notice", async ({
  app,
  page,
  account,
}, testInfo) => {
  test.setTimeout(120_000);
  const suffix = randomUUID().slice(0, 8);
  const phone = "+12025550123";
  const linkedin = `https://www.linkedin.com/in/candidate-${suffix}`;
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  const unitId = await owner.createUnit(`Identity Candidates ${suffix}`);
  const recruiter = await owner.createUser("identity-recruiter", "member", [
    { business_unit_id: unitId, role: "recruiter" },
  ]);
  await owner.dispose();
  await signInAs(page, app.monitor.appOrigin, recruiter);
  app.signedIn();

  const createPath = `/v1/business-units/${unitId}/candidates`;
  const createUrl = new URL(createPath.slice(1), app.monitor.apiBase).toString();
  const submit = page.getByTestId("candidate-create-submit");
  const openCreate = async (name: string) => {
    await app.open("/candidates");
    await page.getByTestId("candidate-create").click();
    await page.getByTestId("field-candidate-full-name").fill(name);
  };
  const createdId = async () => {
    await expect(page.getByTestId("page-candidate")).toHaveAttribute("data-candidate-id", /^[0-9a-f-]{36}$/);
    return await page.getByTestId("page-candidate").getAttribute("data-candidate-id");
  };

  const capture = async (name: string, target: string) => {
    const desktop = page.viewportSize();
    await animationsFinished(page);
    await expectLocalizedStrings(page, app.locale);
    for (const width of [1440, 1024, 768, 390]) {
      await page.setViewportSize({ width, height: 900 });
      await expect(page.getByTestId(target)).toBeVisible();
      const noPageOverflow = await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth);
      expect(noPageOverflow, `${name} fits ${width}px`).toBe(true);
      expect(await findContrastFailures(page), `${name} contrast at ${width}px`).toEqual([]);
      await page.screenshot({ path: testInfo.outputPath(`${name}-${width}.png`), fullPage: true });
    }
    if (desktop) await page.setViewportSize(desktop);
  };

  await openCreate("Phone Candidate");
  await capture("add-candidate", "candidate-create-dialog");
  const writes: string[] = [];
  page.on("request", (request) => {
    if (request.url() === createUrl && request.method() === "POST") writes.push(request.url());
  });
  await submit.click();
  await expect(page.getByTestId("candidate-create-error")).toHaveText(
    app.t("errors.fields.candidate.identity_required"),
  );
  expect(writes).toHaveLength(0);
  await page.getByTestId("field-candidate-phone").fill("202-555-0123");
  await page.getByTestId("field-candidate-phone-country").fill("US");
  // Started offline, nothing is sent. A lost answer then stays unconfirmed through an offline try.
  const createError = page.getByTestId("candidate-create-error");
  const add = () => submit.click();
  await actOffline(page, add, createError, app.t("errors.notSent"));
  app.monitor.expectFailedRequest(createUrl);
  await page.route(createUrl, (route) => route.abort("connectionclosed"), { times: 1 });
  await add();
  await expect(createError).toHaveText(app.t("candidates.create.unconfirmed"));
  await actOffline(page, add, createError, app.t("candidates.create.unconfirmed"));
  await submit.click();
  const phoneId = await createdId();
  await expect(page.getByTestId("candidate-phone")).toHaveText(phone);
  await expect(page.getByTestId("candidate-email")).toHaveCount(0);
  await expect(page.getByTestId("candidate-notice-reason")).toHaveText(
    app.t("candidates.notice.reasons.channel_unavailable"),
  );

  await openCreate("Duplicate Candidate");
  await page.getByTestId("field-candidate-phone").fill(phone);
  app.monitor.expectErrorResponse({ url: createUrl, status: 409 });
  await submit.click();
  const conflict = page.getByTestId("candidate-conflict-phone");
  await expect(page.getByTestId("field-candidate-phone-error")).toHaveText(app.t("candidates.create.conflicts.phone"));
  await expect(conflict).toHaveAttribute("href", `/candidates/${phoneId}`);
  await expect(page.getByTestId("candidate-conflict-email")).toHaveCount(0);

  await openCreate("LinkedIn Candidate");
  await page.getByTestId("field-candidate-linkedin-url").fill(linkedin);
  await submit.click();
  const linkedInId = await createdId();
  await expect(page.getByTestId("candidate-linkedin_url")).toHaveText(linkedin);
  await expect(page.getByTestId("candidate-notice-reason")).toHaveText(app.t("candidates.notice.reasons.no_address"));
  await expect(page.getByTestId("candidate-no-consent-channel")).toBeVisible();
  await expect(page.getByTestId("candidate-notice-due")).toBeVisible();

  // The API reports both visible collisions with their respective holders.
  await openCreate("Multiple Key Conflicts");
  await page.getByTestId("field-candidate-phone").fill(phone);
  await page.getByTestId("field-candidate-linkedin-url").fill(linkedin);
  app.monitor.expectErrorResponse({ url: createUrl, status: 409 });
  await submit.click();
  await expect(page.getByTestId("candidate-conflict-phone")).toHaveAttribute("href", `/candidates/${phoneId}`);
  await expect(page.getByTestId("candidate-conflict-linkedin_url")).toHaveAttribute(
    "href",
    `/candidates/${linkedInId}`,
  );
  await expect(page.getByTestId("field-candidate-phone-error")).toHaveText(app.t("candidates.create.conflicts.phone"));
  await expect(page.getByTestId("field-candidate-linkedin-url-error")).toHaveText(
    app.t("candidates.create.conflicts.linkedin_url"),
  );
  await expect(page.getByTestId("candidate-conflict-email")).toHaveCount(0);
  await expect(page.getByTestId("candidate-conflict-tax_id")).toHaveCount(0);
  await page.getByTestId("candidate-create-cancel").click();

  // Serve a past-due notice from a candidate created 30 days before its original legal deadline.
  // Record delivery against the real API; subsequent reads retain the recorded result.
  const dueAt = "2025-01-31T12:00:00Z";
  const overdueNotice = (candidate: Candidate): Candidate => {
    if (candidate.id !== linkedInId || candidate.privacy_notice?.status !== "undelivered") return candidate;
    return {
      ...candidate,
      created_at: "2025-01-01T12:00:00Z",
      privacy_notice: { ...candidate.privacy_notice, due_at: dueAt, overdue: true },
    };
  };
  await page.route(
    (url) => url.pathname === createPath || url.pathname === `${createPath}/${linkedInId}`,
    async (route) => {
      if (route.request().method() !== "GET") return route.continue();
      const response = await route.fetch();
      if (!response.ok()) return route.fulfill({ response });
      const data = await response.json();
      await route.fulfill({
        response,
        json: "items" in data ? { ...data, items: data.items.map(overdueNotice) } : overdueNotice(data),
      });
    },
  );
  const formattedDue = await page.evaluate(
    ({ locale, dueAt }) => new Intl.DateTimeFormat(locale, { dateStyle: "medium" }).format(new Date(dueAt)),
    { locale: app.locale, dueAt },
  );
  const rowNotice = page.getByTestId(`candidate-row-${linkedInId}`).getByTestId("candidate-row-notice-overdue");
  await app.open("/candidates");
  await expect(rowNotice).toContainText(app.t("candidates.notice.overdue"));
  await expect(rowNotice).toHaveClass(/\btext-destructive\b/);
  await expect(rowNotice.locator("time")).toHaveAttribute("datetime", dueAt);
  await expect(rowNotice.locator("time")).toHaveText(formattedDue);
  await capture("overdue-notice-list", "candidate-row-notice-overdue");
  await page.getByTestId(`candidate-row-${linkedInId}`).getByTestId("candidate-row-link").click();
  const detailDue = page.getByTestId("candidate-notice-due");
  await expect(detailDue).toContainText(app.t("candidates.notice.overdue"));
  await expect(detailDue).toHaveClass(/\btext-destructive\b/);
  await expect(detailDue.locator("time")).toHaveAttribute("datetime", dueAt);
  await expect(detailDue.locator("time")).toHaveText(formattedDue);
  await expect(page.getByTestId("candidate-notice-status")).toHaveClass(/\btext-destructive\b/);
  await capture("undelivered-notice", "candidate-notice-record");
  await page.getByTestId("candidate-notice-record").click();
  await capture("record-notice", "candidate-notice-dialog");
  const noticeUrl = `${createUrl}/${linkedInId}/privacy-notice`;
  const noticeWrites = () => app.monitor.apiCalls.filter((url) => url === noticeUrl).length;
  const beforeCancel = noticeWrites();
  await page.getByTestId("candidate-notice-cancel").click();
  await expect(page.getByTestId("candidate-notice-dialog")).toHaveCount(0);
  await expect(detailDue).toBeVisible();
  expect(noticeWrites()).toBe(beforeCancel);
  await page.getByTestId("candidate-notice-record").click();
  await page.getByTestId("field-candidate-notice-method").click();
  await page.getByTestId("candidate-notice-method-in_person").click();
  const recordNotice = () => page.getByTestId("candidate-notice-submit").click();
  await actOffline(page, recordNotice, page.getByTestId("candidate-notice-error"), app.t("errors.notSent"));
  await expect(page.getByTestId("candidate-notice-submit")).toBeEnabled();
  await page.getByTestId("candidate-notice-submit").click();
  await expect(page.getByTestId("candidate-notice-status")).toHaveText(app.t("candidates.notice.statuses.recorded"));
  await expect(page.getByTestId("candidate-notice-method")).toHaveText(app.t("candidates.notice.methods.in_person"));
  await expect(page.getByTestId("candidate-notice-date")).toBeVisible();
  await expect(page.getByTestId("candidate-notice-dialog")).toHaveCount(0);
  await expect(detailDue).toHaveCount(0);
  await expect(page.getByTestId("candidate-notice-status")).not.toHaveClass(/\btext-destructive\b/);
  await expect(page.getByTestId("candidate-notice-record")).toHaveCount(0);
  await app.open("/candidates");
  await expect(page.getByTestId(`candidate-row-${linkedInId}`)).toBeVisible();
  await expect(rowNotice).toHaveCount(0);

  await openCreate("Tax ID Candidate");
  await page.getByTestId("field-candidate-tax-id").fill("529.982.247-25");
  await submit.click();
  const taxId = await createdId();
  await expect(page.getByTestId("candidate-tax_id")).toHaveText(app.t("candidates.onFile"));
  await expect(page.locator("body")).not.toContainText("529.982.247-25");

  await openCreate("Duplicate Tax ID");
  await page.getByTestId("field-candidate-tax-id").fill("529.982.247-25");
  app.monitor.expectErrorResponse({ url: createUrl, status: 409 });
  await submit.click();
  await expect(page.getByTestId("candidate-conflict-tax_id")).toHaveAttribute("href", `/candidates/${taxId}`);
  await expect(page.getByTestId("field-candidate-tax-id-error")).toHaveText(
    app.t("candidates.create.conflicts.tax_id"),
  );
  await expect(page.getByTestId("candidate-conflict-email")).toHaveCount(0);
  await page.getByTestId("candidate-create-cancel").click();

  await app.open("/candidates");
  await expect(page.getByTestId(`candidate-row-${linkedInId}`).getByTestId("candidate-row-linkedin_url")).toHaveText(
    linkedin,
  );
  await expect(page.getByTestId(`candidate-row-${taxId}`).getByTestId("candidate-row-tax_id")).toHaveText(
    app.t("candidates.onFile"),
  );
  await page.getByTestId(`candidate-row-${phoneId}`).getByTestId("candidate-row-link").click();
  await page.getByTestId("candidate-edit").click();
  const emailInput = page.getByTestId("field-candidate-email");
  await emailInput.fill(`identity-${suffix}@example.com`);
  const editUrl = `${createUrl}/${phoneId}`;
  const saveEdit = () => page.getByTestId("candidate-edit-submit").click();
  await actOffline(page, saveEdit, page.getByTestId("candidate-edit-error"), app.t("errors.notSent"));
  await expect(page.getByTestId("candidate-edit-submit")).toBeEnabled();
  // The write commits, but its response is lost. The form must prevent blind resubmission
  // and the page must show the authoritative record after closing it.
  await page.route(editUrl, async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    const response = await route.fetch();
    expect(response.ok()).toBe(true);
    await route.fulfill({
      status: 503,
      contentType: "application/problem+json",
      json: { type: "urn:talvoro:problem:outcome-unknown", title: "Outcome unknown", status: 503 },
    });
  });
  app.monitor.expectErrorResponse({ url: editUrl, status: 503 });
  await page.getByTestId("candidate-edit-submit").click();
  await expect(page.getByTestId("candidate-edit-error")).toHaveText(app.t("candidates.writeOutcomeUnknown"));
  await expect(page.getByTestId("candidate-edit-submit")).toBeDisabled();
  await page.getByTestId("candidate-edit-cancel").click();
  await page.unroute(editUrl);
  await expect(page.getByTestId("candidate-email")).toHaveText(`identity-${suffix}@example.com`);
  await page.getByTestId("candidate-edit").click();
  await emailInput.clear();
  await page.getByTestId("candidate-edit-submit").click();
  await expect(page.getByTestId("candidate-email")).toHaveCount(0);
  await expect(page.getByTestId("candidate-phone")).toHaveText(phone);
  // A lost write response followed by navigation cancels the authoritative read.
  // On return, the pre-write record must not permit another edit or notice recording.
  await app.open(`/candidates/${taxId}`);
  await expect(page.getByTestId("candidate-notice-record")).toBeEnabled();
  await page.getByTestId("candidate-edit").click();
  const updatedName = "Updated Tax ID Candidate";
  await page.getByTestId("field-candidate-full-name").fill(updatedName);
  const taxUrl = `${createUrl}/${taxId}`;
  let committed = false;
  let reads = 0;
  let releaseRecovery!: () => void;
  let releaseReturn!: () => void;
  const recoveryReleased = new Promise<void>((resolve) => {
    releaseRecovery = resolve;
  });
  const returnReleased = new Promise<void>((resolve) => {
    releaseReturn = resolve;
  });
  await page.route(taxUrl, async (route) => {
    if (route.request().method() === "PATCH") {
      const response = await route.fetch();
      expect(response.ok()).toBe(true);
      committed = true;
      return route.fulfill({
        status: 503,
        contentType: "application/problem+json",
        json: { type: "urn:talvoro:problem:outcome-unknown", title: "Outcome unknown", status: 503 },
      });
    }
    if (route.request().method() !== "GET" || !committed) return route.fallback();
    await (++reads === 1 ? recoveryReleased : returnReleased);
    await route.continue().catch(() => undefined);
  });
  app.monitor.expectErrorResponse({ url: taxUrl, status: 503 });
  try {
    const recoveryRead = page.waitForRequest(
      (request) => committed && request.url() === taxUrl && request.method() === "GET",
    );
    await page.getByTestId("candidate-edit-submit").click();
    const recovery = await recoveryRead;
    const cancelled = page.waitForEvent("requestfailed", (request) => request === recovery);
    await page.getByTestId("candidate-edit-cancel").click();
    await page.getByTestId("candidate-back").click();
    const taxRow = page.getByTestId(`candidate-row-${taxId}`);
    await expect(taxRow).toBeVisible();
    releaseRecovery();
    await cancelled;

    const freshRead = page.waitForRequest((request) => request.url() === taxUrl && request.method() === "GET");
    await taxRow.getByTestId("candidate-row-link").click();
    await freshRead;
    await expect(page.getByTestId("candidate-loading")).toBeVisible();
    await expect(page.getByTestId("candidate-edit")).toHaveCount(0);
    await expect(page.getByTestId("candidate-notice-record")).toHaveCount(0);
    releaseReturn();
    await expect(page.getByTestId("candidate-heading")).toHaveText(updatedName);
    await expect(page.getByTestId("candidate-edit")).toBeEnabled();
    await expect(page.getByTestId("candidate-notice-record")).toBeEnabled();
    await page.getByTestId("candidate-edit").click();
    await expect(page.getByTestId("field-candidate-full-name")).toHaveValue(updatedName);
    await page.getByTestId("candidate-edit-cancel").click();
  } finally {
    releaseRecovery();
    releaseReturn();
    await page.unroute(taxUrl);
  }
  expect(app.monitor.consoleErrors).toEqual([]);
  expect(app.monitor.pageErrors).toEqual([]);
  app.monitor.expectNoErrorResponses();
});
