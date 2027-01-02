import { useState } from "react";

import { createRoot } from "react-dom/client";
import { I18nextProvider } from "react-i18next";

import { type AttemptViewState, AttemptViews } from "@/components/interview-room/attempt";
import type { Attempt } from "@/components/interview-room/types";
import { PageHeader } from "@/components/shell/page-header";
import { Button } from "@/components/ui/button";
import { createI18n } from "@/lib/i18n";
import "@/styles/app.css";

// A host over typed fixtures: no microphone, no network. `window.room` plays the server.
const params = new URLSearchParams(location.search);
const locale = params.get("locale") === "pt-BR" ? "pt-BR" : "en-US";
const i18n = createI18n(locale);
document.documentElement.lang = locale;
document.documentElement.className = matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
const practice = params.get("scenario") === "practice";
const attempts = {
  practice_used: practice ? 2 : 3,
  official_used: practice ? 2 : 1,
  max_practice: 3,
  max_official: 2,
};
const scope = new AbortController();

function attempt(mode: Attempt["mode"]): Attempt {
  return {
    id: "one",
    mode,
    number: mode === "practice" ? 3 : 2,
    answered: 0,
    total: mode === "practice" ? 1 : 2,
    status: "in_progress",
    // A server clock years away from the browser's: only the difference counts.
    server_now: "2040-01-01T12:00:00Z",
    deadline_at: mode === "practice" ? "2040-01-01T12:02:00Z" : "2040-01-01T12:10:00Z",
    question: { question_id: "first", kind: "question", text: "What did you do?" },
  };
}

declare global {
  interface Window {
    room: { show: (state: AttemptViewState) => void; calls: string[] };
  }
}

function Fixture() {
  const [state, setState] = useState<AttemptViewState>({ screen: "setup", check: practice ? "passed" : "idle" });
  window.room = { show: setState, calls: window.room?.calls ?? [] };
  const call = (name: string) => () => {
    window.room.calls.push(name);
  };
  return (
    <main className="mx-auto flex max-w-5xl flex-col gap-4 p-4">
      <PageHeader
        compact
        title="Veytor"
        actions={
          <Button data-testid="human" variant="outline" onClick={() => scope.abort()}>
            {i18n.t("roomAttempt.human")}
          </Button>
        }
      />
      <AttemptViews
        locale={locale}
        signal={scope.signal}
        attempts={attempts}
        state={state}
        onCheck={() => {
          call("check")();
          setState({ screen: "setup", check: "pending" });
        }}
        onStart={(mode) => {
          call(`start:${mode}`)();
          setState({ screen: "attempt", attempt: attempt(mode), receivedAt: performance.now(), answer: "ready" });
        }}
        onRecord={call("record")}
        onStop={call("stop")}
        onSend={call("send")}
        onEnd={call("end")}
        onRetryUpload={call("retry-upload")}
        onBack={call("back")}
      />
    </main>
  );
}

createRoot(document.getElementById("root") as HTMLElement).render(
  <I18nextProvider i18n={i18n}>
    <Fixture />
  </I18nextProvider>,
);
