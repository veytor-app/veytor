import { describe, expect, it } from "vitest";

import { emptyBlock, isRemovableBlock, optionalBlockTypes, withPlaceholders } from "../src/lib/career-blocks";

describe("career blocks", () => {
  it("never removes the hero or the roles board", () => {
    expect(isRemovableBlock("hero")).toBe(false);
    expect(isRemovableBlock("open_roles_board")).toBe(false);
  });

  it("offers the talent pool, with three empty texts, and removes it", () => {
    expect(isRemovableBlock("talent_pool_cta")).toBe(true);
    expect(optionalBlockTypes).toContain("talent_pool_cta");
    expect(emptyBlock("talent_pool_cta")).toEqual({
      type: "talent_pool_cta",
      headline: "",
      description: "",
      button_label: "",
    });
  });

  it("numbers the steps of a new hiring process from 1", () => {
    expect(emptyBlock("hiring_process")).toMatchObject({ steps: [{ step_number: 1 }, { step_number: 2 }] });
  });

  it("shows the field name in the preview for an empty text, without changing the document", () => {
    const block = emptyBlock("team_testimonials");
    const [shown] = withPlaceholders([block], (field) => `<${field}>`);
    expect(shown).toEqual({
      type: "team_testimonials",
      title: "<title>",
      items: [{ quote: "<quote>", author_name: "<author>", author_role: "" }],
    });
    expect(block).toEqual(emptyBlock("team_testimonials"));
  });
});
