import { describe, expect, it } from "vitest";

import type { Job } from "@/lib/jobs/api";

import { characterCount, jobBody, jobFormSchema, jobFormValues, openingsBody, updateJobBody } from "./job-form";

const OPENING_ID = "8d0c3f5e-3c8a-4f36-9f7c-5a1d2b3c4d5e";
const CRITERION_ID = "0b6f0f8e-1f2a-4c3d-8e9f-a0b1c2d3e4f5";

function job(overrides: Partial<Job> = {}): Job {
  return {
    id: "1f6c7a52-6c7b-4e3c-9a8d-0e1f2a3b4c5d",
    business_unit_id: "2a7d8b63-7d8c-4f4d-8b9e-1f2a3b4c5d6e",
    status: "draft",
    title: "Data engineer",
    language: "en-US",
    contract_type: null,
    workplace_type: "onsite",
    location: { country_code: "BR", subdivision_code: null, city: null },
    salary: null,
    description: "",
    requirements_json: { criteria: [] },
    knockout_questions: [],
    scorecard_template: { attributes: [] },
    autopilot_mode: "off",
    valid_through: null,
    openings: [{ id: OPENING_ID, status: "open", target_start_date: null }],
    headcount: { total: 1, open: 1, filled: 0, cancelled: 0 },
    pending_approval: null,
    compliance: { rules_version: "jr1-0123456789abcdef", findings: [], blocking: false },
    ideal_disc_vector: null,
    created_by: { kind: "user", id: "3b8e9c74-8e9d-4a5e-9caf-2a3b4c5d6e7f" },
    created_at: "2026-12-04T10:00:00Z",
    updated_at: "2026-12-04T10:00:00Z",
    ...overrides,
  };
}

describe("job form conversion", () => {
  it("holds valid_through as a local day, sends its last second, and keeps an untouched instant", () => {
    const values = jobFormValues(job({ valid_through: "2030-03-15T12:00:00Z" }), "BRL");
    expect(values.valid_through).toBe("2030-03-15");
    expect(updateJobBody(values, values)).not.toHaveProperty("valid_through");
    const changed = updateJobBody({ ...values, valid_through: "2030-04-01" }, values).valid_through;
    expect(changed).toBe(new Date(2030, 3, 1, 23, 59, 59).toISOString());
    expect(updateJobBody({ ...values, valid_through: "" }, values).valid_through).toBeNull();
  });

  it("trims the department, clears a previous value, and omits an unchanged value", () => {
    const previous = job({ department: "Design" });
    const values = jobFormValues(previous, "BRL");
    expect(values.department).toBe("Design");
    expect(updateJobBody(values, values)).not.toHaveProperty("department");
    expect(updateJobBody({ ...values, department: " Engineering " }, values).department).toBe("Engineering");
    expect(updateJobBody({ ...values, department: "" }, values).department).toBeNull();
    expect(jobFormSchema.safeParse({ ...values, department: "a".repeat(81) }).success).toBe(false);
  });

  it("proposes the unit's currency for a job without a salary, and the salary's otherwise", () => {
    expect(jobFormValues(job(), "BRL").currency).toBe("BRL");
    const paid = job({ salary: { min_cents: 800_000, max_cents: 1_200_050, currency: "USD", period: "month" } });
    expect(jobFormValues(paid, "BRL")).toMatchObject({
      currency: "USD",
      salary_min: "8000",
      salary_max: "12000.50",
      salary_period: "month",
    });
  });

  it("sends the currency only with a salary, as exact minor units", () => {
    const values = jobFormValues(job(), "BRL");
    const withoutSalary = jobBody({ ...values, currency: "USD" });
    expect(withoutSalary).not.toHaveProperty("currency");
    expect(withoutSalary).toMatchObject({ salary_min_cents: null, salary_max_cents: null, salary_period: null });
    const withSalary = jobBody({ ...values, salary_min: "0.29", salary_max: "1.15", salary_period: "hour" });
    expect(withSalary).toMatchObject({ currency: "BRL", salary_min_cents: 29, salary_max_cents: 115 });
  });

  it("keeps criterion IDs, and links an attribute only to a criterion that is still there", () => {
    const values = {
      ...jobFormValues(job(), "BRL"),
      criteria: [{ key: CRITERION_ID, name: " SQL ", description: "", weight: "100", must_have: true }],
      attributes: [
        { id: null, name: "Depth", description: "", criterion_key: CRITERION_ID },
        { id: null, name: "Gone", description: "", criterion_key: "removed" },
      ],
    };
    const body = jobBody(values);
    expect(body.requirements_json?.criteria).toEqual([
      { id: CRITERION_ID, name: "SQL", description: "", weight: 100, must_have: true },
    ]);
    expect(body.scorecard_template?.attributes?.map(({ criterion_id }) => criterion_id)).toEqual([CRITERION_ID, null]);
  });

  it("sends the openings only when they changed", () => {
    const current = job();
    const values = jobFormValues(current, "BRL");
    expect(openingsBody(values, values)).toBeNull();
    expect(
      openingsBody(
        { ...values, openings: [...values.openings, { id: null, target_start_date: "2027-01-04" }] },
        values,
      ),
    ).toEqual([{ id: OPENING_ID, target_start_date: null }, { target_start_date: "2027-01-04" }]);
  });
});

describe("job edits", () => {
  const baseline = jobFormValues(job({ contract_type: "clt" }), "BRL");

  it("sends nothing for an untouched form, and one member for one change", () => {
    expect(updateJobBody(baseline, baseline)).toEqual({});
    expect(updateJobBody({ ...baseline, title: "Analyst" }, baseline)).toEqual({ title: "Analyst" });
  });

  it("sends the form's currency again while it is unconfirmed, also without a salary", () => {
    const values = { ...baseline, currency: "EUR" };
    const resend = new Set(["currency", "salary_min_cents", "salary_max_cents", "salary_period"] as const);
    expect(updateJobBody(values, baseline, resend)).toEqual({
      currency: "EUR",
      salary_min_cents: null,
      salary_max_cents: null,
      salary_period: null,
    });
    expect(updateJobBody(values, baseline)).toEqual({});
  });

  it("sends the members that belong together", () => {
    const paid = { ...baseline, salary_min: "10", salary_max: "20", salary_period: "hour" as const };
    expect(updateJobBody({ ...paid, salary_max: "30" }, paid)).toEqual({
      currency: "BRL",
      salary_min_cents: 1000,
      salary_max_cents: 3000,
      salary_period: "hour",
    });
    expect(updateJobBody({ ...baseline, location_country_code: "US", contract_type: "clt" }, baseline)).toEqual({
      location_country_code: "US",
      location_subdivision_code: null,
      contract_type: "clt",
    });
    const criteria = [{ key: CRITERION_ID, name: "SQL", description: "", weight: "100", must_have: false }];
    expect(Object.keys(updateJobBody({ ...baseline, criteria }, baseline))).toEqual([
      "requirements_json",
      "scorecard_template",
    ]);
  });
});

describe("job form checks", () => {
  const valid = jobFormValues(job(), "BRL");
  const issues = (values: typeof valid) => {
    const result = jobFormSchema.safeParse(values);
    return result.success ? [] : result.error.issues.map(({ path, message }) => `${path.join(".")} ${message}`);
  };

  it("counts characters as the API does: code points, after trimming", () => {
    expect(characterCount("\u{1F680}")).toBe(1);
    expect(issues({ ...valid, title: "\u{1F680}".repeat(200) })).toEqual([]);
    expect(issues({ ...valid, title: "a".repeat(201) })).toEqual(["title jobs.editor.validation.titleTooLong"]);
    expect(issues({ ...valid, title: "   " })).toEqual(["title jobs.editor.validation.titleRequired"]);
    expect(issues({ ...valid, location_city: ` ${"c".repeat(120)} ` })).toEqual([]);
  });

  it("asks for weights that sum to 100, both salary bounds, and a period", () => {
    const criteria = ["50", "30", "30"].map((weight, index) => ({
      key: `k${index}`,
      name: `C${index}`,
      description: "",
      weight,
      must_have: false,
    }));
    expect(issues({ ...valid, criteria })).toEqual(["criteria.root jobs.editor.validation.weightsSum"]);
    expect(issues({ ...valid, salary_min: "10" })).toEqual([
      "salary_max jobs.editor.validation.salaryBothBounds",
      "salary_period jobs.editor.validation.salaryPeriodRequired",
    ]);
    expect(issues({ ...valid, salary_min: "10.001", salary_max: "9", salary_period: "year" })).toEqual([
      "salary_min jobs.editor.validation.amountFormat",
    ]);
    expect(issues({ ...valid, salary_min: "10", salary_max: "9", salary_period: "year" })).toEqual([
      "salary_max jobs.editor.validation.salaryMinAboveMax",
    ]);
  });

  it("refuses an amount typed with a thousands separator instead of reading it as a smaller one", () => {
    // `8.000` (pt-BR) and `8,000` (en-US) mean eight thousand: never 8 BRL, which would pass as 8 <= 12000.
    for (const typed of ["8.000", "8,000"]) {
      const values = {
        ...valid,
        currency: "BRL",
        salary_min: typed,
        salary_max: "12000",
        salary_period: "month" as const,
      };
      expect(issues(values)).toEqual(["salary_min jobs.editor.validation.amountFormat"]);
    }
    expect(
      issues({ ...valid, currency: "BRL", salary_min: "8000", salary_max: "12.000", salary_period: "month" }),
    ).toEqual(["salary_max jobs.editor.validation.amountFormat"]);
    expect(issues({ ...valid, currency: "JPY", salary_min: "1.0", salary_max: "2", salary_period: "month" })).toEqual([
      "salary_min jobs.editor.validation.amountDecimals",
    ]);
  });
});
