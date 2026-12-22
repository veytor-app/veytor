import { describe, expect, it } from "vitest";

import { readLinkToken, readRecoveryHandle } from "./link-token";

describe("readLinkToken (spec §4, links with tokens)", () => {
  it("reads the token of the fragment", () => {
    expect(readLinkToken("#token=abc_DEF-123")).toBe("abc_DEF-123");
    expect(readLinkToken("token=abc")).toBe("abc");
    expect(readLinkToken("#other=1&token=abc")).toBe("abc");
  });

  it("finds no token in an empty, blank, or unrelated fragment", () => {
    expect(readLinkToken("")).toBeNull();
    expect(readLinkToken("#")).toBeNull();
    expect(readLinkToken("#token=")).toBeNull();
    expect(readLinkToken("#token=%20%20")).toBeNull();
    expect(readLinkToken("#abc")).toBeNull();
  });
});

it("accepts only the bare recovery fragment", () => {
  expect(readRecoveryHandle("#abc_DEF-123")).toBe("abc_DEF-123");
  for (const hash of ["", "#", "?handle=abc", "#token=abc", "#abc&extra", "abc"]) {
    expect(readRecoveryHandle(hash)).toBeNull();
  }
});
