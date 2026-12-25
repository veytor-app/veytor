import { describe, expect, it } from "vitest";

import { changedMembers } from "./changed-members";

type Body = { a?: string; b?: string | null; list?: string[] };

describe("changedMembers", () => {
  const before: Body = { a: "1", b: null, list: ["x"] };

  it("keeps only what differs, and nothing for an equal body", () => {
    expect(changedMembers(before, { a: "1", b: null, list: ["x"] })).toEqual({});
    expect(changedMembers(before, { a: "1", b: "2", list: ["x"] })).toEqual({ b: "2" });
    expect(changedMembers(before, { a: "1", b: null, list: [] })).toEqual({ list: [] });
  });

  it("sends a group when one of its triggers differs, and not otherwise", () => {
    const groups = [{ when: ["a"], send: ["a", "b"] }] as const;
    expect(changedMembers(before, { ...before, a: "2" }, groups)).toEqual({ a: "2", b: null });
    expect(changedMembers(before, { ...before, b: "3" }, groups)).toEqual({ b: "3" });
  });

  it("sends a member again when an earlier save may have stored it", () => {
    expect(changedMembers(before, before, [], new Set<keyof Body>(["a"]))).toEqual({ a: "1" });
  });
});
