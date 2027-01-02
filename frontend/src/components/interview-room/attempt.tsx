import { type RefObject, useEffect, useId, useRef, useState, useSyncExternalStore } from "react";

import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";

import { Countdown } from "./countdown";
import type { Attempt, AttemptViewState, AttemptViewsProps } from "./types";
import { canSpeak, useSpeech } from "./use-speech";

export type { AttemptViewState, AttemptViewsProps } from "./types";

type Act = (name: string, action: () => void) => void;

/** True when the focused control was removed or disabled and nothing else took the focus. */
const focusLost = () => !document.activeElement || document.activeElement === document.body;

/** False at first, so a live region is on the page, empty, before its text: only then is the text announced. */
function useAfterMount() {
  const [after, setAfter] = useState(false);
  useEffect(() => {
    const timer = window.setTimeout(() => setAfter(true), 100);
    return () => window.clearTimeout(timer);
  }, []);
  return after;
}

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
  // A new screen replaces the controls: the focus follows it to the heading, but not on the first one.
  const heading = useRef<HTMLHeadingElement>(null);
  const screen = useRef(state.screen);
  useEffect(() => {
    if (screen.current !== state.screen) heading.current?.focus();
    screen.current = state.screen;
  }, [state.screen]);
  if (withdrawn) return null;
  const shared = { ...props, act, heading };
  if (state.screen === "setup") return <Setup {...shared} state={state} />;
  if (state.screen === "attempt") return <InProgress key={state.attempt.id} {...shared} state={state} />;
  return <Done {...shared} state={state} />;
}

type ScreenProps<Screen extends AttemptViewState["screen"]> = AttemptViewsProps & {
  state: Extract<AttemptViewState, { screen: Screen }>;
  act: Act;
  heading: RefObject<HTMLHeadingElement | null>;
};

function Setup({ attempts, state, act, heading, onCheck, onStart }: ScreenProps<"setup">) {
  const { t } = useTranslation();
  const passed = state.check === "passed";
  const checkButton = useRef<HTMLButtonElement>(null);
  const checkStatus = useRef<HTMLParagraphElement>(null);
  const previousCheck = useRef(state.check);
  useEffect(() => {
    if (previousCheck.current !== state.check && focusLost()) {
      // Not a start button: one Enter too many would use up an attempt.
      if (state.check === "passed") checkStatus.current?.focus();
      if (state.check === "failed") checkButton.current?.focus();
    }
    previousCheck.current = state.check;
  }, [state.check]);
  const startButtons = useRef<Partial<Record<Attempt["mode"], HTMLButtonElement | null>>>({});
  const previousStarting = useRef(state.starting);
  useEffect(() => {
    const refused = previousStarting.current;
    if (refused && !state.starting && focusLost()) startButtons.current[refused]?.focus();
    previousStarting.current = state.starting;
  }, [state.starting]);
  const modes = [
    { mode: "practice", used: attempts.practice_used, max: attempts.max_practice },
    { mode: "official", used: attempts.official_used, max: attempts.max_official },
  ] as const;
  return (
    <div className="flex flex-col gap-4" data-testid="room-setup">
      <div className="flex flex-wrap items-center gap-3">
        {!passed && (
          <Button
            ref={checkButton}
            data-testid="room-check"
            disabled={state.check === "pending"}
            onClick={() => act("check", onCheck)}
          >
            {t(
              state.check === "pending"
                ? "roomAttempt.checking"
                : state.check === "failed"
                  ? "roomAttempt.retryCheck"
                  : "roomAttempt.check",
            )}
          </Button>
        )}
        <p ref={checkStatus} tabIndex={-1} role="status" className="outline-hidden" data-testid="room-check-status">
          {state.startFailed
            ? t("roomAttempt.startFailed")
            : passed
              ? t("roomAttempt.checkPassed")
              : state.check === "failed"
                ? t("roomAttempt.checkFailed")
                : null}
        </p>
      </div>
      <div className="grid gap-4 sm:grid-cols-2">
        {modes.map(({ mode, used, max }) => {
          const left = Math.max(0, max - used);
          const count = { used: Math.min(used, max), max };
          return (
            <section key={mode} className="bg-card shadow-card flex flex-col gap-2 rounded-xl border p-5">
              <h2
                ref={mode === "practice" ? heading : undefined}
                tabIndex={-1}
                className="text-muted-foreground text-sm outline-hidden"
              >
                {t(`roomAttempt.${mode}.title`)}
              </h2>
              <p className="font-medium tabular-nums" data-testid={`room-${mode}-count`}>
                {t(`roomAttempt.${mode}.used`, count)}
              </p>
              <p className="text-sm">{t(left ? `roomAttempt.${mode}.about` : `roomAttempt.${mode}.exhausted`)}</p>
              {left > 0 && (
                <Button
                  ref={(button) => {
                    startButtons.current[mode] = button;
                  }}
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
  const title = useId();
  return (
    <div className="bg-muted min-w-0 rounded-lg p-4" data-testid="room-heard">
      <h3 id={title} className="text-muted-foreground text-sm">
        {t("roomAttempt.heard")}
      </h3>
      <section
        // biome-ignore lint/a11y/noNoninteractiveTabindex: a scrollable region must be reachable by keyboard.
        tabIndex={0}
        aria-labelledby={title}
        data-testid="room-heard-text"
        className="focus-visible:ring-ring max-h-40 overflow-y-auto rounded-md outline-hidden focus-visible:ring-2"
      >
        <p lang={locale} className="break-words" data-user-content="">
          {text}
        </p>
      </section>
    </div>
  );
}

const ANSWER_ACTIONS = {
  ready: "record",
  recording: "stop",
  recorded: "send",
  sending: "sending",
  failed: "resend",
  rejected: "record",
  ending: "record",
} as const;

function InProgress({
  attempts,
  locale,
  state,
  act,
  heading,
  onRecord,
  onStop,
  onSend,
  onEnd,
}: ScreenProps<"attempt">) {
  const { t } = useTranslation();
  const { attempt, answer, heard } = state;
  const { question } = attempt;
  const [confirming, setConfirming] = useState(false);
  useSpeech(question, locale, answer !== "ready");
  // Speech reads the question itself: a live region would have a screen reader say it over the speech.
  const speaks = canSpeak();
  const afterMount = useAfterMount();
  const busy = answer === "sending" || answer === "ending";
  const onAnswer = answer === "ready" || answer === "rejected" ? onRecord : answer === "recording" ? onStop : onSend;
  // A follow-up belongs to the question already counted as answered.
  const number = question?.kind === "follow_up" ? attempt.answered : attempt.answered + 1;
  const current = Math.max(1, Math.min(number, attempt.total));

  const answerButton = useRef<HTMLButtonElement>(null);
  const endButton = useRef<HTMLButtonElement>(null);
  const keepButton = useRef<HTMLButtonElement>(null);
  const warning = useId();
  const wasConfirming = useRef(false);
  useEffect(() => {
    if (confirming) keepButton.current?.focus();
    else if (wasConfirming.current) endButton.current?.focus();
    wasConfirming.current = confirming;
  }, [confirming]);
  // Sending disables the buttons: give the focus back once the next answer can be given.
  const wasBusy = useRef(false);
  const hasQuestion = question !== null;
  useEffect(() => {
    if (busy) wasBusy.current = true;
    else if (wasBusy.current && hasQuestion) {
      wasBusy.current = false;
      if (focusLost()) answerButton.current?.focus();
    }
  }, [busy, hasQuestion]);
  return (
    <div className="bg-card shadow-card flex flex-col gap-4 rounded-xl border p-5" data-testid="room-attempt">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h2 ref={heading} tabIndex={-1} className="font-semibold outline-hidden">
            {t(`roomAttempt.${attempt.mode}.attempt`, {
              number: attempt.number,
              max: attempt.mode === "practice" ? attempts.max_practice : attempts.max_official,
            })}
          </h2>
          <p className="text-muted-foreground text-sm" data-testid="room-progress">
            {t("roomAttempt.progress", { current, total: attempt.total })}
          </p>
        </div>
        <Countdown attempt={attempt} receivedAt={state.receivedAt} />
      </div>
      <div className={heard ? "grid gap-4 md:grid-cols-3" : "grid gap-4"}>
        <div className="min-w-0 md:col-span-2" aria-live={speaks ? undefined : "polite"} data-testid="room-prompt">
          {(speaks || afterMount) && (
            <>
              {question?.kind === "follow_up" && (
                <p className="text-muted-foreground text-sm">{t("roomAttempt.followUp")}</p>
              )}
              <p lang={locale} className="text-xl break-words" data-testid="room-question" data-user-content="">
                {question?.text}
              </p>
              {!speaks && <p className="text-muted-foreground text-sm">{t("roomAttempt.noSpeech")}</p>}
            </>
          )}
        </div>
        {heard && <Heard text={heard} locale={locale} />}
      </div>
      <p role="status" data-testid="room-answer-status" className="text-sm">
        {answer === "recording" && t("roomAttempt.recording")}
        {answer === "recorded" && t("roomAttempt.recorded")}
        {answer === "failed" && t("roomAttempt.sendFailed")}
        {answer === "rejected" && t("roomAttempt.answerRejected")}
        {answer === "ending" && t("roomAttempt.ending")}
      </p>
      <div className="flex flex-wrap items-center justify-between gap-3">
        <Button
          ref={answerButton}
          data-testid="room-answer"
          disabled={busy || !question}
          onClick={() => act("answer", onAnswer)}
        >
          {t(`roomAttempt.${ANSWER_ACTIONS[answer]}`)}
        </Button>
        {confirming ? (
          <div className="flex flex-wrap items-center gap-2">
            <span id={warning} className="text-sm">
              {t(`roomAttempt.${attempt.mode}.endWarning`)}
            </span>
            <Button
              ref={keepButton}
              aria-describedby={warning}
              variant="outline"
              data-testid="room-end-cancel"
              onClick={() => setConfirming(false)}
            >
              {t("roomAttempt.keepGoing")}
            </Button>
            <Button variant="outline" data-testid="room-end-confirm" disabled={busy} onClick={() => act("end", onEnd)}>
              {t("roomAttempt.endConfirm")}
            </Button>
          </div>
        ) : (
          <Button
            ref={endButton}
            variant="ghost"
            data-testid="room-end"
            disabled={busy}
            onClick={() => setConfirming(true)}
          >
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

function Done({ locale, state, act, heading, onRetryUpload, onBack }: ScreenProps<"done">) {
  const { t } = useTranslation();
  const { attempt, final, heard, upload } = state;
  const afterMount = useAfterMount();
  const unfinished = upload?.status === "uploading" || upload?.status === "failed";
  // A change of upload status replaces or disables the button that had the focus.
  const previousUpload = useRef(upload?.status);
  useEffect(() => {
    if (previousUpload.current !== upload?.status && focusLost()) heading.current?.focus();
    previousUpload.current = upload?.status;
  }, [upload?.status, heading]);
  return (
    <div className="bg-card shadow-card flex flex-col gap-4 rounded-xl border p-5" data-testid="room-done">
      <h2 ref={heading} tabIndex={-1} className="text-xl font-semibold outline-hidden" data-testid="room-ending">
        {t(ENDINGS[attempt.status])}
      </h2>
      {attempt.mode === "practice" && <p>{t("roomAttempt.done.practice")}</p>}
      {heard && <Heard text={heard} locale={locale} />}
      {/* Both status lines stay mounted. Empty, they take no room but stay in the accessibility tree. */}
      <p role="status" className="empty:sr-only" data-testid="room-upload">
        {afterMount && upload ? t(`roomAttempt.upload.${upload.status}`) : null}
      </p>
      {upload && upload.status !== "closed" && !upload.indexed && (
        <p className="bg-warning-subtle text-warning rounded-md p-3 text-sm" data-testid="room-limited-seeking">
          {t("roomAttempt.upload.limitedSeeking")}
        </p>
      )}
      <p role="status" className="empty:sr-only" data-testid="room-finished">
        {afterMount && final && !unfinished ? t("roomAttempt.done.finished") : null}
      </p>
      {upload?.status === "failed" ? (
        <Button
          key="retry"
          className="self-start"
          data-testid="room-upload-retry"
          onClick={() => act("upload", onRetryUpload)}
        >
          {t("roomAttempt.upload.retry")}
        </Button>
      ) : final ? null : (
        <Button
          key="back"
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
