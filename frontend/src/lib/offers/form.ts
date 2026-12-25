/** The offer editor's values, and their conversion to and from the API's offer. */
import { minorToInput, parseAmount, toApiMinorUnits } from "@/lib/jobs/money";
import { currencyExponent } from "@/lib/jobs/reference-data";

import type { Offer, OfferFields } from "./api";

export const AMOUNT_FIELDS = ["base_salary_cents", "sign_on_bonus_cents", "variable_pay_target_cents"] as const;
export type AmountField = (typeof AMOUNT_FIELDS)[number];

export type OfferForm = Record<AmountField, string> & {
  job_opening_id: string;
  contract_type: string;
  start_date: string;
  currency: string;
  salary_period: string;
  additional_terms: string;
  letter_body: string;
  approver_user_ids: string[];
  expires_in_days: string;
};

export const FORM_FIELDS = [
  "job_opening_id",
  "contract_type",
  "start_date",
  "currency",
  ...AMOUNT_FIELDS,
  "salary_period",
  "additional_terms",
  "letter_body",
  "approver_user_ids",
  "expires_in_days",
] as const satisfies readonly (keyof OfferForm)[];
export type OfferField = (typeof FORM_FIELDS)[number];

export function offerForm(offer: Offer): OfferForm {
  const exponent = currencyExponent(offer.currency ?? "") ?? 2;
  const amount = (value: number | null) => (value === null ? "" : minorToInput(value, exponent));
  return {
    job_opening_id: offer.job_opening_id,
    contract_type: offer.contract_type.id,
    start_date: offer.start_date ?? "",
    currency: offer.currency ?? "",
    base_salary_cents: amount(offer.base_salary_cents),
    sign_on_bonus_cents: amount(offer.sign_on_bonus_cents),
    variable_pay_target_cents: amount(offer.variable_pay_target_cents),
    salary_period: offer.salary_period ?? "",
    additional_terms: offer.additional_terms ?? "",
    letter_body: offer.letter_body ?? "",
    approver_user_ids: offer.approvers.map((approver) => approver.user_id),
    expires_in_days: String(offer.expires_in_days),
  };
}

export type FormResult = { ok: true; body: OfferFields } | { ok: false; errors: Partial<Record<OfferField, string>> };

/** Every editable value as the API takes it; an empty date or amount clears it. Amounts never pass through floating point. */
export function offerBody(form: OfferForm): FormResult {
  const errors: Partial<Record<OfferField, string>> = {};
  const exponent = currencyExponent(form.currency) ?? 2;
  const amounts: Partial<Record<AmountField, number | null>> = {};
  for (const field of AMOUNT_FIELDS) {
    const text = form[field].trim();
    if (text === "") {
      amounts[field] = null;
      continue;
    }
    const parsed = parseAmount(text, exponent);
    if (parsed.ok) amounts[field] = toApiMinorUnits(parsed.minorUnits);
    else errors[field] = `offers.editor.amount.${parsed.error}`;
  }
  const days = form.expires_in_days.trim();
  if (!/^\d+$/.test(days)) errors.expires_in_days = "errors.fields.offer.expires_in_days_out_of_range";
  if (Object.keys(errors).length > 0) return { ok: false, errors };
  return {
    ok: true,
    body: {
      ...amounts,
      job_opening_id: form.job_opening_id,
      contract_type: form.contract_type,
      start_date: form.start_date || null,
      ...(form.currency ? { currency: form.currency } : {}),
      ...(form.salary_period ? { salary_period: form.salary_period } : {}),
      additional_terms: form.additional_terms,
      letter_body: form.letter_body,
      approver_user_ids: form.approver_user_ids,
      expires_in_days: Number(days),
    },
  };
}

const MONEY_FIELDS: readonly OfferField[] = ["currency", "salary_period", ...AMOUNT_FIELDS];

/**
 * The `PATCH` body: only what the user changed since the editor opened. The server rebuilds an
 * untouched default letter from the terms only when `letter_body` is absent, and an unchanged field
 * must not overwrite another user's edit. Money is one group: an amount alone would take the currency
 * and period the offer holds by then, which the user may never have seen.
 */
export function offerPatch(initial: OfferForm, form: OfferForm): FormResult {
  const result = offerBody(form);
  if (!result.ok) return result;
  const moneyChanged = MONEY_FIELDS.some((field) => form[field] !== initial[field]);
  const changed = (field: OfferField) => {
    if (MONEY_FIELDS.includes(field)) return moneyChanged;
    if (field === "approver_user_ids") return [...form[field]].sort().join() !== [...initial[field]].sort().join();
    return form[field] !== initial[field];
  };
  const body = Object.fromEntries(Object.entries(result.body).filter(([field]) => changed(field as OfferField)));
  return { ok: true, body };
}
