// ATS-006 S6 part 2 (resume parsing spec §§7.1, 7.3, 7.4): the review of mailed-in resumes, the
// source of the application it creates, and postal codes, against the real API.

import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { createActiveUnit, createOpenJob } from "./support/career-journey";
import { pdfResume, RESUME_MARKER } from "./support/resume-files";
import { OwnerApi, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";

type Schema = components["schemas"];

function message(from: string, file: Buffer): Buffer {
  const head = [
    `From: Mailed Person <${from}>`,
    `Message-ID: <${randomUUID()}@e2e.test>`,
    "Subject: Application",
    "MIME-Version: 1.0",
    "Content-Type: multipart/mixed; boundary=b",
    "",
    "--b",
    "Content-Type: application/pdf",
    'Content-Disposition: attachment; filename="mailed.pdf"',
    "Content-Transfer-Encoding: base64",
    "",
    file.toString("base64"),
    "--b--",
    "",
  ];
  return Buffer.from(head.join("\r\n"));
}

test("a recruiter accepts and rejects mailed-in resumes", async ({ app, account }) => {
  test.setTimeout(180_000);
  const { page } = app;
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  await app.signIn();
  const unit = await createActiveUnit(app, owner);
  const job = await createOpenJob(app, unit, "Platform Engineer");
  await owner.dispose();
  const url = (path: string) => new URL(`v1/business-units/${unit}/${path}`, app.monitor.apiBase).toString();
  const mail = async (name: string) => {
    const response = await page.request.post(url(`inbound-email?job_id=${job.id}`), {
      headers: { Origin: app.monitor.appOrigin, "content-type": "message/rfc822" },
      data: message(uniqueEmail(account, name), pdfResume([RESUME_MARKER, name])),
    });
    expect(response.status(), "import the message").toBe(201);
    return (await response.json()) as Schema["InboundEmailResult"];
  };
  const accepted = await mail(`mailed-${randomUUID().slice(0, 8)}`);
  const rejected = await mail(`mailed-${randomUUID().slice(0, 8)}`);

  await test.step("the document says where it came from, and Accept creates the application", async () => {
    await app.open(`/candidates/${accepted.candidate_id}`);
    const review = page.getByTestId(`document-review-${accepted.document_ids[0]}`);
    await expect(review.getByTestId(/-channel$/)).toContainText(
      app.t("candidates.documentReview.channels.inbound_email"),
    );
    await expect(review.getByTestId(/-sender$/)).toContainText(app.t("candidates.documentReview.notAuthenticated"));
    await expect(review.getByTestId(/-poster$/)).toContainText(app.t("candidates.documentReview.posters.user"));
    await expect(review.getByTestId(/-job$/)).toContainText(job.title);
    await expect(review.getByTestId(/-effect$/)).toHaveText(app.t("candidates.documentReview.createsApplication"));
    await page.screenshot({ path: test.info().outputPath("mailed-pending.png"), fullPage: true });
    await review.getByTestId(/-accept$/).focus();
    await page.keyboard.press("Enter");
    await expect(review).toHaveCount(0);
  });

  await test.step("the drawer shows the source and the resume in effect", async () => {
    const list = await page.request.get(url(`candidates/${accepted.candidate_id}/applications`));
    const [application] = ((await list.json()) as Schema["CandidateApplications"]).items;
    await app.open(`/jobs/${job.id}/pipeline`);
    await page.getByTestId(`application-open-${application?.id}`).click();
    await expect(page.getByTestId("application-source")).toContainText(app.t("jobs.fastApply.intake.sources.email"));
    await expect(page.getByTestId("resume-choice")).toContainText("mailed.pdf");
    await page.screenshot({ path: test.info().outputPath("mailed-drawer.png"), animations: "disabled" });
  });

  await test.step("Reject asks first, removes the document, and creates no application", async () => {
    await app.open(`/candidates/${rejected.candidate_id}`);
    const review = page.getByTestId(`document-review-${rejected.document_ids[0]}`);
    await review.getByTestId(/-reject$/).focus();
    await page.keyboard.press("Enter");
    await page.getByTestId(/-confirm-reject$/).focus();
    await page.keyboard.press("Enter");
    await expect(page.getByTestId(`candidate-document-${rejected.document_ids[0]}`)).toHaveCount(0);
    const list = await page.request.get(url(`candidates/${rejected.candidate_id}/applications`));
    expect(((await list.json()) as Schema["CandidateApplications"]).items).toEqual([]);
  });

  await test.step("the candidate form saves a postal code and refuses an invalid one", async () => {
    await app.open(`/candidates/${rejected.candidate_id}`);
    await page.getByTestId("candidate-edit").click();
    const field = page.getByTestId("field-candidate-postal-code");
    await field.fill("!!");
    app.monitor.expectErrorResponse({ url: url(`candidates/${rejected.candidate_id}`), status: 422 });
    await page.getByTestId("candidate-edit-submit").click();
    await expect(page.getByTestId("candidate-edit-form")).toContainText(app.t("errors.fields.postal_code.invalid"));
    await field.fill("80202");
    await field.press("Enter");
    await expect(page.getByTestId("candidate-postal-code")).toHaveText("80202");
  });

  await test.step("the job editor saves a postal code on a draft", async () => {
    const created = await page.request.post(url("jobs"), {
      headers: { Origin: app.monitor.appOrigin },
      data: { title: "Draft Engineer" },
    });
    const draft = (await created.json()) as Schema["JobBody"];
    await app.open(`/jobs/${draft.id}`);
    const field = page.getByTestId("field-job-postal-code");
    await field.fill("!!");
    app.monitor.expectErrorResponse({ url: url(`jobs/${draft.id}`), status: 422 });
    await page.getByTestId("job-save").click();
    await expect(page.getByTestId("job-section-location")).toContainText(app.t("errors.fields.postal_code.invalid"));
    await field.fill("80202");
    await page.getByTestId("job-save").click();
    await expect(page.getByTestId("job-save-status")).toBeVisible();
    await page.reload();
    await expect(page.getByTestId("field-job-postal-code")).toHaveValue("80202");
    await page.screenshot({ path: test.info().outputPath("job-postal-code.png"), fullPage: true });
  });
});

test("the Candidates page shows which candidates have a resume waiting for review", async ({ app, account }) => {
  test.setTimeout(180_000);
  const { page } = app;
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  await app.signIn();
  const unit = await createActiveUnit(app, owner);
  const candidate = (name: string, email: string) =>
    owner.write<Schema["CandidateBody"]>("post", `/v1/business-units/${unit}/candidates`, { full_name: name, email });
  // The existing candidate is added first, so two newer ones sit above them in the list.
  const existingEmail = uniqueEmail(account, "existing");
  const existing = await candidate("Existing Person", existingEmail);
  const quiet = await candidate("Quiet Person", uniqueEmail(account, "quiet"));
  await candidate("Newest Person", uniqueEmail(account, "newest"));
  const other = await owner.createUnit(`Other ${randomUUID().slice(0, 8)}`, { countryCode: "US" });
  await owner.dispose();
  const url = new URL(`v1/business-units/${unit}/inbound-email`, app.monitor.apiBase).toString();
  const mail = async (from: string, marker: string) => {
    const response = await page.request.post(url, {
      headers: { Origin: app.monitor.appOrigin, "content-type": "message/rfc822" },
      data: message(from, pdfResume([RESUME_MARKER, marker])),
    });
    expect(response.status(), "import the message").toBe(201);
    return (await response.json()) as Schema["InboundEmailResult"];
  };

  const text = page.getByTestId("candidates-review-notice-text");
  const control = page.getByTestId("candidates-review-filter");
  const rows = page.getByTestId("candidates-table").locator("tbody tr");
  const marks = page.getByTestId("candidate-row-review-waiting");

  await test.step("nothing waits: no notice and no mark", async () => {
    await app.open("/candidates");
    await expect(rows).toHaveCount(3);
    await expect(page.getByTestId("candidates-review-notice")).toHaveCount(0);
    await expect(marks).toHaveCount(0);
  });

  const fromExisting = await mail(existingEmail, "first");
  expect(fromExisting.candidate_id).toBe(existing.id);
  const second = await mail(existingEmail, "second");
  const fromNew = await mail(uniqueEmail(account, "new-sender"), "third");
  const waitingRows = [existing.id, fromNew.candidate_id].map((id) => page.getByTestId(`candidate-row-${id}`));

  await test.step("a new sender and an existing candidate raise the notice and mark their rows", async () => {
    await app.open("/candidates");
    await expect(text).toHaveText(app.t("candidates.reviewWaiting.notice_other", { count: "2" }));
    await expect(rows).toHaveCount(4);
    await expect(marks).toHaveCount(2);
    await expect(
      page.getByTestId(`candidate-row-${existing.id}`).getByTestId("candidate-row-review-waiting"),
    ).toHaveText(app.t("candidates.reviewWaiting.mark_other", { count: "2" }));
    await expect(
      page.getByTestId(`candidate-row-${fromNew.candidate_id}`).getByTestId("candidate-row-review-waiting"),
    ).toHaveText(app.t("candidates.reviewWaiting.mark_one"));
    await page.screenshot({ path: test.info().outputPath("candidates-waiting.png"), fullPage: true });
  });

  await test.step("another business unit shows none of this unit's count or rows", async () => {
    const switchTo = async (id: string) => {
      await page.getByTestId("business-unit-switcher-trigger").click();
      await page.getByTestId(`business-unit-option-${id}`).click();
    };
    await app.open("/candidates?review=waiting");
    await expect(rows).toHaveCount(2);
    await switchTo(other);
    await expect(text).toHaveText(app.t("candidates.reviewWaiting.none"));
    await expect(rows).toHaveCount(0);
    await control.click();
    await expect(page.getByTestId("candidates-review-notice")).toHaveCount(0);
    await switchTo(unit);
    await expect(text).toHaveText(app.t("candidates.reviewWaiting.notice_other", { count: "2" }));
    await app.open("/candidates");
  });

  await test.step("the filter works by keyboard and survives a reload and Back", async () => {
    await control.focus();
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL(/review=waiting/);
    await expect(control).toBeFocused();
    await expect(rows).toHaveCount(2);
    for (const row of waitingRows) await expect(row).toBeVisible();
    await expect(page.getByTestId(`candidate-row-${quiet.id}`)).toHaveCount(0);
    await page.reload();
    await expect(rows).toHaveCount(2);
    await page.getByTestId(`candidate-row-${existing.id}`).getByTestId("candidate-row-link").click();
    await expect(page.getByTestId(`document-review-${fromExisting.document_ids[0]}`)).toBeVisible();
    await page.goBack();
    await expect(rows).toHaveCount(2);
    await page.getByTestId(`candidate-row-${existing.id}`).getByTestId("candidate-row-link").click();
    await page.getByTestId("candidate-back").click();
    await expect(page).toHaveURL(/review=waiting/);
    await expect(rows).toHaveCount(2);
  });

  await test.step("after the last decision the filtered view says that nothing waits", async () => {
    const decisions = [
      { candidate: existing.id, document: fromExisting.document_ids[0] },
      { candidate: existing.id, document: second.document_ids[0] },
      { candidate: fromNew.candidate_id, document: fromNew.document_ids[0] },
    ];
    for (const decision of decisions) {
      await app.open(`/candidates/${decision.candidate}`);
      const review = page.getByTestId(`document-review-${decision.document}`);
      await review.getByTestId(/-reject$/).click();
      await page.getByTestId(/-confirm-reject$/).click();
      await expect(review).toHaveCount(0);
    }
    await app.open("/candidates?review=waiting");
    await expect(text).toHaveText(app.t("candidates.reviewWaiting.none"));
    await expect(page.getByTestId("candidates-table")).toHaveCount(0);
    await page.screenshot({ path: test.info().outputPath("candidates-none-waiting.png"), fullPage: true });
    await control.click();
    await expect(rows).toHaveCount(4);
    await expect(page.getByTestId("candidates-review-notice")).toHaveCount(0);
    await expect(marks).toHaveCount(0);
  });

  await test.step("an unknown value is ignored", async () => {
    await app.open("/candidates?review=other");
    await expect(rows).toHaveCount(4);
  });
});
