import type { CareerBlock } from "./career-site";

export type CareerBlockType = CareerBlock["type"];

/** The sections a person may add by hand. Each type appears at most once; the hero and the roles board always stay. */
export const optionalBlockTypes = [
  "stats_strip",
  "culture_values",
  "benefits_grid",
  "team_testimonials",
  "faq_accordion",
  "cta_banner",
  "hiring_process",
  "problem_spaces",
  "work_model_highlight",
  "talent_pool_cta",
] as const satisfies CareerBlockType[];

/** Also true of a section that is not in the list above: what is in the document can be taken off. */
export const isRemovableBlock = (type: CareerBlockType) => type !== "hero" && type !== "open_roles_board";

/** A new section with the fewest items the document allows. Its text is empty: nothing is invented for the company. */
export function emptyBlock(type: (typeof optionalBlockTypes)[number]): CareerBlock {
  const stat = { value: "", label: "" };
  const feature = { title: "", description: "" };
  const question = { question: "", answer: "" };
  switch (type) {
    case "stats_strip":
      return { type, items: [stat, { ...stat }] };
    case "culture_values":
      return {
        type,
        title: "",
        items: [
          { ...feature, icon: "heart" },
          { ...feature, icon: "users" },
        ],
      };
    case "benefits_grid":
      return {
        type,
        title: "",
        items: [
          { ...feature, icon: "star" },
          { ...feature, icon: "wallet" },
        ],
      };
    case "team_testimonials":
      return { type, title: "", items: [{ quote: "", author_name: "", author_role: "" }] };
    case "faq_accordion":
      return { type, title: "", items: [question] };
    case "cta_banner":
      return { type, headline: "", button_label: "" };
    case "talent_pool_cta":
      return { type, headline: "", description: "", button_label: "" };
    case "hiring_process": {
      const step = { title: "", description: "", duration_hint: "" };
      return {
        type,
        title: "",
        subtitle: "",
        steps: [
          { ...step, step_number: 1 },
          { ...step, step_number: 2 },
        ],
      };
    }
    case "problem_spaces":
      return {
        type,
        title: "",
        items: [
          { ...feature, icon: "target" },
          { ...feature, icon: "lightbulb" },
        ],
      };
    case "work_model_highlight":
      return {
        type,
        title: "",
        model_summary: "",
        highlights: [
          { ...feature, icon: "house" },
          { ...feature, icon: "globe" },
        ],
      };
  }
}

/** The locale key, under `jobs.careerSite.fields`, that stands in for each required text. */
const fieldNames = {
  title: "title",
  headline: "headline",
  cta_label: "button",
  button_label: "button",
  value: "value",
  label: "label",
  description: "description",
  quote: "quote",
  author_name: "author",
  question: "question",
  answer: "answer",
  model_summary: "summary",
} as const;

export type CareerFieldName = (typeof fieldNames)[keyof typeof fieldNames];

const isRequiredText = (key: string): key is keyof typeof fieldNames => Object.hasOwn(fieldNames, key);

/** For the preview only: a required text that is still empty shows the name of its field, so the section is visible. */
export function withPlaceholders(blocks: CareerBlock[], fieldLabel: (field: CareerFieldName) => string): CareerBlock[] {
  const fill = (value: unknown, key: string): unknown => {
    if (Array.isArray(value)) return value.map((entry) => fill(entry, key));
    if (value !== null && typeof value === "object")
      return Object.fromEntries(Object.entries(value).map(([name, entry]) => [name, fill(entry, name)]));
    return value === "" && isRequiredText(key) ? fieldLabel(fieldNames[key]) : value;
  };
  return blocks.map((block) => fill(block, "") as CareerBlock);
}
