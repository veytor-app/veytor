import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { phoneDeliveries } from "../e2e/support/phone-delivery";
import { randomUUID } from "node:crypto";
import { mkdtemp, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

const target = { organization_id: randomUUID(), destination: "+12025550101", kind: "code" } as const;
let dir: string;
beforeEach(async () => {
  dir = await mkdtemp(join(tmpdir(), "phone-"));
  vi.stubEnv("VEYTOR_E2E_PHONE_DIR", dir);
  vi.stubEnv("VEYTOR_E2E_PHONE_DRAIN", "/bin/true");
});
afterEach(async () => {
  vi.unstubAllEnvs();
  await rm(dir, { recursive: true, force: true });
});
async function publish(fields: Record<string, unknown> = {}) {
  const challenge_id = randomUUID();
  await writeFile(
    join(dir, `${challenge_id}.json`),
    JSON.stringify({ ...target, challenge_id, code: "001234", link: null, ...fields }),
    { mode: 0o600 },
  );
}
it("isolates the current action, organization, phone and kind and leaves files for teardown", async () => {
  await publish();
  const result = await phoneDeliveries(
    target,
    async () => {
      await publish({ organization_id: randomUUID() });
      await publish({ destination: "+12025550102" });
      await publish({ kind: "recovery", link: "https://example.org/recover#test" });
      await publish();
    },
    1,
  );
  expect(result?.code).toBe("001234");
  expect(await readdir(dir)).toHaveLength(5);
});
it("drains even when no delivery is expected", async () => {
  await expect(phoneDeliveries(target, async () => {}, 0)).resolves.toBeUndefined();
  vi.stubEnv("VEYTOR_E2E_PHONE_DRAIN", "/bin/false");
  await expect(phoneDeliveries(target, async () => {}, 0)).rejects.toThrow("drain failed");
});
it("rejects unexpected or duplicate sends", async () => {
  await expect(phoneDeliveries(target, () => publish(), 0)).rejects.toThrow("received 1");
  await expect(
    phoneDeliveries(
      target,
      async () => {
        await publish();
        await publish();
      },
      1,
    ),
  ).rejects.toThrow("received 2");
});
it("fails closed without exposing malformed content", async () => {
  await expect(phoneDeliveries(target, () => publish({ code: 123 }), 0)).rejects.toThrow(
    /^Cannot read private phone delivery$/,
  );
});

it("accepts loopback recovery links and rejects non-web protocols", async () => {
  const recovery = { ...target, kind: "recovery" } as const;
  const link = "http://127.0.0.1:3168/privacy/example/recover#test";
  const send = (url: string) => phoneDeliveries(recovery, () => publish({ ...recovery, link: url }), 1);
  expect((await send(link))?.link).toBe(link);
  await expect(send("file:///recover#test")).rejects.toThrow("Cannot read private phone delivery");
});
