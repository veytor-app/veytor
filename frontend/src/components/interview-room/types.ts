// The fields of the room contract that the attempt views use (spec §7.6).
export type Question = { question_id: string; kind: "question" | "follow_up"; text: string };

export type Attempt = {
  id: string;
  mode: "practice" | "official";
  number: number;
  status: "in_progress" | "completed" | "ended_by_candidate" | "timed_out";
  server_now: string;
  deadline_at: string;
  answered: number;
  total: number;
  question: Question | null;
};

export type InterviewAttempts = {
  practice_used: number;
  official_used: number;
  max_practice: number;
  max_official: number;
};

export type AttemptViewState =
  | {
      screen: "setup";
      check: "idle" | "pending" | "failed" | "passed";
      starting?: Attempt["mode"];
      startFailed?: boolean;
    }
  | {
      screen: "attempt";
      attempt: Attempt;
      /** `performance.now()` when the server's snapshot of `attempt` arrived. */
      receivedAt: number;
      answer: "ready" | "recording" | "recorded" | "sending" | "failed" | "rejected" | "ending";
      /** The transcript of the answer just sent. */
      heard?: string;
    }
  | {
      screen: "done";
      attempt: Attempt;
      heard?: string;
      /** No further attempt can follow: the interview is over. */
      final: boolean;
      /** Only an official attempt has a recording to upload. `closed`: the server no longer accepts it. */
      upload?: { status: "uploading" | "uploaded" | "failed" | "closed"; indexed: boolean };
    };

export type AttemptViewsProps = {
  /** The candidate's locale, used to read questions aloud. */
  locale: string;
  /** Aborted when the candidate withdraws: nothing of the attempt stays on screen. */
  signal: AbortSignal;
  attempts: InterviewAttempts;
  /** Every callback must be answered with a new `state` object; until then the views ignore repeats. */
  state: AttemptViewState;
  onCheck: () => void;
  onStart: (mode: Attempt["mode"]) => void;
  onRecord: () => void;
  onStop: () => void;
  onSend: () => void;
  onEnd: () => void;
  onRetryUpload: () => void;
  onBack: () => void;
};
