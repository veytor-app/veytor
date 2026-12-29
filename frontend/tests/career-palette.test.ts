import { describe, expect, it } from "vitest";

import { resolvePalette } from "../src/lib/career-palette";

const surfaces = { light: "#FFFFFF", dark: "#151B24" };

describe("resolvePalette", () => {
  // What `career_site::theme::resolve` answers for the same input.
  it.each([
    ["#767676", "light", "#767676", false],
    ["#767676", "dark", "#828282", true],
    ["#777777", "light", "#747474", true],
    ["#777777", "dark", "#838383", true],
    ["#000000", "light", "#000000", false],
    ["#000000", "dark", "#838383", true],
    ["#FFFFFF", "light", "#747474", true],
    ["#FFFFFF", "dark", "#FFFFFF", false],
    ["#FFCC00", "light", "#9E6D00", true],
    ["#FFCC00", "dark", "#FFCC00", false],
    ["#3366ff", "light", "#3366ff", false],
    ["#3366ff", "dark", "#437AFF", true],
    ["#00FF00", "light", "#008A00", true],
    ["#00FF00", "dark", "#00FF00", false],
    ["#123456", "light", "#123456", false],
    ["#123456", "dark", "#6286AD", true],
    ["#fe017f", "light", "#E7006D", true],
    ["#fe017f", "dark", "#fe017f", false],
    ["#010101", "light", "#010101", false],
    ["#010101", "dark", "#828282", true],
  ] as const)("matches the server for %s on %s", (brand, mode, primary, adjusted) => {
    expect(resolvePalette(brand, mode, surfaces[mode])).toEqual({ primary, on_primary: surfaces[mode], adjusted });
  });

  it("answers nothing for a half typed color", () => {
    expect(resolvePalette("#12", "light", surfaces.light)).toBeNull();
  });
});
