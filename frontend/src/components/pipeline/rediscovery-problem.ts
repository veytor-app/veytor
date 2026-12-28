import type { TFunction } from "i18next";

import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";

import { pipelineError } from "./labels";

/** The message of a refused add-plan, add or dismiss (spec §7.5). */
export function rediscoveryProblem(t: TFunction, error: unknown) {
  if (isWriteOutcomeUnknown(error)) return t("pipeline.rediscovery.error.unconfirmed");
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
