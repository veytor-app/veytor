import type { TFunction } from "i18next";

import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { isNotSent } from "@/lib/not-sent";

import { pipelineError } from "./labels";

/** The message of a refused add-plan read, add or dismiss (spec §7.5). */
export function rediscoveryProblem(t: TFunction, error: unknown, action: "read" | "write" = "write") {
  if (isNotSent(error)) return t("errors.notSent");
  if (isWriteOutcomeUnknown(error)) {
    // A read changes nothing, so it has no change to confirm.
    return t(
      action === "read" ? "pipeline.rediscovery.error.planLoadFailed" : "pipeline.rediscovery.error.unconfirmed",
    );
  }
  if (!isApiError(error)) return pipelineError(t, error);
  if (error.status === 404) return t("pipeline.rediscovery.error.gone");
  switch (error.type) {
    case "urn:talvoro:problem:conflict":
      return t("pipeline.rediscovery.error.decided");
    case "urn:talvoro:problem:consent-required":
      return t("pipeline.rediscovery.error.consent");
    default:
      return pipelineError(t, error);
  }
}
