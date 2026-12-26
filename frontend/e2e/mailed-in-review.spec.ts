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
