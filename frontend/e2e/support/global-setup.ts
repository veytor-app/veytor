/**
 * Creates the E2E organizations the way an operator does (spec §7.10): the API's `bootstrap`
 * command, with the owner's password on standard input. `--if-absent` makes a re-run against the
 * same test database a no-op. `migrate` runs first, so this does not depend on the API server
 * having started yet.
 */

import type { FullConfig } from "@playwright/test";

import { accountFor, enterpriseAccountFor, llmCredentialsAccountFor, otherAccountFor, ssoAccountFor } from "./accounts";
import { enterpriseAppOrigin, identityProviderOrigin } from "./editions";
import { startIdentityProvider } from "./oidc-provider";
import { spawnSync } from "node:child_process";
import { join } from "node:path";

const REPO_ROOT = join(import.meta.dirname, "..", "..", "..");

/** Runs the Community Edition API's command line, built from this checkout, as the E2E API server is. */
function apiCommand(args: readonly string[], input = ""): void {
  const result = spawnSync(
    "cargo",
    ["run", "--locked", "--quiet", "-p", "ats-api", "--no-default-features", "--", ...args],
    { cwd: REPO_ROOT, input, encoding: "utf8", stdio: ["pipe", "pipe", "pipe"] },
  );
  if (result.status !== 0) {
    throw new Error(`ats-api ${args[0]} failed (exit ${result.status}): ${result.stderr || result.error?.message}`);
  }
}

export default async function globalSetup(config: FullConfig): Promise<() => Promise<void>> {
  apiCommand(["migrate"]);
  // The provider settings scenarios change the organization's provider. Give them their own
  // organization so the Job Architect can use the fake provider while those scenarios run.
  const accounts = config.projects.flatMap((project) => [
    accountFor(project.name),
    otherAccountFor(project.name),
    enterpriseAccountFor(project.name),
    llmCredentialsAccountFor(project.name),
    ssoAccountFor(project.name),
  ]);
  for (const account of accounts) {
    apiCommand(
      [
        "bootstrap",
        "--org-slug",
        account.organizationSlug,
        "--org-name",
        account.organizationName,
        "--country",
        "BR",
        "--owner-email",
        account.email,
        "--owner-name",
        account.displayName,
        "--if-absent",
      ],
      account.password,
    );
  }
  // The SSO scenarios' identity provider: in this process, on a loopback port, until the run ends.
  const provider = await startIdentityProvider({
    origin: identityProviderOrigin(),
    redirectUri: `${enterpriseAppOrigin()}/v1/auth/sso/callback`,
  });
  return () => provider.stop();
}
