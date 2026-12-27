import type { ParseKeys } from "i18next";

import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { isNotSent, writeFailureKey } from "@/lib/not-sent";

/**
 * The translated message for a failed API key write that no form field shows (spec §7.7): a `409`
 * names the taken name on create, a `503` lock timeout is retryable (`Retry-After` seconds when
 * the API sent one), and a `403` means the caller's role changed since the page loaded.
 */
export function apiKeyGeneralError(
  error: unknown,
  context: "create" | "revoke",
): { key: ParseKeys; seconds: number | undefined } {
  // Creating a key has its own notice for a lost answer: the key must then be revoked.
  if (context === "revoke" && (isNotSent(error) || isWriteOutcomeUnknown(error))) {
    return { key: writeFailureKey(error, "settings.apiKeys.errors.failed" as const), seconds: undefined };
  }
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
