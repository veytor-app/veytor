/**
 * Generates the job editor's subdivision names from Unicode CLDR.
 *
 * `pnpm --dir frontend generate:subdivision-names` reads CLDR's subdivision names at the pinned
 * release and writes one file per UI locale and country, with the names of the codes that the Country
 * Packs' `subdivisions.tsv` files list, and no other. A code CLDR names only in English carries that
 * name in every locale's file, so a page loads one language; a code it does not name is left out. The
 * superscript digits CLDR appends to tell entries with the same name apart are removed. CLDR's XML is
 * read rather than its JSON packages, which omit the names marked provisional, and with them almost
 * every Portuguese one.
 */

import { mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";

const CLDR_TAG = "release-49-1";
const CLDR_VERSION = "49.1";
const SOURCE = `https://github.com/unicode-org/cldr/tree/${CLDR_TAG}/common/subdivisions`;
const LANGUAGES = { "en-US": "en", "pt-BR": "pt" } as const;
const PACKS = ["br", "eu", "us"];

const SUPERSCRIPT_MARKER = /\s*[¹²³⁰⁴-⁹]+$/;

const FRONTEND_ROOT = join(import.meta.dirname, "..");
const PACKS_ROOT = join(FRONTEND_ROOT, "..", "crates", "ats-core", "src", "country_packs");

const ENTITIES: Record<string, string> = { "&amp;": "&", "&lt;": "<", "&gt;": ">", "&quot;": '"', "&apos;": "'" };

async function listedCodes(): Promise<string[]> {
  const tables = await Promise.all(PACKS.map((pack) => readFile(join(PACKS_ROOT, pack, "subdivisions.tsv"), "utf8")));
  return tables
    .join("\n")
    .split("\n")
    .map((line) => line.trim().split("\t")[0] ?? "")
    .filter((code) => code !== "" && !code.startsWith("#"))
    .toSorted();
}

/** CLDR's names by its own key (`usca` for `US-CA`), without the alternative forms. */
async function cldrNames(language: string): Promise<Map<string, string>> {
  const url = `https://raw.githubusercontent.com/unicode-org/cldr/${CLDR_TAG}/common/subdivisions/${language}.xml`;
  const response = await fetch(url);
  if (!response.ok) {
    throw new Error(`${url}: HTTP ${response.status}`);
  }
  const names = new Map<string, string>();
  for (const [, key = "", attributes = "", name = ""] of (await response.text()).matchAll(
    /<subdivision type="(\w+)"([^>]*)>([^<]*)</g,
  )) {
    if (!attributes.includes("alt=")) {
      const text = name.replace(/&(?:amp|lt|gt|quot|apos);/g, (entity) => ENTITIES[entity] ?? entity);
      // The job editor tells equal names apart by their code instead.
      names.set(key, text.replace(SUPERSCRIPT_MARKER, ""));
    }
  }
  return names;
}

const codes = await listedCodes();
const countries = [...new Set(codes.map((code) => code.slice(0, 2)))];
const english = await cldrNames(LANGUAGES["en-US"]);
for (const [locale, language] of Object.entries(LANGUAGES)) {
  const names = language === LANGUAGES["en-US"] ? english : await cldrNames(language);
  const directory = join(FRONTEND_ROOT, "src", "locales", "subdivision-names", locale);
  await rm(directory, { recursive: true, force: true });
  await mkdir(directory, { recursive: true });
  let translated = 0;
  let written = 0;
  for (const country of countries) {
    const listed = codes.flatMap((code) => {
      if (!code.startsWith(`${country}-`)) {
        return [];
      }
      const key = code.replace("-", "").toLowerCase();
      translated += names.has(key) ? 1 : 0;
      const name = names.get(key) ?? english.get(key);
      return name === undefined ? [] : [[code, name] as const];
    });
    written += listed.length;
    const file = {
      source: SOURCE,
      version: `Unicode CLDR ${CLDR_VERSION}`,
      license: "Unicode-3.0 (https://www.unicode.org/license.txt)",
      copyright: "Copyright © 1991-2026 Unicode, Inc.",
      names: Object.fromEntries(listed),
    };
    await writeFile(join(directory, `${country}.json`), `${JSON.stringify(file, null, 2)}\n`);
  }
  console.log(`${locale}: ${translated} of ${codes.length} codes named in ${language}, ${written} written`);
}
