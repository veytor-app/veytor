import { useState } from "react";

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import { createRoot } from "react-dom/client";
import { I18nextProvider } from "react-i18next";

import { staffRequests } from "@/components/assessments/staff-api";
import { StaffAssessments, type StaffAssessmentsProps } from "@/components/assessments/staff-assessments";
import { ApplicationHistory } from "@/components/pipeline/application-assessments";
import { AutomationEditor } from "@/components/pipeline/automation-editor";
import { pipelineError } from "@/components/pipeline/labels";
import { ApiError, type ProblemDetails } from "@/lib/api-client";
import { createI18n } from "@/lib/i18n";

import "@/styles/app.css";

const params = new URLSearchParams(location.search);
const i18n = createI18n(params.get("locale") === "pt-BR" ? "pt-BR" : "en-US");
document.documentElement.lang = i18n.language;
document.documentElement.className = matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";

const { actions } = staffRequests("unit", "application");

const props: StaffAssessmentsProps = {
  read: () => fetch("/list").then((r) => r.json()),
  readDetail: (id) => fetch(`/detail/${id}`).then((r) => r.json()),
  manage: params.has("read")
    ? undefined
    : {
        templates: [
          { id: "test", title: "Technical", kind: "technical", time_limit_minutes: 20, scored: true },
          { id: "disc", title: "DISC", kind: "disc", time_limit_minutes: null, scored: false },
        ],
        currentStageId: "current",
        stages: [
          { id: "previous", label: "Previous", category: "active", archived_at: null },
          { id: "current", label: "Current", category: "active", archived_at: null },
          { id: "next", label: "Next", category: "active", archived_at: null },
          { id: "archived", label: "Archived", category: "active", archived_at: "2026-01-01" },
          { id: "hired", label: "Hired", category: "hired", archived_at: null },
          { id: "rejected", label: "Rejected", category: "rejected", archived_at: null },
        ],
        send: actions.send,
        resend: (id, input) => write(`resend/${id}`, input),
        cancel: (id) => write(`cancel/${id}`),
        voidResult: (id, input) => write(`void/${id}`, input),
        share: (id) => write(`share/${id}`),
      },
};

async function write(path: string, input?: unknown) {
  const response = await fetch(`/${path}`, { method: "POST", body: JSON.stringify(input) });
  const data = await response.json();
  if (!response.ok) throw data;
  return data;
}

const transition = {
  from_stage_id: "current",
  to_stage_id: "next",
  bulk_move_id: null,
  moved_at: "2026-01-01T00:00:00Z",
};
const history = ["first", "second"].map((id) => ({
  ...transition,
  id,
  moved_by: { kind: "automated" as const, id: null },
}));
const name = (id: string) => id;
const settings = props.manage;
function EditorFixture() {
  const [error, setError] = useState<string>();
  if (!settings) return null;
  return (
    <QueryClientProvider client={new QueryClient()}>
      <AutomationEditor
        unit="unit"
        busy={false}
        error={error}
        reload={undefined}
        reloadFailed={false}
        stage={{
          id: "current",
          category: "active",
          archived_at: null,
          default_key: null,
          name: "Current",
          created_at: "",
          updated_at: "",
          position: "1",
          has_scorecard_template: false,
          job_id: "job",
          entry_automations: params.has("edit")
            ? [
                {
                  id: "saved",
                  type: "send_assessment",
                  template_id: "test",
                  expires_in_days: 14,
                  passing_score: 70,
                  advance_to_stage_id: "next",
                },
              ]
            : [],
        }}
        assessment={settings}
        close={() => undefined}
        save={(values) => {
          setError(undefined);
          void write("automation", values).catch((problem: ProblemDetails) =>
            setError(pipelineError(i18n.t, new ApiError(problem))),
          );
        }}
      />
    </QueryClientProvider>
  );
}

createRoot(document.body).render(
  <I18nextProvider i18n={i18n}>
    <main className="mx-auto max-w-xl p-4">
      {params.has("masked") ? (
        <ApplicationHistory history={history} name={name} />
      ) : params.has("editor") && settings ? (
        <EditorFixture />
      ) : (
        <StaffAssessments
          {...props}
          history={
            params.has("history")
              ? (items, focus) => (
                  <ApplicationHistory
                    items={items}
                    focus={focus}
                    name={name}
                    history={[
                      {
                        ...transition,
                        id: "first",
                        moved_by: { kind: "assessment", id: "one" },
                      },
                    ]}
                  />
                )
              : undefined
          }
        />
      )}
    </main>
  </I18nextProvider>,
);
