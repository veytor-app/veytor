import { createElement } from "react";

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { expect, it } from "vitest";

import type { Candidate } from "@/lib/candidates";
import { createI18n } from "@/lib/i18n";
import { CONSENT_PURPOSES } from "@/lib/portal";

import { StaffRecord } from "./staff-record";

it.each(["en-US", "pt-BR"] as const)(
  "offers recording without a phone and withdrawal only for active consent in %s",
  (locale) => {
    const i18n = createI18n(locale);
    function render(active: boolean, writing = false) {
      const candidate = {
        id: "candidate",
        business_unit_id: "unit",
        phone: null,
        consents: Object.fromEntries(
          CONSENT_PURPOSES.map((key, i) => [key, { status: active && i === 0 ? "active" : "withdrawn" }]),
        ),
      } as Candidate;
      return renderToStaticMarkup(
        createElement(
          QueryClientProvider,
          { client: new QueryClient() },
          createElement(I18nextProvider, { i18n }, createElement(StaffRecord, { candidate, writing })),
        ),
      );
    }
    expect(render(false)).toContain(i18n.t("privacy.staffRecord.request"));
    expect(render(false)).not.toContain("staff-record-withdrawal");
    expect(render(true)).toContain(i18n.t("privacy.staffRecord.withdrawal"));
    expect(render(true, true).match(/disabled=/g)).toHaveLength(2);
  },
);
