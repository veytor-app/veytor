import { createElement } from "react";

import { renderToStaticMarkup } from "react-dom/server";
import { FormProvider, useForm } from "react-hook-form";
import { I18nextProvider } from "react-i18next";
import { expect, it } from "vitest";

import { ApiError } from "@/lib/api-client";
import { createI18n } from "@/lib/i18n";
import type { ScreeningFormValues } from "@/lib/screening-questions";

import { QuestionFields } from "./question-fields";
import { applyScreeningErrors } from "./screening-errors";

const values: ScreeningFormValues = {
  questions: [
    { id: "q1", text: "First", follow_up: null, criteria: [{ id: "c1", text: "One" }] },
    { id: "q2", text: "How old are you?", follow_up: "Since when?", criteria: [{ id: "c2", text: "Two" }] },
  ],
};

function Harness({ index, errors }: { index: number; errors: Record<string, unknown> }) {
  const form = useForm<ScreeningFormValues>({ defaultValues: values });
  const fields = createElement(QuestionFields, {
    index,
    count: 2,
    canRemove: true,
    findings: new Map(),
    language: "en-US",
    onMove: () => undefined,
    onRemove: () => undefined,
  });
  const formState = { ...form.formState, errors: errors as never };
  const Provider = FormProvider<ScreeningFormValues>;
  // biome-ignore lint/correctness/noChildrenProp: a `.ts` test has no JSX to nest the child in.
  return createElement(Provider, { ...form, formState, children: fields });
}

it.each(["en-US", "pt-BR"] as const)("puts each 422 finding on the text it points at in %s", (locale) => {
  const i18n = createI18n(locale);
  // Static markup reads no later state, so the errors the form would hold are collected here.
  const errors: Record<string, unknown> = {};
  const setError = (path: string, error: unknown) => {
    const keys = path.split(".");
    let node = errors;
    for (const key of keys.slice(0, -1)) {
      node[key] ??= {};
      node = node[key] as Record<string, unknown>;
    }
    node[keys.at(-1) as string] = error;
  };
  applyScreeningErrors(
    { setError, setFocus: () => undefined } as never,
    i18n,
    new ApiError({
      type: "urn:talvoro:problem:validation-failed",
      title: "Validation Failed",
      status: 422,
      errors: [
        { pointer: "/questions/1/text", code: "compliance.generic.knockout.age", message: "" },
        { pointer: "/questions/1/follow_up", code: "compliance.not.a.known.rule", message: "" },
      ],
    }),
  );
  const render = (index: number) =>
    renderToStaticMarkup(createElement(I18nextProvider, { i18n }, createElement(Harness, { index, errors })));

  const second = render(1);
  expect(second).toMatch(
    new RegExp(`field-screening-question-1-text-error[^>]*>${i18n.t("jobs.workflow.rules.generic.knockout.age")}<`),
  );
  expect(second).toMatch(
    new RegExp(`field-screening-question-1-follow-up-error[^>]*>${i18n.t("jobs.screening.errors.refused")}<`),
  );
  expect(render(0)).not.toContain("-error");
});
