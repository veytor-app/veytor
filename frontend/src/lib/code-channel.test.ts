import { describe, expect, it } from "vitest";

import { publicWarning } from "./code-channel";

describe("public code allowance", () => {
  it.each([
    [4, 10, null],
    [5, 10, "half"],
    [7, 10, "half"],
    [8, 10, "critical"],
    [10, 10, "spent"],
    [11, 10, "spent"],
    [8, 11, "half"],
  ] as const)("reports %i of %i", (sent, allowance, expected) => {
    expect(publicWarning({ sent, allowance })).toBe(expected);
  });
});
