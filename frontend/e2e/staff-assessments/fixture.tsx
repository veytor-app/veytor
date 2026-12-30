import { createRoot } from "react-dom/client";
import { I18nextProvider } from "react-i18next";

import { StaffAssessments, type StaffAssessmentsProps } from "@/components/assessments/staff-assessments";
import { createApiClient } from "@/lib/api-client";
import { createI18n } from "@/lib/i18n";

import type { paths } from "../../../openapi/assessment-contract.gen";
import "@/styles/app.css";

const params = new URLSearchParams(location.search);
const i18n = createI18n(params.get("locale") === "pt-BR" ? "pt-BR" : "en-US");
document.documentElement.lang = i18n.language;
document.documentElement.className = matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";

const client = createApiClient<paths>({ fetch: (request) => fetch(new Request("/send", request)) });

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
        send: (body) =>
          client.POST("/v1/business-units/{business_unit_id}/applications/{application_id}/assessments", {
            params: { path: { business_unit_id: "unit", application_id: "application" } },
            body,
          }),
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

createRoot(document.body).render(
  <I18nextProvider i18n={i18n}>
    <main className="mx-auto max-w-xl p-4">
      <StaffAssessments {...props} />
    </main>
  </I18nextProvider>,
);
