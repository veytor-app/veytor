/**
 * Creates the E2E organizations the way an operator does (spec §7.10): the API's `bootstrap`
 * command, with the owner's password on standard input. Both servers have migrated their own databases.
 */

import type { FullConfig } from "@playwright/test";

import { E2E_LICENSED_ORGANIZATIONS } from "../fixtures/licenses";
import {
  accountFor,
  analyticsAccountFor,
  enterpriseAccountFor,
  expiredLicenseAccountFor,
  interviewAccountFor,
  llmCredentialsAccountFor,
  noWhiteLabelAccountFor,
  otherAccountFor,
  phoneAccountsFor,
  phoneApplyAccountFor,
  screeningAccountFor,
  ssoAccountFor,
} from "./accounts";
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
      ? phoneAccountsFor(name).map((account) => [phone, account] as const)
      : ([
          ["ce", accountFor(name)],
          ["ce", otherAccountFor(name)],
          ["ce", llmCredentialsAccountFor(name)],
          ["ce", analyticsAccountFor(name)],
          ["ee", enterpriseAccountFor(name)],
          ["ee", ssoAccountFor(name)],
          ["ee", expiredLicenseAccountFor(name)],
          ["ee", noWhiteLabelAccountFor(name)],
          ["ee", interviewAccountFor(name)],
          ["ce", phoneApplyAccountFor(name)],
          ["ce", screeningAccountFor(name)],
        ] as const);
    for (const [edition, account] of accounts) {
      // A license names one organization ID, so every Enterprise organization has a fixed one.
      const fixedId = E2E_LICENSED_ORGANIZATIONS[account.organizationSlug];
      if (edition === "ee" && !fixedId) {
        throw new Error(`No license fixture for ${account.organizationSlug}: run generate:license-fixtures`);
      }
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
          ...(edition === "ee" && fixedId ? ["--org-id", fixedId] : []),
        ],
        account.password,
      );
      // A marker in the phone server's directory gives that organization a recording code channel.
      const channel = phone ?? (account.organizationSlug === phoneApplyAccountFor(name).organizationSlug ? "ce" : null);
      if (channel) writeFileSync(join(phoneDirectory(channel), id), "", { mode: 0o600, flag: "wx" });
      // Another marker gives the journey's organization the fake AI provider on the Enterprise server.
      if (account.organizationSlug === interviewAccountFor(name).organizationSlug) {
        writeFileSync(join(phoneDirectory("ee"), `llm-${id}`), "", { mode: 0o600, flag: "wx" });
      }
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
