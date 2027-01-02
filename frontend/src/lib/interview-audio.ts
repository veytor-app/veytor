const opus = "audio/webm;codecs=opus";
const answerLimitMs = 180_000;
// Allow for recorder startup and timer jitter before enforcing the hard limit.
const automaticStopMs = answerLimitMs - 250;
const MiB = 1024 * 1024;

/** Integer milliseconds since startAttempt(), or since startAnswer() in practice. */
export interface AnswerClip {
  clip: Blob;
  startMs: number;
  endMs: number;
}

/** One microphone lease. Start the official recording once, before the first answer.
 * Practice uses only the answer methods. Always cancel on exit or consent withdrawal.
 */
export interface InterviewAudio {
  startAttempt(): void;
  startAnswer(): void;
  /** Collects the final chunk. An overrun rejects with RangeError and allows a retry. */
  stopAnswer(): Promise<AnswerClip>;
  /** Stops the official recording and releases the microphone. Finish any answer first. */
  finishAttempt(): Promise<Blob>;
  /** Discards pending media and releases the microphone. Safe to call repeatedly. */
  cancel(): void;
}

interface Recording {
  stop(): Promise<Blob>;
  discard(): void;
}

/** Call only after explicit user action and consent. Aborting during the permission
 * prompt releases any stream the browser subsequently grants.
 */
export async function captureInterviewAudio(signal?: AbortSignal): Promise<InterviewAudio> {
  signal?.throwIfAborted();
  if (!MediaRecorder.isTypeSupported(opus)) throw new Error("WebM Opus unavailable");
  const stream = await navigator.mediaDevices.getUserMedia({ audio: true, video: false });
  let attempt: Recording | undefined;
  let answer: Recording | undefined;
  let origin: number | undefined;
  let collectAnswer: (() => Promise<AnswerClip>) | undefined;
  let finishing = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let failure: Error | undefined;
  let closed = false;

  function cancel() {
    if (closed) return;
    closed = true;
    signal?.removeEventListener("abort", cancel);
    clearTimeout(timer);
    answer?.discard();
    attempt?.discard();
    for (const track of stream.getTracks()) track.stop();
  }
  function checkOpen() {
    if (failure) throw failure;
    if (closed) throw new DOMException("Capture closed", "AbortError");
  }
  function fail(error: Error) {
    failure = error;
    cancel();
  }
  signal?.addEventListener("abort", cancel);
  if (signal?.aborted) {
    cancel();
    signal.throwIfAborted();
  }

  function record(maxBytes: number): Recording {
    const chunks: Blob[] = [];
    let size = 0;
    let stopped = false;
    let resolve: () => void;
    const complete = new Promise<void>((done) => {
      resolve = done;
    });
    let recorder: MediaRecorder;
    try {
      recorder = new MediaRecorder(stream, { mimeType: opus });
      recorder.start(1000);
    } catch (error) {
      cancel();
      throw error;
    }
    recorder.ondataavailable = ({ data }) => {
      if (closed || !data.size) return;
      size += data.size;
      if (size > maxBytes) {
        fail(new RangeError("Recording exceeds byte limit"));
        return;
      }
      chunks.push(data);
    };
    recorder.onerror = () => fail(new Error("Audio recording failed"));
    recorder.onstop = () => {
      if (!stopped) fail(new Error("Audio recording stopped unexpectedly"));
      resolve();
    };
    return {
      async stop() {
        checkOpen();
        if (!stopped) {
          stopped = true;
          try {
            recorder.stop();
          } catch (error) {
            cancel();
            throw error;
          }
        }
        await complete;
        checkOpen();
        if (!size) {
          cancel();
          throw new Error("Empty recording");
        }
        return new Blob(chunks, { type: "audio/webm" });
      },
      discard() {
        chunks.length = 0;
        stopped = true;
        recorder.ondataavailable = null;
        recorder.onerror = null;
        recorder.onstop = null;
        if (recorder.state !== "inactive") recorder.stop();
        resolve();
      },
    };
  }

  return {
    startAttempt() {
      checkOpen();
      if (attempt || answer) throw new Error("Capture already started");
      origin = performance.now();
      attempt = record(64 * MiB);
    },
    startAnswer() {
      checkOpen();
      if (finishing) throw new Error("Attempt is finishing");
      if (answer || collectAnswer) throw new Error("Answer already started");
      const started = performance.now();
      const base = origin ?? started;
      const startMs = Math.round(started - base);
      const recording = record(8 * MiB);
      answer = recording;
      const stop = async () => {
        const stopped = performance.now();
        if (stopped - started > answerLimitMs) {
          recording.discard();
          answer = undefined;
          throw new RangeError("Answer exceeds three minutes");
        }
        const clip = await recording.stop();
        return { clip, startMs, endMs: Math.round(stopped - base) };
      };
      let result: Promise<AnswerClip> | undefined;
      collectAnswer = () => result ?? stop();
      timer = setTimeout(() => {
        result = stop();
        // The timer can fire before stopAnswer() collects the original rejection.
        void result.catch(() => {});
      }, automaticStopMs);
    },
    async stopAnswer() {
      checkOpen();
      if (!collectAnswer) throw new Error("No active answer");
      const collect = collectAnswer;
      collectAnswer = undefined;
      clearTimeout(timer);
      const result = await collect();
      checkOpen();
      answer = undefined;
      return result;
    },
    async finishAttempt() {
      checkOpen();
      if (finishing) throw new Error("Attempt is finishing");
      if (!attempt || answer || collectAnswer) throw new Error("Attempt cannot finish");
      finishing = true;
      try {
        return await attempt.stop();
      } finally {
        cancel();
      }
    },
    cancel,
  };
}
