import { useState } from "react";

import { createRoot } from "react-dom/client";
import { I18nextProvider } from "react-i18next";

import { AttemptHost } from "@/components/interview-room/attempt-host";
import type { AttemptPort } from "@/components/interview-room/port";
import { createAttemptScope } from "@/components/interview-room/scope.test-support";
import type { Attempt } from "@/components/interview-room/types";
import { PageHeader } from "@/components/shell/page-header";
import { Button } from "@/components/ui/button";
import { ApiError } from "@/lib/api-client";
import { createI18n } from "@/lib/i18n";
import "@/styles/app.css";

// The attempt host over a fake port: real capture on the browser's fake microphone, no network.
const params = new URLSearchParams(location.search);
const locale = params.get("locale") === "pt-BR" ? "pt-BR" : "en-US";
const i18n = createI18n(locale);
document.documentElement.lang = locale;
document.documentElement.className = matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";

declare global {
  interface Window {
    port: {
      calls: string[];
      turns: { id: string; bytes: number[] }[];
      uploads: Blob[];
    };
  }
}
window.port = { calls: [], turns: [], uploads: [] };

const unavailable = () => new ApiError({ type: "about:blank", title: "Unavailable", status: 503 });
const counters = { practice_used: 0, official_used: 0, max_practice: 3, max_official: 2 };

function attempt(mode: Attempt["mode"], change: Partial<Attempt> = {}): Attempt {
  return {
    id: mode,
    mode,
    number: 1,
    status: "in_progress",
    server_now: "2040-01-01T12:00:00Z",
    deadline_at: "2040-01-01T12:10:00Z",
    answered: 0,
    total: 1,
    question: { question_id: "first", kind: "question", text: "What did you do?" },
    ...change,
  };
}

const port: AttemptPort = {
  async start(mode) {
    window.port.calls.push(`start:${mode}`);
    counters[`${mode}_used`] += 1;
    return attempt(mode);
  },
  async answer(id, clip) {
    window.port.calls.push("answer");
    const bytes = Array.from(new Uint8Array(await clip.audio.arrayBuffer()));
    window.port.turns.push({ id: clip.client_turn_id, bytes });
    const mode = id as Attempt["mode"];
    if (mode === "official" && window.port.turns.length === 2) throw unavailable();
    return {
      heard: "I planned the work.",
      next: null,
      attempt: attempt(mode, { status: "completed", answered: 1, question: null }),
    };
  },
  async end(id) {
    window.port.calls.push("end");
    return attempt(id as Attempt["mode"], { status: "ended_by_candidate" });
  },
  async upload(_, recording) {
    window.port.calls.push("upload");
    window.port.uploads.push(recording);
    if (window.port.uploads.length === 1) throw unavailable();
  },
  async read() {
    window.port.calls.push("read");
    return { status: "in_progress", attempts: { ...counters }, current_attempt: null };
  },
};

const scope = createAttemptScope();

function Fixture() {
  const [withdrawn, setWithdrawn] = useState(false);
  return (
    <main className="mx-auto flex max-w-5xl flex-col gap-4 p-4">
      <PageHeader
        compact
        title="Veytor"
        actions={
          <Button
            data-testid="human"
            variant="outline"
            disabled={withdrawn}
            onClick={() => {
              scope.stop();
              setWithdrawn(true);
            }}
          >
            {i18n.t("roomAttempt.human")}
          </Button>
        }
      />
      <AttemptHost
        locale={locale}
        attempts={{ ...counters }}
        currentAttempt={null}
        status="invited"
        scope={scope}
        port={port}
        onInvalidLink={() => window.port.calls.push("invalid")}
      />
    </main>
  );
}

createRoot(document.getElementById("root") as HTMLElement).render(
  <I18nextProvider i18n={i18n}>
    <Fixture />
  </I18nextProvider>,
);
