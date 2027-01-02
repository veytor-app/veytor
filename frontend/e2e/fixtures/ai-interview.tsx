import "@fontsource-variable/hanken-grotesk";
import "@fontsource-variable/bricolage-grotesque";
import "@/styles/tokens.css";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createRootRoute, createRouter, RouterContextProvider } from "@tanstack/react-router";

import { createRoot } from "react-dom/client";
import { I18nextProvider } from "react-i18next";

import { AiInterviewControls, type AiInterviewControlsProps } from "@/components/interviews/ai-interview-controls";
import { ApiError } from "@/lib/api-client";
import { createI18n } from "@/lib/i18n";
import type { Locale } from "@/lib/preferences";

type Props = AiInterviewControlsProps;
type Interview = Props["interviews"][number];
const started = "2027-01-02T10:00:00Z";
const interview: Interview = {
  id: "first",
  application_id: "application",
  stage_id: "screen",
  kind: "ai_autonomous_voice",
  status: "invited",
  created_at: started,
  expires_at: "2027-01-09T10:00:00Z",
  attempts: { practice_used: 1, official_used: 0, max_practice: 3, max_official: 2 },
  completed_at: null,
  duration_ms: null,
  has_transcript: false,
  interviewer: null,
  locale: "en-US",
  opted_out_at: null,
  recording: null,
  speaker_labels: [],
  synthesis: null,
};
const active = {
  items: [
    {
      id: "practice",
      mode: "practice",
      status: "in_progress",
      number: 1,
      started_at: started,
      deadline_at: "2027-01-02T10:02:00Z",
      ended_at: null,
    },
  ],
} satisfies Awaited<ReturnType<Props["attempts"]>>;

export function mount(locale: Locale, theme: string) {
  document.documentElement.lang = locale;
  document.documentElement.classList.toggle("dark", theme === "dark");
  const i18n = createI18n(locale);
  const root = createRoot(document.body);
  const client = new QueryClient();
  const calls: string[] = [];
  let issue: unknown;
  let historyIssue: ApiError | undefined;
  // The "no access" page links home, so it needs a router around it.
  const router = createRouter({ routeTree: createRootRoute() });
  let pending: Promise<void> | undefined;
  let resume: (() => void) | undefined;
  let current = interview;
  let history: Awaited<ReturnType<Props["attempts"]>> = active;
  const props: Props = {
    identity: "staff",
    edition: "enterprise",
    canRead: true,
    canManage: true,
    application: { business_unit_id: "unit", application_id: "application" },
    candidateId: "candidate",
    email: "candidate@example.org",
    anonymized: false,
    currentStageId: "screen",
    interviews: [],
    stages: [
      { id: "screen", category: "active", name: null, default_key: "screening", archived_at: null },
      { id: "panel", category: "active", name: null, default_key: "interview", archived_at: null },
    ],
    async send(path, body, signal) {
      calls.push(JSON.stringify({ path, body }));
      await pending;
      if (signal.aborted) calls.push("aborted");
      if (issue) throw issue;
      current = { ...interview, stage_id: body.stage_id, application_id: path.application_id };
      return current;
    },
    async resend(path) {
      calls.push(`resend:${path.interview_id}`);
      if (issue) throw issue;
      history = {
        items: active.items.map((attempt) => ({ ...attempt, status: "timed_out", ended_at: "2027-01-02T10:01:00Z" })),
      };
      // Keep the first read pending while the refreshed history returns immediately.
      pending = undefined;
      return current;
    },
    async cancel(path) {
      calls.push(`cancel:${path.interview_id}`);
      if (issue) throw issue;
      current = { ...current, status: "cancelled" };
      return current;
    },
    async attempts(path, signal) {
      calls.push(`attempts:${path.interview_id}`);
      const snapshot = history;
      await pending;
      if (signal.aborted) calls.push("read-aborted");
      if (historyIssue) throw historyIssue;
      return snapshot;
    },
    async refresh(path, signal, id) {
      calls.push(`refresh:${path.application_id}:${id}`);
      if (!signal.aborted) render({ interviews: [current] });
    },
  };
  function render(changes: Partial<Props>) {
    Object.assign(props, changes);
    root.render(
      <RouterContextProvider router={router}>
        <I18nextProvider i18n={i18n}>
          <QueryClientProvider client={client}>
            <main className="bg-background text-foreground mx-auto grid max-w-2xl p-4">
              <AiInterviewControls {...props} />
            </main>
          </QueryClientProvider>
        </I18nextProvider>
      </RouterContextProvider>,
    );
  }
  render({});
  return {
    calls,
    render,
    fail(problem: unknown) {
      issue = problem;
    },
    failAttempts(type: string) {
      historyIssue = new ApiError({ type, title: "Forbidden", status: 403 });
    },
    show(status: Interview["status"]) {
      current = { ...interview, status };
      render({ interviews: [current] });
    },
    hold() {
      pending = new Promise<void>((resolve) => {
        resume = resolve;
      });
    },
    release() {
      resume?.();
      pending = undefined;
    },
  };
}

declare global {
  interface Window {
    fixture: ReturnType<typeof mount>;
    fixtureApp: { mount: typeof mount };
  }
}
