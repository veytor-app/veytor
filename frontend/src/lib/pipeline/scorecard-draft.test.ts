import { describe, expect, it } from "vitest";

import { differs, typedAttributes } from "./scorecards";

const stored = {
  recommendation: "yes",
  notes: null,
  ratings: [{ attribute_id: "a", rating: "yes", note: null }],
} as const;
const typed = (drafts: Parameters<typeof differs>[0]["drafts"]) => ({ notes: "", drafts });

describe("an unsaved scorecard", () => {
  it('differs when "Not assessed" was chosen against a stored rating', () => {
    const draft = typed({ a: { rating: "not_assessed", note: "", name: "A" } });

    expect(differs(draft, { ...stored, ratings: [...stored.ratings] })).toBe(true);
  });

  it('does not differ when "Not assessed" was chosen and no rating is stored', () => {
    const draft = typed({ b: { rating: "not_assessed", note: "", name: "B" } });

    expect(differs(draft, { ...stored, ratings: [...stored.ratings] })).toBe(false);
  });

  it("lists a typed attribute that the stored template does not have", () => {
    const attributes = typedAttributes([{ id: "a", name: "A" }], {
      a: { rating: "yes", note: "", name: "A" },
      gone: { rating: undefined, note: "typed", name: "Removed" },
    });

    expect(attributes).toEqual([
      { id: "a", name: "A" },
      { id: "gone", name: "Removed" },
    ]);
  });
});
