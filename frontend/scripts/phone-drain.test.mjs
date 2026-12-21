import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { promisify } from "node:util";

test("the drain requires a positive worker acknowledgement", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "phone-"));
  let reply = "failed";
  const socket = createServer((client) => client.end(reply));
  t.after(async () => {
    socket.close();
    await rm(dir, { recursive: true, force: true });
  });
  await new Promise((resolve) => socket.listen(join(dir, "drain.sock"), resolve));
  const drain = () =>
    promisify(execFile)(join(import.meta.dirname, "../e2e/support/phone-drain.mjs"), [], {
      env: { ...process.env, VEYTOR_E2E_PHONE_DIR: dir },
    });
  await assert.rejects(drain, { code: 1 });
  reply = "ok";
  const result = await drain();
  assert.equal(result.stdout + result.stderr, "");
});
