import { describe, expect, it } from "vitest";

import type { ComplianceFinding, JobProposal } from "@/lib/jobs/api";

import {
  applyProposal,
  findingPart,
  formatBudgetRenewal,
  type ProposalPart,
  unassignedFindings,
} from "./job-architect";
import type { JobFormValues } from "./job-form";

const CRITERION = "6f1c1d0e-0000-4000-8000-000000000001";

const proposal: JobProposal = {
  title: "Platform Engineer",
  description: "Build it.",
  criteria: [{ id: CRITERION, name: "Rust", description: "Writes Rust.", weight: 100, must_have: true }],
  knockout_questions: [{ id: "q", question: "Can you work here?", disqualifying_answer: "no" }],
  scorecard_template: { attributes: [{ id: "a", name: "Depth", description: "", criterion_id: CRITERION }] },
};

const current = {
  title: "Old",
  description: "Old text",
  criteria: [],
  knockout_questions: [],
  attributes: [],
} as unknown as JobFormValues;

const parts = (...names: ProposalPart[]) => new Set(names);

describe("applyProposal", () => {
  it("applies only the chosen parts", () => {
    const next = applyProposal(current, proposal, parts("title"));
    expect(next.title).toBe("Platform Engineer");
    expect(next.description).toBe("Old text");
    expect(next.criteria).toEqual([]);
  });

  it("keeps the proposal's criterion IDs so the scorecard still points at them", () => {
    const next = applyProposal(current, proposal, parts("criteria", "scorecard"));
    expect(next.criteria[0]?.key).toBe(CRITERION);
    expect(next.criteria[0]?.weight).toBe("100");
    expect(next.attributes[0]?.criterion_key).toBe(CRITERION);
  });

  it("links no criterion when the criteria are not applied", () => {
    const next = applyProposal(current, proposal, parts("scorecard"));
    expect(next.attributes[0]?.criterion_key).toBe("");
    expect(next.attributes[0]?.id).toBeNull();
  });
});

describe("findingPart", () => {
  it("maps pointers to the proposal's parts", () => {
    expect(findingPart("/title")).toBe("title");
    expect(findingPart("/requirements_json/criteria/2/name")).toBe("criteria");
    expect(findingPart("/knockout_questions/0/question")).toBe("knockout");
    expect(findingPart("/scorecard_template/attributes/1/name")).toBe("scorecard");
    expect(findingPart("/salary_min_cents")).toBeNull();
  });
});

describe("unassignedFindings", () => {
  const finding = (pointer: string): ComplianceFinding =>
    ({ pointer, rule_id: "rule", severity: "warn", legal_reference: "ref" }) as ComplianceFinding;

  it("keeps the findings outside every part, such as a pay finding", () => {
    const pay = finding("/salary_min_cents");
    const list = [finding("/title"), pay, finding("/knockout_questions/0/question"), finding("/location")];
    expect(unassignedFindings(list)).toEqual([pay, list[3]]);
  });
});

describe("formatBudgetRenewal", () => {
  const now = new Date("2026-12-14T08:00:00Z");
  // 1,641,600 seconds is 19 days: the budget window ends at the start of the next month.
  it("gives the renewal moment as a date and time in the UI locale", () => {
    const en = formatBudgetRenewal(1_641_600, now, "en-US");
    const pt = formatBudgetRenewal(1_641_600, now, "pt-BR");
    expect(en).toMatch(/January 2, 2027/);
    expect(pt).toMatch(/2 de janeiro de 2027/);
    expect(en).not.toContain("1641600");
  });
});
