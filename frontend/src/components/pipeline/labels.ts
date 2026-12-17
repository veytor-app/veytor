import type { TFunction } from "i18next";

import { isApiError } from "@/lib/api-client";
import type { Card, Stage } from "@/lib/pipeline/api";

export function stageName(t: TFunction, stage: Stage | undefined) {
  if (stage?.name != null) return stage.name;
  return stage?.default_key ? t(`pipeline.stages.${stage.default_key}`) : t("pipeline.unknownStage");
}

export function cardName(t: TFunction, card: Card) {
  if (card.candidate.anonymized) return t("pipeline.anonymizedCandidate");
  return card.candidate.full_name ?? t("pipeline.maskedCandidate");
}

export function pipelineError(t: TFunction, error: unknown) {
  if (!isApiError(error)) return t("pipeline.error.generic");
  switch (error.type) {
    case "urn:talvoro:problem:stage-conflict":
      return t("pipeline.error.stageConflict");
    case "urn:talvoro:problem:pipeline-conflict":
      return t("pipeline.error.pipelineConflict");
    case "urn:talvoro:problem:job-state-conflict":
      return t("pipeline.error.jobConflict");
    case "urn:talvoro:problem:pipeline-not-ready":
      return t("pipeline.error.notReady");
    case "urn:talvoro:problem:application-exists":
      return t("pipeline.error.exists");
    case "urn:talvoro:problem:candidate-anonymized":
      return t("pipeline.error.anonymized");
    default:
      if (error.errors?.some(({ code }) => code === "automation.unknown_placeholder")) {
        return t("pipeline.error.placeholder");
      }
      if (error.errors?.some(({ code }) => code === "automation.recipient_without_access")) {
        return t("pipeline.error.recipient");
      }
      return error.status === 422 ? t("pipeline.error.validation") : t("pipeline.error.generic");
  }
}
