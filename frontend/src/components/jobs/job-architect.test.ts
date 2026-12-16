import { describe, expect, it } from "vitest";

import type { ComplianceFinding, JobProposal } from "@/lib/jobs/api";

import {
  appliedScorecard,
  applyProposal,
  contextKey,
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

const OLD = "old-criterion";
const linked = {
  ...current,
  criteria: [{ key: OLD, name: " rust ", description: "", weight: "100", must_have: false }],
  attributes: [{ id: "x", name: "Depth", description: "", criterion_key: OLD }],
} as unknown as JobFormValues;

describe("attribute links when only one of criteria and scorecard is applied", () => {
  it("criteria only: keeps a link whose criterion has a same-named proposal criterion", () => {
    const next = applyProposal(linked, proposal, parts("criteria"));
    expect(next.attributes[0]).toMatchObject({ id: "x", criterion_key: CRITERION });
    expect(appliedScorecard(linked, proposal, parts("criteria")).cleared).toEqual([]);
  });

  it("criteria only: names the attribute whose link has no counterpart", () => {
    const renamed = { ...linked, criteria: [{ ...linked.criteria[0], name: "Go" }] } as unknown as JobFormValues;
    const applied = appliedScorecard(renamed, proposal, parts("criteria"));
    expect(applied.attributes[0]?.criterion_key).toBe("");
    expect(applied.cleared).toEqual(["Depth"]);
  });

  it("scorecard only: re-points the proposal's links at the existing criterion of the same name", () => {
    const next = applyProposal(linked, proposal, parts("scorecard"));
    expect(next.attributes[0]?.criterion_key).toBe(OLD);
  });

  it("scorecard only: names the attribute whose criterion does not exist in the form", () => {
    expect(appliedScorecard(current, proposal, parts("scorecard")).cleared).toEqual(["Depth"]);
  });
});

describe("contextKey", () => {
  const base = { language: "en-US", location_country_code: "US", salary_min: "1" } as unknown as JobFormValues;
  it("changes with any field the API reads from the saved job", () => {
    expect(contextKey(base)).not.toBe(contextKey({ ...base, salary_min: "2" }));
    expect(contextKey(base)).toBe(contextKey({ ...base }));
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
