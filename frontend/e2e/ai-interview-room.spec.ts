// The AI interview journey (interviews spec §9 S5 AC 6), against the Enterprise API: a recruiter sends
// the interview, the candidate takes it in the public room from the emailed link, and staff read it.
// Nothing is stubbed. The job title names the fake provider's script of answers (ADR 0026 A7).
import { type APIRequestContext, type Page, request } from "@playwright/test";

import type { AnswerResult } from "../src/components/interview-room/port";
import type { components } from "../src/lib/api-types.gen";
import { interviewAccountFor } from "./support/accounts";
import { type AppDriver, expect, test } from "./support/app-test";
import { enterpriseAppOrigin } from "./support/editions";
import { emailedInterviewLink, linkToken, waitForSubject } from "./support/mailpit";
import { openJob } from "./support/pipeline-job";
import { type CreatedUser, OwnerApi, signInAs, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";

type Schema = components["schemas"];

// The fake microphone stays local to this file.
test.use({
  baseURL: enterpriseAppOrigin(),
  // The trace would keep the interview link's token.
  trace: "off",
  permissions: ["microphone"],
  launchOptions: { args: ["--use-fake-ui-for-media-stream", "--use-fake-device-for-media-stream"] },
});

const JOB_TITLE = "Backend Engineer [[interview-script:interview-room-journey]]";
/** Five planned questions, each with at most one follow-up (the fake provider's script). */
const QUESTIONS = 5;
const ATTRIBUTE = "00000000-0000-4000-8000-000000000010";

type Media = { constraints: MediaStreamConstraints[]; recorded: boolean[] };

/** Keeps what the room asks the browser for, and whether each recorder has handed over audio. */
async function watchMedia(page: Page) {
  await page.addInitScript(() => {
    const media: Media = { constraints: [], recorded: [] };
    Object.assign(window, { media });
    const ask = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
    navigator.mediaDevices.getUserMedia = (constraints) => {
      media.constraints.push(constraints ?? {});
      return ask(constraints);
    };
    const start = MediaRecorder.prototype.start;
    MediaRecorder.prototype.start = function (timeslice) {
      const index = media.recorded.push(false) - 1;
      this.addEventListener("dataavailable", ({ data }) => {
        if (data.size) media.recorded[index] = true;
      });
      start.call(this, timeslice);
    };
  });
}

async function expectAudioOnly(page: Page) {
  const asked = await page.evaluate(() => (window as unknown as { media: Media }).media.constraints);
  expect(asked.length).toBeGreaterThan(0);
  for (const constraints of asked) {
    expect(constraints.audio).toBeTruthy();
    expect(constraints.video).toBe(false);
  }
}

/** A job with a scorecard, a candidate who consented to nothing yet, and the people who read along. */
async function arrange(app: AppDriver, project: string) {
  const { page } = app;
  const account = interviewAccountFor(project);
  const origin = app.monitor.appOrigin;
  const headers = { Origin: origin };
  const owner = await OwnerApi.signIn(origin, account);
  const unit = await owner.createUnit(`AI interview ${randomUUID().slice(0, 8)}`);
  const recruiter = await owner.createUser("room-recruiter", "member", [{ business_unit_id: unit, role: "recruiter" }]);
  const manager = await owner.createUser("room-manager", "member", [
    { business_unit_id: unit, role: "hiring_manager" },
  ]);
  const panelist = await owner.createUser("room-panel", "member", [{ business_unit_id: unit, role: "interviewer" }]);
  const email = uniqueEmail(account, "room");
  const candidate = await owner.createCandidate(unit, { fullName: "Jordan Example", email, locale: app.locale });
  await owner.dispose();
  const job = await openJob(app, unit, recruiter, manager, undefined, undefined, { title: JOB_TITLE });
  const created = await page.request.post(`${job.url}/applications`, { headers, data: { candidate_id: candidate } });
  expect(created.status()).toBe(201);
  const card: Schema["PipelineApplicationCard"] = await created.json();
  const application = `/v1/business-units/${unit}/applications/${card.id}`;
  const stage = job.stage("interview");
  const template = await page.request.put(`${job.url}/stages/${stage}/scorecard-template`, {
    headers,
    data: { attributes: [{ id: ATTRIBUTE, name: "Teamwork", description: "", criterion_id: null }] },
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
  return { account, origin, unit, recruiter, panelist, email, job, card, application, stage };
}

type Scene = Awaited<ReturnType<typeof arrange>>;

/** Sends the AI interview from the drawer and returns its ID. */
async function send(app: AppDriver, scene: Scene) {
  const { page } = app;
  await app.open(scene.job.path);
  await page.getByTestId(`application-open-${scene.card.id}`).click();
  await expect(page.getByTestId("ai-interview")).toBeVisible();
  await page.getByTestId("ai-stage").click();
  await page.getByTestId(`ai-stage-${scene.stage}`).click();
  await page.getByTestId("ai-questions").fill(String(QUESTIONS));
  await page.getByTestId("ai-days").fill("7");
  const sent = page.waitForResponse(
    (response) => response.url().endsWith("/recorded-interviews/ai") && response.request().method() === "POST",
  );
  await page.getByTestId("ai-send").click();
  const response = await sent;
  expect(response.status()).toBe(201);
  const interview: Schema["Interview"] = await response.json();
  await expect(page.getByTestId("ai-notice")).toContainText(app.t("interviews.ai.sent"));
  await expect(page.getByTestId(`ai-interview-${interview.id}`)).toContainText(app.t("interviews.ai.states.invited"));
  return interview.id;
}

/** A staff session of its own, which stays signed in while the candidate uses the page. */
async function staffReader(page: Page, scene: Scene): Promise<APIRequestContext> {
  return request.newContext({ baseURL: scene.origin, storageState: await page.request.storageState() });
}

/** Opens the emailed link as the candidate: no staff session, the token out of the address bar. */
async function openRoom(app: AppDriver, link: URL) {
  const { page } = app;
  await page.context().clearCookies();
  app.signedOut();
  await page.goto("about:blank");
  await page.goto(link.href);
  await expect(page.getByTestId("interview-room")).toBeVisible();
  await expect.poll(() => new URL(page.url()).hash).toBe("");
  await app.expectTheme(app.theme);
  await expect(page.locator("html")).toHaveAttribute("lang", app.locale);
}

const human = (page: Page) => expect(page.getByTestId("interview-room-human")).toBeVisible();

async function consent(app: AppDriver) {
  const { page } = app;
  for (const notice of ["ai_disclosure", "privacy", "interview_recording"]) {
    await expect(page.getByTestId(`interview-room-${notice}`)).toBeVisible();
  }
  await expect(page.getByTestId("interview-room-consent-status")).toHaveAttribute("data-status", "none");
  await human(page);
  await page.getByTestId("interview-room-consent").click();
  await expect(page.getByTestId("interview-room-consent-status")).toHaveAttribute("data-status", "active");
}

async function checkMicrophone(app: AppDriver) {
  const { page } = app;
  await page.getByTestId("room-check").click();
  await expect(page.getByTestId("room-check-status")).toHaveText(app.t("roomAttempt.checkPassed"));
}

async function expectUsed(app: AppDriver, practice: number, official: number) {
  for (const [mode, used, max] of [
    ["practice", practice, 3],
    ["official", official, 2],
  ] as const) {
    await expect(app.page.getByTestId(`room-${mode}-count`)).toHaveText(
      app.t(`roomAttempt.${mode}.used`, { used: String(used), max: String(max) }),
    );
  }
}

/** Records and sends one answer, and returns the server's result. */
async function answer(app: AppDriver) {
  const { page } = app;
  const button = page.getByTestId("room-answer");
  const status = page.getByTestId("room-answer-status");
  await human(page);
  await button.click();
  await expect(status).toHaveText(app.t("roomAttempt.recording"));
  await page.waitForFunction(() => {
    const { recorded } = (window as unknown as { media: Media }).media;
    return recorded.length > 0 && recorded.every(Boolean);
  });
  await button.click();
  await expect(status).toHaveText(app.t("roomAttempt.recorded"));
  const sent = page.waitForResponse(
    (response) => response.url().endsWith("/answers") && response.request().method() === "POST",
  );
  await button.click();
  const response = await sent;
  expect(response.status()).toBe(200);
  const result: AnswerResult = await response.json();
  await expect(page.getByTestId("room-heard-text")).toHaveText(result.heard);
  return result;
}

async function endAttempt(page: Page) {
  await page.getByTestId("room-end").click();
  await page.getByTestId("room-end-confirm").click();
  await expect(page.getByTestId("room-done")).toBeVisible();
}

async function expectUploaded(app: AppDriver) {
  await expect(app.page.getByTestId("room-upload")).toHaveText(app.t("roomAttempt.upload.uploaded"));
  await human(app.page);
}

/** The panelist, who cannot read candidates, sees the consent state the candidate gave. */
async function expectPanelistConsent(app: AppDriver, panelist: CreatedUser) {
  const { page } = app;
  await signInAs(page, app.monitor.appOrigin, panelist);
  app.signedIn();
  await app.open("/interviews");
  await page.getByTestId(/^interviews-request-/).click();
  await expect(page.getByTestId("interview-consent")).toHaveAttribute("data-status", "active");
}

test("the candidate practices, takes both official attempts, and staff jump to a cited answer", async ({
  app,
  page,
}, info) => {
  test.setTimeout(420_000);
  await watchMedia(page);
  const scene = await arrange(app, info.project.name);
  const id = await send(app, scene);
  const staff = await staffReader(page, scene);
  const detail = `/v1/business-units/${scene.unit}/recorded-interviews/${id}`;
  const attempts = async () => {
    const response = await staff.get(detail);
    expect(response.status()).toBe(200);
    return ((await response.json()) as Schema["Interview"]).attempts;
  };
  const link = await emailedInterviewLink(scene.email, 2);

  try {
    await test.step("consent and check the microphone", async () => {
      await openRoom(app, link);
      await consent(app);
      await checkMicrophone(app);
      await expectUsed(app, 0, 0);
      await human(page);
    });

    await test.step("a practice attempt leaves the official attempts alone", async () => {
      await page.getByTestId("room-practice").click();
      expect((await answer(app)).attempt.status).toBe("completed");
      await expect(page.getByTestId("room-done")).toBeVisible();
      await human(page);
      await page.getByTestId("room-back").click();
      await expectUsed(app, 1, 0);
      expect(await attempts()).toMatchObject({ practice_used: 1, official_used: 0 });
    });

    await test.step("an official attempt ended early counts", async () => {
      await checkMicrophone(app);
      await page.getByTestId("room-official").click();
      expect((await answer(app)).attempt.status).toBe("in_progress");
      await endAttempt(page);
      await expectUploaded(app);
      await page.getByTestId("room-back").click();
      await expectUsed(app, 1, 1);
      expect(await attempts()).toMatchObject({ practice_used: 1, official_used: 1 });
    });

    await test.step("the second official attempt is completed", async () => {
      await checkMicrophone(app);
      await page.getByTestId("room-official").click();
      let status: Schema["Attempt"]["status"] = "in_progress";
      for (let sent = 0; status === "in_progress" && sent < QUESTIONS * 2; sent += 1) {
        const result = await answer(app);
        status = result.attempt.status;
        if (result.next) await expect(page.getByTestId("room-question")).toHaveText(result.next.text);
      }
      expect(status).toBe("completed");
      await expect(page.getByTestId("room-done")).toBeVisible();
      await expect(page.getByTestId("room-finished")).toBeVisible();
      await expectUploaded(app);
      await expectAudioOnly(page);
    });

    await test.step("another attempt is refused", async () => {
      await openRoom(app, link);
      await expect(page.getByTestId("interview-room-ended")).toBeVisible();
      await expect(page.getByTestId("room-official")).toHaveCount(0);
      const refused = await page.request.post("/v1/interview-room/attempts", {
        headers: { Origin: scene.origin, Authorization: `Interview ${linkToken(link)}` },
        data: { mode: "official" },
      });
      expect(refused.status()).toBe(409);
    });

    await test.step("staff read the counters and jump from a citation to the recording", async () => {
      await signInAs(page, scene.origin, scene.recruiter);
      app.signedIn();
      await app.open(scene.job.path);
      await page.getByTestId(`application-open-${scene.card.id}`).click();
      await expect(page.getByTestId(`ai-practice-${id}`)).toHaveText(
        app.t("interviews.ai.used", { used: "1", max: "3" }),
      );
      await expect(page.getByTestId(`ai-official-${id}`)).toHaveText(
        app.t("interviews.ai.used", { used: "2", max: "2" }),
      );
      await page.getByTestId(`interview-open-${id}`).click();
      await expect(page.getByTestId("interview-transcript")).toBeVisible();
      const citation = page.getByTestId(new RegExp(`^interview-citation-${ATTRIBUTE}-`)).last();
      await expect(citation).toBeVisible({ timeout: 60_000 });
      const segmentId = Number((await citation.getAttribute("data-testid"))?.split("-").at(-3));
      const response = await staff.get(`${detail}/transcript`);
      expect(response.status()).toBe(200);
      const { segments }: Schema["Transcript"] = await response.json();
      const cited = segments.find((segment) => segment.segment_id === segmentId);
      if (!cited) throw new Error("The citation names no segment of the transcript.");
      // The first segment starts at zero, where an unmoved player already is.
      expect(cited.start_ms).toBeGreaterThan(0);
      const player = page.getByTestId("interview-player");
      await expect.poll(() => player.evaluate((video: HTMLVideoElement) => video.readyState)).toBeGreaterThan(0);
      await citation.click();
      await expect
        .poll(() =>
          player.evaluate(
            (video: HTMLVideoElement, start) =>
              video.seeking ? Number.MAX_VALUE : Math.abs(video.currentTime - start),
            cited.start_ms / 1000,
          ),
        )
        .toBeLessThanOrEqual(0.25);
    });

    await test.step("a panelist sees the consent state", async () => {
      await expectPanelistConsent(app, scene.panelist);
    });
  } finally {
    await staff.dispose();
  }
});

test("the candidate chooses a human interview", async ({ app, page }, info) => {
  test.setTimeout(240_000);
  const scene = await arrange(app, info.project.name);
  const id = await send(app, scene);
  await openRoom(app, await emailedInterviewLink(scene.email, 2));
  await consent(app);
  await page.getByTestId("interview-room-human").click();
  await page.getByTestId("interview-room-confirm").click();
  await expect(page.getByTestId("interview-room-opted-out")).toBeVisible();

  await signInAs(page, scene.origin, scene.recruiter);
  app.signedIn();
  await app.open(scene.job.path);
  await page.getByTestId(`application-open-${scene.card.id}`).click();
  await expect(page.getByTestId(`ai-interview-${id}`)).toContainText(app.t("interviews.ai.states.opted_out"));
  // The pt-BR emails of this epic all have the subject "Veytor"; the body tells them apart.
  const notice = await waitForSubject(
    scene.recruiter.email,
    app.locale === "en-US" ? "Human interview requested" : "Veytor",
  );
  expect(notice).toContain(JOB_TITLE);
  expect(notice).not.toContain("/interview-room/");
});
