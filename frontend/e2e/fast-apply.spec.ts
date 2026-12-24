// ATS-005 S5 (spec §9, criterion 5): Fast Apply against the real API, Mailpit and the recording
// code channel.

import { phoneApplyAccountFor } from "./support/accounts";
import { AppDriver, expect, test } from "./support/app-test";
import {
  confirmByEmail,
  createActiveUnit,
  createOpenJob,
  expectEmptyBoard,
  expectJobPosting,
  expectOneCandidate,
  fastApply,
  publishSite,
  visitorOnPhone,
} from "./support/career-journey";
import { phoneDeliveries } from "./support/phone-delivery";
import { phoneDirectory } from "./support/phone-launch";
import { OwnerApi, uniqueEmail } from "./support/team-api";
import { join } from "node:path";

test("a visitor applies twice by email, once by referral, and the recruiter sees one candidate once confirmed", async ({
  app,
  account,
  browser,
}, testInfo) => {
  test.setTimeout(240_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  await app.signIn();
  const unit = await createActiveUnit(app, owner);
  const first = await createOpenJob(app, unit, "Product Engineer");
  const second = await createOpenJob(app, unit, "Platform Engineer");
  const path = await publishSite(app, unit);
  const applicant = { name: "Example Candidate", contact: { email: uniqueEmail(account, "applicant") } };
  const visitor = await visitorOnPhone(browser, app, testInfo);
  try {
    const { page } = visitor;
    await page.goto(path);
    await page.getByRole("link", { name: first.title }).click();
    await expectJobPosting(page, first);
    await fastApply(page, app, applicant);
    await page.screenshot({ path: testInfo.outputPath("receipt.png") });
    // Without a code channel the form offers no phone option and asks for an email.
    await page.goto(path);
    await page.getByRole("link", { name: second.title }).click();
    await page.getByTestId("careers-apply").click();
    await expect(page.getByTestId("apply-email")).toBeVisible();
    await expect(page.getByTestId("apply-contact-toggle")).toHaveCount(0);
    // The second application comes from the recruiter's own referral link to that job.
    await app.open(`/jobs/${second.id}`);
    await app.page.getByTestId("job-referral-get").click();
    const referral = new URL((await app.page.getByTestId("job-referral-url").textContent()) ?? "");
    await page.goto(`${referral.pathname}${referral.search}`);
    await fastApply(page, app, applicant);
    await expectEmptyBoard(app, first);
    await expectEmptyBoard(app, second);
    await confirmByEmail(page, app, applicant.contact.email, 2);
    await expectOneCandidate(app, unit, applicant, [first, second]);
    await app.open(`/jobs/${second.id}/pipeline`);
    await app.page.getByTestId(/^application-open-/).click();
    await expect(app.page.getByTestId("intake-source")).toContainText(app.t("jobs.fastApply.intake.sources.referral"));
    await expect(app.page.getByTestId("intake-referrer")).toContainText("Ada Lovelace");
    expect(visitor.errors).toEqual([]);
  } finally {
    await visitor.close();
    await owner.dispose();
  }
});

test("a visitor applies with a phone only and confirms with the code", async ({ app, browser }, testInfo) => {
  test.setTimeout(240_000);
  const account = phoneApplyAccountFor(testInfo.project.name);
  process.env.VEYTOR_E2E_PHONE_DIR = phoneDirectory("ce");
  process.env.VEYTOR_E2E_PHONE_DRAIN = join(import.meta.dirname, "support", "phone-drain.mjs");
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  const staff = new AppDriver(app.page, app.locale, app.theme, app.monitor, account);
  await staff.signIn();
  const unit = await createActiveUnit(staff, owner);
  const job = await createOpenJob(staff, unit, "Field Engineer");
  const path = await publishSite(staff, unit);
  const phone = "+14155550142";
  const applicant = { name: "Phone Candidate", contact: { phone } };
  const visitor = await visitorOnPhone(browser, staff, testInfo);
  try {
    const { page } = visitor;
    await page.goto(path);
    await page.getByRole("link", { name: job.title }).click();
    const delivery = await phoneDeliveries(
      { organization_id: await owner.organizationId(), destination: phone, kind: "code" },
      () => fastApply(page, staff, applicant),
      1,
    );
    if (!delivery) throw new Error("No code was delivered.");
    await page.getByTestId("apply-code").fill(delivery.code);
    await page.getByTestId("apply-code-confirm").click();
    await expect(page.getByTestId("confirmation-consent-none_ticked")).toBeVisible();
    await expectOneCandidate(staff, unit, applicant, [job]);
    expect(visitor.errors).toEqual([]);
  } finally {
    await visitor.close();
    await owner.dispose();
  }
});
