import { describe, expect, it } from "vitest";

import ptUs from "@/locales/subdivision-names/pt-BR/US.json";

import { subdivisionsOf } from "./reference-data";
import {
  countriesWithSubdivision,
  loadSubdivisionNames,
  subdivisionNames,
  subdivisionOptions,
} from "./subdivision-names";

const COUNTRIES_OF_THE_TABLES = [
  ...["BR", "US"],
  ...["AT", "BE", "BG", "CY", "CZ", "DE", "DK", "EE", "ES", "FI", "FR", "GR", "HR", "HU"],
  ...["IE", "IT", "LT", "LU", "LV", "MT", "NL", "PL", "PT", "RO", "SE", "SI", "SK"],
];
const LISTED = new Set(COUNTRIES_OF_THE_TABLES.flatMap(subdivisionsOf));

type File = { names: Record<string, string> };
const FILES = import.meta.glob<File>("../../locales/subdivision-names/*/*.json", { eager: true });
const LOCALES = ["en-US", "pt-BR"];

const filesOf = (locale: string) => Object.entries(FILES).filter(([path]) => path.includes(`/${locale}/`));

describe("subdivision names", () => {
  it.each(LOCALES)("the %s files name only the codes the table lists for their country", (locale) => {
    expect(filesOf(locale).length).toBeGreaterThan(0);
    for (const [path, file] of filesOf(locale)) {
      const country = path.slice(-"XX.json".length, -".json".length);
      const listed = new Set(subdivisionsOf(country));
      expect(Object.keys(file.names).filter((code) => !listed.has(code))).toEqual([]);
    }
  });

  it.each(LOCALES)("%s has a name for every code of the tables, in English where CLDR has no other", (locale) => {
    const named = new Set(filesOf(locale).flatMap(([, file]) => Object.keys(file.names)));

    expect([...LISTED].filter((code) => !named.has(code))).toEqual([]);
  });

  it.each(LOCALES)("no name in the %s files carries a superscript marker", (locale) => {
    const names = filesOf(locale).flatMap(([, file]) => Object.values(file.names));

    expect(names.filter((name) => /[¹²³⁰-₟]/.test(name))).toEqual([]);
  });

  it("reads one country in one language", async () => {
    const names = await loadSubdivisionNames("US", "pt-BR");

    expect(names["US-CA"]).toBe(ptUs.names["US-CA"]);
    expect(names["US-PR"]).toBe("Puerto Rico");
    expect(Object.keys(names).every((code) => code.startsWith("US-"))).toBe(true);
    expect((await loadSubdivisionNames("US", "en-US"))["US-CA"]).toBe("California");
  });

  it("reads nothing for a country without names", async () => {
    expect(await loadSubdivisionNames("ZZ", "en-US")).toEqual({});
  });

  it("falls back to the code", () => {
    const names = subdivisionNames({});

    expect(names.nameOf("US-ZZ")).toBe("US-ZZ");
    expect(names.labelOf("US-ZZ")).toBe("US-ZZ");
  });

  it("tells the two Washingtons apart in Portuguese by their codes", async () => {
    const names = subdivisionNames(await loadSubdivisionNames("US", "pt-BR"));

    expect(subdivisionOptions(["US-WA", "US-DC"], "pt-BR", names.nameOf)).toEqual([
      { code: "US-DC", name: "Washington", ambiguous: true },
      { code: "US-WA", name: "Washington", ambiguous: true },
    ]);
    expect(names.labelOf("US-WA")).toBe("Washington (US-WA)");
    expect(names.labelOf("US-CA")).toBe(ptUs.names["US-CA"]);
  });

  it("reads only the countries of locations that state a subdivision", () => {
    expect(
      countriesWithSubdivision([
        { country_code: "US", subdivision_code: "US-CA" },
        { country_code: "BR", subdivision_code: null },
        { country_code: "PT" },
      ]),
    ).toEqual(["US"]);
  });

  it("sorts by name in the UI language", async () => {
    const codes = ["US-NY", "US-NC", "US-CA"];

    const english = subdivisionNames(await loadSubdivisionNames("US", "en-US"));
    const portuguese = subdivisionNames(await loadSubdivisionNames("US", "pt-BR"));

    expect(subdivisionOptions(codes, "en-US", english.nameOf).map((option) => option.code)).toEqual([
      "US-CA",
      "US-NY",
      "US-NC",
    ]);
    // In Portuguese, both Carolina and California sort before New York.
    expect(subdivisionOptions(codes, "pt-BR", portuguese.nameOf).map((option) => option.code)).toEqual([
      "US-CA",
      "US-NC",
      "US-NY",
    ]);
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
