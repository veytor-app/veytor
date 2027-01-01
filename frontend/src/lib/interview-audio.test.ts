import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { captureInterviewAudio } from "./interview-audio";

const stopTrack = vi.fn();
const stream = { getTracks: () => [{ stop: stopTrack }] };
const getUserMedia = vi.fn(async () => stream);
const recorders: Recorder[] = [];

class Recorder extends EventTarget {
  static isTypeSupported(type: string) {
    return type === "audio/webm;codecs=opus";
  }
  state = "inactive";
  ondataavailable?: (event: { data: Blob }) => void;
  onstop?: () => void;
  onerror?: () => void;
  constructor(
    readonly source: unknown,
    readonly options: MediaRecorderOptions,
  ) {
    super();
    recorders.push(this);
  }
  start() {
    this.state = "recording";
  }
  chunk(data: Blob) {
    this.ondataavailable?.({ data });
  }
  stop() {
    this.state = "inactive";
    queueMicrotask(() => {
      this.chunk(new Blob(["end"]));
      this.onstop?.();
    });
  }
}

function recorderAt(index: number) {
  const recorder = recorders.at(index);
  if (!recorder) throw new Error("Missing recorder");
  return recorder;
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["performance", "setTimeout", "clearTimeout"] });
  vi.stubGlobal("navigator", { mediaDevices: { getUserMedia } });
  vi.stubGlobal("MediaRecorder", Recorder);
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  vi.clearAllMocks();
  recorders.length = 0;
});

it("captures one official attempt and separate answers including their final chunks", async () => {
  const audio = await captureInterviewAudio();
  expect(getUserMedia).toHaveBeenCalledExactlyOnceWith({ audio: true, video: false });
  audio.startAttempt();
  vi.advanceTimersByTime(500);
  audio.startAnswer();
  recorderAt(0).chunk(new Blob(["whole"]));
  recorderAt(1).chunk(new Blob(["first"]));
  vi.advanceTimersByTime(750);
  const first = await audio.stopAnswer();
  expect(await first.clip.text()).toBe("firstend");
  expect(first).toMatchObject({ startMs: 500, endMs: 1250 });
  expect(stopTrack).not.toHaveBeenCalled();
  vi.advanceTimersByTime(250);
  audio.startAnswer();
  vi.advanceTimersByTime(200);
  const second = await audio.stopAnswer();
  expect(await second.clip.text()).toBe("end");
  expect(second).toMatchObject({ startMs: 1500, endMs: 1700 });
  const attempt = await audio.finishAttempt();
  expect(await attempt.text()).toBe("wholeend");
  expect(attempt.type).toBe("audio/webm");
  expect(first.clip.type).toBe("audio/webm");
  expect(recorders.map((r) => r.options.mimeType)).toEqual(Array(3).fill("audio/webm;codecs=opus"));
  expect(stopTrack).toHaveBeenCalledTimes(1);
});

it("stops practice before the three-minute limit and keeps the final chunk until collected", async () => {
  const audio = await captureInterviewAudio();
  vi.advanceTimersByTime(400);
  audio.startAnswer();
  vi.advanceTimersByTime(181_000);
  expect(recorderAt(0).state).toBe("inactive");
  const result = await audio.stopAnswer();
  expect(result).toMatchObject({ startMs: 0, endMs: 179_750 });
  expect(await result.clip.text()).toBe("end");
  audio.cancel();
  expect(stopTrack).toHaveBeenCalledTimes(1);
});

it("preserves the answer and official recording when the automatic stop runs late", async () => {
  const audio = await captureInterviewAudio();
  audio.startAttempt();
  recorderAt(0).chunk(new Blob(["earlier"]));
  audio.startAnswer();
  recorderAt(1).chunk(new Blob(["answer"]));

  const now = performance.now.bind(performance);
  vi.spyOn(performance, "now").mockImplementation(() => now() + 25);
  vi.advanceTimersByTime(180_000);
  expect(recorderAt(1).state).toBe("inactive");
  const result = await audio.stopAnswer();
  expect(result).toMatchObject({ startMs: 0, endMs: 179_775 });
  expect(await result.clip.text()).toBe("answerend");
  expect(stopTrack).not.toHaveBeenCalled();
  expect(await (await audio.finishAttempt()).text()).toBe("earlierend");
  expect(stopTrack).toHaveBeenCalledTimes(1);
});

it.each(["timer", "manual"])("discards only the oversized answer on %s stop", async (stop) => {
  const audio = await captureInterviewAudio();
  audio.startAttempt();
  const attempt = recorderAt(0);
  attempt.chunk(new Blob(["earlier"]));
  audio.startAnswer();
  recorderAt(1).chunk(new Blob(["oversized"]));
  const clock = vi.spyOn(performance, "now").mockReturnValue(185_000);
  if (stop === "timer") {
    vi.advanceTimersByTime(180_000);
    await expect(audio.finishAttempt()).rejects.toThrow("Attempt cannot finish");
  }
  await expect(audio.stopAnswer()).rejects.toThrow(RangeError);
  expect(recorderAt(1).state).toBe("inactive");
  expect(attempt.state).toBe("recording");
  expect(stopTrack).not.toHaveBeenCalled();
  expect(vi.getTimerCount()).toBe(0);

  clock.mockRestore();
  audio.startAnswer();
  attempt.chunk(new Blob(["later"]));
  recorderAt(2).chunk(new Blob(["retry"]));
  expect(await (await audio.stopAnswer()).clip.text()).toBe("retryend");
  expect(await (await audio.finishAttempt()).text()).toBe("earlierlaterend");
  expect(stopTrack).toHaveBeenCalledTimes(1);
});

it("claims the answer once and freezes the end before the final event", async () => {
  const audio = await captureInterviewAudio();
  audio.startAnswer();
  vi.advanceTimersByTime(1000);
  const first = audio.stopAnswer();
  vi.advanceTimersByTime(100);
  const duplicate = audio.stopAnswer();
  expect(() => audio.startAnswer()).toThrow("Answer already started");
  await expect(duplicate).rejects.toThrow("No active answer");
  expect(await first).toMatchObject({ startMs: 0, endMs: 1000 });
  audio.cancel();
});

it("blocks a second finish and new answers until the final event", async () => {
  const audio = await captureInterviewAudio();
  audio.startAttempt();
  const first = audio.finishAttempt();
  const duplicate = audio.finishAttempt();
  expect(() => audio.startAnswer()).toThrow("Attempt is finishing");
  expect(recorders).toHaveLength(1);
  await expect(duplicate).rejects.toThrow("Attempt is finishing");
  expect(await (await first).text()).toBe("end");
  expect(stopTrack).toHaveBeenCalledTimes(1);
});

it.each([8, 64])("enforces the %i MiB limit including the final chunk", async (limit) => {
  const audio = await captureInterviewAudio();
  audio.startAttempt();
  if (limit === 8) audio.startAnswer();
  recorderAt(-1).chunk(new Blob([new Uint8Array(limit * 1024 * 1024 - 2)]));
  await expect(limit === 8 ? audio.stopAnswer() : audio.finishAttempt()).rejects.toThrow(RangeError);
  expect(stopTrack).toHaveBeenCalledTimes(1);
  expect(recorders.every((r) => r.state === "inactive")).toBe(true);
});

it("discards both streams on cancellation while the final chunk is pending", async () => {
  const audio = await captureInterviewAudio();
  audio.startAttempt();
  audio.startAnswer();
  const pending = audio.stopAnswer();
  audio.cancel();
  audio.cancel();
  await expect(pending).rejects.toMatchObject({ name: "AbortError" });
  expect(stopTrack).toHaveBeenCalledTimes(1);
  expect(vi.getTimerCount()).toBe(0);
});

it("releases a microphone granted after cancellation", async () => {
  const controller = new AbortController();
  const pending = captureInterviewAudio(controller.signal);
  controller.abort();
  await expect(pending).rejects.toMatchObject({ name: "AbortError" });
  expect(stopTrack).toHaveBeenCalledTimes(1);
});

it("releases both recorders when the browser reports an error", async () => {
  const audio = await captureInterviewAudio();
  audio.startAttempt();
  audio.startAnswer();
  recorderAt(1).onerror?.();
  await expect(audio.stopAnswer()).rejects.toThrow("Audio recording failed");
  expect(stopTrack).toHaveBeenCalledTimes(1);
  expect(vi.getTimerCount()).toBe(0);
});

it("releases the microphone when starting a recorder fails", async () => {
  const audio = await captureInterviewAudio();
  audio.startAttempt();
  vi.spyOn(Recorder.prototype, "start").mockImplementationOnce(() => {
    throw new Error("Unavailable");
  });
  expect(() => audio.startAnswer()).toThrow("Unavailable");
  expect(stopTrack).toHaveBeenCalledTimes(1);
  expect(recorderAt(0).state).toBe("inactive");
});
