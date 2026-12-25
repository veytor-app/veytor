import { expect, it } from "vitest";

import { ApiError } from "@/lib/api-client";
import { createI18n } from "@/lib/i18n";

import { moveError, pipelineError } from "./labels";

it.each(["en-US", "pt-BR"] as const)("names a live offer as what refused a move (%s)", (locale) => {
  const { t } = createI18n(locale);
  const error = new ApiError({ type: "urn:talvoro:problem:offer-live", title: "Offer live", status: 409 });
  expect(pipelineError(t, error)).toBe(t("pipeline.error.offerLive"));
  expect(pipelineError(t, error)).not.toBe(t("pipeline.error.generic"));
});

it.each(["en-US", "pt-BR"] as const)("says what an erased candidate stopped (%s)", (locale) => {
  const { t } = createI18n(locale);
  const error = new ApiError({
    type: "urn:talvoro:problem:candidate-anonymized",
    title: "Candidate anonymized",
    status: 409,
  });
  expect(moveError(t, error, false)).toBe(t("pipeline.error.erasedMove"));
  expect(moveError(t, error, true)).toBe(t("pipeline.error.erasedInSelection"));
  // Adding a candidate to a job.
  expect(pipelineError(t, error)).toBe(t("pipeline.error.anonymized"));
});
