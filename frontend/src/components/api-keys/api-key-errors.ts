import type { ParseKeys } from "i18next";

import { isApiError } from "@/lib/api-client";

/**
 * The translated message for a failed API key write that no form field shows (spec §7.7): a `409`
 * names the taken name on create, a `503` lock timeout is retryable (`Retry-After` seconds when
 * the API sent one), and a `403` means the caller's role changed since the page loaded.
 */
export function apiKeyGeneralError(
  error: unknown,
  context: "create" | "revoke",
): { key: ParseKeys; seconds: number | undefined } {
  if (!isApiError(error)) {
    return { key: "settings.apiKeys.errors.failed", seconds: undefined };
  }
  if (error.status === 503) {
    return error.retryAfterSeconds != null
      ? { key: "settings.apiKeys.errors.lockTimeout", seconds: error.retryAfterSeconds }
      : { key: "settings.apiKeys.errors.lockTimeoutGeneric", seconds: undefined };
  }
  if (error.status === 403) {
    return { key: "settings.apiKeys.errors.forbidden", seconds: undefined };
  }
  if (context === "create" && error.status === 409) {
    return { key: "settings.apiKeys.errors.nameTaken", seconds: undefined };
  }
  return { key: "settings.apiKeys.errors.failed", seconds: undefined };
}
