import { useEffect, useRef, useState, useSyncExternalStore } from "react";

import { useTranslation } from "react-i18next";

import { AttemptViews } from "./attempt";
import { type AttemptHostOptions, createAttemptHost } from "./host";

export type { AnswerResult, AnswerUpload, AttemptPort, AttemptScope, InterviewStatus, RoomSnapshot } from "./port";

export type AttemptHostProps = Omit<AttemptHostOptions, "capture" | "index"> & {
  /** The candidate's locale, used to read questions aloud. */
  locale: string;
};

type Host = ReturnType<typeof createAttemptHost>;

/**
 * Runs the attempts of one consent scope. `attempts`, `currentAttempt` and `status` are the room as it
 * was when the scope started; later reads go through `port`. A new `scope.signal` starts over.
 */
export function AttemptHost(props: AttemptHostProps) {
  // The parent may pass new objects on every render; the host keeps the latest.
  const latest = useRef(props);
  latest.current = props;
  const [host, setHost] = useState<Host>();
  const { signal } = props.scope;
  useEffect(() => {
    const { scope } = latest.current;
    const current = createAttemptHost({
      attempts: latest.current.attempts,
      currentAttempt: latest.current.currentAttempt,
      status: latest.current.status,
      scope: { ...scope, signal },
      port: {
        start: (mode) => latest.current.port.start(mode),
        answer: (id, clip) => latest.current.port.answer(id, clip),
        end: (id) => latest.current.port.end(id),
        upload: (id, blob) => latest.current.port.upload(id, blob),
        read: () => latest.current.port.read(),
      },
      onInvalidLink: () => latest.current.onInvalidLink(),
    });
    setHost(current);
    return current.dispose;
  }, [signal]);
  return host ? <Attempts host={host} locale={props.locale} signal={signal} /> : null;
}

function Attempts({ host, locale, signal }: { host: Host; locale: string; signal: AbortSignal }) {
  const { t } = useTranslation();
  const { view, attempts } = useSyncExternalStore(host.subscribe, host.snapshot, host.snapshot);
  if (view.screen === "closed") return null;
  if (view.screen === "over") {
    return (
      <p role="status" data-testid="room-finished">
        {t("roomAttempt.done.finished")}
      </p>
    );
  }
  return (
    <AttemptViews
      locale={locale}
      signal={signal}
      attempts={attempts}
      state={view}
      onCheck={() => void host.check()}
      onStart={(mode) => void host.start(mode)}
      onRecord={() => void host.record()}
      onStop={() => void host.stop()}
      onSend={() => void host.send()}
      onEnd={() => void host.end()}
      onRetryUpload={() => void host.retryUpload()}
      onBack={() => void host.back()}
    />
  );
}
