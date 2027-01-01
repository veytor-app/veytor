// ATS-005 S5 (spec §9, criterion 5): Fast Apply against the real API, Mailpit and the recording
// code channel.

import type { Page } from "@playwright/test";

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
  type OpenJob,
  publishSite,
  visitorOnPhone,
} from "./support/career-journey";
import { emailedConfirmationLink } from "./support/mailpit";
import { phoneDeliveries } from "./support/phone-delivery";
import { phoneDirectory } from "./support/phone-launch";
import { OwnerApi, uniqueEmail } from "./support/team-api";
import { join } from "node:path";

async function openCareerJob(page: Page, organizationSlug: string, job: OpenJob): Promise<void> {
  // The server link can disappear between pointer down and pointer up during takeover.
  await expect(page.locator("#server-page")).toHaveCount(0);
  const role = page.getByTestId(`career-role-${job.id}`);
  await role.getByRole("link", { name: job.title }).click();
  await expect(page).toHaveURL(`/careers/${organizationSlug}/jobs/${job.id}`);
}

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
    await openCareerJob(page, account.organizationSlug, first);
    await expectJobPosting(page, first);
    await fastApply(page, app, applicant);
    await page.screenshot({ path: testInfo.outputPath("receipt.png") });
    // Without a code channel the form offers no phone option and asks for an email.
    await page.goto(path);
    await openCareerJob(page, account.organizationSlug, second);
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

test("a first-time applicant whose link is used applies again and is not sent to the portal", async ({
  app,
  account,
  browser,
}, testInfo) => {
  test.setTimeout(240_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  await app.signIn();
  const unit = await createActiveUnit(app, owner);
  const job = await createOpenJob(app, unit, "Support Engineer");
  const slug = account.organizationSlug;
  const jobPage = `/careers/${slug}/jobs/${job.id}`;
  const email = uniqueEmail(account, "first-time");
  const applicant = { name: "First Time Candidate", contact: { email } };
  const visitor = await visitorOnPhone(browser, app, testInfo);
  try {
    const { page } = visitor;
    const expectNoOverflow = async () =>
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);

    await page.goto(jobPage);
    await fastApply(page, app, applicant);
    await expect(page.getByTestId("apply-receipt-fallback")).toHaveText(app.t("jobs.fastApply.receipt.emailFallback"));
    await expectNoOverflow();
    await page.screenshot({ path: testInfo.outputPath("receipt-fallback.png"), fullPage: true });

    // Opening the link spends it. The applicant leaves without confirming and comes back to it.
    const link = (await emailedConfirmationLink(email, slug, 1)).toString();
    await page.goto(link);
    await expect(page.getByTestId(/^submission-confirm-/)).toHaveCount(1);
    await page.context().clearCookies();
    await page.goto("about:blank");
    await page.goto(link);
    await expect(page.getByTestId("page-privacy-confirm-invalid")).toContainText(
      app.t("jobs.fastApply.toConfirm.invalid"),
    );
    await expectNoOverflow();
    await page.screenshot({ path: testInfo.outputPath("link-cannot-be-used.png"), fullPage: true });

    // With no confirmed application, the portal answers as for any address and names the other way.
    await page.goto(`/privacy/${slug}`);
    await page.getByTestId("field-email").fill(email);
    await page.getByTestId("privacy-request-submit").click();
    await expect(page.getByTestId("privacy-request-confirmation")).toContainText(
      app.t("privacy.request.sentDescription"),
    );
    await expectNoOverflow();

    // Applying again is that other way: it sends a link that works.
    await page.goto(jobPage);
    await fastApply(page, app, applicant);
    await confirmByEmail(page, app, email, 2);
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
    await openCareerJob(page, account.organizationSlug, job);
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
