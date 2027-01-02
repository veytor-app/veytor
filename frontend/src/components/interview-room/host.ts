// The controller behind the attempt views: capture, answers, upload, retries and timeouts.
// The server owns every attempt; nothing here ends one because a local clock reached zero.
import { isApiError } from "@/lib/api-client";
import { captureInterviewAudio, type InterviewAudio } from "@/lib/interview-audio";
import { indexWebm } from "@/lib/webm-index";

import type { AnswerUpload, AttemptPort, AttemptScope, InterviewStatus, RoomSnapshot } from "./port";
import type { Attempt, AttemptViewState, InterviewAttempts } from "./types";

/** The capture module also enforces this; stopping here keeps the screen in step with it. */
const answerStopMs = 179_750;
/** The server accepts answers until this long after the deadline (spec §6.4). */
const graceMs = 30_000;
const rereadMs = 5_000;

/** `over`: the interview takes no further attempt and none is known here. `closed`: show nothing. */
export type HostView = AttemptViewState | { screen: "over" } | { screen: "closed" };
export type HostSnapshot = { view: HostView; attempts: InterviewAttempts };

export type AttemptHostOptions = {
  attempts: InterviewAttempts;
  currentAttempt: Attempt | null;
  status: InterviewStatus;
  scope: AttemptScope;
  port: AttemptPort;
  onInvalidLink: () => void;
  capture?: typeof captureInterviewAudio;
  index?: typeof indexWebm;
};

type Running = Extract<AttemptViewState, { screen: "attempt" }>;
type Done = Extract<AttemptViewState, { screen: "done" }>;
type Upload = NonNullable<Done["upload"]>["status"];

const isFinal = (status: InterviewStatus) => status !== "invited" && status !== "in_progress";

const hasStatus = (error: unknown, ...statuses: number[]) => isApiError(error) && statuses.includes(error.status);

/** A refusal the same request gets again: no retry can succeed. */
const isPermanent = (error: unknown) =>
  isApiError(error) &&
  error.status >= 400 &&
  error.status < 500 &&
  error.status !== 408 &&
  error.status !== 429 &&
  error.retryAfterSeconds === undefined;

const isProblem = (error: unknown, name: string) =>
  isApiError(error) && error.status === 409 && error.type === `urn:talvoro:problem:${name}`;

export function createAttemptHost(options: AttemptHostOptions) {
  const { scope, port, capture = captureInterviewAudio, index = indexWebm } = options;
  const { signal } = scope;
  let interview = options.status;
  let snapshot: HostSnapshot = { attempts: options.attempts, view: { screen: "closed" } };
  const listeners = new Set<() => void>();
  let disposed = false;

  /** The microphone lease, and what is being recorded on it. */
  let audio: InterviewAudio | undefined;
  let unregister: (() => void) | undefined;
  let recordingAttempt = false;
  let stopping: Promise<"recorded" | "rejected"> | undefined;
  let answering = false;
  /** Set while an answer waits for the microphone. */
  let arming = false;
  /** The answer not yet accepted: a retry sends exactly this again. */
  let pending: AnswerUpload | undefined;
  /** The finished official recording: every upload sends this same Blob. */
  let recording: { attemptId: string; blob: Blob } | undefined;
  /** Whether the room was read since the last attempt ended. */
  let synced = false;
  let answerTimer: ReturnType<typeof setTimeout> | undefined;
  let deadlineTimer: ReturnType<typeof setTimeout> | undefined;

  const dead = () => disposed || signal.aborted;
  const view = () => snapshot.view;
  const running = () => (snapshot.view.screen === "attempt" ? snapshot.view : undefined);

  function publish(change: Partial<HostSnapshot>) {
    snapshot = { ...snapshot, ...change };
    for (const listener of listeners) listener();
  }
  const show = (next: HostView) => publish({ view: next });

  function change(next: Partial<Running>) {
    const current = running();
    if (current) show({ ...current, ...next });
  }

  function clearTimers() {
    clearTimeout(answerTimer);
    clearTimeout(deadlineTimer);
  }

  function release() {
    unregister?.();
    unregister = undefined;
    audio?.cancel();
    audio = undefined;
    recordingAttempt = false;
    answering = false;
    stopping = undefined;
  }

  /** Stops everything for good: abort, unmount or an invalid link. */
  function stop() {
    if (disposed) return;
    disposed = true;
    signal.removeEventListener("abort", stop);
    clearTimers();
    release();
    pending = undefined;
    recording = undefined;
    show({ screen: "closed" });
  }

  /** Runs one room operation. A result or failure that arrives after the scope ended is dropped. */
  async function send<T>(operation: () => Promise<T>, apply: (value: T) => void, refuse: (error: unknown) => unknown) {
    if (dead()) return;
    try {
      await scope.accept(operation(), (value) => {
        if (!dead()) apply(value);
      });
    } catch (error) {
      if (dead()) return;
      if (hasStatus(error, 401)) {
        stop();
        options.onInvalidLink();
      } else {
        await refuse(error);
      }
    }
  }

  /** Reads the room; false when that failed. */
  async function read(apply: (room: RoomSnapshot) => void = () => {}) {
    let read = false;
    await send(
      () => port.read(),
      (room) => {
        read = true;
        interview = room.status;
        publish({ attempts: room.attempts });
        apply(room);
      },
      () => {},
    );
    return read;
  }

  async function acquire() {
    const lease = await capture(signal);
    if (dead()) {
      lease.cancel();
      throw new DOMException("Capture closed", "AbortError");
    }
    release();
    audio = lease;
    unregister = scope.registerCleanup(lease.cancel);
    return lease;
  }

  /** The official recording starts once, before the first answer. */
  function startRecording(attempt: Attempt) {
    if (attempt.mode !== "official" || recordingAttempt || !audio) return;
    audio.startAttempt();
    recordingAttempt = true;
  }

  function showAttempt(attempt: Attempt, heard?: string) {
    show({ screen: "attempt", attempt, receivedAt: performance.now(), answer: "ready", heard });
    armDeadline(attempt, 1_000);
  }

  function showSetup(check: "idle" | "failed" | "passed") {
    show(isFinal(interview) ? { screen: "over" } : { screen: "setup", check });
  }

  function armDeadline(attempt: Attempt, atLeast: number) {
    clearTimeout(deadlineTimer);
    const left = Date.parse(attempt.deadline_at) - Date.parse(attempt.server_now) + graceMs + 1_000;
    const elapsed = performance.now() - (running()?.receivedAt ?? performance.now());
    // A deadline that cannot be read gives no time to wait for: ask the server at the usual pace.
    const wait = Number.isNaN(left) ? rereadMs : Math.max(atLeast, left - elapsed);
    deadlineTimer = setTimeout(() => void checkDeadline(), wait);
  }

  /** Past the cutoff, asks the server whether the attempt still runs. */
  async function checkDeadline() {
    const before = running();
    if (!before || dead()) return;
    // An answer or end in flight may still bring the final status.
    const busy = () => running()?.answer === "sending" || running()?.answer === "ending";
    const again = () => armDeadline(before.attempt, rereadMs);
    if (busy()) return again();
    const ok = await read((room) => {
      const now = running();
      if (!now || now.attempt.id !== before.attempt.id) return;
      if (busy()) return again();
      if (room.current_attempt?.id !== now.attempt.id) return ended({ ...now.attempt, status: "timed_out" });
      change({ attempt: room.current_attempt, receivedAt: performance.now() });
      armDeadline(room.current_attempt, rereadMs);
    });
    if (!ok && running()?.attempt.id === before.attempt.id) again();
  }

  /** After a refusal that says the room moved on: shows what the server has now. */
  async function reconcile(otherwise: () => void) {
    const ok = await read((room) => {
      const now = running();
      const current = room.current_attempt;
      if (now && current?.id === now.attempt.id) return otherwise();
      if (current) {
        // Another attempt took this one's place: neither its recording nor its unsent answer carries over.
        if (now) {
          clearTimeout(answerTimer);
          release();
          pending = undefined;
        }
        return showAttempt(current);
      }
      if (now) {
        const late = Date.parse(now.attempt.deadline_at) - Date.parse(now.attempt.server_now);
        const timedOut = performance.now() - now.receivedAt >= late + graceMs;
        return ended({
          ...now.attempt,
          status: room.status === "completed" ? "completed" : timedOut ? "timed_out" : "ended_by_candidate",
        });
      }
      showSetup("passed");
    });
    if (!ok && !dead()) otherwise();
  }

  function ended(attempt: Attempt, heard = running()?.heard) {
    clearTimers();
    pending = undefined;
    recording = undefined;
    synced = false;
    const official = attempt.mode === "official" && recordingAttempt;
    show({
      screen: "done",
      attempt,
      heard,
      final: isFinal(interview),
      upload: official ? { status: "uploading", indexed: true } : undefined,
    });
    if (official) void finishRecording(attempt.id);
    else release();
    void readAfterEnd();
  }

  async function readAfterEnd() {
    synced = await read(() => {
      const current = view();
      if (current.screen === "done") show({ ...current, final: isFinal(interview) });
    });
  }

  function setUpload(status: Upload, indexed?: boolean) {
    const current = view();
    if (current.screen !== "done" || !current.upload) return;
    show({ ...current, upload: { status, indexed: indexed ?? current.upload.indexed } });
  }

  async function finishRecording(attemptId: string) {
    const lease = audio;
    if (!lease) return;
    try {
      // The last answer stops first; what it holds is not sent.
      if (stopping) await stopping;
      else if (answering) await lease.stopAnswer().catch(() => {});
      const raw = await lease.finishAttempt();
      release();
      const { blob, indexed } = await index(raw);
      if (dead()) return;
      recording = { attemptId, blob };
      setUpload("uploading", indexed);
      await upload();
    } catch {
      // The recording was lost: there is nothing to upload or retry.
      release();
      const current = view();
      if (!dead() && current.screen === "done") show({ ...current, upload: undefined });
    }
  }

  async function upload() {
    const file = recording;
    if (!file) return;
    await send(
      () => port.upload(file.attemptId, file.blob),
      () => setUpload("uploaded"),
      (error) => setUpload(isPermanent(error) ? "closed" : "failed"),
    );
  }

  /** Stops the clip being recorded and keeps it as the answer to send. */
  function stopAnswer() {
    const now = running();
    const lease = audio;
    if (stopping || !now?.attempt.question || !lease || !answering) return stopping;
    clearTimeout(answerTimer);
    const { question_id } = now.attempt.question;
    stopping = lease
      .stopAnswer()
      .then(
        ({ clip, startMs, endMs }) => {
          pending = {
            client_turn_id: crypto.randomUUID(),
            question_id,
            start_ms: startMs,
            end_ms: endMs,
            audio: clip,
          };
          return "recorded" as const;
        },
        () => "rejected" as const,
      )
      .finally(() => {
        answering = false;
        stopping = undefined;
      });
    return stopping;
  }

  async function check() {
    const current = view();
    if (current.screen !== "setup" || current.check === "pending") return;
    show({ screen: "setup", check: "pending" });
    try {
      (await capture(signal)).cancel();
      if (!dead()) show({ screen: "setup", check: "passed" });
    } catch {
      if (!dead()) show({ screen: "setup", check: "failed" });
    }
  }

  async function start(mode: Attempt["mode"]) {
    const current = view();
    if (current.screen !== "setup" || current.check !== "passed" || current.starting) return;
    show({ screen: "setup", check: "passed", starting: mode });
    // The microphone first: a refusal must not use up an attempt.
    try {
      await acquire();
    } catch {
      if (!dead()) show({ screen: "setup", check: "failed" });
      return;
    }
    await send(
      () => port.start(mode),
      (attempt) => {
        try {
          startRecording(attempt);
        } catch {
          // The next answer asks for the microphone again.
          release();
        }
        showAttempt(attempt);
      },
      async () => {
        release();
        await reconcile(() => showSetup("passed"));
        // Back on setup: say that nothing started, or the button seems to do nothing.
        const now = view();
        if (!dead() && now.screen === "setup") show({ ...now, startFailed: true });
      },
    );
  }

  async function record() {
    const now = running();
    if (!now?.attempt.question || (now.answer !== "ready" && now.answer !== "rejected") || answering || arming) return;
    const { attempt } = now;
    const begin = (lease: InterviewAudio) => {
      startRecording(attempt);
      lease.startAnswer();
    };
    try {
      try {
        if (!audio) throw new Error("No microphone");
        begin(audio);
      } catch {
        // A resumed attempt, or a capture that failed: take the microphone again.
        release();
        arming = true;
        const lease = await acquire().finally(() => {
          arming = false;
        });
        // The screen moved on while the browser asked: keep no microphone open.
        if (running()?.attempt.id !== attempt.id || running()?.answer !== now.answer) return release();
        begin(lease);
      }
    } catch {
      release();
      if (!dead()) change({ answer: "rejected" });
      return;
    }
    answering = true;
    pending = undefined;
    answerTimer = setTimeout(() => void finishAnswer(), answerStopMs);
    change({ answer: "recording" });
  }

  async function finishAnswer() {
    if (running()?.answer !== "recording") return;
    const answer = await stopAnswer();
    if (answer && !dead() && running()?.answer === "recording") change({ answer });
  }

  async function sendAnswer() {
    const now = running();
    const clip = pending;
    if (!now || !clip || (now.answer !== "recorded" && now.answer !== "failed")) return;
    const { id } = now.attempt;
    const same = () => running()?.attempt.id === id;
    change({ answer: "sending" });
    await send(
      () => port.answer(id, clip),
      ({ heard, next, attempt }) => {
        if (!same()) return;
        pending = undefined;
        if (attempt.status !== "in_progress") return ended(attempt, heard);
        showAttempt({ ...attempt, question: next }, heard);
      },
      (error) => {
        const current = running();
        if (!current || current.attempt.id !== id) return;
        if (isProblem(error, "attempt-time-over")) return ended({ ...current.attempt, status: "timed_out" });
        if (hasStatus(error, 413, 415, 422)) {
          pending = undefined;
          return change({ answer: "rejected" });
        }
        const failed = () => change({ answer: "failed" });
        return isProblem(error, "interview-state-conflict") ? reconcile(failed) : failed();
      },
    );
  }

  async function end() {
    const now = running();
    if (!now || now.answer === "sending" || now.answer === "ending") return;
    const { id } = now.attempt;
    let previous = now.answer;
    clearTimeout(answerTimer);
    change({ answer: "ending" });
    if (previous === "recording") previous = (await stopAnswer()) ?? "ready";
    if (running()?.attempt.id !== id) return;
    const restore = () => change({ answer: previous });
    await send(
      () => port.end(id),
      (attempt) => {
        if (running()?.attempt.id === id) ended(attempt);
      },
      (error) => {
        if (isProblem(error, "attempt-time-over")) {
          const current = running();
          if (current) ended({ ...current.attempt, status: "timed_out" });
          return;
        }
        return isProblem(error, "interview-state-conflict") ? reconcile(restore) : restore();
      },
    );
  }

  async function retryUpload() {
    const current = view();
    if (current.screen !== "done" || current.upload?.status !== "failed") return;
    setUpload("uploading");
    await upload();
  }

  /** Back to the counters, only once a read has shown that another attempt can follow. */
  async function back() {
    const current = view();
    if (current.screen !== "done" || current.final) return;
    if (!synced) await readAfterEnd();
    const now = view();
    if (dead() || now.screen !== "done") return;
    // A new object lets the button work again when the read failed.
    if (!synced) return show({ ...now });
    if (!now.final) showSetup("passed");
  }

  signal.addEventListener("abort", stop);
  if (signal.aborted) stop();
  else if (options.currentAttempt) showAttempt(options.currentAttempt);
  else showSetup("idle");

  return {
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    snapshot: () => snapshot,
    check,
    start,
    record,
    stop: finishAnswer,
    send: sendAnswer,
    end,
    retryUpload,
    back,
    dispose: stop,
  };
}
