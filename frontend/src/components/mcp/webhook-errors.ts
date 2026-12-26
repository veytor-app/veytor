import type { TFunction } from "i18next";

import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { isNotSent } from "@/lib/not-sent";
import { ENCRYPTION_NOT_CONFIGURED_TYPE } from "@/lib/webhooks";

/** The message for a refused webhook action that no form field explains. */
export function webhookErrorMessage(t: TFunction, error: unknown): string {
  if (isNotSent(error)) return t("errors.notSent");
  if (isApiError(error)) {
    if (error.type === ENCRYPTION_NOT_CONFIGURED_TYPE) {
      return t("settings.webhooks.errors.encryption");
    }
    if (error.code === "webhooks.limit") {
      return t("settings.webhooks.errors.limit");
    }
    if (error.status === 404) {
      return t("settings.webhooks.errors.gone");
    }
    if (error.code === "webhooks.endpoint_disabled") {
      return t("settings.webhooks.errors.disabled");
    }
    if (error.status === 409) {
      return t("settings.webhooks.errors.stillPending");
    }
  }
  if (isWriteOutcomeUnknown(error)) return t("settings.webhooks.errors.unconfirmed");
  return t("settings.webhooks.errors.failed");
}
