// The room operations the attempt host needs (spec §7.6). The live client binds these to the
// generated `/v1/interview-room` paths. A failed operation rejects with an `ApiError`.
import type { Attempt, InterviewAttempts, Question } from "./types";

export type InterviewStatus =
  | "awaiting_speakers"
  | "ready"
  | "invited"
  | "in_progress"
  | "completed"
  | "incomplete"
  | "opted_out"
  | "expired"
  | "cancelled"
  | "purged";

/** The fields of the multipart answer request. */
export type AnswerUpload = {
  client_turn_id: string;
  question_id: string;
  start_ms: number;
  end_ms: number;
  audio: Blob;
};

export type AnswerResult = { heard: string; next: Question | null; attempt: Attempt };

export type RoomSnapshot = {
  status: InterviewStatus;
  attempts: InterviewAttempts;
  current_attempt: Attempt | null;
};

export type AttemptPort = {
  start: (mode: Attempt["mode"]) => Promise<Attempt>;
  answer: (attemptId: string, clip: AnswerUpload) => Promise<AnswerResult>;
  end: (attemptId: string) => Promise<Attempt>;
  upload: (attemptId: string, recording: Blob) => Promise<void>;
  read: () => Promise<RoomSnapshot>;
};

/** The lifetime of one mounted attempt: the room's consent slot supplies it. */
export type AttemptScope = {
  /** Aborted on withdrawal and exit. */
  signal: AbortSignal;
  /** Applies a late result only while the scope is alive. */
  accept: <T>(pending: Promise<T>, apply: (value: T) => void) => Promise<void>;
  /** Runs `cancel` on abort; the returned function unregisters it. */
  registerCleanup: (cancel: () => void) => () => void;
};
