import { describe, expect, it } from "vitest";

import { NAV_SECTIONS, WORKSPACE_NAV } from "./nav-items";

describe("the menu's sections", () => {
  it("hold every workspace page exactly once", () => {
    const listed = NAV_SECTIONS.flatMap(({ testIds }) => [...testIds]).toSorted();
    expect(listed).toEqual(WORKSPACE_NAV.map(({ testId }) => testId).toSorted());
  });
});
