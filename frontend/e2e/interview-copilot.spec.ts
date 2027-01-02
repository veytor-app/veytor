import { type Page, request } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { CandidatePortalApi } from "./support/candidates";
import { emailedPortalLink } from "./support/mailpit";
import { openJob } from "./support/pipeline-job";
import { OwnerApi, signInAs, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";
import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";

const fixture = (name: string) => fileURLToPath(new URL(`./fixtures/interview/${name}`, import.meta.url));

async function assignRoles(page: Page) {
  const save = page.getByTestId("interview-save-roles");
  await expect(save).toBeDisabled();
  const first = page.getByTestId("speaker-0");
  await first.press("Enter");
  await page.getByTestId("speaker-0-interviewer").press("Enter");
  await page.getByTestId("speaker-1").click();
  await page.getByTestId("speaker-1-other").click();
  await expect(save).toBeDisabled();
  await page.getByTestId("speaker-1").press("Enter");
  await page.getByTestId("speaker-1-candidate").press("Enter");
  await save.press("Enter");
  await expect(page.getByTestId("interview-transcript")).toBeVisible();
}

test("a recruiter and a panelist review the same interview stage with and without a recording", async ({
  app,
  page,
  account,
}, info) => {
  test.setTimeout(180_000);
  const origin = app.monitor.appOrigin;
  const headers = { Origin: origin };
  const owner = await OwnerApi.signIn(origin, account);
  const unit = await owner.createUnit(`Interview ${randomUUID().slice(0, 8)}`);
  const recruiter = await owner.createUser("copilot-recruiter", "member", [
    { business_unit_id: unit, role: "recruiter" },
  ]);
  const manager = await owner.createUser("copilot-manager", "member", [
    { business_unit_id: unit, role: "hiring_manager" },
  ]);
  const panelist = await owner.createUser("copilot-panel", "member", [{ business_unit_id: unit, role: "interviewer" }]);
  const outsider = await owner.createUser("copilot-other", "member", [{ business_unit_id: unit, role: "interviewer" }]);
  const email = uniqueEmail(account, "copilot");
  const candidate = await owner.createCandidate(unit, { fullName: "Jordan Example", email, locale: app.locale });
  await owner.dispose();
  const job = await openJob(app, unit, recruiter, manager);
  const created = await page.request.post(`${job.url}/applications`, { headers, data: { candidate_id: candidate } });
  expect(created.status()).toBe(201);
  const card: components["schemas"]["PipelineApplicationCard"] = await created.json();
  const application = `/v1/business-units/${unit}/applications/${card.id}`;
  const stage = job.stage("interview");
  const template = await page.request.put(`${job.url}/stages/${stage}/scorecard-template`, {
    headers,
    data: { attributes: [{ id: randomUUID(), name: "Teamwork", description: "", criterion_id: null }] },
  });
  expect(template.status()).toBe(200);
  const moved = await page.request.post(`${application}/move-stage`, {
    headers,
    data: { from_stage_id: card.stage_id, to_stage_id: stage, expected_revision: card.revision },
  });
  expect(moved.status()).toBe(200);
  const panel = await page.request.put(`${application}/stages/${stage}/panel`, {
    headers,
    data: { user_ids: [panelist.id] },
  });
  expect(panel.status()).toBe(200);

  const openSheet = async () => {
    await app.open(job.path);
    await page.getByTestId(`application-open-${card.id}`).click();
    await expect(page.getByTestId("interviews-section")).toBeVisible();
    await page.getByTestId("interview-upload").click();
  };
  await openSheet();
  const upload = page.getByTestId("interview-submit");
  const error = page.getByTestId("interview-upload-error");
  const vtt = page.getByTestId("interview-vtt");
  await expect(page.getByTestId("interview-consent")).toHaveAttribute("data-status", "none");
  await vtt.setInputFiles(fixture("sample.vtt"));
  const endpoint = new URL(`${application}/recorded-interviews/copilot`, origin).href;
  app.monitor.expectErrorResponse({ url: endpoint, status: 409 });
  await upload.click();
  await expect(error).toHaveText(app.t("interviews.recorded.errors.consent"));
  const portal = await CandidatePortalApi.signIn(origin, await emailedPortalLink(email, account.organizationSlug, 1));
  try {
    await portal.decideConsent("interview_recording", "grant");
  } finally {
    await portal.dispose();
  }
  await openSheet();
  await expect(page.getByTestId("interview-consent")).toHaveAttribute("data-status", "active");
  // A rename made elsewhere reloads the application under the open dialog, which keeps its file.
  await vtt.setInputFiles(fixture("sample.vtt"));
  const renamed = await page.request.patch(`/v1/business-units/${unit}/candidates/${candidate}`, {
    headers,
    data: { full_name: "Jordan Renamed" },
  });
  expect(renamed.status()).toBe(200);
  await expect(page.getByTestId("pipeline-application-sheet")).toContainText("Jordan Renamed");
  expect(await vtt.evaluate((input: HTMLInputElement) => input.files?.[0]?.name)).toBe("sample.vtt");
  await vtt.setInputFiles({ name: "invalid.vtt", mimeType: "text/vtt", buffer: Buffer.from("invalid") });
  app.monitor.expectErrorResponse({ url: endpoint, status: 422 });
  await upload.click();
  await expect(error).toHaveText(app.t("interviews.recorded.errors.transcript.not_webvtt"));
  await page.getByTestId("interview-person").click();
  await page.getByTestId(`interview-person-${manager.id}`).click();
  await vtt.setInputFiles({ name: "sample.vtt", mimeType: "", buffer: await readFile(fixture("sample.vtt")) });
  const file = page.getByTestId("interview-file");
  await file.setInputFiles({ name: "bad.webm", mimeType: "application/octet-stream", buffer: Buffer.from("bad") });
  const recordingUrl = /\/recorded-interviews\/[^/]+\/recording$/;
  app.monitor.expectErrorResponse({ url: recordingUrl, status: 415 });
  const failedPut = page.waitForResponse((response) => recordingUrl.test(response.url()) && response.status() === 415);
  await upload.click();
  const failedUrl = (await failedPut).url();
  await expect(error).toContainText(app.t("interviews.recorded.errors.format"));
  await expect(vtt).toBeDisabled();
  await file.setInputFiles(fixture("sample.webm"));
  // A dropped connection leaves the outcome unknown: the recording can still be sent again.
  app.monitor.expectFailedRequest(failedUrl);
  await page.route(failedUrl, (route) => route.abort(), { times: 1 });
  await upload.click();
  await expect(error).toContainText(app.t("interviews.recorded.errors.unknownRecording"));
  await expect(upload).toBeEnabled();
  // The refusal the server gives when that lost attempt had attached the recording after all.
  app.monitor.expectErrorResponse({ url: failedUrl, status: 409 });
  await page.route(
    failedUrl,
    (route) =>
      route.fulfill({
        status: 409,
        contentType: "application/problem+json",
        json: { status: 409, title: "Interview State Conflict", type: "urn:talvoro:problem:interview-state-conflict" },
      }),
    { times: 1 },
  );
  await upload.click();
  await expect(error).toContainText(app.t("interviews.recorded.errors.checkInterview"));
  await expect(page.getByTestId("interview-continue")).toBeEnabled();
  const retry = page.waitForResponse(
    (response) => response.url() === failedUrl && response.request().method() === "PUT",
  );
  await upload.click();
  expect((await retry).ok()).toBe(true);
  await expect(page).toHaveURL(/\/recorded-interviews\//);
  const recordedPath = new URL(page.url()).pathname;
  await assignRoles(page);
  const player = page.getByTestId("interview-player");
  await expect(player).toHaveAttribute("src", new RegExp(`${recordedPath}/recording$`));
  await expect.poll(() => player.evaluate((video: HTMLVideoElement) => video.readyState)).toBeGreaterThan(0);
  const search = page.getByTestId("transcript-search");
  await search.fill("CAFE");
  await search.press("Enter");
  await expect(page.getByTestId("transcript-count")).toContainText("2");
  await expect(page.getByTestId("segment-2")).toHaveAttribute("aria-current", "true");
  await page.getByTestId("transcript-next").press("Enter");
  await expect(page.getByTestId("segment-4")).toHaveAttribute("aria-current", "true");
  await page.getByTestId("seek-4").press("Enter");
  await expect
    .poll(() =>
      player.evaluate((video: HTMLVideoElement) => ({
        time: video.currentTime,
        frameReady: !video.seeking && video.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA,
      })),
    )
    .toEqual({ time: 3, frameReady: true });
  await page.getByTestId("transcript-previous").press("Enter");
  await expect(page.getByTestId("segment-2")).toHaveAttribute("aria-current", "true");
  const viewport = page.viewportSize();
  for (const width of [1440, 1280, 1024, 768, 390]) {
    await page.setViewportSize({ width, height: 720 });
    await expect.poll(() => page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
    await page.screenshot({ path: info.outputPath(`interview-${width}.png`) });
  }
  if (viewport) await page.setViewportSize(viewport);

  await page.getByTestId("interview-edit-roles").click();
  await page.getByTestId("speaker-0").click();
  await page.getByTestId("speaker-0-other").click();
  await page.getByTestId("interview-save-roles").click();
  await expect(search).toHaveValue("");
  await expect(page.getByTestId("transcript-count")).toHaveCount(0);
  await expect(page.getByTestId("segment-1")).toContainText(app.t("interviews.recorded.speaker.other"));

  const recruiterSession = await page.request.storageState();
  await signInAs(page, origin, manager);
  await app.open(recordedPath);
  await expect(page.getByTestId("interview-transcript")).toBeVisible();
  await expect(page.getByTestId("interview-edit-roles")).toHaveCount(0);
  await expect(page.getByTestId("interview-save-roles")).toHaveCount(0);

  await signInAs(page, origin, outsider);
  const forbidden = await page.request.get(`/v1/business-units/${unit}${recordedPath}`);
  expect(forbidden.status()).toBe(404);
  await signInAs(page, origin, panelist);
  await app.open("/interviews");
  await page.getByTestId(/^interviews-request-/).click();
  await expect(page.getByTestId("recorded-interviews")).not.toContainText(
    app.t("interviews.recorded.kind.human_with_ai_copilot"),
  );
  // No candidate access: the fallback is its own element, set apart from the consent label.
  await expect(page.getByTestId("interview-consent-unverified")).toHaveText(app.t("interviews.recorded.unverified"));
  await page.getByTestId("interview-upload").click();
  await expect(page.getByTestId("interview-person")).toBeDisabled();
  await vtt.setInputFiles({ name: "sample.vtt", mimeType: "", buffer: await readFile(fixture("sample.vtt")) });
  await upload.press("Enter");
  await assignRoles(page);
  await expect(player).toHaveCount(0);
  await expect(page.getByTestId("segment-2")).toContainText("We worked on a caf\u00e9.");
  await expect(page.getByTestId("segment-2")).toContainText("00:00:01");
  await expect(page.getByTestId("interview-edit-roles")).toBeVisible();

  // Keep the panelist's query cache alive across the navigation.
  const panelPath = new URL(page.url()).pathname;
  await page.getByTestId("nav-interviews").click();
  await expect(page.getByTestId("page-interviews")).toBeVisible();
  const staff = await request.newContext({ baseURL: origin, storageState: recruiterSession });
  try {
    const removal = await staff.put(`${application}/stages/${stage}/panel`, { headers, data: { user_ids: [] } });
    expect(removal.status()).toBe(200);
  } finally {
    await staff.dispose();
  }
  const detailUrl = new URL(`/v1/business-units/${unit}${panelPath}`, origin).href;
  app.monitor.expectErrorResponse({ url: detailUrl, status: 403 });
  await page.goBack();
  await expect(page.getByTestId("forbidden-page")).toBeVisible();
  await expect(page.getByTestId("interview-page")).toHaveCount(0);
  await expect(page.getByTestId("interview-transcript")).toHaveCount(0);
});
