import { describe, expect, it } from "vitest";

import { type OfferForm, offerBody } from "./form";
import { letterBlocks, previewLetter } from "./letter";

const form: OfferForm = {
  job_opening_id: "opening",
  contract_type: "clt",
  start_date: "",
  currency: "BRL",
  base_salary_cents: "0,29",
  sign_on_bonus_cents: "",
  variable_pay_target_cents: "1000.5",
  salary_period: "month",
  additional_terms: "",
  letter_body: "Hello",
  approver_user_ids: [],
  expires_in_days: "7",
};

describe("offerBody", () => {
  it("converts major units exactly and clears empty values", () => {
    const result = offerBody(form);
    expect(result).toEqual({
      ok: true,
      body: expect.objectContaining({
        base_salary_cents: 29,
        sign_on_bonus_cents: null,
        variable_pay_target_cents: 100050,
        start_date: null,
        expires_in_days: 7,
      }),
    });
  });

  it("uses the currency exponent", () => {
    const result = offerBody({ ...form, currency: "JPY", variable_pay_target_cents: "" });
    expect(result).toEqual({ ok: false, errors: { base_salary_cents: "offers.editor.amount.too_many_decimals" } });
  });
});

describe("letter preview", () => {
  it("fills known values, keeps missing placeholders, and unescapes braces", () => {
    expect(previewLetter("{{x}} {job_title} {start_date}", { job_title: "Engineer" })).toBe(
      "{x} Engineer {start_date}",
    );
  });

  it("splits paragraphs and lists", () => {
    expect(letterBlocks("Hi\nthere\n\n- one\n- two")).toEqual([
      { kind: "paragraph", text: "Hi\nthere" },
      { kind: "list", items: ["one", "two"] },
    ]);
  });
});
