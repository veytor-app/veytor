import { describe, expect, it } from "vitest";

import type { CareerBlock } from "./career-site";
import { unchangedSections } from "./career-template-texts";

const hero: CareerBlock = { type: "hero", headline: "Care", subheadline: "Describe the company.", cta_label: "Roles" };
const benefits: CareerBlock = {
  type: "benefits_grid",
  title: "Benefits",
  items: [
    { title: "Wellbeing", description: "Describe the support.", icon: "heart" },
    { title: "Shifts", description: "Say how shifts work.", icon: "star" },
  ],
};
const hiring: CareerBlock = {
  type: "hiring_process",
  title: "How we hire",
  subtitle: "Say what to expect.",
  steps: [{ step_number: 1, title: "Apply", description: "Say what to send.", duration_hint: "Give the time." }],
};
const faq: CareerBlock = {
  type: "faq_accordion",
  title: "Questions",
  items: [{ question: "How?", answer: "Answer." }],
};
const pool: CareerBlock = {
  type: "talent_pool_cta",
  headline: "No role?",
  description: "Leave it.",
  button_label: "Join",
};
const banner: CareerBlock = { type: "cta_banner", headline: "Join us", button_label: "See roles" };
const catalogue = [hero, benefits, hiring, faq, pool, banner];

const edited: CareerBlock[] = [
  { ...hero, subheadline: "We run two clinics." },
  { ...benefits, items: benefits.items.map((item) => ({ ...item, description: "Ours." })) },
  {
    ...hiring,
    subtitle: "Two weeks.",
    steps: [{ step_number: 1, title: "Apply", description: "A resume.", duration_hint: "" }],
  },
  { ...faq, items: [{ question: "How?", answer: "Online." }] },
  pool,
  banner,
];

describe("unchangedSections", () => {
  it("names every section of an untouched base that has a text to replace", () => {
    expect(unchangedSections(catalogue, catalogue)).toEqual([
      "hero",
      "benefits_grid",
      "hiring_process",
      "faq_accordion",
    ]);
  });

  it("accepts finished copy that is kept: titles, headlines, questions, buttons and the talent pool text", () => {
    expect(unchangedSections(edited, catalogue)).toEqual([]);
  });

  it("names only the section of one remaining text, wherever its item and section moved", () => {
    const moved: CareerBlock = {
      ...benefits,
      items: [benefits.items[1]!, { ...benefits.items[0]!, description: "x" }],
    };
    expect(unchangedSections([moved, ...edited.filter((block) => block.type !== "benefits_grid")], catalogue)).toEqual([
      "benefits_grid",
    ]);
  });

  it.each(["answer", "duration_hint", "subtitle"])("counts an unchanged %s", (field) => {
    const block: CareerBlock =
      field === "answer"
        ? faq
        : {
            ...hiring,
            subtitle: field === "subtitle" ? hiring.subtitle : "Ours.",
            steps: [
              {
                ...hiring.steps[0]!,
                description: "Ours.",
                duration_hint: field === "duration_hint" ? "Give the time." : "",
              },
            ],
          };
    expect(unchangedSections([block], catalogue)).toEqual([block.type]);
  });

  it("compares a text only with the same section type and field", () => {
    expect(unchangedSections([{ ...hero, subheadline: "Describe the support." }], catalogue)).toEqual([]);
  });
});
