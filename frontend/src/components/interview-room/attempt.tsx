import { useRef, useState, useSyncExternalStore } from "react";

import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";

import { Countdown } from "./countdown";
import type { Attempt, AttemptViewState, AttemptViewsProps } from "./types";
import { canSpeak, useSpeech } from "./use-speech";

export type { AttemptViewState, AttemptViewsProps } from "./types";

type Act = (name: string, action: () => void) => void;

/** The attempt screens of the interview room. The host owns the network, the media and the human choice. */
export function AttemptViews(props: AttemptViewsProps) {
  const { signal, state } = props;
  const withdrawn = useSyncExternalStore(
    (changed) => {
      signal.addEventListener("abort", changed);
      return () => signal.removeEventListener("abort", changed);
    },
    () => signal.aborted,
    () => signal.aborted,
  );
  // Each action once per state: a second click before the host answers sends nothing.
  const sent = useRef<{ state?: AttemptViewState; names: Set<string> }>({ names: new Set() });
  const act: Act = (name, action) => {
    if (sent.current.state !== state) sent.current = { state, names: new Set() };
    if (sent.current.names.has(name) || signal.aborted) return;
    sent.current.names.add(name);
    action();
  };
  if (withdrawn) return null;
  if (state.screen === "setup") return <Setup {...props} state={state} act={act} />;
  if (state.screen === "attempt") return <InProgress key={state.attempt.id} {...props} state={state} act={act} />;
  return <Done {...props} state={state} act={act} />;
}

type ScreenProps<Screen extends AttemptViewState["screen"]> = AttemptViewsProps & {
  state: Extract<AttemptViewState, { screen: Screen }>;
  act: Act;
};

function Setup({ attempts, state, act, onCheck, onStart }: ScreenProps<"setup">) {
  const { t } = useTranslation();
  const passed = state.check === "passed";
  const modes = [
    { mode: "practice", used: attempts.practice_used, max: attempts.max_practice },
    { mode: "official", used: attempts.official_used, max: attempts.max_official },
  ] as const;
  return (
    <div className="flex flex-col gap-4" data-testid="room-setup">
      <div className="flex flex-wrap items-center gap-3">
        {!passed && (
          <Button data-testid="room-check" disabled={state.check === "pending"} onClick={() => act("check", onCheck)}>
            {t(
              state.check === "pending"
                ? "roomAttempt.checking"
                : state.check === "failed"
                  ? "roomAttempt.retryCheck"
                  : "roomAttempt.check",
            )}
          </Button>
        )}
        <p role="status" data-testid="room-check-status">
          {passed ? t("roomAttempt.checkPassed") : state.check === "failed" ? t("roomAttempt.checkFailed") : null}
        </p>
      </div>
      <div className="grid gap-4 sm:grid-cols-2">
        {modes.map(({ mode, used, max }) => {
          const left = Math.max(0, max - used);
          return (
            <section key={mode} className="bg-card shadow-card flex flex-col gap-2 rounded-xl border p-5">
              <h2 className="text-muted-foreground text-sm">{t(`roomAttempt.${mode}.title`)}</h2>
              <p data-testid={`room-${mode}-count`}>
                <span className="font-display text-4xl tabular-nums">{left}</span>{" "}
                <span className="text-muted-foreground text-sm">{t("roomAttempt.left", { max })}</span>
              </p>
              <p className="text-sm">{t(left ? `roomAttempt.${mode}.about` : `roomAttempt.${mode}.exhausted`)}</p>
              {left > 0 && (
                <Button
                  className="mt-auto self-start"
                  variant={passed && mode === "official" ? "default" : "outline"}
                  data-testid={`room-${mode}`}
                  disabled={!passed || state.starting !== undefined}
                  onClick={() => act("start", () => onStart(mode))}
                >
                  {t(state.starting === mode ? "roomAttempt.starting" : `roomAttempt.${mode}.start`)}
                </Button>
              )}
            </section>
          );
        })}
      </div>
    </div>
  );
}

function Heard({ text, locale }: { text: string; locale: string }) {
  const { t } = useTranslation();
  return (
    <section className="bg-muted min-w-0 rounded-lg p-4" data-testid="room-heard">
      <h3 className="text-muted-foreground text-sm">{t("roomAttempt.heard")}</h3>
      <p lang={locale} className="max-h-40 overflow-y-auto break-words" data-user-content="">
        {text}
      </p>
    </section>
  );
}

const ANSWER_ACTIONS = {
  ready: "record",
  recording: "stop",
  recorded: "send",
  sending: "sending",
  failed: "resend",
  ending: "record",
} as const;

function InProgress({ locale, state, act, onRecord, onStop, onSend, onEnd }: ScreenProps<"attempt">) {
  const { t } = useTranslation();
  const { attempt, answer, heard } = state;
  const { question } = attempt;
  const [confirming, setConfirming] = useState(false);
  useSpeech(question, locale, answer !== "ready");
  const busy = answer === "sending" || answer === "ending";
  const onAnswer = answer === "ready" ? onRecord : answer === "recording" ? onStop : onSend;
  const current = Math.min(attempt.answered + 1, attempt.total);
  return (
    <div className="bg-card shadow-card flex flex-col gap-4 rounded-xl border p-5" data-testid="room-attempt">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h2 className="font-semibold">{t(`roomAttempt.${attempt.mode}.attempt`, { number: attempt.number })}</h2>
          <p className="text-muted-foreground text-sm" data-testid="room-progress">
            {t("roomAttempt.progress", { current, total: attempt.total })}
          </p>
        </div>
        <Countdown attempt={attempt} receivedAt={state.receivedAt} />
      </div>
      <div className={heard ? "grid gap-4 md:grid-cols-3" : "grid gap-4"}>
        <div className="min-w-0 md:col-span-2" aria-live="polite">
          {question?.kind === "follow_up" && (
            <p className="text-muted-foreground text-sm">{t("roomAttempt.followUp")}</p>
          )}
          <p lang={locale} className="text-xl break-words" data-testid="room-question" data-user-content="">
            {question?.text}
          </p>
          {!canSpeak() && <p className="text-muted-foreground text-sm">{t("roomAttempt.noSpeech")}</p>}
        </div>
        {heard && <Heard text={heard} locale={locale} />}
      </div>
      <p role="status" data-testid="room-answer-status" className="text-sm">
        {answer === "recording" && t("roomAttempt.recording")}
        {answer === "recorded" && t("roomAttempt.recorded")}
        {answer === "failed" && t("roomAttempt.sendFailed")}
        {answer === "ending" && t("roomAttempt.ending")}
      </p>
      <div className="flex flex-wrap items-center justify-between gap-3">
        <Button data-testid="room-answer" disabled={busy || !question} onClick={() => act("answer", onAnswer)}>
          {t(`roomAttempt.${ANSWER_ACTIONS[answer]}`)}
        </Button>
        {confirming ? (
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-sm">{t(`roomAttempt.${attempt.mode}.endWarning`)}</span>
            <Button variant="outline" data-testid="room-end-cancel" onClick={() => setConfirming(false)}>
              {t("roomAttempt.keepGoing")}
            </Button>
            <Button variant="outline" data-testid="room-end-confirm" disabled={busy} onClick={() => act("end", onEnd)}>
              {t("roomAttempt.endConfirm")}
            </Button>
          </div>
        ) : (
          <Button variant="ghost" data-testid="room-end" disabled={busy} onClick={() => setConfirming(true)}>
            {t("roomAttempt.end")}
          </Button>
        )}
      </div>
    </div>
  );
}

const ENDINGS = {
  completed: "roomAttempt.done.completed",
  ended_by_candidate: "roomAttempt.done.ended",
  timed_out: "roomAttempt.done.timedOut",
  in_progress: "roomAttempt.done.ended",
} as const satisfies Record<Attempt["status"], string>;

function Done({ locale, state, act, onRetryUpload, onBack }: ScreenProps<"done">) {
  const { t } = useTranslation();
  const { attempt, heard, upload } = state;
  return (
    <div className="bg-card shadow-card flex flex-col gap-4 rounded-xl border p-5" data-testid="room-done">
      <h2 role="status" className="text-xl font-semibold" data-testid="room-ending">
        {t(ENDINGS[attempt.status])}
      </h2>
      {attempt.mode === "practice" && <p>{t("roomAttempt.done.practice")}</p>}
      {heard && <Heard text={heard} locale={locale} />}
      {upload && (
        <p role="status" data-testid="room-upload">
          {t(`roomAttempt.upload.${upload.status}`)}
        </p>
      )}
      {upload && !upload.indexed && (
        <p className="bg-warning-subtle text-warning rounded-md p-3 text-sm" data-testid="room-limited-seeking">
          {t("roomAttempt.upload.limitedSeeking")}
        </p>
      )}
      {upload?.status === "failed" ? (
        <Button className="self-start" data-testid="room-upload-retry" onClick={() => act("upload", onRetryUpload)}>
          {t("roomAttempt.upload.retry")}
        </Button>
      ) : (
        <Button
          className="self-start"
          variant="outline"
          data-testid="room-back"
          disabled={upload?.status === "uploading"}
          onClick={() => act("back", onBack)}
        >
          {t("roomAttempt.done.back")}
        </Button>
      )}
    </div>
  );
}
