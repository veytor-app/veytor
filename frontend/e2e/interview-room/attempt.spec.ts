import { expect, type Page } from "@playwright/test";
import tailwindcss from "@tailwindcss/vite";
import { createServer } from "vite";

import type { AttemptViewState } from "../../src/components/interview-room/types";
import { test as base } from "../support/app-test";
import { animationsFinished, findContrastFailures } from "../support/audits";
import { translate } from "../support/locale-bundles";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

type Running = Extract<AttemptViewState, { screen: "attempt" }>;

const test = base.extend<{ open: (scenario?: string) => Promise<void> }, { origin: string }>({
  origin: [
    // biome-ignore lint/correctness/noEmptyPattern: Playwright requires a destructured fixture argument.
    async ({}, use) => {
      const cacheDir = await mkdtemp(join(tmpdir(), "room-attempt-"));
      const server = await createServer({
        root: join(import.meta.dirname, "../.."),
        configFile: false,
        cacheDir,
        optimizeDeps: { entries: ["e2e/interview-room/fixture.tsx"] },
        plugins: [tailwindcss()],
        resolve: { tsconfigPaths: true },
        server: { host: "127.0.0.1", port: 0, strictPort: true, hmr: false },
      });
      try {
        await server.listen();
        const address = server.httpServer?.address();
        if (!address || typeof address === "string") throw new Error("Missing fixture server address");
        await use(`http://127.0.0.1:${address.port}`);
      } finally {
        await server.close();
        await rm(cacheDir, { recursive: true, force: true });
      }
    },
    { scope: "worker" },
  ],
  open: async ({ page, origin, appLocale, appTheme }, use) => {
    await page.route("**/fixture.html*", (route) =>
      route.fulfill({
        contentType: "text/html",
        body: '<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1"><body><div id="root"></div><script type="module" src="/e2e/interview-room/fixture.tsx"></script>',
      }),
    );
    await use(async (scenario = "setup") => {
      await page.goto(`${origin}/fixture.html?locale=${appLocale}&scenario=${scenario}`);
      await expect(page.locator("html")).toHaveClass(appTheme);
      await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
      await expect(page.getByTestId("human")).toBeVisible();
    });
  },
});

async function show(page: Page, state: AttemptViewState) {
  await page.evaluate((next) => window.room.show(next), state);
}

const calls = (page: Page) => page.evaluate(() => window.room.calls);

function running(answer: Running["answer"], change: Partial<Running["attempt"]> = {}, heard?: string): Running {
  return {
    screen: "attempt",
    receivedAt: 0,
    answer,
    heard,
    attempt: {
      id: "one",
      mode: "official",
      number: 2,
      answered: 0,
      total: 2,
      status: "in_progress",
      server_now: "2040-01-01T12:00:00Z",
      deadline_at: "2040-01-01T12:10:00Z",
      question: { question_id: "first", kind: "question", text: "What did you do?" },
      ...change,
    },
  };
}

/** A new snapshot, received now on the page's clock. */
async function snapshot(page: Page, state: Running) {
  await page.evaluate((next) => window.room.show({ ...next, receivedAt: performance.now() }), state);
}

/** Stands in for the browser's speech synthesis and records what it is asked to do. */
async function recordSpeech(page: Page) {
  await page.addInitScript(() => {
    const log: string[] = [];
    Object.assign(window, { speech: log });
    Object.defineProperty(window, "speechSynthesis", {
      value: {
        speak: (utterance: SpeechSynthesisUtterance) => log.push(`speak:${utterance.lang}:${utterance.text}`),
        cancel: () => log.push("cancel"),
      },
    });
  });
}
const spoken = (page: Page) => page.evaluate(() => (window as unknown as { speech: string[] }).speech.splice(0));

async function press(page: Page, id: string) {
  const button = page.getByTestId(id);
  await button.focus();
  await page.keyboard.press("Enter");
}

test("microphone retry and independent limits", async ({ page, open, appLocale }) => {
  await open();
  const check = page.getByTestId("room-check");
  await page.keyboard.press("Tab");
  await expect(page.getByTestId("human")).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(check).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(check).toBeDisabled();
  await expect(page.getByTestId("human")).toBeEnabled();
  await show(page, { screen: "setup", check: "failed" });
  await expect(check).toHaveText(translate(appLocale, "roomAttempt.retryCheck"));
  await press(page, "room-check");
  await show(page, { screen: "setup", check: "passed" });
  await expect(page.getByTestId("room-practice")).toBeHidden();
  await expect(page.getByTestId("room-official")).toBeEnabled();
  await expect(page.getByTestId("room-official-count")).toContainText("1");
  await press(page, "room-official");
  await expect(page.getByTestId("room-clock")).toHaveText("10:00");
  await open("practice");
  await expect(page.getByTestId("room-official")).toBeHidden();
  await expect(page.getByTestId("room-practice")).toBeEnabled();
  await press(page, "room-practice");
  await expect(page.getByTestId("room-clock")).toHaveText("02:00");
});

test("countdown follows the server and waits at zero", async ({ page, open }) => {
  await page.clock.install();
  await open("practice");
  await press(page, "room-practice");
  const clock = page.getByTestId("room-clock");
  await expect(clock).toHaveText("02:00");
  await page.clock.runFor(30_000);
  await expect(clock).toHaveText("01:30");
  await snapshot(page, running("ready", { server_now: "2040-01-01T12:00:00Z", deadline_at: "2040-01-01T12:00:05Z" }));
  await expect(clock).toHaveText("00:05");
  await page.clock.runFor(10_000);
  await expect(clock).toHaveText("00:00");
  await expect(page.getByTestId("room-time-over")).toBeVisible();
  await expect(page.getByTestId("room-attempt")).toBeVisible();
  expect(await calls(page)).toEqual(["start:practice"]);
  await snapshot(page, running("ready"));
  await expect(clock).toHaveText("10:00");
  await expect(page.getByTestId("room-time-over")).toBeHidden();
});

test("each question is spoken once and speech stops", async ({ page, open, appLocale }) => {
  await recordSpeech(page);
  await page.clock.install();
  await open();
  await snapshot(page, running("ready"));
  await expect(page.getByTestId("room-question")).toHaveText("What did you do?");
  expect(await spoken(page)).toEqual([`speak:${appLocale}:What did you do?`]);
  await page.clock.runFor(5_000);
  await snapshot(page, running("ready"));
  expect(await spoken(page)).toEqual([]);
  await snapshot(page, running("recording"));
  await expect(page.getByTestId("room-answer")).toHaveText(translate(appLocale, "roomAttempt.stop"));
  expect(await spoken(page)).toEqual(["cancel"]);
  await snapshot(
    page,
    running(
      "ready",
      { question: { question_id: "first", kind: "follow_up", text: "What was the result?" } },
      "I led it.",
    ),
  );
  await expect(page.getByTestId("room-heard")).toContainText("I led it.");
  expect(await spoken(page)).toEqual(["cancel", `speak:${appLocale}:What was the result?`]);
  await page.getByTestId("human").click();
  await expect(page.getByTestId("room-attempt")).toBeHidden();
  await expect(page.getByTestId("room-heard")).toBeHidden();
  expect(await spoken(page)).toEqual(["cancel"]);
});

test("the text stays usable without speech", async ({ page, open, appLocale }) => {
  await page.addInitScript(() => {
    delete (window as { speechSynthesis?: unknown }).speechSynthesis;
    delete (Window.prototype as { speechSynthesis?: unknown }).speechSynthesis;
  });
  await open();
  await snapshot(page, running("ready"));
  await expect(page.getByTestId("room-question")).toHaveText("What did you do?");
  await expect(page.getByText(translate(appLocale, "roomAttempt.noSpeech"))).toBeVisible();
  await expect(page.getByTestId("room-answer")).toBeEnabled();
});

test("pending answers are sent once and ending asks first", async ({ page, open }) => {
  await open();
  await snapshot(page, running("recorded"));
  // Two clicks in one task: the host has not answered yet.
  await page.getByTestId("room-answer").evaluate((button: HTMLButtonElement) => {
    button.click();
    button.click();
  });
  expect(await calls(page)).toEqual(["send"]);
  await snapshot(page, running("sending"));
  await expect(page.getByTestId("room-answer")).toBeDisabled();
  await expect(page.getByTestId("room-end")).toBeDisabled();
  await snapshot(page, running("failed", {}, "The last answer."));
  await expect(page.getByTestId("room-heard")).toContainText("The last answer.");
  await press(page, "room-answer");
  await press(page, "room-end");
  await expect(page.getByTestId("human")).toBeEnabled();
  await press(page, "room-end-cancel");
  await press(page, "room-end");
  await press(page, "room-end-confirm");
  expect(await calls(page)).toEqual(["send", "send", "end"]);
});

test("completion, upload retry and withdrawal", async ({ page, open, appLocale }) => {
  await open();
  const done = {
    screen: "done",
    attempt: { ...running("ready").attempt, status: "completed" },
    heard: "My answer.",
  } as const;
  await show(page, { ...done, upload: { status: "uploading", indexed: true } });
  await expect(page.getByTestId("room-back")).toBeDisabled();
  await expect(page.getByTestId("room-limited-seeking")).toBeHidden();
  await show(page, { ...done, upload: { status: "failed", indexed: false } });
  await expect(page.getByTestId("room-ending")).toHaveText(translate(appLocale, "roomAttempt.done.completed"));
  await expect(page.getByTestId("room-limited-seeking")).toBeVisible();
  await expect(page.getByTestId("room-back")).toBeHidden();
  await press(page, "room-upload-retry");
  await show(page, { ...done, upload: { status: "uploaded", indexed: false } });
  await press(page, "room-back");
  expect(await calls(page)).toEqual(["retry-upload", "back"]);
  await press(page, "human");
  await expect(page.getByTestId("room-done")).toBeHidden();
  await expect(page.getByText("My answer.")).toBeHidden();
});

for (const width of [1440, 1280, 1024, 768, 390]) {
  test(`fits and reads at ${width} px`, async ({ page, open }, testInfo) => {
    await page.setViewportSize({ width, height: 720 });
    await open();
    for (const [name, state] of [
      ["setup", { screen: "setup", check: "passed" }],
      ["attempt", running("recorded", {}, "I planned the work with the team and shipped it in two weeks.")],
      [
        "done",
        {
          screen: "done",
          attempt: { ...running("ready").attempt, status: "timed_out" },
          upload: { status: "failed", indexed: false },
        },
      ],
    ] as const) {
      if (state.screen === "attempt") await snapshot(page, state);
      else await show(page, state);
      await expect(page.getByTestId(`room-${name}`)).toBeVisible();
      await animationsFinished(page);
      await page.screenshot({ path: testInfo.outputPath(`${name}-${width}.png`), fullPage: true });
      expect(await findContrastFailures(page)).toEqual([]);
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
      if (width === 1280)
        expect(await page.evaluate(() => document.documentElement.scrollHeight <= innerHeight)).toBe(true);
    }
  });
}
