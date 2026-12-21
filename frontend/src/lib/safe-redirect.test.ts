import { describe, expect, it } from "vitest";

import { safeRedirectPath, ssoRedirectPath } from "./safe-redirect";

describe("safeRedirectPath", () => {
  it("keeps a same-origin path with its query and fragment", () => {
    expect(safeRedirectPath("/")).toBe("/");
    expect(safeRedirectPath("/jobs")).toBe("/jobs");
    expect(safeRedirectPath("/settings/team?tab=members#invite")).toBe("/settings/team?tab=members#invite");
    expect(safeRedirectPath("/candidates/../jobs")).toBe("/jobs");
  });

  it("ignores other origins and every way of spelling one", () => {
    for (const value of [
      "https://evil.example/jobs",
      "//evil.example/jobs",
      "/\\evil.example/jobs",
      "\\\\evil.example",
      "/\t/evil.example",
      "/\n/evil.example",
      "javascript:alert(1)",
      "data:text/html,hi",
      "jobs",
      "",
      " /jobs",
    ]) {
      expect(safeRedirectPath(value), JSON.stringify(value)).toBeUndefined();
    }
  });

  it("ignores a path that normalises to a protocol-relative URL", () => {
    for (const value of [
      "/.//evil.com",
      "/a/..//evil.com",
      "/%2e//evil.com",
      "/%2e%2e//evil.com",
      "/./\\evil.com",
      "/a/..\\/evil.com",
    ]) {
      expect(safeRedirectPath(value), JSON.stringify(value)).toBeUndefined();
    }
  });

  it("ignores a value that is not a string", () => {
    for (const value of [undefined, null, 42, ["/jobs"], { to: "/jobs" }]) {
      expect(safeRedirectPath(value)).toBeUndefined();
    }
  });
});

it("only forwards redirects accepted by SSO start", () => {
  expect(ssoRedirectPath("/jobs?view=open#new")).toBe("/jobs?view=open#new");
  for (const path of [
    "/jobs?q=a\\b",
    "/jobs#part\\two",
    "/%2fhost",
    "/a%5Cb",
    "/?q=%2F",
    "//host",
    `/${"a".repeat(2048)}`,
  ]) {
    expect(ssoRedirectPath(path)).toBeUndefined();
  }
});
