import { describe, expect, it } from "vitest";

import { activeSearch, hasRequestFilters, requestFilters, searchable } from "./filters";

describe("searchable", () => {
  it("needs a run of 3 letters or digits once accents are folded", () => {
    expect(searchable("jos")).toBe(true);
    expect(searchable("Jos\u00e9")).toBe(true);
    expect(searchable("a1b")).toBe(true);
    expect(searchable("ab")).toBe(false);
    expect(searchable("@@@")).toBe(false);
    expect(searchable("-.-")).toBe(false);
    expect(searchable("\u00e9\u00e9")).toBe(false);
    expect(searchable("a b c")).toBe(false);
  });
});

describe("requestFilters", () => {
  const now = Date.parse("2026-03-10T12:00:30Z");

  it("sends no search under 3 characters", () => {
    expect(activeSearch({ q: "ab" })).toBeUndefined();
    expect(requestFilters({ q: "ab" }, now)).toEqual({});
    expect(hasRequestFilters(requestFilters({ q: "  jose " }, now))).toBe(true);
    expect(requestFilters({ q: "  jose " }, now)).toEqual({ q: "jose" });
  });

  it("turns a time preset into a timestamp rounded to the minute", () => {
    expect(requestFilters({ entered: "over-14d" }, now)).toEqual({ entered_before: "2026-02-24T12:00:00.000Z" });
    expect(requestFilters({ entered: "under-7d" }, now)).toEqual({ entered_after: "2026-03-03T12:00:00.000Z" });
  });

  it("passes the scorecard status", () => {
    expect(requestFilters({ scorecards: "pending" }, now)).toEqual({ scorecards: "pending" });
  });
});
