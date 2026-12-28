import { expect, it } from "vitest";

import { dayPart } from "./greeting";

it("greets by the local hour", () => {
  expect([4, 5, 11, 12, 17, 18, 23].map(dayPart)).toEqual([
    "evening",
    "morning",
    "morning",
    "afternoon",
    "afternoon",
    "evening",
    "evening",
  ]);
});
