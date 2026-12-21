// API-only launcher contract. The phone journeys consume the messages separately through the UI.
import { accountFor } from "./support/accounts";
import { expect, test } from "./support/app-test";
import { testClientAddress } from "./support/client-address";
import { phoneDirectory, phoneEdition } from "./support/phone-launch";
import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";

test("the private inspector drains the live delivery worker", async ({ request, baseURL }, info) => {
  const account = accountFor(`check-${info.project.name}`);
  const dir = process.env.VEYTOR_E2E_PHONE_DIR;
  const drain = process.env.VEYTOR_E2E_PHONE_DRAIN;
  if (!dir || !drain || !baseURL) throw new Error("Missing phone launcher");
  expect(statSync(dir).mode & 0o777).toBe(0o700);
  const edition = phoneEdition(info.project.name);
  const peer = phoneDirectory(edition === "ce" ? "ee" : "ce");
  expect(dir).not.toBe(peer);
  expect(readFileSync(join(dir, "database"), "utf8")).not.toBe(readFileSync(join(peer, "database"), "utf8"));
  const headers = { Origin: new URL(baseURL).origin, "x-forwarded-for": testClientAddress() };
  const organization_slug = account.organizationSlug;
  const login = await request.post("/v1/auth/sessions", {
    headers,
    data: { organization_slug, email: account.email, password: account.password },
  });
  expect(login.status()).toBe(200);
  const { organization } = await (await request.get("/v1/me")).json();
  const { business_units } = await (await request.get("/v1/business-units")).json();
  const path = `/v1/business-units/${business_units[0].id}/candidates`;
  const phone = `+141555501${String(info.project.name.endsWith("dark") ? 60 : 70)}`;
  const records = () => {
    execFileSync(drain, [], { stdio: "ignore" });
    return readdirSync(dir)
      .filter((name) => name.endsWith(".json"))
      .flatMap((name) => {
        const file = join(dir, name);
        expect(statSync(file).mode & 0o777).toBe(0o600);
        expect(existsSync(join(peer, name))).toBe(false);
        let item: Record<string, unknown>;
        try {
          item = JSON.parse(readFileSync(file, "utf8"));
        } catch {
          throw new Error("Invalid delivery record");
        }
        expect(name === `${item.challenge_id}.json`).toBe(true);
        return item.organization_id === organization.id && item.destination === phone ? [item] : [];
      });
  };
  const requestCode = async (phone: string) => {
    const response = await request.post("/v1/portal/codes", { headers, data: { organization_slug, phone } });
    expect(response.status()).toBe(202);
  };
  const ask = async () => {
    await requestCode(phone);
    return records();
  };
  const channel = "/v1/privacy/code-channel";
  const ceiling = await request.put(channel, { headers, data: { daily_ceiling: 40 } });
  expect(ceiling.status()).toBe(200);
  expect((await ceiling.json()).lanes.public).toEqual({ sent: 0, allowance: 10 });
  expect((await ask()).length).toBe(0);
  const created = await request.post(path, { headers, data: { full_name: "Delivery Check", phone } });
  expect(created.status()).toBe(201);
  const candidate = await created.json();
  const sent = await ask();
  expect(sent.length).toBe(1);
  expect(
    typeof sent[0]?.code === "string" &&
      sent[0].kind === "code" &&
      sent[0].link === null &&
      /^\d{6}$/.test(sent[0].code),
  ).toBe(true);
  // Spend the remaining allowance on distinct held numbers. The original
  // number still has capacity, so only the organization limit can stop it.
  for (let i = 1; i < 10; i++) {
    const filler = `${phone.slice(0, -1)}${i}`;
    const added = await request.post(path, { headers, data: { full_name: "Quota Check", phone: filler } });
    expect(added.status()).toBe(201);
    await requestCode(filler);
  }
  const before = new Set(records().map((item) => item.challenge_id));
  const status = await request.get(channel);
  expect(status.status()).toBe(200);
  expect((await status.json()).lanes.public).toEqual({ sent: 10, allowance: 10 });
  const after = await ask();
  expect(after.filter((item) => !before.has(item.challenge_id)).length).toBe(0);

  const recovery = await request.post(`${path}/${candidate.id}/recovery-code`, {
    headers,
    data: {
      received_via: "phone_call",
      received_on: new Date().toISOString().slice(0, 10),
      identity_checked: true,
      phone_checked: true,
      phone_revision: candidate.phone_revision,
    },
  });
  expect(recovery.status()).toBe(202);
  const all = records();
  expect(all.length).toBe(2);
  const received = all.find((item) => item.kind === "recovery");
  expect(typeof received?.code === "string" && /^\d{6}$/.test(received.code)).toBe(true);
  expect(
    typeof received?.link === "string" &&
      received.link.startsWith(`${headers.Origin}/`) &&
      received.link.includes("/recover#"),
  ).toBe(true);
});
