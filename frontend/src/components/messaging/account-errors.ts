import type { UseFormReturn } from "react-hook-form";

import type { ApiError } from "@/lib/api-client";
import { type i18n as I18n, isTranslationKey } from "@/lib/i18n";
import { ACCOUNT_POINTERS, type AccountFormValues } from "@/lib/messaging";
import { FALLBACK_FIELD_ERROR_KEY, serverFieldErrors } from "@/lib/server-errors";

/** Puts each server validation error on its field, translated, and focuses the first. */
export function applyAccountErrors(form: UseFormReturn<AccountFormValues>, i18n: typeof I18n, error: ApiError): void {
  const fieldErrors = serverFieldErrors(error, [], ACCOUNT_POINTERS);
  for (const { field, code } of fieldErrors) {
    const key = `settings.messaging.fieldErrors.${code ?? ""}`;
    form.setError(field, {
      type: "server",
      message: code && isTranslationKey(i18n, key) ? key : FALLBACK_FIELD_ERROR_KEY,
    });
  }
  const [first] = fieldErrors;
  if (first) form.setFocus(first.field);
}
