import { describe, expect, it } from "vitest";

import type { hasUnitPermission } from "./access";
import { ApiError } from "./api-client";
import {
  canEditScreening,
  findingKey,
  findingsByText,
  holdsTexts,
  type ScreeningQuestionSet,
  screeningBody,
  screeningFailureKey,
  screeningFormValues,
  screeningPath,
} from "./screening-questions";

const set: ScreeningQuestionSet = {
  id: "s1",
  job_id: "j1",
  created_at: "2027-01-01T00:00:00Z",
  updated_at: "2027-01-01T00:00:00Z",
  questions: [
    { id: "q1", text: "Why?", follow_up: null, criteria: [{ id: "c1", text: "A reason" }] },
    { id: "q2", text: "How?", follow_up: "More?", criteria: [{ id: "c2", text: "A method" }] },
  ],
  compliance: {
    rules_version: "1",
    blocking: false,
    findings: [
      {
        rule_id: "generic.age.range",
        category: "age",
        severity: "warn",
        pointer: "/questions/1/criteria/0/text",
        legal_reference: "ref",
        code: "compliance.generic.age.range",
      },
    ],
  },
};

const me = (permissions: string[]) =>
  ({ permissions: { organization: [], business_units: { u1: permissions } } }) as unknown as Parameters<
    typeof hasUnitPermission
  >[0];

describe("screening questions", () => {
  it("shows the editor for jobs.manage on a job that can still change", () => {
    expect(canEditScreening(me(["jobs.manage"]), "u1", "open")).toBe(true);
    expect(canEditScreening(me(["jobs.manage"]), "u1", "closed")).toBe(false);
    expect(canEditScreening(me(["jobs.manage"]), "u1", "filled")).toBe(false);
    expect(canEditScreening(me(["jobs.read"]), "u1", "open")).toBe(false);
  });

  it("sends stored IDs back, and none for new items or an empty follow-up", () => {
    const values = screeningFormValues(set);
    values.questions.push({ text: " New ", follow_up: "  ", criteria: [{ text: "C" }] });
    const body = screeningBody(values);
    expect(body.questions[0]).toMatchObject({ id: "q1", follow_up: null, criteria: [{ id: "c1" }] });
    expect(body.questions[2]).toEqual({ text: "New", follow_up: null, criteria: [{ text: "C" }] });
    expect(holdsTexts(set, body)).toBe(false);
    expect(holdsTexts(set, screeningBody(screeningFormValues(set)))).toBe(true);
  });

  it("keeps a finding with the text it was raised on, by ID", () => {
    expect(findingsByText(set).get(findingKey("criterion", "c2"))?.[0]?.savedText).toBe("A method");
  });

  it("reads the field a server pointer names", () => {
    expect(screeningPath("/questions/1/criteria/0/text")).toBe("questions.1.criteria.0.text");
    expect(screeningPath("/questions/0/follow_up")).toBe("questions.0.follow_up");
    expect(screeningPath("/questions")).toBe("questions");
    expect(screeningPath("/questions/0/id")).toBeUndefined();
  });

  it("names a refused save", () => {
    const refusal = (status: number, type: string) =>
      new ApiError({ type: `urn:talvoro:problem:${type}`, title: type, status });
    expect(screeningFailureKey(refusal(403, "forbidden"))).toBe("jobs.screening.errors.forbidden");
    expect(screeningFailureKey(refusal(409, "job-state-conflict"))).toBe("jobs.screening.errors.jobClosed");
  });
});
