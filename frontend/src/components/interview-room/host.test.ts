import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ApiError } from "@/lib/api-client";

import { type AttemptHostOptions, createAttemptHost } from "./host";
import type { AttemptPort, RoomSnapshot } from "./port";
import { createAttemptScope } from "./scope.test-support";
import type { Attempt } from "./types";

const attempts = { practice_used: 0, official_used: 0, max_practice: 3, max_official: 2 };

const attempt = (change: Partial<Attempt> = {}): Attempt => ({
  id: "attempt-1",
  mode: "official",
  number: 1,
  status: "in_progress",
  server_now: "2040-01-01T12:00:00Z",
  deadline_at: "2040-01-01T12:10:00Z",
  answered: 0,
  total: 2,
  question: { question_id: "q1", kind: "question", text: "What did you do?" },
  ...change,
});

const problem = (status: number, name = "x") =>
  new ApiError({ type: `urn:talvoro:problem:${name}`, title: name, status });

const room = (change: Partial<RoomSnapshot> = {}): RoomSnapshot => ({
  status: "in_progress",
  attempts: { ...attempts, official_used: 1 },
  current_attempt: null,
  ...change,
});

function microphone() {
  let clips = 0;
  const lease = {
    startAttempt: vi.fn(),
    startAnswer: vi.fn(),
    stopAnswer: vi.fn(async () => {
      clips += 1;
      return { clip: new Blob([`clip-${clips}`]), startMs: 10, endMs: 20 };
    }),
    finishAttempt: vi.fn(async () => new Blob(["recording"])),
    cancel: vi.fn(),
  };
  return lease;
}

function setup(change: Partial<AttemptHostOptions> = {}) {
  const lease = microphone();
  const port = {
    start: vi.fn<AttemptPort["start"]>(async (mode) => attempt({ mode })),
    answer: vi.fn<AttemptPort["answer"]>(async () => ({
      heard: "I led it.",
      next: { question_id: "q2", kind: "question", text: "And then?" },
      attempt: attempt({ answered: 1 }),
    })),
    end: vi.fn<AttemptPort["end"]>(async () => attempt({ status: "ended_by_candidate" })),
    upload: vi.fn<AttemptPort["upload"]>(async () => {}),
    read: vi.fn<AttemptPort["read"]>(async () => room()),
  };
  const scope = createAttemptScope();
  const capture = vi.fn(async () => lease);
  const index = vi.fn(async (blob: Blob) => ({ indexed: false, blob }));
  const onInvalidLink = vi.fn();
  const host = createAttemptHost({
    attempts,
    currentAttempt: null,
    status: "invited",
    scope,
    port,
    onInvalidLink,
    capture,
    index,
    ...change,
  });
  return { host, port, lease, scope, capture, index, onInvalidLink };
}

type Harness = ReturnType<typeof setup>;
const view = ({ host }: Harness) => host.snapshot().view;
const settle = () => vi.advanceTimersByTimeAsync(0);

async function begin(harness: Harness, mode: Attempt["mode"] = "official") {
  await harness.host.check();
  await harness.host.start(mode);
}

async function answer(harness: Harness) {
  await harness.host.record();
  await harness.host.stop();
  await harness.host.send();
}

const sent = (harness: Harness, call: number) => harness.port.answer.mock.calls[call]?.[1];

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["performance", "setTimeout", "clearTimeout"] });
});
afterEach(() => {
  vi.useRealTimers();
});

describe("attempt host", () => {
  it("starts an official attempt once, records it once and sends the answer fields", async () => {
    const harness = setup();
    await begin(harness);
    await answer(harness);
    await answer(harness);
    expect(harness.lease.startAttempt).toHaveBeenCalledTimes(1);
    expect(harness.port.start).toHaveBeenCalledExactlyOnceWith("official");
    expect(sent(harness, 0)).toMatchObject({ question_id: "q1", start_ms: 10, end_ms: 20 });
    expect(sent(harness, 1)).toMatchObject({ question_id: "q2" });
    expect(sent(harness, 1)?.client_turn_id).not.toBe(sent(harness, 0)?.client_turn_id);
    expect(view(harness)).toMatchObject({ screen: "attempt", answer: "ready", heard: "I led it." });
  });

  it("does not use up an attempt when the microphone is refused", async () => {
    const harness = setup();
    await harness.host.check();
    harness.capture.mockRejectedValueOnce(new Error("denied"));
    await harness.host.start("official");
    expect(harness.port.start).not.toHaveBeenCalled();
    expect(view(harness)).toEqual({ screen: "setup", check: "failed" });
  });

  it.each([503, 429, 0])("retries the same answer after a %s", async (status) => {
    const harness = setup();
    await begin(harness);
    harness.port.answer.mockRejectedValueOnce(problem(status));
    await answer(harness);
    expect(view(harness)).toMatchObject({ answer: "failed" });
    await harness.host.send();
    expect(sent(harness, 1)).toBe(sent(harness, 0));
  });

  it.each([413, 415, 422])("asks for a new clip after a %s", async (status) => {
    const harness = setup();
    await begin(harness);
    harness.port.answer.mockRejectedValueOnce(problem(status));
    await answer(harness);
    expect(view(harness)).toMatchObject({ answer: "rejected" });
    await harness.host.send();
    expect(harness.port.answer).toHaveBeenCalledTimes(1);
    await answer(harness);
    expect(sent(harness, 1)?.client_turn_id).not.toBe(sent(harness, 0)?.client_turn_id);
  });

  it("stops a clip before three minutes", async () => {
    const harness = setup();
    await begin(harness, "practice");
    await harness.host.record();
    await vi.advanceTimersByTimeAsync(179_999);
    expect(harness.lease.stopAnswer).toHaveBeenCalledTimes(1);
  });

  it("practice records no attempt and uploads nothing", async () => {
    const harness = setup();
    harness.port.answer.mockResolvedValueOnce({
      heard: "I led it.",
      next: null,
      attempt: attempt({ mode: "practice", status: "completed" }),
    });
    await begin(harness, "practice");
    await answer(harness);
    await settle();
    expect(harness.lease.startAttempt).not.toHaveBeenCalled();
    expect(harness.lease.finishAttempt).not.toHaveBeenCalled();
    expect(harness.port.upload).not.toHaveBeenCalled();
    expect(view(harness)).toMatchObject({ screen: "done", heard: "I led it.", final: false });
    await harness.host.back();
    expect(view(harness)).toEqual({ screen: "setup", check: "passed" });
  });

  it("shows time over from a refused answer", async () => {
    const harness = setup();
    await begin(harness);
    harness.port.answer.mockRejectedValueOnce(problem(409, "attempt-time-over"));
    await answer(harness);
    expect(view(harness)).toMatchObject({ screen: "done", attempt: { status: "timed_out" } });
  });

  it("re-reads after the deadline and the grace, and never ends an attempt itself", async () => {
    const harness = setup();
    await begin(harness);
    await vi.advanceTimersByTimeAsync(630_000);
    expect(harness.port.read).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(view(harness)).toMatchObject({ screen: "done", attempt: { status: "timed_out" } });
    expect(harness.port.end).not.toHaveBeenCalled();
  });

  it("reads again while the server still has the attempt or cannot be reached", async () => {
    const harness = setup();
    await begin(harness);
    harness.port.read
      .mockRejectedValueOnce(problem(0))
      .mockResolvedValueOnce(room({ current_attempt: attempt({ server_now: "2040-01-01T12:10:31Z" }) }));
    await vi.advanceTimersByTimeAsync(636_000);
    expect(view(harness)).toMatchObject({ screen: "attempt" });
    await vi.advanceTimersByTimeAsync(5_000);
    expect(view(harness)).toMatchObject({ screen: "done", attempt: { status: "timed_out" } });
  });

  it("keeps the final status an answer gave", async () => {
    const harness = setup();
    harness.port.answer.mockResolvedValueOnce({
      heard: "Done.",
      next: null,
      attempt: attempt({ status: "completed" }),
    });
    await begin(harness);
    await answer(harness);
    await vi.advanceTimersByTimeAsync(700_000);
    expect(view(harness)).toMatchObject({ screen: "done", attempt: { status: "completed" } });
  });

  it.each(["completed", "incomplete"] as const)("never shows setup once the interview is %s", async (status) => {
    expect(view(setup({ status }))).toEqual({ screen: "over" });
    const harness = setup();
    harness.port.read.mockResolvedValue(room({ status }));
    await begin(harness);
    await harness.host.end();
    await settle();
    expect(view(harness)).toMatchObject({ screen: "done", final: true });
    await harness.host.back();
    expect(view(harness).screen).toBe("done");
  });

  it("stays on the ending until a read allows another attempt", async () => {
    const harness = setup();
    harness.port.read.mockRejectedValue(problem(0));
    await begin(harness);
    await harness.host.end();
    await settle();
    await harness.host.back();
    expect(view(harness).screen).toBe("done");
    harness.port.read.mockResolvedValue(room({ status: "completed" }));
    await harness.host.back();
    expect(view(harness)).toMatchObject({ screen: "done", final: true });
  });

  it("finishes, indexes once and uploads the identical blob", async () => {
    const harness = setup();
    harness.port.upload.mockRejectedValueOnce(problem(503));
    await begin(harness);
    await harness.host.record();
    await harness.host.end();
    await settle();
    expect(harness.lease.stopAnswer).toHaveBeenCalledTimes(1);
    expect(harness.port.answer).not.toHaveBeenCalled();
    expect(view(harness)).toMatchObject({ upload: { status: "failed", indexed: false } });
    await harness.host.retryUpload();
    expect(harness.index).toHaveBeenCalledTimes(1);
    expect(harness.port.upload.mock.calls[1]?.[1]).toBe(harness.port.upload.mock.calls[0]?.[1]);
    expect(view(harness)).toMatchObject({ upload: { status: "uploaded", indexed: false } });
  });

  it("closes the upload on a state conflict", async () => {
    const harness = setup();
    harness.port.upload.mockRejectedValueOnce(problem(409, "interview-state-conflict"));
    await begin(harness);
    await harness.host.end();
    await settle();
    expect(view(harness)).toMatchObject({ upload: { status: "closed" } });
  });

  it.each([
    [403, "csrf-rejected"],
    [409, "consent-required"],
    [413, "payload-too-large"],
    [415, "unsupported-media-type"],
    [422, "validation-failed"],
  ])("closes an upload refused for good with %i and offers the next attempt", async (status, name) => {
    const harness = setup();
    harness.port.upload.mockRejectedValueOnce(problem(status, name));
    await begin(harness);
    await harness.host.end();
    await settle();
    expect(view(harness)).toMatchObject({ upload: { status: "closed" } });
    await harness.host.back();
    expect(view(harness).screen).toBe("setup");
  });

  it.each([0, 429, 500, 503])("keeps an upload that failed with %i for a retry", async (status) => {
    const harness = setup();
    harness.port.upload.mockRejectedValueOnce(problem(status));
    await begin(harness);
    await harness.host.end();
    await settle();
    expect(view(harness)).toMatchObject({ upload: { status: "failed" } });
    await harness.host.retryUpload();
    expect(view(harness)).toMatchObject({ upload: { status: "uploaded" } });
  });

  it("asks for the microphone once while an answer waits for it", async () => {
    const harness = setup({ currentAttempt: attempt() });
    const first = harness.host.record();
    const second = harness.host.record();
    await Promise.all([first, second]);
    expect(harness.capture).toHaveBeenCalledTimes(1);
    expect(view(harness)).toMatchObject({ screen: "attempt", answer: "recording" });
  });

  it("re-reads at the usual pace when the deadline cannot be read", async () => {
    const harness = setup({ currentAttempt: attempt({ deadline_at: "soon" }) });
    harness.port.read.mockResolvedValue(room({ current_attempt: attempt({ deadline_at: "soon" }) }));
    await vi.advanceTimersByTimeAsync(4_999);
    expect(harness.port.read).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(harness.port.read).toHaveBeenCalledTimes(1);
  });

  it("goes back to the answer when ending fails", async () => {
    const harness = setup();
    harness.port.end.mockRejectedValueOnce(problem(503));
    await begin(harness);
    await harness.host.record();
    await harness.host.end();
    expect(view(harness)).toMatchObject({ screen: "attempt", answer: "recorded" });
    await harness.host.send();
    expect(harness.port.answer).toHaveBeenCalledTimes(1);
  });

  it("ends the attempt the server no longer has after a state conflict", async () => {
    const harness = setup();
    harness.port.answer.mockRejectedValueOnce(problem(409, "interview-state-conflict"));
    await begin(harness);
    await answer(harness);
    expect(view(harness)).toMatchObject({ screen: "done", attempt: { status: "ended_by_candidate" } });
  });

  it("resumes the attempt the server says is in progress", async () => {
    const harness = setup();
    harness.port.start.mockRejectedValueOnce(problem(409, "attempt-in-progress"));
    harness.port.read.mockResolvedValueOnce(room({ current_attempt: attempt() }));
    await begin(harness);
    await answer(harness);
    expect(harness.lease.startAttempt).toHaveBeenCalledTimes(1);
    expect(harness.port.answer).toHaveBeenCalledTimes(1);
  });

  it("records again for the attempt that took this one's place", async () => {
    const harness = setup();
    await begin(harness);
    await answer(harness);
    harness.port.answer.mockRejectedValueOnce(problem(409, "interview-state-conflict"));
    harness.port.read.mockResolvedValueOnce(room({ current_attempt: attempt({ id: "attempt-2", number: 2 }) }));
    await answer(harness);
    expect(view(harness)).toMatchObject({ screen: "attempt", attempt: { id: "attempt-2" }, answer: "ready" });
    expect(harness.lease.cancel).toHaveBeenCalled();
    await harness.host.send();
    expect(harness.port.answer).toHaveBeenCalledTimes(2);
    await answer(harness);
    expect(harness.lease.startAttempt).toHaveBeenCalledTimes(2);
    expect(harness.port.answer.mock.calls[2]?.[0]).toBe("attempt-2");
  });

  it.each([429, 0])("says that nothing started after a %s on start", async (status) => {
    const harness = setup();
    harness.port.start.mockRejectedValueOnce(problem(status));
    await begin(harness);
    expect(view(harness)).toEqual({ screen: "setup", check: "passed", startFailed: true });
    await harness.host.start("official");
    expect(view(harness)).toMatchObject({ screen: "attempt" });
  });

  it("stays closed when the re-read after a refused start says the link is invalid", async () => {
    const harness = setup();
    harness.port.start.mockRejectedValueOnce(problem(503));
    harness.port.read.mockRejectedValueOnce(problem(401));
    await begin(harness);
    expect(harness.onInvalidLink).toHaveBeenCalledTimes(1);
    expect(view(harness)).toEqual({ screen: "closed" });
  });

  it("stops capture on abort, drops late results and sends nothing more", async () => {
    const harness = setup();
    let resolve: (value: Awaited<ReturnType<AttemptPort["answer"]>>) => void = () => {};
    harness.port.answer.mockReturnValueOnce(
      new Promise((done) => {
        resolve = done;
      }),
    );
    await begin(harness);
    await harness.host.record();
    await harness.host.stop();
    const sending = harness.host.send();
    harness.scope.stop();
    resolve({ heard: "late", next: null, attempt: attempt({ status: "completed" }) });
    await sending;
    await harness.host.send();
    await harness.host.end();
    await vi.advanceTimersByTimeAsync(700_000);
    expect(harness.lease.cancel).toHaveBeenCalled();
    expect(view(harness)).toEqual({ screen: "closed" });
    expect(harness.port.answer).toHaveBeenCalledTimes(1);
    expect(harness.port.end).not.toHaveBeenCalled();
    expect(harness.port.upload).not.toHaveBeenCalled();
    expect(harness.port.read).not.toHaveBeenCalled();
  });

  it("releases a microphone granted after abort", async () => {
    const harness = setup();
    const pending = harness.host.check();
    harness.scope.stop();
    await pending;
    expect(harness.lease.cancel).toHaveBeenCalled();
  });

  it.each(["start", "answer", "end", "upload", "read"] as const)("reports a 401 from %s", async (operation) => {
    const harness = setup();
    harness.port[operation].mockRejectedValueOnce(problem(401));
    await begin(harness);
    await answer(harness);
    await harness.host.end();
    await settle();
    expect(harness.onInvalidLink).toHaveBeenCalledTimes(1);
    expect(view(harness)).toEqual({ screen: "closed" });
  });
});
