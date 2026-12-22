import { describe, expect, it } from "vitest";

import { ApiError, HTTP_ERROR_TYPE, NETWORK_ERROR_TYPE } from "@/lib/api-client";
import { i18n } from "@/lib/i18n";
import { INVALID_CREDENTIALS_TYPE } from "@/lib/session";

import { signInError, ssoStartError } from "./sign-in-error";

function apiError(status: number, type = HTTP_ERROR_TYPE, retryAfterSeconds?: number): ApiError {
  return new ApiError(
    { type, title: "Problem", status },
    retryAfterSeconds === undefined ? undefined : { retryAfterSeconds },
  );
}

describe("sign-in error messages (AC 3)", () => {
  it("show one message for every wrong field", () => {
    expect(signInError(apiError(401, INVALID_CREDENTIALS_TYPE))).toEqual({
      key: "auth.signIn.errors.invalidCredentials",
    });
    expect(signInError(apiError(422))).toEqual({ key: "auth.signIn.errors.invalidCredentials" });
  });

  it("name no single field in either locale", () => {
    for (const locale of ["en-US", "pt-BR"]) {
      const t = i18n.getFixedT(locale);
      const message = t("auth.signIn.errors.invalidCredentials");
      for (const field of ["organization", "email", "password"] as const) {
        expect(message, `${locale} ${field}`).toContain(t(`auth.fields.${field}`).toLocaleLowerCase(locale));
      }
    }
  });

  it("turn Retry-After into whole minutes, rounding up", () => {
    expect(signInError(apiError(429, "urn:talvoro:problem:rate-limited", 1))).toEqual({
      key: "auth.signIn.errors.rateLimited",
      count: 1,
    });
    expect(signInError(apiError(429, HTTP_ERROR_TYPE, 60))).toMatchObject({ count: 1 });
    expect(signInError(apiError(429, HTTP_ERROR_TYPE, 61))).toMatchObject({ count: 2 });
    expect(signInError(apiError(429, HTTP_ERROR_TYPE, 900))).toMatchObject({ count: 15 });
  });

  it("say try again later when Retry-After is missing or zero", () => {
    expect(signInError(apiError(429))).toEqual({ key: "auth.signIn.errors.rateLimitedLater" });
    expect(signInError(apiError(429, HTTP_ERROR_TYPE, 0))).toEqual({ key: "auth.signIn.errors.rateLimitedLater" });
  });

  it("pluralize the minutes in both locales", () => {
    expect(i18n.getFixedT("en-US")("auth.signIn.errors.rateLimited", { count: 1 })).toBe(
      "Too many sign-in attempts. Try again in 1 minute.",
    );
    expect(i18n.getFixedT("en-US")("auth.signIn.errors.rateLimited", { count: 2 })).toBe(
      "Too many sign-in attempts. Try again in 2 minutes.",
    );
    const pt = i18n.getFixedT("pt-BR");
    expect(pt("auth.signIn.errors.rateLimited", { count: 1 })).not.toBe(
      pt("auth.signIn.errors.rateLimited", { count: 2 }),
    );
  });

  it("report anything else as not available right now", () => {
    for (const error of [
      apiError(403, "urn:talvoro:problem:csrf-rejected"),
      apiError(500),
      apiError(503),
      new ApiError({ type: NETWORK_ERROR_TYPE, title: "Network", status: 0 }),
      new Error("unexpected"),
    ]) {
      expect(signInError(error)).toEqual({ key: "auth.signIn.errors.unavailable" });
    }
  });
});

describe("SSO start error messages (spec §9.2.3)", () => {
  it("says SSO is not set up on 400, without telling which part is wrong", () => {
    expect(ssoStartError(apiError(400))).toEqual({ key: "auth.signIn.sso.errors.notAvailable" });
  });

  it("tells an unreachable identity provider on 502", () => {
    expect(ssoStartError(apiError(502))).toEqual({ key: "auth.signIn.sso.errors.providerUnavailable" });
  });

  it("tells the wait on 429, in minutes", () => {
    expect(ssoStartError(apiError(429, HTTP_ERROR_TYPE, 61))).toEqual({
      key: "auth.signIn.errors.rateLimited",
      count: 2,
    });
    expect(ssoStartError(apiError(429))).toEqual({ key: "auth.signIn.errors.rateLimitedLater" });
  });

  it("falls back to unavailable", () => {
    expect(ssoStartError(apiError(500))).toEqual({ key: "auth.signIn.errors.unavailable" });
    expect(ssoStartError(apiError(0, NETWORK_ERROR_TYPE))).toEqual({ key: "auth.signIn.errors.unavailable" });
  });
});
