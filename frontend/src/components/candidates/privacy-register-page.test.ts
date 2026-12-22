import { createElement } from "react";

import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { expect, it } from "vitest";

import { createI18n } from "@/lib/i18n";

import { RequestOrigin } from "./privacy-register-page";

it.each(["en-US", "pt-BR"] as const)("distinguishes staff intake from a later staff check in %s", (locale) => {
  const i18n = createI18n(locale);
  function render(requested_by: string, received_via: string | null) {
    const request = { requested_by, received_via, identity_confirmed_via: "staff_check" };
    return renderToStaticMarkup(createElement(I18nextProvider, { i18n }, createElement(RequestOrigin, { request })));
  }
  for (const method of ["phone_call", "in_person", "letter", "other"] as const) {
    const html = render("staff", method);
    expect(html).toContain(i18n.t("privacy.staffRecord.byStaff"));
    expect(html).toContain(i18n.t(`candidates.notice.methods.${method}`));
    expect(render("candidate", method)).toBe("");
  }
  expect(render("staff", null)).toContain(i18n.t("privacy.staffRecord.byStaff"));
  expect(render("staff", "unrecognized")).not.toContain("unrecognized");
});
