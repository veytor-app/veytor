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
