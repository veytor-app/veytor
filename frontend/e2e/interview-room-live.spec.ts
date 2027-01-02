import type { Page } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { RouterContext } from "../src/router";
import { expect, test } from "./support/app-test";
import { animationsFinished, findContrastFailures } from "./support/audits";
import { translate } from "./support/locale-bundles";

// The fake microphone stays local to this file.
test.use({
  trace: "off",
  permissions: ["microphone"],
  launchOptions: { args: ["--use-fake-ui-for-media-stream", "--use-fake-device-for-media-stream"] },
});

type Room = components["schemas"]["InterviewRoom"];
type Attempt = components["schemas"]["Attempt"];

const attempt: Attempt = {
  id: "00000000-0000-4000-8000-000000000001",
  mode: "official",
  number: 1,
  status: "in_progress",
  started_at: "2099-01-01T00:00:00Z",
  server_now: "2099-01-01T00:00:00Z",
  deadline_at: "2099-01-01T00:30:00Z",
  question: { question_id: "00000000-0000-4000-8000-000000000002", kind: "question", text: "What did you do?" },
  answered: 0,
  total: 2,
};

const room = (locale: string): Room => ({
  organization_name: "Northwind",
  job_title: "Engineer",
  locale,
  status: "invited",
  notices: {
    ai_disclosure: { version: 1, sha256: "a".repeat(64), text: "AI notice" },
    privacy: { version: 2, sha256: "b".repeat(64), text: "Privacy notice" },
    interview_recording: { version: 3, sha256: "c".repeat(64), text: "Recording notice" },
  },
  consent: "active",
  attempts: { practice_used: 0, official_used: 0, max_practice: 3, max_official: 2 },
  current_attempt: null,
  expires_at: "2099-01-01T00:00:00Z",
});

const problem = (status: number, name: string) => ({
  status,
  contentType: "application/problem+json",
  json: { type: `urn:talvoro:problem:${name}`, status, title: name },
});

/** Keeps the tracks the room is given, so a test can see that the microphone was released. */
async function watchMicrophone(page: Page) {
  await page.addInitScript(() => {
    const tracks: MediaStreamTrack[] = [];
    const recorded: boolean[] = [];
    Object.assign(window, { tracks, recorded });
    const request = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
    navigator.mediaDevices.getUserMedia = async (constraints) => {
      const stream = await request(constraints);
      tracks.push(...stream.getTracks());
      return stream;
    };
    const start = MediaRecorder.prototype.start;
    MediaRecorder.prototype.start = function (timeslice) {
      const index = recorded.push(false) - 1;
      this.addEventListener("dataavailable", ({ data }) => {
        if (data.size) recorded[index] = true;
      });
      start.call(this, timeslice);
    };
  });
}

const liveTracks = (page: Page) =>
  page.evaluate(
    () =>
      (window as unknown as { tracks: MediaStreamTrack[] }).tracks.filter((track) => track.readyState === "live")
        .length,
  );

async function open(page: Page, current: () => Room) {
  await watchMicrophone(page);
  await page.route("**/v1/interview-room", (route) => route.fulfill({ json: current() }));
  await page.goto("/interview-room/open#token=synthetic");
}

async function startOfficial(page: Page) {
  await page.getByTestId("room-check").click();
  await page.getByTestId("room-official").click();
}

/** Records one answer, once the answer's recorder has handed over audio. */
async function record(page: Page) {
  const button = page.getByTestId("room-answer");
  // The official recorder starts with the first answer's.
  await button.click();
  await expect(page.getByTestId("room-answer-status")).not.toBeEmpty();
  await page.waitForFunction(() => {
    const { recorded } = window as unknown as { recorded: boolean[] };
    return recorded.length > 0 && recorded.every(Boolean);
  });
  await button.click();
}

test("an official attempt sends the answer parts and the WebM recording", async ({ page, appLocale }, testInfo) => {
  const uploads: { type: string; authorization: string; bytes: number }[] = [];
  const parts: string[] = [];
  await page.route("**/v1/interview-room/attempts", (route) => route.fulfill({ status: 201, json: attempt }));
  await page.route("**/answers", (route) => {
    const body = route.request().postDataBuffer()?.toString("latin1") ?? "";
    parts.push(...[...body.matchAll(/; name="([^"]+)"/g)].map((match) => match[1] ?? ""));
    expect(body).toContain("Content-Type: audio/webm\r\n");
    return route.fulfill({
      json: { heard: "I led it.", next: null, attempt: { ...attempt, answered: 1, status: "completed" } },
    });
  });
  await page.route("**/recording", (route) => {
    const request = route.request();
    uploads.push({
      type: request.headers()["content-type"] ?? "",
      authorization: request.headers().authorization ?? "",
      bytes: request.postDataBuffer()?.length ?? 0,
    });
    return route.fulfill({ status: 204 });
  });
  await open(page, () => room(appLocale));
  await startOfficial(page);
  await expect(page.getByTestId("room-question")).toBeVisible();
  await animationsFinished(page);
  expect(await findContrastFailures(page)).toEqual([]);
  await page.screenshot({ path: testInfo.outputPath("attempt.png"), fullPage: true });
  await record(page);
  await page.getByTestId("room-answer").click();
  await expect(page.getByTestId("room-heard")).toContainText("I led it.");
  await expect.poll(() => uploads.length).toBe(1);
  expect(parts).toEqual(["client_turn_id", "question_id", "start_ms", "end_ms", "audio"]);
  expect(uploads[0]).toMatchObject({ type: "audio/webm", authorization: "Interview synthetic" });
  expect(uploads[0]?.bytes).toBeGreaterThan(0);
  expect(await liveTracks(page)).toBe(0);
});

test("an invalid link during an attempt shows the invalid invitation", async ({ page, appLocale, monitor }) => {
  let revoked = false;
  monitor.expectErrorResponse({ url: /\/v1\/interview-room(\/attempts)?$/, status: 401 });
  await page.route("**/v1/interview-room/attempts", (route) => {
    revoked = true;
    return route.fulfill({ status: 401 });
  });
  await watchMicrophone(page);
  await page.route("**/v1/interview-room", (route) =>
    revoked ? route.fulfill({ status: 401 }) : route.fulfill({ json: room(appLocale) }),
  );
  await page.goto("/interview-room/open#token=synthetic");
  await startOfficial(page);
  await expect(page.getByTestId("interview-room-invalid")).toBeVisible();
  expect(await liveTracks(page)).toBe(0);
});

test("lapsed consent returns to the consent step", async ({ page, appLocale, monitor }) => {
  let consent: Room["consent"] = "active";
  monitor.expectErrorResponse({ url: /\/v1\/interview-room\/attempts$/, status: 409 });
  await page.route("**/v1/interview-room/attempts", (route) => {
    consent = "none";
    return route.fulfill(problem(409, "consent-required"));
  });
  await open(page, () => ({ ...room(appLocale), consent }));
  await startOfficial(page);
  await expect(page.getByTestId("interview-room-consent")).toBeVisible();
  await expect(page.getByTestId("room-setup")).toHaveCount(0);
  expect(await liveTracks(page)).toBe(0);
});

test("choosing a human interview during a recording releases the microphone", async ({ page, appLocale }) => {
  const sent: string[] = [];
  page.on("request", (request) => {
    if (/\/(answers|recording)$/.test(request.url())) sent.push(request.url());
  });
  await page.route("**/v1/interview-room/attempts", (route) => route.fulfill({ status: 201, json: attempt }));
  await page.route("**/v1/interview-room/opt-out", (route) => route.fulfill({ json: { status: "opted_out" } }));
  await open(page, () => room(appLocale));
  await startOfficial(page);
  await page.getByTestId("room-answer").click();
  await expect(page.getByTestId("room-answer-status")).not.toBeEmpty();
  expect(await liveTracks(page)).toBe(1);
  await page.getByTestId("interview-room-human").click();
  await page.getByTestId("interview-room-confirm").click();
  await expect(page.getByTestId("interview-room-opted-out")).toBeVisible();
  expect(await liveTracks(page)).toBe(0);
  expect(sent).toEqual([]);
});

/** Reads the room again the way nothing in the page does yet, and lets the page show the outcome. */
const refetch = (page: Page) =>
  page.evaluate(async () => {
    const router = (window as unknown as { __TSR_ROUTER__: { options: { context: RouterContext } } }).__TSR_ROUTER__;
    await router.options.context.queryClient.refetchQueries({ queryKey: ["interview-room"] });
    await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
  });

/** Serves the room, or the failure a test asks for in its place. */
async function openRefetchable(page: Page, locale: string) {
  const server = { room: room(locale), failure: undefined as number | "network" | undefined };
  await watchMicrophone(page);
  await page.route("**/v1/interview-room", (route) => {
    if (server.failure === "network") return route.abort();
    return server.failure ? route.fulfill({ status: server.failure }) : route.fulfill({ json: server.room });
  });
  await page.goto("/interview-room/open#token=synthetic");
  return server;
}

test("a room refetch keeps a recording attempt", async ({ page, appLocale, monitor }) => {
  const url = /\/v1\/interview-room$/;
  await page.route("**/v1/interview-room/attempts", (route) => route.fulfill({ status: 201, json: attempt }));
  const server = await openRefetchable(page, appLocale);
  await startOfficial(page);
  await page.getByTestId("room-answer").click();
  await expect(page.getByTestId("room-answer-status")).not.toBeEmpty();
  const recording = (await page.getByTestId("room-answer-status").textContent()) ?? "";
  const kept = async () => {
    await expect(page.getByTestId("room-answer-status")).toHaveText(recording);
    expect(await liveTracks(page)).toBe(1);
    // The official recorder and the answer's: no new ones.
    expect(await page.evaluate(() => (window as unknown as { recorded: boolean[] }).recorded.length)).toBe(2);
  };
  server.room = { ...server.room, job_title: "Senior engineer" };
  await refetch(page);
  await expect(page.getByRole("heading", { name: "Senior engineer" })).toBeVisible();
  await kept();
  for (const failure of ["network", 429, 503] as const) {
    if (failure !== "network") monitor.expectErrorResponse({ url, status: failure });
    server.failure = failure;
    await refetch(page);
    await kept();
    await expect(page.getByTestId("interview-room-error")).toHaveCount(0);
  }
});

test("a room refetch keeps a recording upload", async ({ page, appLocale, monitor }) => {
  let release = () => {};
  const held = new Promise<void>((done) => {
    release = done;
  });
  let uploads = 0;
  await page.route("**/v1/interview-room/attempts", (route) => route.fulfill({ status: 201, json: attempt }));
  await page.route("**/answers", (route) =>
    route.fulfill({
      json: { heard: "I led it.", next: null, attempt: { ...attempt, answered: 1, status: "completed" } },
    }),
  );
  await page.route("**/recording", async (route) => {
    uploads++;
    await held;
    await route.fulfill({ status: 204 });
  });
  const server = await openRefetchable(page, appLocale);
  await startOfficial(page);
  await record(page);
  await page.getByTestId("room-answer").click();
  await expect.poll(() => uploads).toBe(1);
  const upload = page.getByTestId("room-upload");
  await expect(upload).toHaveText(translate(appLocale, "roomAttempt.upload.uploading"));
  // The server already counts the interview as over.
  server.room = { ...server.room, status: "completed", job_title: "Senior engineer" };
  await refetch(page);
  await expect(page.getByRole("heading", { name: "Senior engineer" })).toBeVisible();
  await expect(upload).toHaveText(translate(appLocale, "roomAttempt.upload.uploading"));
  monitor.expectErrorResponse({ url: /\/v1\/interview-room$/, status: 503 });
  server.failure = 503;
  await refetch(page);
  await expect(upload).toHaveText(translate(appLocale, "roomAttempt.upload.uploading"));
  release();
  await expect(upload).toHaveText(translate(appLocale, "roomAttempt.upload.uploaded"));
  expect(uploads).toBe(1);
});

for (const [status, state] of [
  [401, "invalid"],
  [403, "unavailable"],
] as const) {
  test(`a ${status} room refetch closes a recording attempt`, async ({ page, appLocale, monitor }) => {
    await page.route("**/v1/interview-room/attempts", (route) => route.fulfill({ status: 201, json: attempt }));
    const server = await openRefetchable(page, appLocale);
    await startOfficial(page);
    await page.getByTestId("room-answer").click();
    await expect(page.getByTestId("room-answer-status")).not.toBeEmpty();
    monitor.expectErrorResponse({ url: /\/v1\/interview-room$/, status });
    server.failure = status;
    await refetch(page);
    await expect(page.getByTestId(`interview-room-${state}`)).toBeVisible();
    await expect(page.getByTestId("room-answer")).toHaveCount(0);
    expect(await liveTracks(page)).toBe(0);
  });
}

for (const action of ["consent", "opt-out"] as const) {
  test(`a 403 from ${action} says the room is unavailable`, async ({ page, appLocale, monitor }) => {
    const url = new RegExp(`/v1/interview-room/${action}$`);
    monitor.expectErrorResponse({ url, status: 403 });
    await page.route(url, (route) => route.fulfill(problem(403, "enterprise-feature")));
    await page.route("**/v1/interview-room/attempts", (route) => route.fulfill({ status: 201, json: attempt }));
    await open(page, () => ({ ...room(appLocale), consent: action === "consent" ? "none" : "active" }));
    if (action === "consent") {
      await page.getByTestId("interview-room-consent").click();
    } else {
      await startOfficial(page);
      await page.getByTestId("room-answer").click();
      await expect(page.getByTestId("room-answer-status")).not.toBeEmpty();
      expect(await liveTracks(page)).toBe(1);
      await page.getByTestId("interview-room-human").click();
      await page.getByTestId("interview-room-confirm").click();
    }
    await expect(page.getByTestId("interview-room-unavailable")).toHaveText(
      translate(appLocale, "interviewRoom.unavailable"),
    );
    // No staff page or link, and nothing left to choose or attempt.
    await expect(page.getByTestId("interview-room").getByRole("link")).toHaveCount(0);
    await expect(page.getByTestId("interview-room").getByRole("button")).toHaveCount(0);
    await expect(page.getByTestId("interview-room-attempt")).toHaveCount(0);
    await animationsFinished(page);
    expect(await findContrastFailures(page)).toEqual([]);
    expect(await liveTracks(page)).toBe(0);
  });
}
