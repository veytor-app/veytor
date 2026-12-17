import { expect, test } from "./support/app-test";
import { animationsFinished, expectLocalizedStrings, findContrastFailures } from "./support/audits";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";

test("staff create candidates without email, resolve a key conflict, and record a privacy notice", async ({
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
    return new URL(page.url()).pathname.split("/").at(-1);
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
  await capture("undelivered-notice", "candidate-notice-record");
  await page.getByTestId("candidate-notice-record").click();
  await capture("record-notice", "candidate-notice-dialog");
  await page.getByTestId("field-candidate-notice-method").click();
  await page.getByTestId("candidate-notice-method-in_person").click();
  await page.getByTestId("candidate-notice-submit").click();
  await expect(page.getByTestId("candidate-notice-status")).toHaveText(app.t("candidates.notice.statuses.recorded"));
  await expect(page.getByTestId("candidate-notice-method")).toHaveText(app.t("candidates.notice.methods.in_person"));
  await expect(page.getByTestId("candidate-notice-date")).toBeVisible();

  await openCreate("Tax ID Candidate");
  await page.getByTestId("field-candidate-tax-id").fill("529.982.247-25");
  await submit.click();
  const taxId = await createdId();
  await expect(page.getByTestId("candidate-tax_id")).toHaveText(app.t("candidates.onFile"));
  await expect(page.locator("body")).not.toContainText("529.982.247-25");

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
  await page.getByTestId("candidate-edit-submit").click();
  await expect(page.getByTestId("candidate-email")).toHaveText(`identity-${suffix}@example.com`);
  await page.getByTestId("candidate-edit").click();
  await emailInput.clear();
  await page.getByTestId("candidate-edit-submit").click();
  await expect(page.getByTestId("candidate-email")).toHaveCount(0);
  await expect(page.getByTestId("candidate-phone")).toHaveText(phone);
  expect(app.monitor.consoleErrors).toEqual([]);
  expect(app.monitor.pageErrors).toEqual([]);
  app.monitor.expectNoErrorResponses();
});
