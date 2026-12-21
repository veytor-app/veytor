import { createElement } from "react";

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { expect, it } from "vitest";

import type { Candidate } from "@/lib/candidates";
import { codeChannel } from "@/lib/code-channel";
import { createI18n } from "@/lib/i18n";

import { StaffPhone } from "./staff-phone";

it.each(["en-US", "pt-BR"] as const)("keeps confirmation independent of recovery availability in %s", (locale) => {
  const i18n = createI18n(locale);
  function render(sent: number, configured = true, phone: string | null = "+5511999999999") {
    const client = new QueryClient();
    client.setQueryData<unknown>(codeChannel.queryKey, {
      channel_configured: configured,
      lanes: { recovery: { sent, allowance: 5 } },
    });
    const candidate = { phone, id: "candidate", business_unit_id: "unit" } as Candidate;
    return renderToStaticMarkup(
      createElement(
        QueryClientProvider,
        { client },
        createElement(I18nextProvider, { i18n }, createElement(StaffPhone, { candidate, writing: false })),
      ),
    );
  }
  expect(render(2)).toContain(i18n.t("privacy.staffPhone.left", { left: 3 }));
  expect(render(2)).not.toContain("disabled=");
  for (const sent of [5, 6]) {
    const html = render(sent);
    expect(html).toContain(i18n.t("privacy.staffPhone.spent"));
    expect(html).toMatch(/<button[^>]*data-testid="staff-phone-recover"[^>]*disabled/);
    expect(html.match(/disabled=/g)).toHaveLength(1);
  }
  expect(render(1, false)).toContain(i18n.t("privacy.staffPhone.off"));
  expect(render(1, true, null)).toBe("");
});
