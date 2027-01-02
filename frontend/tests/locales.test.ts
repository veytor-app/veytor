import { describe, expect, it } from "vitest";

import { createI18n } from "@/lib/i18n";
import enUS from "@/locales/en-US.json";
import ptBR from "@/locales/pt-BR.json";
import { IDENTICAL_TRANSLATION_ALLOWLIST, IDENTICAL_TRANSLATION_PREFIXES } from "@/locales/translation-allowlist";

import { FRONTEND_ROOT, listFiles, readSource } from "./source-files";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const ROUTE_NAMESPACES = ["overview", "jobs", "candidates", "pipeline", "interviews", "referrals", "settings"];
const NAMESPACES = [
  "common",
  "nav",
  "shell",
  ...ROUTE_NAMESPACES,
  "businessUnit",
  "auth",
  "privacy",
  "offerPage",
  "bookingPage",
  "screeningPage",
  "interviewRoom",
  "errors",
  "offers",
  "locale",
  "imports",
  "theme",
  "analytics",
  "talentPool",
  "assessments",
  "roomAttempt",
  "spam",
];

/** Route shells and their empty-state key prefixes (spec section 4, AC-R1). */
const EMPTY_STATE_PREFIXES = ["overview", "jobs", "candidates", "pipeline", "interviews"];

/** The ISO 3166-1 codes the API knows (`GET /v1/countries`), from the committed Country Pack data. */
const COUNTRY_CODES = readFileSync(
  join(FRONTEND_ROOT, "..", "crates", "ats-core", "src", "country_packs", "countries.tsv"),
  "utf8",
)
  .split("\n")
  .filter((line) => line.trim() !== "" && !line.startsWith("#"))
  .map((line) => line.split("\t")[0] ?? "");

/**
 * The contract type IDs of each Country Pack (job requisitions spec §6.1), read from the packs'
 * committed sources: the API sends IDs and `en-US` labels; the bundles name them in each locale.
 */
const CONTRACT_TYPES: Record<string, string[]> = Object.fromEntries(
  ["us", "eu", "br", "generic"].map((pack) => {
    const source = readFileSync(
      join(FRONTEND_ROOT, "..", "crates", "ats-core", "src", "country_packs", pack, "mod.rs"),
      "utf8",
    );
    const table = /static CONTRACT_TYPES[^=]*=\s*\[([\s\S]*?)\n\];/.exec(source)?.[1] ?? "";
    return [pack, [...table.matchAll(/id: "([a-z_]+)"/g)].map(([, id]) => id ?? "")];
  }),
);

function flatten(value: unknown, prefix = ""): Map<string, string> {
  const entries = new Map<string, string>();
  if (typeof value === "string") {
    entries.set(prefix, value);
    return entries;
  }
  if (value && typeof value === "object") {
    for (const [key, child] of Object.entries(value)) {
      for (const [path, text] of flatten(child, prefix ? `${prefix}.${key}` : key)) {
        entries.set(path, text);
      }
    }
  }
  return entries;
}

const english = flatten(enUS);
const portuguese = flatten(ptBR);

describe("locale bundles", () => {
  it("have exactly the same key set (i18n rule 5)", () => {
    const missingInPortuguese = [...english.keys()].filter((key) => !portuguese.has(key));
    const extraInPortuguese = [...portuguese.keys()].filter((key) => !english.has(key));
    expect(missingInPortuguese).toEqual([]);
    expect(extraInPortuguese).toEqual([]);
  });

  it("translate every pt-BR value except the allowlisted ones (i18n rule 6)", () => {
    const untranslated = [...english]
      .filter(([key, text]) => portuguese.get(key) === text)
      .map(([key]) => key)
      .filter((key) => !IDENTICAL_TRANSLATION_ALLOWLIST.includes(key))
      .filter((key) => !IDENTICAL_TRANSLATION_PREFIXES.some((prefix) => key.startsWith(prefix)));
    expect(untranslated).toEqual([]);
  });

  it("name every country the API knows, and only those, in both bundles (spec §7.8)", () => {
    expect(COUNTRY_CODES).toHaveLength(249);
    for (const bundle of [english, portuguese]) {
      const named = [...bundle.keys()]
        .filter((key) => key.startsWith("common.countries."))
        .map((key) => key.slice("common.countries.".length));
      expect(named.toSorted()).toEqual(COUNTRY_CODES.toSorted());
    }
  });

  it("translate most country names (the identical-name exemption is not a blanket pass)", () => {
    const identical = COUNTRY_CODES.filter(
      (code) => english.get(`common.countries.${code}`) === portuguese.get(`common.countries.${code}`),
    );
    expect(identical.length).toBeLessThan(COUNTRY_CODES.length / 3);
    expect(portuguese.get("common.countries.BR")).not.toBe(english.get("common.countries.BR"));
    expect(portuguese.get("common.countries.US")).not.toBe(english.get("common.countries.US"));
  });

  it("keep the allowlist free of stale keys", () => {
    expect(IDENTICAL_TRANSLATION_ALLOWLIST.filter((key) => !english.has(key))).toEqual([]);
  });

  it("namespace every key by area (i18n rule 4)", () => {
    const outside = [...english.keys()].filter((key) => !NAMESPACES.includes(key.split(".")[0] ?? ""));
    expect(outside).toEqual([]);
  });

  it("count zero stage automations in the plural in both locales", () => {
    for (const locale of ["en-US", "pt-BR"] as const) {
      const { t } = createI18n(locale);
      const plural = t("pipeline.settings.automationCount_other", { count: 0 });
      expect(t("pipeline.settings.automationCount", { count: 0 })).toBe(plural);
    }
  });

  it("have no empty values", () => {
    const empty = [...english, ...portuguese].filter(([, text]) => text.trim() === "").map(([key]) => key);
    expect(empty).toEqual([]);
  });

  it("never translate brand names (i18n rule 9)", () => {
    expect(portuguese.get("common.appName")).toBe("Veytor");
    expect(english.get("common.appName")).toBe("Veytor");
  });

  it("list each locale by its own name in both bundles (i18n rule 3)", () => {
    // The pt-BR self-name comes from CLDR, so no Portuguese literal lives in this file.
    const language = new Intl.DisplayNames(["pt-BR"], { type: "language" }).of("pt") ?? "";
    const region = new Intl.DisplayNames(["pt-BR"], { type: "region" }).of("BR") ?? "";
    const portugueseSelfName = `${language.charAt(0).toLocaleUpperCase("pt-BR")}${language.slice(1)} (${region})`;
    expect(english.get("locale.en-US")).toBe("English (US)");
    expect(english.get("locale.pt-BR")).toBe(portugueseSelfName);
    expect(portuguese.get("locale.en-US")).toBe(english.get("locale.en-US"));
    expect(portuguese.get("locale.pt-BR")).toBe(english.get("locale.pt-BR"));
  });

  it("give every route shell an empty-state title and description (AC-R1)", () => {
    const missing = EMPTY_STATE_PREFIXES.flatMap((prefix) =>
      ["title", "description"].map((part) => `${prefix}.empty.${part}`).filter((key) => !english.has(key)),
    );
    expect(missing).toEqual([]);
  });

  it("name every contract type of every Country Pack, and only those, in both bundles (spec §6.1)", () => {
    expect(Object.values(CONTRACT_TYPES).every((ids) => ids.length >= 5)).toBe(true);
    const expected = Object.entries(CONTRACT_TYPES)
      .flatMap(([pack, ids]) => ids.map((id) => `jobs.contractTypes.${pack}.${id}`))
      .toSorted();
    for (const bundle of [english, portuguese]) {
      expect([...bundle.keys()].filter((key) => key.startsWith("jobs.contractTypes.")).toSorted()).toEqual(expected);
    }
  });

  it("keep the coming-soon copy free of dates and numbers (AC-R4)", () => {
    const keys = [...english.keys()].filter((key) => /^(?:pipeline|interviews)\.empty\./.test(key));
    expect(keys).toHaveLength(4);
    const withDigits = keys.flatMap((key) =>
      [english.get(key), portuguese.get(key)].filter((text) => /\d/.test(text ?? "")).map(() => key),
    );
    expect(withDigits).toEqual([]);
  });

  it("keep non-English text inside the locale bundles only (English-only rule)", () => {
    // Non-ASCII letters (accented Latin letters, for example) signal translated copy; punctuation is fine.
    const codeFiles = ["src", "tests", "e2e"]
      .flatMap((dir) => listFiles(`${FRONTEND_ROOT}/${dir}`))
      .filter((path) => /\.(?:ts|tsx)$/.test(path));
    const violations = codeFiles.flatMap((path) =>
      readSource(path)
        .split("\n")
        .flatMap((line, index) => (/[^\p{ASCII}\P{L}]/u.test(line) ? [`${path}:${index + 1}`] : [])),
    );
    expect(codeFiles.length).toBeGreaterThan(0);
    expect(violations).toEqual([]);
  });
});

describe("portal request page", () => {
  it("states before submit that an application must be confirmed", () => {
    const { description } = enUS.privacy.request;
    expect(description).toContain("An application you have not confirmed yet does not count.");
    // Portuguese text stays in the bundle: the translation has to carry every sentence.
    expect(ptBR.privacy.request.description.split(". ")).toHaveLength(description.split(". ").length);
  });
});
