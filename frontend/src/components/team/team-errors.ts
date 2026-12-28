import type { ParseKeys } from "i18next";

import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { CONFLICT_TYPE, FORBIDDEN_TYPE } from "@/lib/business-units";
import type { i18n } from "@/lib/i18n";
import { isNotSent, writeFailureKey } from "@/lib/not-sent";
import { fieldErrorKey, serverErrorCodes } from "@/lib/server-errors";
import { ENTERPRISE_FEATURE_TYPE } from "@/lib/team";

/** What a `409 conflict` means for the action that got it (spec §7.5). */
export type ConflictKey =
  | "settings.team.errors.emailTaken"
  | "settings.team.errors.lastOwner"
  | "settings.team.errors.deactivateConflict";

/**
 * The translated message for a failed Team action: a server validation code (`memberships.*`)
 * through `errors.fields.*` with its fallback, the action's own meaning of a conflict, an
 * Enterprise-only role in the Community build, a refusal, or a generic failure.
 */
export function teamErrorKey(
  instance: Pick<typeof i18n, "exists" | "t">,
  error: unknown,
  conflict: ConflictKey,
): ParseKeys {
  if (isNotSent(error) || isWriteOutcomeUnknown(error)) {
    return writeFailureKey(error, "settings.team.errors.failed" as const);
  }
  if (!isApiError(error)) {
    return "settings.team.errors.failed";
  }
  const [code] = serverErrorCodes(error);
  if (error.status === 422) {
    return fieldErrorKey(instance, code);
  }
  if (error.type === CONFLICT_TYPE) {
    return conflict;
  }
  if (error.type === ENTERPRISE_FEATURE_TYPE) {
    return "settings.team.errors.enterpriseFeature";
  }
  if (error.type === FORBIDDEN_TYPE || error.status === 403) {
    return "settings.team.errors.forbidden";
  }
  if (error.status === 404) {
    return "settings.team.errors.gone";
  }
  return "settings.team.errors.failed";
}
