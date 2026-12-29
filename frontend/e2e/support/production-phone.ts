import { databaseFor, type Edition, phoneDirectory } from "./phone-launch";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { createInterface } from "node:readline";

export async function checkProductionPhone(edition: Edition, slug: string, liveOrigin: string) {
  const endpoint = `/v1/portal/capabilities?organization_slug=${encodeURIComponent(slug)}`;
  const capabilities = async (origin: string) => {
    const response = await fetch(origin + endpoint, { signal: AbortSignal.timeout(5000) });
    assert.equal(response.status, 200);
    return response.json();
  };
  // A missing tenant would also report false. Check this exact tenant on the live launcher first.
  assert.equal((await capabilities(liveOrigin)).phone_sign_in, true);
  const dir = join(phoneDirectory(edition), "production");
  const binary = edition === "ce" ? "ats-api" : "veytor-ee";
  const root = join(import.meta.dirname, "../../..");
  const server = spawn(join(process.env.CARGO_TARGET_DIR ?? join(root, "target"), "debug", binary), [], {
    cwd: root,
    stdio: ["ignore", "ignore", "pipe"],
    env: {
      ...process.env,
      DATABASE_URL: databaseFor(edition),
      PUBLIC_ORIGIN: liveOrigin,
      VEYTOR_LISTEN_ADDR: "127.0.0.1:0",
      VEYTOR_E2E_PHONE_DIR: dir,
      VEYTOR_E2E_PHONE_DRAIN: join(import.meta.dirname, "phone-drain.mjs"),
      IDENTITY_DIGEST_KEY: process.env.IDENTITY_DIGEST_KEY ?? Buffer.alloc(32, 0x7c).toString("base64"),
      PIPELINE_CURSOR_KEY: process.env.PIPELINE_CURSOR_KEY ?? Buffer.alloc(32, 0x11).toString("base64url"),
      OFFER_LINK_KEY: process.env.OFFER_LINK_KEY ?? Buffer.alloc(32, 0x22).toString("base64url"),
      SPAM_NETWORK_KEY: process.env.SPAM_NETWORK_KEY ?? Buffer.alloc(32, 0x55).toString("base64"),
      SCHEDULING_LINK_KEY: process.env.SCHEDULING_LINK_KEY ?? Buffer.alloc(32, 0x44).toString("base64url"),
      TALENT_SEARCH_CURSOR_KEY: process.env.TALENT_SEARCH_CURSOR_KEY ?? Buffer.alloc(32, 0x33).toString("base64url"),
      RUST_LOG: "info",
      NO_COLOR: "1",
    },
  });
  const exited = once(server, "close");
  const timer = setTimeout(() => server.kill("SIGKILL"), 30000);
  try {
    for await (const line of createInterface({ input: server.stderr })) {
      const address = /serving.*addr=(127\.0\.0\.1:\d+)/.exec(line)?.[1];
      if (!address) continue;
      const result = await capabilities(`http://${address}`);
      assert.equal(result.phone_sign_in, false);
      assert.equal(result.phone_form, false);
      assert.equal(existsSync(dir), false);
      return;
    }
    throw new Error(`${binary} did not start`);
  } finally {
    server.kill();
    await exited;
    clearTimeout(timer);
    assert.equal(existsSync(dir), false);
  }
}
