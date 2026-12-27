import { describe, expect, it } from "vitest";

import { talentSearchFixture } from "../e2e/support/talent-pool";
import { mergeJobPreferences, missingTalentConsents } from "../src/lib/talent-membership";
import {
  chipRefs,
  contactLine,
  decodeFragment,
  encodeFragment,
  isEmptySearch,
  isUnusedSkill,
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
    const kept = { businessUnitId: "unit-1", state };
    expect(decodeFragment(encodeFragment(kept))).toEqual(kept);
  });

  it.each([
    "",
    "#other",
    "#s=%",
    "#s=null",
    '#s={"businessUnitId":"u","semanticText":1,"filter":{}}',
    '#s={"businessUnitId":"u","semanticText":"","filter":{"skills":1}}',
    '#s={"semanticText":"payments","filter":{}}',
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
});

describe("job preferences over a colleague's save", () => {
  const pay = { min_cents: 100, currency: "USD", period: "year" } as const;
  const loaded = { desired_pay: pay, contract_types: ["a", "b"] };

  it("keeps the newest value of each part the user did not change", () => {
    const newest = { desired_pay: { ...pay, min_cents: 200 }, contract_types: ["b", "c"] };
    expect(mergeJobPreferences(loaded, loaded, newest)).toEqual(newest);
  });

  it("applies the user's pay as one part, and each contract type they added or removed", () => {
    const edited = { desired_pay: { ...pay, period: "month" as const }, contract_types: ["a", "d"] };
    const newest = { desired_pay: { ...pay, min_cents: 200 }, contract_types: ["a", "b", "c", "d"] };
    expect(mergeJobPreferences(loaded, edited, newest)).toEqual({
      desired_pay: edited.desired_pay,
      contract_types: ["a", "c", "d"],
    });
    expect(mergeJobPreferences(loaded, { ...loaded, desired_pay: null }, newest).desired_pay).toBeNull();
  });
});

describe("a skill chip the search does not use", () => {
  /** The server's finding for the first `word` in `name`, with offsets in UTF-16 units. */
  const marked = (name: string, word: string, rule = "talent_search.protected_term") => ({
    rule_id: rule,
    code: rule,
    severity: "warn" as const,
    category: "sex_or_gender" as const,
    pointer: "/filter/skills/0/name",
    start: name.lastIndexOf(word),
    end: name.lastIndexOf(word) + word.length,
    excerpt: word,
  });
  const unused = (name: string, ...words: string[]) =>
    isUnusedSkill(
      name,
      words.map((word) => marked(name, word)),
    );

  it("holds only words for sex or age", () => {
    expect(unused("female", "female")).toBe(true);
    expect(unused("Female, male", "Female", "male")).toBe(true);
    expect(unused("female 30", "female")).toBe(true);
  });

  it("is used when another word is left, or no such word is found", () => {
    expect(unused("female nurse", "female")).toBe(false);
    expect(unused("women's health")).toBe(false);
    expect(isUnusedSkill("female", [marked("female", "female", "talent_search.experience_cap")])).toBe(false);
  });

  it("counts the offsets after an accented word as the server does", () => {
    expect(unused("j\u00f3vem female", "j\u00f3vem", "female")).toBe(true);
    expect(unused("S\u00eanior female", "female")).toBe(false);
  });

  it("ignores a finding left from the chip that had this position", () => {
    expect(isUnusedSkill("Rust", [marked("female", "female")])).toBe(false);
  });
});
