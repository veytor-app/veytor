import type { FieldPath, UseFormReturn } from "react-hook-form";

import type { ApiError } from "@/lib/api-client";
import { VALIDATION_FAILED_TYPE } from "@/lib/business-units";
import { type i18n as I18n, isTranslationKey } from "@/lib/i18n";
import { type ScreeningFormValues, screeningPath } from "@/lib/screening-questions";
import { FALLBACK_FIELD_ERROR_KEY } from "@/lib/server-errors";

const COMPLIANCE_PREFIX = "compliance.";

/** The translation key for a server code: a guardrail rule's own text, or the code's. */
function messageKey(i18n: typeof I18n, code: string | undefined): string {
  const guardrail = code?.startsWith(COMPLIANCE_PREFIX);
  const key = guardrail
    ? `jobs.workflow.rules.${code?.slice(COMPLIANCE_PREFIX.length)}`
    : `jobs.screening.fieldErrors.${code ?? ""}`;
  if (code && isTranslationKey(i18n, key)) return key;
  return guardrail ? "jobs.screening.errors.refused" : FALLBACK_FIELD_ERROR_KEY;
}

/** Puts each server validation error on the question text it points at, and focuses the first. */
export function applyScreeningErrors(
  form: UseFormReturn<ScreeningFormValues>,
  i18n: typeof I18n,
  error: ApiError,
): void {
  if (error.type !== VALIDATION_FAILED_TYPE) return;
  let first: FieldPath<ScreeningFormValues> | undefined;
  for (const { pointer, code } of error.errors ?? []) {
    const path = screeningPath(pointer);
    if (!path) continue;
    const list = path === "questions" || path.endsWith(".criteria");
    form.setError((list ? `${path}.root` : path) as FieldPath<ScreeningFormValues>, {
      type: "server",
      message: messageKey(i18n, code),
    });
    if (!list) first ??= path as FieldPath<ScreeningFormValues>;
  }
  if (first) form.setFocus(first);
}
