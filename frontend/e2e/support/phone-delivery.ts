import { z } from "zod";

import { execFile } from "node:child_process";
import { lstat, readdir, readFile } from "node:fs/promises";
import { join } from "node:path";
import { promisify } from "node:util";

const delivery = z
  .object({
    challenge_id: z.uuid(),
    organization_id: z.uuid(),
    destination: z.string().regex(/^\+[1-9]\d{1,14}$/),
    code: z.string().min(1),
  })
  .and(
    z.discriminatedUnion("kind", [
      z.object({ kind: z.literal("code"), link: z.null() }),
      z.object({ kind: z.literal("recovery"), link: z.url({ protocol: /^https?$/ }) }),
    ]),
  );
type Delivery = z.infer<typeof delivery>;
type Target = Pick<Delivery, "organization_id" | "destination" | "kind">;

async function readDelivery(path: string, name: string) {
  const info = await lstat(path);
  if (!info.isFile() || (info.mode & 0o777) !== 0o600) throw new Error("Unsafe phone delivery file");
  const result = delivery.safeParse(JSON.parse(await readFile(path, "utf8")));
  if (!result.success || name !== `${result.data.challenge_id}.json`) throw new Error("Invalid phone delivery");
  return result.data;
}

// The action must await the API response. Never attach the records or drain output to a report.
export async function phoneDeliveries(target: Target, action: () => Promise<void>, expected: 0 | 1) {
  const dir = process.env.VEYTOR_E2E_PHONE_DIR;
  const drain = process.env.VEYTOR_E2E_PHONE_DRAIN;
  if (!dir || !drain) throw new Error("Phone delivery harness required");
  const info = await lstat(dir);
  if (!info.isDirectory() || (info.mode & 0o777) !== 0o700) throw new Error("Unsafe phone delivery directory");
  // Leave files for launcher teardown so concurrent readers can finish their snapshots.
  const before = new Set(await readdir(dir));
  await action();
  await promisify(execFile)(drain, []).catch(() => {
    throw new Error("Phone delivery drain failed");
  });
  const matches: Delivery[] = [];
  for (const name of await readdir(dir)) {
    if (before.has(name) || !name.endsWith(".json")) continue;
    const path = join(dir, name);
    const record = await readDelivery(path, name).catch(() => {
      throw new Error("Cannot read private phone delivery");
    });
    if (
      record.organization_id !== target.organization_id ||
      record.destination !== target.destination ||
      record.kind !== target.kind
    )
      continue;
    matches.push(record);
  }
  if (matches.length !== expected) throw new Error(`Expected ${expected} phone deliveries, received ${matches.length}`);
  return matches[0];
}
