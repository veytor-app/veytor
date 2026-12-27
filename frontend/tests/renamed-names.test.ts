import { describe, expect, test } from "vitest";

import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "../..");

/**
 * The only forms of the old product name that product code may hold (ADR 0019). A new use of the
 * name fails this test: use `veytor` instead.
 */
const ALLOWED: RegExp[] = [
  // Problem Details types, which clients branch on.
  /urn:talvoro:problem[:a-z0-9*<>{}-]*/g,
  // Database roles, settings, functions, indexes and test databases.
  /\btalvoro_(?!(?:session|portal(?:_org)?|confirmation|sso)\b)[a-z0-9_*{}]*/g,
  /\btalvoro\.(?:organization_id|system_access)\b/g,
  // Versioned hash, HMAC and key-derivation domains.
  /\btalvoro[.:/-](?:ai-audit|ai-audit-verify|ai-inputs|criteria-digest|embedding-config|fit-criteria|fit-inputs|login-throttle|mcp|mcp-calls|messaging-webhook-secret|offer-link|password-reset|portal-link|rediscovery-query|rescore-evidence|screening-address|screening-key-check|screening-message-id|screening-page|identity|secret|file-download)\b[a-z0-9_.:-]*/g,
  // Persisted content identifiers.
  /\btalvoro(?:-disc-v1|\.candidate-export)\b/g,
  // Environment variable fallbacks.
  /\bTALVORO_[A-Z0-9_*]*/g,
  // A unit test of the environment fallback, inside its source file.
  /\ba_legacy_talvoro_variable\w*/g,
  // The names of 1.0.0, still accepted until 2.0.
  /__Host-talvoro_(?:session|portal|confirmation|sso)\b/g,
  /\b(?:x-talvoro-background|talvoro-portal-session-reference|X-Talvoro-Idempotency-Key)\b/g,
  /"talvoro_portal_org"/g,
  /\/\^veytor\\\.\/, "talvoro\."/g,
];

/** Test code names old values on purpose. */
const SKIPPED = /(?:^|\/)(?:node_modules|dist|tests|testing)(?:\/|$)|\.test\.tsx?$|_tests?\.rs$|\/tests\.rs$/;

function sources(directory: string): string[] {
  return readdirSync(directory).flatMap((name) => {
    const path = join(directory, name);
    if (SKIPPED.test(relative(root, path))) return [];
    if (statSync(path).isDirectory()) return sources(path);
    return /\.(?:rs|sql|ts|tsx|css|json)$/.test(name) ? [path] : [];
  });
}

describe("the old product name", () => {
  test("appears in product code only in the forms ADR 0019 keeps", () => {
    const crates = readdirSync(join(root, "crates")).map((name) => join(root, "crates", name, "src"));
    const files = [...crates, join(root, "frontend/src"), join(root, "openapi")].flatMap(sources);
    expect(files.length).toBeGreaterThan(300);

    const found = files.flatMap((file) =>
      readFileSync(file, "utf8")
        .split("\n")
        .flatMap((line, index) => {
          const rest = ALLOWED.reduce((text, allowed) => text.replace(allowed, ""), line);
          return /talvoro/i.test(rest) ? [`${relative(root, file)}:${index + 1}: ${line.trim()}`] : [];
        }),
    );
    expect(found).toEqual([]);
  });
});
