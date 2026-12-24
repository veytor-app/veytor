import { createElement } from "react";

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { describe, expect, it } from "vitest";

import { createI18n } from "@/lib/i18n";

import { CodeHelp, PortalPhone } from "./portal-phone";
import { PortalRequestCard } from "./portal-request-card";

it.each(["en-US", "pt-BR"] as const)(
  "keeps both anonymous help options identical and forgets the previous contact in %s",
  (locale) => {
    const i18n = createI18n(locale);
    const render = (child: React.ReactElement) => renderToStaticMarkup(createElement(I18nextProvider, { i18n }, child));
    const anonymous = render(createElement(CodeHelp, {}));
    expect(anonymous).toContain(i18n.t("privacy.phone.requestHelp"));
    expect(anonymous).toContain(i18n.t("privacy.phone.recoveryHelp"));
    expect(anonymous).not.toContain("mailto:");
    expect(render(createElement(PortalPhone, { organizationSlug: "north", onBack: () => {} }))).toContain(anonymous);
    const recovery = render(
      createElement(PortalPhone, { organizationSlug: "north", recoveryHandle: "secret-handle", onBack: () => {} }),
    );
    expect(recovery).toContain(anonymous);
    expect(recovery).toContain('data-testid="portal-code"');
    expect(recovery).toContain('type="password"');
    expect(recovery).toContain('autoComplete="one-time-code"');
    expect(recovery).not.toContain("secret-handle");
    expect(recovery).not.toContain('data-testid="portal-phone"');
    const help = (business_unit_name: string, privacy_contact_email?: string | null) =>
      render(
        createElement(CodeHelp, {
          controller: { organization_name: "Org", country_code: "BR", business_unit_name, privacy_contact_email },
        }),
      );
    expect(help("North", " north@example.org ")).toContain('href="mailto:north@example.org"');
    for (const contact of [null, undefined, "", "  "]) expect(help("South", contact)).toBe(anonymous);
    expect(help("South", "south@example.org")).not.toContain("north@example.org");
    expect(render(createElement(CodeHelp, {}))).toBe(anonymous);
  },
);

describe.each(["en-US", "pt-BR"] as const)("sign-in page help in %s", (locale) => {
  const i18n = createI18n(locale);
  const page = (phone_sign_in?: boolean) => {
    const client = new QueryClient();
    if (phone_sign_in !== undefined)
      client.setQueryData(["portal-capabilities", "north"], { phone_sign_in, phone_form: phone_sign_in });
    return renderToStaticMarkup(
      createElement(
        QueryClientProvider,
        { client },
        createElement(I18nextProvider, { i18n }, createElement(PortalRequestCard, { organizationSlug: "north" })),
      ),
    );
  };

  it.each([
    ["is false", false],
    ["has not answered", undefined],
  ])("gives no recovery-code advice when phone_sign_in %s", (_, phoneSignIn) => {
    const markup = page(phoneSignIn);
    expect(markup).toContain(i18n.t("privacy.phone.otherHelp"));
    expect(markup).not.toContain(i18n.t("privacy.phone.help"));
    expect(markup).toContain(i18n.t("privacy.phone.requestHelp"));
    expect(markup).not.toContain(i18n.t("privacy.phone.recoveryHelp"));
  });

  it("gives both ways, without speaking of a missing code, when phone_sign_in is true", () => {
    const markup = page(true);
    expect(markup).toContain(i18n.t("privacy.phone.otherHelp"));
    expect(markup).not.toContain(i18n.t("privacy.phone.help"));
    expect(markup).toContain(i18n.t("privacy.phone.requestHelp"));
    expect(markup).toContain(i18n.t("privacy.phone.recoveryHelp"));
  });
});
