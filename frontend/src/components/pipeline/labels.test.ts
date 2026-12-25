import { expect, it } from "vitest";

import { ApiError } from "@/lib/api-client";
import { createI18n } from "@/lib/i18n";

import { pipelineError } from "./labels";

it.each(["en-US", "pt-BR"] as const)("names a live offer as what refused a move (%s)", (locale) => {
  const { t } = createI18n(locale);
  const error = new ApiError({ type: "urn:talvoro:problem:offer-live", title: "Offer live", status: 409 });
  expect(pipelineError(t, error)).toBe(t("pipeline.error.offerLive"));
  expect(pipelineError(t, error)).not.toBe(t("pipeline.error.generic"));
});
