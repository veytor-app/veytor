import type { ParseKeys } from "i18next";
import { z } from "zod";

import {
  type BusinessUnit,
  DISTANCE_UNITS,
  MAX_COMPANY_SUMMARY_CHARS,
  MAX_WEBSITE_URL_CHARS,
} from "@/lib/business-units";
import { INDUSTRY_VERTICALS } from "@/lib/industry-verticals";

/**
 * The business unit form (spec §5.2, §7.6). The browser checks what it can without the Country
 * Pack (presence, length, the currency code's shape); the API validates the tax ID and the codes
 * and answers with error codes the form translates. Messages are translation keys.
 */
export const businessUnitSchema = z.object({
  name: z
    .string()
    .trim()
    .min(1, { error: "settings.businessUnits.validation.nameRequired" satisfies ParseKeys })
    .max(120, { error: "settings.businessUnits.validation.nameTooLong" satisfies ParseKeys }),
  country_code: z.string().min(1, { error: "settings.businessUnits.validation.countryRequired" satisfies ParseKeys }),
  tax_id: z.string().trim(),
  currency_code: z
    .string()
    .trim()
    .toUpperCase()
    .regex(/^[A-Z]{3}$/, { error: "settings.businessUnits.validation.currencyFormat" satisfies ParseKeys }),
  distance_unit: z.enum(DISTANCE_UNITS),
  is_external_client: z.boolean(),
  /** `""` is none, as for the two texts below: the form sends `null` for it. */
  industry_vertical: z.enum([...INDUSTRY_VERTICALS, ""]),
  company_summary: z
    .string()
    .trim()
    // Code points, as the API counts them.
    .refine((value) => [...value].length <= MAX_COMPANY_SUMMARY_CHARS, {
      error: "settings.businessUnits.validation.summaryTooLong" satisfies ParseKeys,
    }),
  website_url: z
    .string()
    .trim()
    .refine((value) => value === "" || (value.startsWith("https://") && [...value].length <= MAX_WEBSITE_URL_CHARS), {
      error: "settings.businessUnits.validation.websiteFormat" satisfies ParseKeys,
    }),
});

export type BusinessUnitFormInput = z.input<typeof businessUnitSchema>;
export type BusinessUnitFormValues = z.output<typeof businessUnitSchema>;

export const EMPTY_BUSINESS_UNIT_FORM: BusinessUnitFormInput = {
  name: "",
  country_code: "",
  tax_id: "",
  currency_code: "",
  distance_unit: "km",
  is_external_client: false,
  industry_vertical: "",
  company_summary: "",
  website_url: "",
};

/** The form's starting values for an existing unit. */
export function formValuesOf(unit: BusinessUnit): BusinessUnitFormInput {
  return {
    name: unit.name,
    country_code: unit.country_code,
    tax_id: unit.tax_id ?? "",
    currency_code: unit.currency_code,
    distance_unit: unit.distance_unit,
    is_external_client: unit.is_external_client,
    industry_vertical: unit.industry_vertical ?? "",
    company_summary: unit.company_summary ?? "",
    website_url: unit.website_url ?? "",
  };
}
