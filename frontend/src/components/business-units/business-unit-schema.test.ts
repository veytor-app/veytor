import { describe, expect, it } from "vitest";

import { businessUnitSchema, EMPTY_BUSINESS_UNIT_FORM, formValuesOf } from "./business-unit-schema";

const VALID = { ...EMPTY_BUSINESS_UNIT_FORM, name: "  Acme Brasil ", country_code: "BR", currency_code: " brl " };

describe("businessUnitSchema", () => {
  it("trims the name and the tax ID, and upper-cases the currency", () => {
    expect(businessUnitSchema.parse({ ...VALID, tax_id: " 07.195.358/0001-66 " })).toEqual({
      name: "Acme Brasil",
      country_code: "BR",
      tax_id: "07.195.358/0001-66",
      currency_code: "BRL",
      distance_unit: "km",
      is_external_client: false,
      industry_vertical: "",
      company_summary: "",
      website_url: "",
    });
  });

  it("limits the summary to 1,000 characters and takes only an https website", () => {
    expect(businessUnitSchema.safeParse({ ...VALID, company_summary: "😀".repeat(1000) }).success).toBe(true);
    expect(businessUnitSchema.safeParse({ ...VALID, company_summary: "x".repeat(1001) }).success).toBe(false);
    expect(businessUnitSchema.safeParse({ ...VALID, website_url: " https://example.com " }).success).toBe(true);
    expect(businessUnitSchema.safeParse({ ...VALID, website_url: "http://example.com" }).success).toBe(false);
    expect(businessUnitSchema.safeParse({ ...VALID, website_url: `https://${"a".repeat(505)}` }).success).toBe(false);
  });

  it("answers with translation keys", () => {
    const result = businessUnitSchema.safeParse({ ...EMPTY_BUSINESS_UNIT_FORM, name: " ", currency_code: "R$" });
    expect(result.success).toBe(false);
    const messages = Object.fromEntries((result.error?.issues ?? []).map((issue) => [issue.path[0], issue.message]));
    expect(messages).toEqual({
      name: "settings.businessUnits.validation.nameRequired",
      country_code: "settings.businessUnits.validation.countryRequired",
      currency_code: "settings.businessUnits.validation.currencyFormat",
    });
  });

  it("limits the name to 120 characters", () => {
    expect(businessUnitSchema.safeParse({ ...VALID, name: "x".repeat(120) }).success).toBe(true);
    expect(businessUnitSchema.safeParse({ ...VALID, name: "x".repeat(121) }).error?.issues[0]?.message).toBe(
      "settings.businessUnits.validation.nameTooLong",
    );
  });

  it("starts an edit from the unit's values, with an empty tax ID when it has none", () => {
    expect(
      formValuesOf({
        id: "0b8f0e0a-5d1c-4c6a-9d6c-1f0f3c1b2a10",
        name: "Acme US",
        country_code: "US",
        tax_id: null,
        currency_code: "USD",
        distance_unit: "mi",
        is_external_client: true,
        archived: false,
        branding_config: {},
        created_at: "2026-12-01T00:00:00Z",
      }),
    ).toEqual({
      name: "Acme US",
      country_code: "US",
      tax_id: "",
      currency_code: "USD",
      distance_unit: "mi",
      is_external_client: true,
      industry_vertical: "",
      company_summary: "",
      website_url: "",
    });
  });
});
