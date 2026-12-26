import { createElement } from "react";

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { describe, expect, it, vi } from "vitest";

import { createI18n } from "@/lib/i18n";
import { type ApiPortalMe, CONSENT_PURPOSES } from "@/lib/portal";

import { PortalHome } from "./portal-home";
import type { ErasureConfirmation } from "./use-erasure-confirmation";

vi.mock("@tanstack/react-router", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@tanstack/react-router")>()),
  useNavigate: () => () => {},
}));

describe.each(["en-US", "pt-BR"] as const)("phone session home in %s", (locale) => {
  it("keeps the privacy contact and gives no sign-in code advice", () => {
    const i18n = createI18n(locale);
    const me = {
      signed_in_with: "phone_code",
      session_reference: "session-1",
      controller: {
        organization_name: "Org",
        business_unit_name: "North",
        country_code: "BR",
        privacy_contact_email: "north@example.org",
      },
      candidate: null,
      notices: Object.fromEntries(["privacy", ...CONSENT_PURPOSES].map((key) => [key, { text: "Notice" }])),
      consents: Object.fromEntries(CONSENT_PURPOSES.map((purpose) => [purpose, { status: "not_granted" }])),
      requests: [],
      profile: { response_days: { export: 1, erasure: 2, review: 3 } },
      can_grant_consent: false,
      grant_blocked_reason: "identity_check",
    } as unknown as ApiPortalMe;
    const markup = renderToStaticMarkup(
      createElement(
        QueryClientProvider,
        { client: new QueryClient() },
        createElement(
          I18nextProvider,
          { i18n },
          createElement(PortalHome, { organizationSlug: "north", me, readAt: 0, erasure: {} as ErasureConfirmation }),
        ),
      ),
    );
    const help = markup.slice(markup.indexOf('data-testid="portal-code-help"'));
    expect(help).toContain(i18n.t("privacy.phone.otherHelp"));
    expect(help).toContain(i18n.t("privacy.phone.requestHelp"));
    expect(help).toContain('href="mailto:north@example.org"');
    expect(markup).not.toContain(i18n.t("privacy.phone.help"));
    expect(markup).not.toContain(i18n.t("privacy.phone.recoveryHelp"));
  });
});
