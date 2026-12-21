/**
 * Creates the E2E organizations the way an operator does (spec §7.10): the API's `bootstrap`
 * command, with the owner's password on standard input. Both servers have migrated their own databases.
 */

import type { FullConfig } from "@playwright/test";

import { accountFor, enterpriseAccountFor, llmCredentialsAccountFor, otherAccountFor, ssoAccountFor } from "./accounts";
import { enterpriseAppOrigin, identityProviderOrigin } from "./editions";
import { startIdentityProvider } from "./oidc-provider";
import { databaseFor, type Edition, phoneDirectory, phoneEdition } from "./phone-launch";
import { checkProductionPhone } from "./production-phone";
import { spawnSync } from "node:child_process";
import { readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const REPO_ROOT = join(import.meta.dirname, "..", "..", "..");

/** Runs the Community Edition API's command line, built from this checkout, as the E2E API server is. */
function apiCommand(edition: Edition, args: readonly string[], input: string): string {
  const result = spawnSync(
    "cargo",
    ["run", "--locked", "--quiet", "-p", "ats-api", "--no-default-features", "--", ...args],
    {
      cwd: REPO_ROOT,
      env: { ...process.env, DATABASE_URL: databaseFor(edition) },
      input,
      encoding: "utf8",
      stdio: ["pipe", "pipe", "pipe"],
    },
  );
  if (result.status !== 0) {
    throw new Error(`ats-api bootstrap failed (exit ${result.status})`);
  }
  const id = /^organization_id=([a-f0-9-]{36})$/m.exec(result.stdout)?.[1];
  if (!id) throw new Error("Expected a newly bootstrapped E2E organization");
  return id;
}

export default async function globalSetup(config: FullConfig): Promise<() => Promise<void>> {
  for (const edition of ["ce", "ee"] as const) {
    const files = readdirSync(phoneDirectory(edition));
    if (!files.includes("drain.sock") || files.some((file) => file.endsWith(".json"))) {
      throw new Error("Expected a fresh phone inspector with a drain socket");
    }
  }
  // Existing database fixtures seed the Community API.
  process.env.DATABASE_URL = databaseFor("ce");
  for (const { name } of config.projects) {
    const phone = phoneEdition(name);
    const accounts = phone
      ? ([
          [phone, accountFor(name)],
          [phone, otherAccountFor(name)],
          [phone, accountFor(`check-${name}`)],
          [phone, accountFor(`ceiling-${name}`)],
        ] as const)
      : ([
          ["ce", accountFor(name)],
          ["ce", otherAccountFor(name)],
          ["ce", llmCredentialsAccountFor(name)],
          ["ee", enterpriseAccountFor(name)],
          ["ee", ssoAccountFor(name)],
        ] as const);
    for (const [edition, account] of accounts) {
      const id = apiCommand(
        edition,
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
        ],
        account.password,
      );
      if (phone) writeFileSync(join(phoneDirectory(phone), id), "", { mode: 0o600, flag: "wx" });
    }
  }
  if (process.env.VEYTOR_CHECK_PHONE_LIFECYCLE === "1") {
    for (const edition of ["ce", "ee"] as const) {
      const project = config.projects.find(({ name }) => phoneEdition(name) === edition);
      if (!project?.use.baseURL) throw new Error("Missing phone project");
      await checkProductionPhone(edition, accountFor(project.name).organizationSlug, project.use.baseURL);
    }
  }
  // The SSO scenarios' identity provider: in this process, on a loopback port, until the run ends.
  const provider = await startIdentityProvider({
    origin: identityProviderOrigin(),
    redirectUri: `${enterpriseAppOrigin()}/v1/auth/sso/callback`,
  });
  return () => provider.stop();
}
