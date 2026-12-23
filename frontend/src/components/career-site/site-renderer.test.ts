import { describe, expect, it } from "vitest";

import { careerIcons } from "./site-renderer";
import { readFileSync } from "node:fs";

describe("career site icons", () => {
  it("bundles every icon accepted by the server's closed document schema", () => {
    const rust = readFileSync(
      new URL("../../../../crates/ats-core/src/career_site/document.rs", import.meta.url),
      "utf8",
    );
    const variants = /pub enum CareerSiteIcon \{([^}]+)\}/.exec(rust)?.[1];
    expect(variants).toBeDefined();
    const names = variants
      ?.trim()
      .split(/,\s*/)
      .filter(Boolean)
      .map((name) => name.replace(/[A-Z]/g, (letter, index) => `${index ? "_" : ""}${letter.toLowerCase()}`));
    expect(Object.keys(careerIcons).sort()).toEqual(names?.sort());
  });
});
