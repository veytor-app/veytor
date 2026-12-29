import { createElement } from "react";

import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { expect, it } from "vitest";

import { createI18n } from "@/lib/i18n";

import { Feedback } from "./template-fields";

it.each([
  ["  Olá 🧩 Are you pregnant?", 7],
  ["  \uFEFFOlá 🧩 Are you pregnant?\uFEFF  ", 8],
  ["\u0085Olá 🧩 Are you pregnant\u0085", 7],
])("marks only the server's UTF-16 range in %s", (value, start) => {
  const issues = [
    {
      pointer: "/questions/0/prompt",
      code: "assessment.compliance.generic.knockout.pregnancy",
      message: "",
      start,
      end: start + 16,
    },
  ];
  const html = renderToStaticMarkup(
    createElement(I18nextProvider, { i18n: createI18n("en-US") }, createElement(Feedback, { issues, value })),
  );
  expect(html.match(/<mark [^>]*>(.*?)<\/mark>/)?.[1]).toBe("Are you pregnant");
});

it("keeps a final U+FEFF in the checked range and excludes trailing Unicode whitespace", () => {
  const value = "x\uFEFF\u0085";
  const issue = {
    pointer: "/title",
    code: "assessment.compliance.generic.knockout.pregnancy",
    message: "",
    start: 0,
    end: 2,
  };
  const render = (end: number) =>
    renderToStaticMarkup(
      createElement(
        I18nextProvider,
        { i18n: createI18n("en-US") },
        createElement(Feedback, { issues: [{ ...issue, end }], value }),
      ),
    );
  expect(render(2)).toContain("x\uFEFF</mark>");
  expect(render(3)).not.toContain("<mark");
});
