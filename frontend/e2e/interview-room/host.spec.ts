import { expect, type Page } from "@playwright/test";

import { animationsFinished, findContrastFailures } from "../support/audits";
import { translate } from "../support/locale-bundles";
import { fixtureTest } from "./fixture-server";

const test = fixtureTest("host-fixture.tsx");

// The fake microphone stays local to this file.
test.use({
  permissions: ["microphone"],
  launchOptions: { args: ["--use-fake-ui-for-media-stream", "--use-fake-device-for-media-stream"] },
});

type Media = {
  constraints: MediaStreamConstraints[];
  tracks: MediaStreamTrack[];
  /** One entry per recorder started: whether it has produced audio. */
  recorded: boolean[];
};

/** Records what the room asks the browser for, and the tracks it is given. */
async function watchMicrophone(page: Page) {
  await page.addInitScript(() => {
    const media: Media = { constraints: [], tracks: [], recorded: [] };
    Object.assign(window, { media });
    const request = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
    navigator.mediaDevices.getUserMedia = async (constraints = {}) => {
      media.constraints.push(constraints);
      const stream = await request(constraints);
      media.tracks.push(...stream.getTracks());
      return stream;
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

const liveTracks = (page: Page) =>
  page.evaluate(
    () => (window as unknown as { media: Media }).media.tracks.filter((track) => track.readyState === "live").length,
  );
const calls = (page: Page) => page.evaluate(() => window.port.calls);

async function record(page: Page) {
  const button = page.getByTestId("room-answer");
  const next = await page.evaluate(() => (window as unknown as { media: Media }).media.recorded.length);
  await button.click();
  await expect(page.getByTestId("room-answer-status")).not.toBeEmpty();
  // A clip needs media: wait for the answer's recorder to hand over audio.
  await page.waitForFunction((index) => (window as unknown as { media: Media }).media.recorded[index], next);
  await button.click();
}

async function check(page: Page) {
  await page.getByTestId("room-check").click();
  await expect(page.getByTestId("room-official")).toBeEnabled();
}

test("practice, then an official attempt with a failed answer and a failed upload", async ({
  page,
  open,
  appLocale,
}, testInfo) => {
  await watchMicrophone(page);
  await open();
  await check(page);
  expect(await liveTracks(page)).toBe(0);

  await page.getByTestId("room-practice").click();
  await record(page);
  await page.getByTestId("room-answer").click();
  await expect(page.getByTestId("room-heard")).toContainText("I planned the work.");
  await expect(page.getByTestId("room-upload")).toBeHidden();
  expect(await liveTracks(page)).toBe(0);
  await page.getByTestId("room-back").click();
  await expect(page.getByTestId("room-practice-count")).toHaveText(
    translate(appLocale, "roomAttempt.practice.used", { used: "1", max: "3" }),
  );

  await page.getByTestId("room-official").click();
  await record(page);
  await page.getByTestId("room-answer").click();
  await expect(page.getByTestId("room-answer-status")).toHaveText(translate(appLocale, "roomAttempt.sendFailed"));
  await page.getByTestId("room-answer").click();
  await expect(page.getByTestId("room-upload")).toHaveText(translate(appLocale, "roomAttempt.upload.failed"));
  await expect(page.getByTestId("room-limited-seeking")).toBeHidden();
  await animationsFinished(page);
  await page.screenshot({ path: testInfo.outputPath("upload-failed.png"), fullPage: true });
  expect(await findContrastFailures(page)).toEqual([]);
  await page.getByTestId("room-upload-retry").click();
  await expect(page.getByTestId("room-upload")).toHaveText(translate(appLocale, "roomAttempt.upload.uploaded"));

  const sent = await page.evaluate(() => ({
    turns: window.port.turns,
    sameBlob: window.port.uploads[0] === window.port.uploads[1],
  }));
  expect(sent.turns[2]).toEqual(sent.turns[1]);
  expect(sent.sameBlob).toBe(true);
  expect(await calls(page)).toEqual([
    "start:practice",
    "answer",
    "read",
    "start:official",
    "answer",
    "answer",
    "read",
    "upload",
    "upload",
  ]);
  const constraints = await page.evaluate(() => (window as unknown as { media: Media }).media.constraints);
  expect(constraints).toEqual(constraints.map(() => ({ audio: true, video: false })));
  expect(await liveTracks(page)).toBe(0);
});

test("withdrawal during recording stops the microphone and sends nothing", async ({ page, open }, testInfo) => {
  await watchMicrophone(page);
  await open();
  await check(page);
  await page.getByTestId("room-official").click();
  await page.getByTestId("room-answer").click();
  await expect(page.getByTestId("room-answer-status")).not.toBeEmpty();
  expect(await liveTracks(page)).toBe(1);
  await page.screenshot({ path: testInfo.outputPath("recording.png"), fullPage: true });
  await page.getByTestId("human").click();
  await expect(page.getByTestId("room-attempt")).toBeHidden();
  expect(await liveTracks(page)).toBe(0);
  expect(await calls(page)).toEqual(["start:official"]);
});
