import { describe, expect, it } from "vitest";

import {
  formValuesOf,
  isValidDomain,
  normalizeDomain,
  parseSsoError,
  putBody,
  type SsoConfiguration,
  secretRule,
} from "./sso";

function stored(overrides: Partial<SsoConfiguration> = {}): SsoConfiguration {
  return {
    issuer: "https://login.example.com",
    client_id: "talvoro",
    client_secret_set: true,
    allowed_email_domains: ["example.com"],
    enabled: true,
    redirect_uri: "https://app.example.com/v1/auth/sso/callback",
    updated_at: "2026-12-01T10:00:00Z",
    updated_by: "00000000-0000-0000-0000-000000000001",
    version: "0".repeat(64),
    ...overrides,
  };
}

describe("secretRule (spec §9.2.2, P12)", () => {
  it("requires the secret on the first save", () => {
    expect(secretRule(null, { issuer: "https://a.example", client_id: "x" })).toEqual({
      kind: "required",
      identityChanged: false,
    });
  });

  it("keeps the stored secret when issuer and client ID are unchanged", () => {
    expect(secretRule(stored(), { issuer: " https://login.example.com ", client_id: "talvoro" })).toEqual({
      kind: "optional",
    });
  });

  it("requires the secret again when the issuer or the client ID changes", () => {
    expect(secretRule(stored(), { issuer: "https://login.example.com/", client_id: "talvoro" })).toEqual({
      kind: "required",
      identityChanged: true,
    });
    expect(secretRule(stored(), { issuer: "https://login.example.com", client_id: "other" })).toEqual({
      kind: "required",
      identityChanged: true,
    });
  });
});

describe("domains", () => {
  it("are normalized like the API does", () => {
    expect(normalizeDomain("  Example.COM. ")).toBe("example.com");
  });

  it("need two labels, no wildcard, and ASCII only", () => {
    expect(isValidDomain("example.com")).toBe(true);
    expect(isValidDomain("xn--bcher-kva.example")).toBe(true);
    expect(isValidDomain("localhost")).toBe(false);
    expect(isValidDomain("*.example.com")).toBe(false);
    expect(isValidDomain("b\u00fccher.example")).toBe(false);
    expect(isValidDomain("-a.example.com")).toBe(false);
  });
});

describe("putBody and formValuesOf", () => {
  it("leaves an empty secret out, so the API keeps the stored one", () => {
    const values = { ...formValuesOf(stored()), issuer: " https://login.example.com " };
    expect(putBody(values)).toEqual({
      issuer: "https://login.example.com",
      client_id: "talvoro",
      allowed_email_domains: ["example.com"],
      enabled: true,
    });
  });

  it("sends a typed secret, and the form never starts with one", () => {
    expect(formValuesOf(stored()).client_secret).toBe("");
    expect(putBody({ ...formValuesOf(null), client_secret: "s3cret" })).toMatchObject({ client_secret: "s3cret" });
  });

  it("starts empty and enabled without a configuration", () => {
    expect(formValuesOf(null)).toEqual({
      issuer: "",
      client_id: "",
      client_secret: "",
      allowed_email_domains: [],
      enabled: true,
    });
  });
});

describe("parseSsoError", () => {
  it("accepts only the four results of the callback", () => {
    for (const result of ["cancelled", "expired", "no_account", "failed"]) {
      expect(parseSsoError(result)).toBe(result);
    }
    expect(parseSsoError("access_denied")).toBeUndefined();
    expect(parseSsoError(undefined)).toBeUndefined();
  });
});
