import { createElement } from "react";

import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { expect, it } from "vitest";

import { createI18n } from "@/lib/i18n";

import { PhoneRequests } from "./phone-requests";

it.each(["en-US", "pt-BR"] as const)("shows only phone-safe request details in %s", (locale) => {
  const i18n = createI18n(locale);
  const request = {
    id: "r1",
    kind: "export",
    status: "awaiting_identity_check",
    received_via: "phone_call",
    created_at: "2026-01-01T12:00:00Z",
    due_at: "2037-01-01T12:00:00Z",
    has_response: true,
    response: "private answer",
  };
  const html = renderToStaticMarkup(
    createElement(
      I18nextProvider,
      { i18n },
      createElement(PhoneRequests, {
        days: { export: 13, erasure: 21, review: 32 },
        requests: [
          request,
          { ...request, id: "r2", kind: "human_review", status: "completed", completed_at: "2028-01-01T12:00:00Z" },
        ],
      }),
    ),
  );
  for (const value of [
    i18n.t("privacy.phone.call"),
    i18n.t("candidates.requests.statuses.awaiting_identity_check"),
    i18n.t("privacy.phone.answerHelp"),
    i18n.t("privacy.phone.policy", { exportDays: 13, erasureDays: 21, reviewDays: 32 }),
    "2026",
    "2028",
  ])
    expect(html).toContain(value);
  expect(html).not.toMatch(
    /2037|private answer|awaiting_identity_check<|privacy-request-due|overdue|privacy-request-answered|href=/,
  );
});
