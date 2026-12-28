import { createElement } from "react";

import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { describe, expect, it } from "vitest";

import { ConfirmationOutcome } from "@/components/careers/confirmation-outcome";
import { ApiError } from "@/lib/api-client";
import type { ApplicationConfirmation } from "@/lib/fast-apply";
import { createI18n } from "@/lib/i18n";

import { settledFailure } from "./applications-to-confirm";

function refusal(status: number, type: string): ApiError {
  return new ApiError({ type: `urn:talvoro:problem:${type}`, title: type, status, detail: type });
}

const REFUSALS = [
  refusal(404, "not-found"),
  refusal(409, "job-state-conflict"),
  refusal(409, "submission-cap"),
  refusal(409, "notice-changed"),
];

describe("a refused confirmation", () => {
  it("is told in the words of what was asked", () => {
    expect(REFUSALS.map((error) => settledFailure(error, false))).toEqual(["gone", "jobClosed", "cap", undefined]);
    expect(REFUSALS.map((error) => settledFailure(error, true))).toEqual([
      "talentPoolGone",
      "talentPoolClosed",
      "talentPoolCap",
      "noticeChanged",
    ]);
  });
});

describe.each(["en-US", "pt-BR"] as const)("a talent pool request in %s", (locale) => {
  const i18n = createI18n(locale);

  it("has its own words for every refusal", () => {
    for (const error of REFUSALS) {
      const key = `jobs.fastApply.code.errors.${settledFailure(error, true)}`;
      expect(i18n.exists(key), key).toBe(true);
    }
  });

  it("is not called an application once confirmed", () => {
    const confirmation = { consent: "granted", granted: ["talent_pool"] } as ApplicationConfirmation;
    const markup = renderToStaticMarkup(
      createElement(
        I18nextProvider,
        { i18n },
        createElement(ConfirmationOutcome, { confirmation, organizationName: "Org", talentPool: true }),
      ),
    );
    expect(markup).toContain(i18n.t("jobs.fastApply.outcome.talentPoolTitle"));
    expect(markup).not.toContain(i18n.t("jobs.fastApply.outcome.title"));
    expect(i18n.exists("jobs.fastApply.outcome.talentPoolTitle")).toBe(true);
  });
});
