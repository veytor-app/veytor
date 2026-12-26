import { describe, expect, it } from "vitest";

import { leftProposals, nextReadDelay } from "../src/lib/gate-proposals";

const rows = (...ids: string[]) => ids.map((id) => ({ id }));

describe("when the waiting proposals are read again", () => {
  it("waits for the next expiry", () => {
    expect(nextReadDelay([5_000, 9_000], 1_000, 0)).toBe(4_000);
    expect(nextReadDelay([], 1_000, 0)).toBeUndefined();
  });

  it("reads a proposal that looks expired again, less often each time and at most once a minute", () => {
    expect([0, 1, 2, 10].map((reads) => nextReadDelay([500], 1_000, reads))).toEqual([1_000, 2_000, 4_000, 60_000]);
  });
});

describe("the proposals that left the list", () => {
  it("names each shown proposal that the list no longer holds", () => {
    expect(leftProposals(rows("a", "b"), rows("b"), false)).toEqual(rows("a"));
    expect(leftProposals(rows("a", "b"), rows("a"), true)).toEqual(rows("b"));
  });

  it("does not count a proposal that a newer one moved to a page that is not loaded", () => {
    expect(leftProposals(rows("a", "b"), rows("new", "a"), true)).toEqual([]);
  });

  it("counts the last shown proposal that left when an older one moved in from the next page", () => {
    expect(leftProposals(rows("a", "b"), rows("a", "older"), true)).toEqual(rows("b"));
  });
});
