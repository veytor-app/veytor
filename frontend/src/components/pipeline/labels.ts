import type { TFunction } from "i18next";

import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import type { Card, Stage } from "@/lib/pipeline/api";

export function stageName(t: TFunction, stage: { name?: string | null; default_key?: string | null } | undefined) {
  if (stage?.name != null) return stage.name;
  return stage?.default_key
    ? t(`pipeline.stages.${stage.default_key as NonNullable<Stage["default_key"]>}`)
    : t("pipeline.unknownStage");
}

export function cardName(t: TFunction, card: Card) {
  if (card.candidate.anonymized) return t("pipeline.anonymizedCandidate");
  return card.candidate.full_name ?? t("pipeline.maskedCandidate");
}

const STAGE_RULES = {
  "The pipeline already has 20 active stages.": "pipeline.error.stageLimit",
  "The pipeline must have at least one active stage.": "pipeline.error.lastStage",
  "The stage still has applications.": "pipeline.error.stageHasApplications",
  "Only active stages can be archived.": "pipeline.error.archiveInactiveStage",
  "An archived stage cannot be edited.": "pipeline.error.editArchivedStage",
  "Hired and rejected stages cannot be reordered.": "pipeline.error.reorderTerminalStage",
  "The stage automations changed since they were loaded.": "pipeline.error.automationChanged",
} as const;

function stageRule(detail: string | undefined) {
  return detail && Object.hasOwn(STAGE_RULES, detail) ? STAGE_RULES[detail as keyof typeof STAGE_RULES] : undefined;
}

export function isAutomationConflict(error: unknown) {
  return (
    isApiError(error) &&
    error.type === "urn:talvoro:problem:pipeline-conflict" &&
    stageRule(error.detail) === "pipeline.error.automationChanged"
  );
}

export function pipelineError(t: TFunction, error: unknown) {
  if (!isApiError(error)) return t("pipeline.error.generic");
  switch (error.type) {
    case "urn:talvoro:problem:stage-conflict":
      return t("pipeline.error.stageConflict");
    case "urn:talvoro:problem:pipeline-conflict":
      return t(stageRule(error.detail) ?? "pipeline.error.pipelineConflict");
    case "urn:talvoro:problem:job-state-conflict":
      return t("pipeline.error.jobConflict");
    case "urn:talvoro:problem:pipeline-not-ready":
      return t("pipeline.error.notReady");
    case "urn:talvoro:problem:application-exists":
      return t("pipeline.error.exists");
    case "urn:talvoro:problem:offer-live":
      return t("pipeline.error.offerLive");
    case "urn:talvoro:problem:candidate-anonymized":
      return t("pipeline.error.anonymized");
    default:
      if (error.errors?.some(({ code }) => code === "automation.assessment_disabled")) {
        return t("pipeline.error.assessmentDisabled");
      }
      if (error.errors?.some(({ code }) => code === "automation.unknown_placeholder")) {
        return t("pipeline.error.placeholder");
      }
      if (error.errors?.some(({ code }) => code === "automation.recipient_without_access")) {
        return t("pipeline.error.recipient");
      }
      return error.status === 422 ? t("pipeline.error.validation") : t("pipeline.error.generic");
  }
}

/** The message of a failed board move. */
export function moveError(t: TFunction, error: unknown, bulk: boolean) {
  if (isWriteOutcomeUnknown(error)) return t("pipeline.error.moveUnconfirmed");
  if (isApiError(error) && error.type === "urn:talvoro:problem:candidate-anonymized") {
    return t(bulk ? "pipeline.error.erasedInSelection" : "pipeline.error.erasedMove");
  }
  return pipelineError(t, error);
}

/** The `search.*` code of a refused search or filter, when the API refused it for that reason. */
export function searchProblem(error: unknown): "unavailable" | "too_short" | undefined {
  if (!isApiError(error) || error.status !== 422) return undefined;
  if (error.errors?.some(({ code }) => code === "search.unavailable")) return "unavailable";
  if (error.errors?.some(({ code }) => code === "search.too_short")) return "too_short";
  return undefined;
}

/** The message of a refused scorecard operation: a template, a panel, or a submission. */
export function scorecardError(t: TFunction, error: unknown) {
  if (isApiError(error)) {
    switch (error.type) {
      case "urn:talvoro:problem:scorecard-already-submitted":
        return t("pipeline.scorecards.error.alreadySubmitted");
      case "urn:talvoro:problem:not-a-panelist":
        return t("pipeline.scorecards.error.notPanelist");
      case "urn:talvoro:problem:pipeline-conflict":
        if (error.detail === "panel.already_readable") return t("pipeline.scorecards.error.alreadyReadable");
        if (error.detail === "panel.no_template") return t("pipeline.scorecards.error.noTemplate");
        break;
      default:
        if (error.errors?.some(({ code }) => code === "panel.user_without_access")) {
          return t("pipeline.scorecards.error.userWithoutAccess");
        }
    }
  }
  return pipelineError(t, error);
}
