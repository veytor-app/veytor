import { describe, expect, it } from "vitest";

import { initials, toneIndex } from "./person-avatar";

describe("initials", () => {
  it("uses the first and the last word", () => {
    expect(initials("Ana Maria Souza")).toBe("AS");
    expect(initials("  \u00e9lodie   dubois ")).toBe("\u00c9D");
  });

  it("uses one letter for one word and none for an empty name", () => {
    expect(initials("Cher")).toBe("C");
    expect(initials("  ")).toBe("");
  });

  it("keeps characters outside the basic plane whole", () => {
    expect(initials("\u{20bb7}\u7530 \u592a\u90ce")).toBe("\u{20bb7}\u592a");
  });
});

describe("toneIndex", () => {
  it("is stable for an ID and always within the tones", () => {
    const ids = Array.from({ length: 50 }, (_, index) => `person-${index}`);
    expect(ids.map(toneIndex)).toEqual(ids.map(toneIndex));
    expect(new Set(ids.map(toneIndex)).size).toBe(4);
    expect(Math.max(...ids.map(toneIndex))).toBeLessThan(4);
  });
});
