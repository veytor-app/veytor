import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

export type Edition = "ce" | "ee";

// Playwright loads the config again in workers. Only the server creates the private directory.
export function phoneDirectory(edition: Edition): string {
  process.env.VEYTOR_E2E_RUN_ID ??= randomUUID();
  const run = process.env.VEYTOR_E2E_RUN_ID;
  if (!/^[0-9a-f-]{36}$/.test(run)) throw new Error("Invalid E2E run ID");
  return join(tmpdir(), `veytor-${run}-${edition}`);
}

export function databaseFor(edition: Edition): string {
  const name = readFileSync(join(phoneDirectory(edition), "database"), "utf8");
  if (!/^talvoro_t_[a-f0-9]{32}$/.test(name)) throw new Error("Expected a fresh E2E database");
  const url = new URL(process.env.TEST_DATABASE_URL ?? process.env.DATABASE_URL ?? "");
  url.pathname = `/${name}`;
  return url.toString();
}

export function phoneEdition(project: string): Edition | undefined {
  if (project.startsWith("phone-ce-")) return "ce";
  if (project.startsWith("phone-ee-")) return "ee";
  return undefined;
}
