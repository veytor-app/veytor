import { describe, expect, it } from "vitest";

import { stageTone, stageTones } from "./stage-tone";

describe("stageTone", () => {
  it("gives the outcomes their own colours", () => {
    expect(stageTone({ category: "hired" }, -1, 4)).toBe("var(--stage-hired)");
    expect(stageTone({ category: "rejected" }, -1, 4)).toBe("var(--stage-rejected)");
  });

  it("takes the ramp in order for a short pipeline", () => {
    expect([0, 1, 2, 3].map((index) => stageTone({ category: "active" }, index, 4))).toEqual([
      "var(--stage-1)",
      "var(--stage-2)",
      "var(--stage-3)",
      "var(--stage-4)",
    ]);
  });

  it("spreads a long pipeline over the whole ramp", () => {
    expect(stageTone({ category: "active" }, 0, 18)).toBe("var(--stage-1)");
    expect(stageTone({ category: "active" }, 17, 18)).toBe("var(--stage-6)");
  });

  it("counts only active stages", () => {
    const tones = stageTones([
      { id: "a", category: "active" },
      { id: "h", category: "hired" },
      { id: "b", category: "active" },
    ]);
    expect(Object.fromEntries(tones)).toEqual({ a: "var(--stage-1)", h: "var(--stage-hired)", b: "var(--stage-2)" });
  });
});
