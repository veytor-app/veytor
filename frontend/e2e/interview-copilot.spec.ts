import { type Page, request } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { CandidatePortalApi } from "./support/candidates";
import { holdRequest } from "./support/held-request";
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
  await first.press("Enter");
  await page.getByTestId("speaker-0-candidate").press("Enter");
  await page.getByTestId("speaker-1").press("Enter");
  await page.getByTestId("speaker-1-interviewer").press("Enter");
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
  const attribute = "00000000-0000-4000-8000-000000000010";
  const missing = randomUUID();
  const template = await page.request.put(`${job.url}/stages/${stage}/scorecard-template`, {
    headers,
    data: {
      attributes: [
        { id: attribute, name: "Teamwork", description: "", criterion_id: null },
        { id: missing, name: "Planning", description: "", criterion_id: null },
      ],
    },
  });
  expect(template.status()).toBe(200);
  const moved = await page.request.post(`${application}/move-stage`, {
    headers,
    data: { from_stage_id: card.stage_id, to_stage_id: stage, expected_revision: card.revision },
  });
  expect(moved.status()).toBe(200);
  const panel = await page.request.put(`${application}/stages/${stage}/panel`, {
    headers,
    data: { user_ids: [panelist.id, manager.id] },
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

  // A failed search keeps the transcript; a refusal that can mean lost access replaces it.
  const searchUrl = /\/transcript\?q=/;
  const refuseSearch = async (status: number, word: string) => {
    app.monitor.expectErrorResponse({ url: searchUrl, status });
    await page.route(
      searchUrl,
      (route) =>
        route.fulfill({
          status,
          contentType: "application/problem+json",
          json: { status, title: "Refused", type: "about:blank" },
        }),
      { times: 1 },
    );
    await search.fill(word);
    await search.press("Enter");
  };
  await refuseSearch(503, "Cafe");
  await expect(page.getByTestId("transcript-search-error")).toBeVisible();
  await expect(page.getByTestId("interview-transcript")).toBeVisible();
  await expect(player).toBeVisible();
  await page.getByTestId("transcript-search-error-retry").click();
  await expect(page.getByTestId("transcript-count")).toContainText("2");
  await expect(page.getByTestId("transcript-search-error")).toHaveCount(0);
  await refuseSearch(403, "cafe");
  await expect(page.getByTestId("forbidden-page")).toBeVisible();
  await expect(page.getByTestId("interview-transcript")).toHaveCount(0);
  await page.reload();
  await expect.poll(() => player.evaluate((video: HTMLVideoElement) => video.readyState)).toBeGreaterThan(0);
  const citation = page.getByTestId(`interview-citation-${attribute}-1-0-0`);
  await expect(citation).toContainText("First point", { timeout: 30_000 });
  await expect(page.getByTestId("interview-synthesis-disclaimer")).toContainText(
    app.t("interviews.recorded.synthesis.disclaimer"),
  );
  await expect(page.getByTestId(`synthesis-attribute-${attribute}`)).toContainText(
    app.t("interviews.recorded.synthesis.supporting"),
  );
  await expect(page.getByTestId("interview-synthesis-consent")).toHaveAttribute("data-status", "active");
  await expect(page.getByTestId("interview-use-draft")).toHaveCount(0);
  await citation.press("Enter");
  await expect(page.getByTestId("segment-1")).toHaveAttribute("aria-current", "true");
  await expect(page.getByTestId("segment-1")).toBeInViewport();
  await expect
    .poll(() => player.evaluate((video: HTMLVideoElement) => Math.abs(video.currentTime)))
    .toBeLessThanOrEqual(0.25);
  const viewport = page.viewportSize();
  for (const width of [1440, 1280, 1024, 768, 390]) {
    await page.setViewportSize({ width, height: 720 });
    await expect.poll(() => page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
    await page.getByTestId("interview-page").evaluate((node) => node.scrollIntoView({ block: "start" }));
    await page.screenshot({ path: info.outputPath(`interview-${width}.png`) });
    if (width < 1024) {
      await page.getByTestId("interview-synthesis").scrollIntoViewIfNeeded();
      await page.screenshot({ path: info.outputPath(`synthesis-${width}.png`) });
    }
  }
  if (viewport) await page.setViewportSize(viewport);

  await page.getByTestId("interview-edit-roles").click();
  await page.getByTestId("speaker-1").click();
  await page.getByTestId("speaker-1-other").click();
  await page.getByTestId("interview-save-roles").click();
  await expect(search).toHaveValue("");
  await expect(page.getByTestId("transcript-count")).toHaveCount(0);
  await expect(page.getByTestId("segment-3")).toContainText(app.t("interviews.recorded.speaker.other"));
  await expect(citation).toBeVisible({ timeout: 30_000 });

  const recruiterSession = await page.request.storageState();
  await signInAs(page, origin, manager);
  await app.open(recordedPath);
  await expect(page.getByTestId("interview-transcript")).toBeVisible();
  await expect(page.getByTestId("interview-edit-roles")).toBeVisible();
  await expect(citation).toBeVisible({ timeout: 30_000 });
  await expect(page.getByTestId("interview-use-draft")).toBeVisible();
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

  await expect(citation).toBeVisible({ timeout: 30_000 });
  await citation.click();
  await expect(page.getByTestId("segment-1")).toHaveAttribute("aria-current", "true");
  await expect(page.getByTestId("segment-1")).toBeInViewport();
  await expect(player).toHaveCount(0);
  const panelPath = new URL(page.url()).pathname;
  const held = await holdRequest(page, /\/synthesis$/, (_body, method) => method === "POST");
  await page.getByTestId("interview-request-synthesis").click();
  await held.answered;
  try {
    await expect(page.getByTestId("interview-synthesis-status")).toHaveText(
      app.t("interviews.recorded.synthesis.pending"),
    );
    await expect(citation).toHaveCount(0);
    await signInAs(page, origin, manager);
    await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange", { bubbles: true })));
    await expect(page.getByTestId("interview-synthesis-locked")).toBeVisible();
  } finally {
    await held.release();
  }
  await expect(page.getByTestId("interview-synthesis-locked")).toBeVisible();
  await expect(citation).toHaveCount(0);
  await expect(page.getByTestId("interview-use-draft")).toHaveCount(0);
  const staff = await request.newContext({ baseURL: origin, storageState: recruiterSession });
  const setPanel = async (user_ids: string[]) => {
    const result = await staff.put(`${application}/stages/${stage}/panel`, { headers, data: { user_ids } });
    expect(result.status()).toBe(200);
  };
  const detailUrl = new URL(`/v1/business-units/${unit}${panelPath}`, origin).href;
  const scorecardsUrl = new URL(`${application}/scorecards`, origin).href;
  const synthesisUrl = `${detailUrl}/synthesis`;
  const expectCleared = async () => {
    await expect(page.getByTestId("interview-page")).toHaveCount(0);
    await expect(page.getByTestId("interview-transcript")).toHaveCount(0);
    await expect(player).toHaveCount(0);
    await expect(citation).toHaveCount(0);
    await expect(page.getByTestId("scorecard-sheet")).toHaveCount(0);
    await expect(page.getByTestId("scorecard-confirm-dialog")).toHaveCount(0);
  };

  try {
    // The same manager joins the panel while the server's full answer is held.
    await setPanel([panelist.id]);
    const full = await holdRequest(page, synthesisUrl, (_body, method) => method === "GET");
    await app.open(panelPath);
    await full.answered;
    try {
      await setPanel([panelist.id, manager.id]);
      const rechecked = page.waitForResponse((r) => r.url() === synthesisUrl && r.ok());
      await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange", { bubbles: true })));
      await expect(page.getByTestId("interview-synthesis-locked")).toBeVisible();
      expect(await (await rechecked).json()).toEqual({ locked: true });
    } finally {
      await full.release();
    }
    await expect(page.getByTestId("interview-synthesis-locked")).toBeVisible();
    await expect(page.getByTestId("interview-use-draft")).toHaveCount(0);
    await expect(citation).toHaveCount(0);
    await expect(page.getByTestId("interview-synthesis")).not.toContainText("Described the design tradeoff.");
    await signInAs(page, origin, panelist);
    await app.open(panelPath);
    await expect(page.getByTestId("interview-use-draft")).toBeVisible({ timeout: 30_000 });
    // No candidate access: the synthesis sets its consent fallback apart from the label too.
    await expect(page.getByTestId("interview-synthesis-consent-unverified")).toHaveText(
      app.t("interviews.recorded.unverified"),
    );
    await expect(page.getByTestId(`synthesis-attribute-${missing}`)).toContainText(
      app.t("interviews.recorded.synthesis.unrated"),
    );
    await page.getByTestId("interview-use-draft").click();
    await expect(page.getByTestId(`scorecard-note-${attribute}`)).toHaveValue("Described the design tradeoff.");
    await expect(page.getByTestId(`scorecard-rating-${attribute}-yes`).locator("input")).toBeChecked();
    await expect(page.getByTestId(`scorecard-note-${missing}`)).toHaveValue("");
    await expect(page.locator(`input[name="rating-${missing}"]:checked`)).toHaveCount(0);
    // Keep the same account and cache through removal, a denied revisit and the late POST.
    await page.getByTestId("scorecard-close").click();
    const late = await holdRequest(page, synthesisUrl, (_body, method) => method === "POST");
    await page.getByTestId("interview-request-synthesis").click();
    await late.answered;
    try {
      await page.getByTestId("nav-interviews").click();
      await expect(page.getByTestId("page-interviews")).toBeVisible();
      await setPanel([]);
      app.monitor.expectErrorResponse({ url: detailUrl, status: 403 });
      await page.goBack();
      await expect(page.getByTestId("forbidden-page")).toBeVisible();
      await expectCleared();
    } finally {
      const recheck = page.waitForResponse((r) => r.url() === detailUrl && r.status() === 403);
      await late.release();
      await recheck;
    }
    await expect(page.getByTestId("forbidden-page")).toBeVisible();
    await expectCleared();

    const confirmDraft = async () => {
      await setPanel([panelist.id, manager.id]);
      await app.open(panelPath);
      await page.getByTestId("interview-use-draft").click({ timeout: 30_000 });
      const submit = page.getByTestId("scorecard-submit");
      await expect(submit).toBeDisabled();
      await page.getByTestId("scorecard-recommendation-choice-yes").click();
      await submit.click();
      await expect(page.getByTestId("scorecard-confirm-dialog")).toBeVisible();
    };
    await confirmDraft();
    await setPanel([]);
    const submitUrl = new URL(`${application}/stages/${stage}/scorecard`, origin).href;
    app.monitor.expectErrorResponse({ url: submitUrl, status: 403 });
    app.monitor.expectErrorResponse({ url: scorecardsUrl, status: 404 });
    const denied = page.waitForResponse((r) => r.url() === submitUrl && r.status() === 403);
    const detail = await holdRequest(page, detailUrl, (_body, method) => method === "GET");
    await page.getByTestId("scorecard-confirm").click();
    expect((await (await denied).json()).type).toBe("urn:talvoro:problem:not-a-panelist");
    await detail.answered;
    try {
      await expectCleared();
    } finally {
      await detail.release();
    }
    await expect(page.getByTestId("forbidden-page")).toBeVisible();
    await expectCleared();
    await confirmDraft();
  } finally {
    await staff.dispose();
  }
  const response = page.waitForResponse((r) => r.url().endsWith("/scorecard") && r.request().method() === "POST");
  await page.getByTestId("scorecard-confirm").click();
  const submitted = await response;
  expect(submitted.ok()).toBe(true);
  expect(submitted.request().postDataJSON().ratings).toEqual([
    { attribute_id: attribute, rating: "yes", note: "Described the design tradeoff." },
    { attribute_id: missing, rating: null, note: null },
  ]);
  await expect(page.getByTestId("interview-use-draft")).toHaveCount(0);
  await expect(page.getByTestId("scorecard-sheet")).toHaveCount(0);
  await expect(page.getByTestId(`synthesis-attribute-${attribute}`)).toBeVisible();
});
