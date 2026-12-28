import { describe, expect, it } from "vitest";

import { emptyBlock, isRemovableBlock, optionalBlockTypes, withPlaceholders } from "../src/lib/career-blocks";

describe("career blocks", () => {
  it("never removes the hero or the roles board, and does not offer the talent pool", () => {
    expect(isRemovableBlock("hero")).toBe(false);
    expect(isRemovableBlock("open_roles_board")).toBe(false);
    expect(optionalBlockTypes).not.toContain("talent_pool_cta");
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
