/**
 * The names of the ISO 3166-2 subdivisions the job editor offers, from Unicode CLDR
 * (`scripts/generate-subdivision-names.ts`). Only the job editor imports this module, so the names
 * stay out of the public career pages; they show the code.
 */
import en from "@/locales/subdivision-names/en-US.json";
import pt from "@/locales/subdivision-names/pt-BR.json";

type Names = Readonly<Record<string, string>>;

const ENGLISH: Names = en.names;
const NAMES_BY_LOCALE: Readonly<Record<string, Names>> = { "en-US": ENGLISH, "pt-BR": pt.names };

export interface SubdivisionOption {
  code: string;
  name: string;
  /** Another subdivision in the list has the same name, so the code has to tell them apart. */
  ambiguous: boolean;
}

/** The name of `code` in `locale`; without one, its English name; without that, the code. */
export function subdivisionName(code: string, locale: string): string {
  return NAMES_BY_LOCALE[locale]?.[code] ?? ENGLISH[code] ?? code;
}

/** The subdivisions of one country, sorted by name in the language of `locale`. */
export function subdivisionOptions(
  codes: readonly string[],
  locale: string,
  nameOf: (code: string, locale: string) => string = subdivisionName,
): SubdivisionOption[] {
  const named = codes.map((code) => ({ code, name: nameOf(code, locale) }));
  const uses = new Map<string, number>();
  for (const { name } of named) {
    uses.set(name, (uses.get(name) ?? 0) + 1);
  }
  const collator = new Intl.Collator(locale);
  return named
    .map((option) => ({ ...option, ambiguous: (uses.get(option.name) ?? 0) > 1 }))
    .toSorted((a, b) => collator.compare(a.name, b.name) || a.code.localeCompare(b.code));
}
