import { describe, expect, it } from "vitest";

import en from "@/locales/subdivision-names/en-US.json";
import pt from "@/locales/subdivision-names/pt-BR.json";

import { subdivisionsOf } from "./reference-data";
import { subdivisionName, subdivisionOptions } from "./subdivision-names";

const COUNTRIES_OF_THE_TABLES = [
  ...["BR", "US"],
  ...["AT", "BE", "BG", "CY", "CZ", "DE", "DK", "EE", "ES", "FI", "FR", "GR", "HR", "HU"],
  ...["IE", "IT", "LT", "LU", "LV", "MT", "NL", "PL", "PT", "RO", "SE", "SI", "SK"],
];
const LISTED = new Set(COUNTRIES_OF_THE_TABLES.flatMap(subdivisionsOf));

describe("subdivision names", () => {
  it.each([
    ["en-US", en],
    ["pt-BR", pt],
  ])("the %s file names only codes the subdivision tables list", (_, file) => {
    expect(Object.keys(file.names).filter((code) => !LISTED.has(code))).toEqual([]);
  });

  it("has an English name for every code of the US and Brazil", () => {
    const codes = [...subdivisionsOf("US"), ...subdivisionsOf("BR")];

    expect(codes.length).toBeGreaterThan(0);
    expect(codes.filter((code) => !Object.hasOwn(en.names, code))).toEqual([]);
  });

  it.each([
    ["en-US", en],
    ["pt-BR", pt],
  ])("no name in the %s file carries a superscript marker", (_, file) => {
    expect(Object.values(file.names).filter((name) => /[¹²³⁰-₟]/.test(name))).toEqual([]);
  });

  it("tells the two Washingtons apart in Portuguese by their codes", () => {
    const washingtons = subdivisionOptions(["US-WA", "US-DC"], "pt-BR");

    expect(washingtons).toEqual([
      { code: "US-DC", name: "Washington", ambiguous: true },
      { code: "US-WA", name: "Washington", ambiguous: true },
    ]);
  });

  it("names a subdivision in the UI language", () => {
    expect(subdivisionName("US-CA", "en-US")).toBe("California");
    expect(subdivisionName("US-CA", "pt-BR")).toBe(pt.names["US-CA"]);
    expect(pt.names["US-CA"]).not.toBe(en.names["US-CA"]);
  });

  it("falls back to the English name, then to the code", () => {
    expect(subdivisionName("US-PR", "pt-BR")).toBe("Puerto Rico");
    expect(Object.hasOwn(pt.names, "US-PR")).toBe(false);
    expect(subdivisionName("US-ZZ", "pt-BR")).toBe("US-ZZ");
    expect(subdivisionName("US-ZZ", "en-US")).toBe("US-ZZ");
  });

  it("sorts by name in the UI language", () => {
    const codes = ["US-NY", "US-NC", "US-CA"];

    expect(subdivisionOptions(codes, "en-US").map((option) => option.code)).toEqual(["US-CA", "US-NY", "US-NC"]);
    // In Portuguese, both Carolina and California sort before New York.
    expect(subdivisionOptions(codes, "pt-BR").map((option) => option.code)).toEqual(["US-CA", "US-NC", "US-NY"]);
  });

  it("marks the entries that share a name", () => {
    const names: Record<string, string> = { "XX-1": "Same", "XX-2": "Same", "XX-3": "Other" };
    const options = subdivisionOptions(["XX-2", "XX-3", "XX-1"], "en-US", (code) => names[code] ?? code);

    expect(options).toEqual([
      { code: "XX-3", name: "Other", ambiguous: false },
      { code: "XX-1", name: "Same", ambiguous: true },
      { code: "XX-2", name: "Same", ambiguous: true },
    ]);
  });
});
