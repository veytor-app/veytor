import { describe, expect, it } from "vitest";

import { jobPreferencesFixture, talentSearchFixture } from "../e2e/support/talent-pool";
import { jobPreferencesOf, missingTalentConsents } from "../src/lib/talent-membership";
import {
  chipRefs,
  contactLine,
  decodeFragment,
  encodeFragment,
  isEmptySearch,
  type SearchState,
  submittedText,
  withoutChip,
} from "../src/lib/talent-pool";

const state: SearchState = {
  semanticText: "payments # 100% & more",
  filter: {
    skills: [{ name: "Rust" }, { name: "c#" }],
    experience: { min_years: 5, max_years: null },
    location: { country_code: "US", postal_code: "78701", radius: 30 },
    contract_types: ["full_time"],
  },
  cursor: "sealed",
};

describe("talent pool search state", () => {
  it("round-trips through the fragment", () => {
    expect(decodeFragment(encodeFragment(state))).toEqual(state);
  });

  it.each([
    "",
    "#other",
    "#s=%",
    "#s=null",
    '#s={"semanticText":1,"filter":{}}',
    '#s={"semanticText":"","filter":{"skills":1}}',
  ])("reads no search from %s", (hash) => {
    expect(decodeFragment(hash)).toBeNull();
  });

  it("removes exactly the chip it names", () => {
    const [first] = chipRefs(state.filter);
    expect(first).toEqual({ kind: "skill", index: 0 });
    expect(withoutChip(state.filter, { kind: "skill", index: 0 }).skills).toEqual([{ name: "c#" }]);
    expect(withoutChip(state.filter, { kind: "location" }).location).toBeUndefined();
    expect(withoutChip(state.filter, { kind: "contract_type", id: "full_time" }).contract_types).toEqual([]);
    expect(isEmptySearch({ semanticText: " ", filter: { skills: [] } })).toBe(true);
  });

  it("finds the submitted text a refusal points at", () => {
    expect(submittedText(state, "/filter/skills/1/name")).toBe("c#");
    expect(submittedText(state, "/semantic_text")).toBe(state.semanticText);
    expect(submittedText({ query: "q" }, "/query")).toBe("q");
  });
});

describe("contact line", () => {
  const candidate = talentSearchFixture.items[0]?.candidate;
  if (!candidate) {
    throw new Error("no fixture candidate");
  }

  it("falls back from email to phone, LinkedIn, and none", () => {
    expect(contactLine(candidate)).toEqual({ kind: "value", value: "+15125550100" });
    expect(contactLine({ ...candidate, phone: null, linkedin_url: "https://example.test/in/x" })).toEqual({
      kind: "value",
      value: "https://example.test/in/x",
    });
    expect(contactLine({ ...candidate, phone: null })).toEqual({ kind: "none" });
  });

  it("says nothing about a masked key", () => {
    expect(contactLine({ ...candidate, phone: null, masked_fields: ["email"] })).toEqual({ kind: "hidden" });
  });
});

describe("talent pool membership", () => {
  it("names the consents that are not active", () => {
    const consents = { talent_pool: { status: "withdrawn" }, ai_scoring: { status: "active" } };
    expect(missingTalentConsents({ consents } as never)).toEqual(["talent_pool"]);
  });

  it("reads job preferences only once the API sends them", () => {
    expect(jobPreferencesOf({} as never)).toBeUndefined();
    expect(jobPreferencesOf({ job_preferences: jobPreferencesFixture } as never)).toBe(jobPreferencesFixture);
  });
});
