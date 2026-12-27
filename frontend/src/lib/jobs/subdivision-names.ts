/**
 * The names of ISO 3166-2 subdivisions, from Unicode CLDR (`scripts/generate-subdivision-names.ts`).
 * Each locale and country has its own file and chunk, loaded only where a job of that country is
 * shown or edited, the public career pages included.
 */
import { useQueries } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

type Names = Readonly<Record<string, string>>;

const FILES = import.meta.glob<Names>("../../locales/subdivision-names/*/*.json", { import: "names" });

/** A country's names in `locale`, or in English for a locale without files. Empty if they cannot be read. */
export async function loadSubdivisionNames(country: string, locale: string): Promise<Names> {
  const file = (language: string) => FILES[`../../locales/subdivision-names/${language}/${country}.json`];
  try {
    return (await (file(locale) ?? file("en-US"))?.()) ?? {};
  } catch {
    // The caller shows codes. Not a query error: retrying one on every mount would never settle.
    return {};
  }
}

export interface SubdivisionNames {
  /**
   * Names are still being read. A job is never held back for them: it shows the code until the name
   * arrives. Only the editor's subdivision picker waits.
   */
  pending: boolean;
  /** The name of `code`, or the code. */
  nameOf: (code: string) => string;
  /** The name to show by itself: with the code when the country has another subdivision of that name. */
  labelOf: (code: string) => string;
}

export function subdivisionNames(names: Names, pending = false): SubdivisionNames {
  const nameOf = (code: string) => names[code] ?? code;
  return {
    pending,
    nameOf,
    labelOf: (code) => {
      const name = names[code];
      if (name === undefined) return code;
      const shared = Object.entries(names).some(([other, value]) => other !== code && value === name);
      return shared ? `${name} (${code})` : name;
    },
  };
}

/** The countries of the locations that state a subdivision: the only names a page has to read. */
export function countriesWithSubdivision(
  locations: readonly { country_code: string; subdivision_code?: string | null }[],
): string[] {
  return locations.filter((location) => location.subdivision_code).map((location) => location.country_code);
}

/** The names of the subdivisions of `countries`, in `locale` or else the UI language. */
export function useSubdivisionNames(countries: readonly string[], locale?: string): SubdivisionNames {
  const { i18n } = useTranslation();
  const language = locale ?? i18n.language;
  return useQueries({
    queries: [...new Set(countries)].toSorted().map((country) => ({
      queryKey: ["subdivision-names", language, country],
      queryFn: () => loadSubdivisionNames(country, language),
      staleTime: Number.POSITIVE_INFINITY,
      gcTime: Number.POSITIVE_INFINITY,
      // The files are part of the app, not the API: being offline must not pause the read.
      networkMode: "always" as const,
    })),
    combine: (results) =>
      subdivisionNames(
        Object.assign({}, ...results.map((result) => result.data)),
        results.some((result) => result.isPending),
      ),
  });
}

export interface SubdivisionOption {
  code: string;
  name: string;
  /** Another subdivision in the list has the same name, so the code has to tell them apart. */
  ambiguous: boolean;
}

/** The subdivisions of one country, sorted by name in the language of `locale`. */
export function subdivisionOptions(
  codes: readonly string[],
  locale: string,
  nameOf: (code: string) => string,
): SubdivisionOption[] {
  const named = codes.map((code) => ({ code, name: nameOf(code) }));
  const uses = new Map<string, number>();
  for (const { name } of named) {
    uses.set(name, (uses.get(name) ?? 0) + 1);
  }
  const collator = new Intl.Collator(locale);
  return named
    .map((option) => ({ ...option, ambiguous: (uses.get(option.name) ?? 0) > 1 }))
    .toSorted((a, b) => collator.compare(a.name, b.name) || a.code.localeCompare(b.code));
}
