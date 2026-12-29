import type { CareerBlockType } from "./career-blocks";
import type { CareerBlock } from "./career-site";

/** Catalogue texts in these fields are finished copy, which a site may keep. Every other field counts. */
const finishedFields = new Set(["title", "headline", "question", "button_label", "cta_label"]);
const finishedSectionFields = new Set(["talent_pool_cta.description"]);
/** Members of a section that are not texts a person writes. */
const notTexts = new Set(["type", "id", "icon", "filters"]);

/** Every text of a section that counts, keyed by section type and field. The position of an item does not matter. */
function templateTexts(block: CareerBlock): string[] {
  const found: string[] = [];
  const visit = (value: unknown, field: string) => {
    if (Array.isArray(value)) for (const entry of value) visit(entry, field);
    else if (value !== null && typeof value === "object") {
      for (const [name, entry] of Object.entries(value)) {
        if (notTexts.has(name) || finishedFields.has(name)) continue;
        visit(entry, `${field}.${name}`);
      }
    } else if (typeof value === "string" && value.trim() && !finishedSectionFields.has(field))
      found.push(JSON.stringify([field, value.trim()]));
  };
  visit(block, block.type);
  return found;
}

/** The sections that still carry a text of the inspiration catalogue, in the document's order. */
export function unchangedSections(blocks: CareerBlock[], catalogue: CareerBlock[]): CareerBlockType[] {
  const known = new Set(catalogue.flatMap(templateTexts));
  const unchanged = blocks.filter((block) => templateTexts(block).some((text) => known.has(text)));
  return [...new Set(unchanged.map((block) => block.type))];
}
