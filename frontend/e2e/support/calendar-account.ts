import { request } from "@playwright/test";

import { expect } from "./app-test";
import { calendarMockOrigin } from "./editions";
import { mkdirSync, rmdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

/**
 * The calendar stand-in signs every authorization in as the account named last, so naming it and
 * granting access is one step that parallel workers take in turn. The lock is the one
 * `booking-journey.ts` takes.
 */
export async function grantAsMockAccount(email: string, grant: () => Promise<void>) {
  const lock = join(tmpdir(), `veytor-e2e-calendar-account-${process.env.VEYTOR_E2E_RUN_ID}`);
  await expect(() => mkdirSync(lock), "the calendar stand-in's account is free").toPass({ timeout: 60_000 });
  const context = await request.newContext();
  try {
    const named = await context.post(`${calendarMockOrigin()}/inspector/next-account`, {
      data: { email, sub: `sub-${email}`, oid: `oid-${email}` },
    });
    expect(named.ok(), "name the calendar account").toBe(true);
    await grant();
  } finally {
    await context.dispose();
    rmdirSync(lock);
  }
}
