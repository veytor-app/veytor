import { describe, expect, it } from "vitest";

import { excerpt, headEntries, jobPageHead, namedPageHead } from "./page-head";

describe("excerpt", () => {
  it("keeps a short text, as one line without list markers", () => {
    expect(excerpt("  Care for people.\r\n\r\n- Days\n- Nights ")).toBe("Care for people. Days Nights");
  });

  it("cuts a long text at the last word that fits in 160 characters", () => {
    expect(excerpt(`${"a".repeat(150)} bbbbbbbbbbbb cc`)).toBe("a".repeat(150));
  });

  it("keeps a word that ends exactly at the limit", () => {
    expect(excerpt(`${"a".repeat(155)} bbbb cc`)).toBe(`${"a".repeat(155)} bbbb`);
  });

  it("counts characters, not UTF-16 units, and cuts a single long word", () => {
    expect(excerpt("😀".repeat(200))).toBe("😀".repeat(160));
  });
});

describe("page heads", () => {
  it("titles a job page with the job and its unit", () => {
    expect(jobPageHead({ title: "Nurse", unit: "Acme Health", description: "Care." })).toEqual({
      title: "Nurse - Acme Health",
      description: "Care.",
    });
  });

  it("titles a site or organization page with its name and leaves an empty description out", () => {
    expect(namedPageHead("Acme Health")).toEqual({ title: "Acme Health", description: undefined });
  });

  it("adds no entry for an unknown page", () => {
    expect(headEntries(undefined)).toEqual({});
  });
});
