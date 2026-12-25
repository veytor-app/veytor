import { describe, expect, it } from "vitest";

import { ApiError } from "./api-client";
import { ENCRYPTION_NOT_CONFIGURED_TYPE } from "./llm-credentials";
import { isSaveOutcomeUnknown, rebase } from "./versioned-save";

describe("rebase", () => {
  const before = { model: "a", domains: ["a.example"], enabled: true };

  it("keeps what the person changed and takes the stored value everywhere else", () => {
    const mine = { ...before, model: "mine" };
    const stored = { model: "theirs", domains: ["b.example"], enabled: false };
    expect(rebase(before, mine, stored)).toEqual({ model: "mine", domains: ["b.example"], enabled: false });
  });

  it("keeps a list and a switch the person changed", () => {
    const mine = { ...before, domains: [], enabled: false };
    expect(rebase(before, mine, { ...before, model: "theirs" })).toEqual({ ...mine, model: "theirs" });
  });
});

describe("isSaveOutcomeUnknown", () => {
  const problem = (status: number, type: string) => new ApiError({ type, title: "t", status });

  it("is unknown after no answer or a server error, and known after a refusal", () => {
    expect(isSaveOutcomeUnknown(problem(0, "about:blank"))).toBe(true);
    expect(isSaveOutcomeUnknown(problem(500, "about:blank"))).toBe(true);
    expect(isSaveOutcomeUnknown(problem(503, ENCRYPTION_NOT_CONFIGURED_TYPE))).toBe(false);
    expect(isSaveOutcomeUnknown(problem(409, "urn:talvoro:problem:llm-credentials-changed"))).toBe(false);
  });
});
