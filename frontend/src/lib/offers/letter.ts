/** The editor's live preview of the letter (spec §7.5). The server renders the text that is signed. */
export const PLACEHOLDERS = [
  "candidate_name",
  "job_title",
  "organization_name",
  "business_unit_name",
  "start_date",
  "contract_type",
  "work_location",
  "base_salary",
  "sign_on_bonus",
  "variable_pay_target",
  "additional_terms",
] as const;
export type Placeholder = (typeof PLACEHOLDERS)[number];

/** Fills the placeholders that have a value, keeps the others as typed, and unescapes braces. */
export function previewLetter(body: string, values: Partial<Record<Placeholder, string>>): string {
  return body.replace(/\{\{|\}\}|\{([a-z_]+)\}/g, (match, name: string | undefined) => {
    if (match === "{{") return "{";
    if (match === "}}") return "}";
    return values[name as Placeholder] || match;
  });
}

const TERMS = ["base_salary", "start_date", "sign_on_bonus", "variable_pay_target", "additional_terms"] as const;
export type Term = (typeof TERMS)[number];

/**
 * The terms a submit finds missing from the letter: the server answers one problem for each and
 * does not say which. It always asks for the base salary and start date, and for each other term set.
 */
export function missingTerms(offer: {
  letter_body: string | null;
  sign_on_bonus_cents: number | null;
  variable_pay_target_cents: number | null;
  additional_terms: string | null;
}): Term[] {
  const shown = new Set(
    Array.from((offer.letter_body ?? "").matchAll(/\{\{|\}\}|\{([a-z_]+)\}/g), (match) => match[1]),
  );
  const set: Record<Term, boolean> = {
    base_salary: true,
    start_date: true,
    sign_on_bonus: offer.sign_on_bonus_cents !== null,
    variable_pay_target: offer.variable_pay_target_cents !== null,
    additional_terms: Boolean(offer.additional_terms),
  };
  return TERMS.filter((term) => set[term] && !shown.has(term));
}

export type LetterBlock = { kind: "paragraph"; text: string } | { kind: "list"; items: string[] };

/** Blank lines separate paragraphs; lines that start with `- ` are list items. Never HTML. */
export function letterBlocks(text: string): LetterBlock[] {
  const blocks: LetterBlock[] = [];
  let open: LetterBlock | undefined;
  for (const line of text.replace(/\r\n?/g, "\n").split("\n")) {
    if (line.trim() === "") {
      open = undefined;
    } else if (line.startsWith("- ")) {
      if (open?.kind !== "list") {
        open = { kind: "list", items: [] };
        blocks.push(open);
      }
      open.items.push(line.slice(2));
    } else if (open?.kind === "paragraph") {
      open.text += `\n${line}`;
    } else {
      open = { kind: "paragraph", text: line };
      blocks.push(open);
    }
  }
  return blocks;
}
