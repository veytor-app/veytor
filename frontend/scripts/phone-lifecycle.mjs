// Run before the full suite in CI. Each pass publishes actual deliveries and
// waits for Playwright to stop both servers before checking their private paths.

import { phoneDirectory } from "../e2e/support/phone-launch.ts";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync } from "node:fs";
import { join } from "node:path";

for (let run = 0; run < 2; run++) {
  process.env.VEYTOR_E2E_RUN_ID = randomUUID();
  execFileSync("pnpm", ["exec", "playwright", "test", "phone-launch.spec.ts", "--project=phone-*-en-US-light"], {
    cwd: join(import.meta.dirname, ".."),
    stdio: "inherit",
    env: { ...process.env, VEYTOR_CHECK_PHONE_LIFECYCLE: "1" },
  });
  for (const edition of ["ce", "ee"]) {
    const dir = phoneDirectory(edition);
    assert.equal(existsSync(join(dir, "drain.sock")), false);
    assert.equal(existsSync(dir), false);
  }
}
