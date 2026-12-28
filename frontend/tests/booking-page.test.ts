import { expect, test } from "vitest";

import { bookingPageFixture, bookingPageTokens, fixtureSlots } from "../e2e/support/booking-page";
import { createApiClient } from "../src/lib/api-client";
import { bookingPageApi, localDay, slotsByDay, windowEnd } from "../src/lib/booking-page";

const api = (token: string, fixture = bookingPageFixture()) =>
  bookingPageApi(token, createApiClient({ baseUrl: "https://example.test", fetch: fixture.handle }));

test("a slot window is 336 elapsed hours across a clock change, and ends at the horizon", () => {
  // Berlin leaves summer time on 2026-10-25, so 14 local days there last 337 hours.
  const from = "2026-10-18T22:00:00.000Z";
  expect(windowEnd(from, "2027-01-01T00:00:00Z")).toBe("2026-11-01T22:00:00.000Z");
  expect(windowEnd(from, "2026-10-20T00:00:00Z")).toBe("2026-10-20T00:00:00.000Z");
});

test("a zone regroups the same instants under its own days", () => {
  const starts = ["2026-03-10T23:00:00Z", "2026-03-10T01:00:00Z", "2026-03-10T23:00:00Z"];
  expect(slotsByDay(starts, "UTC")).toEqual([["2026-03-10", ["2026-03-10T01:00:00Z", "2026-03-10T23:00:00Z"]]]);
  expect(slotsByDay(starts, "America/Sao_Paulo").map(([day]) => day)).toEqual(["2026-03-09", "2026-03-10"]);
  expect(localDay("2026-03-10T23:00:00Z", "Europe/Berlin")).toBe("2026-03-11");
});

test("a refused link reads as invalid", async () => {
  expect(await api(bookingPageTokens.invalid).load()).toEqual({ kind: "invalid" });
});

test("the state of a booking that changed elsewhere comes with the refusal", async () => {
  const fixture = bookingPageFixture();
  const booked = api(bookingPageTokens.booked, fixture);
  const view = await booked.load();
  const id = view.kind === "state" ? (view.state.booking?.id ?? "") : "";
  fixture.replaceBooking(bookingPageTokens.booked);

  const error = await booked.cancel(id).catch((caught: unknown) => caught);

  expect(error).toHaveProperty("type", "urn:talvoro:problem:booking-changed");
  expect(error).toHaveProperty("scheduling.status", "booked");
});

test("a booking takes the slot and a second one on the link is refused", async () => {
  const now = Date.now();
  const open = api(bookingPageTokens.open, bookingPageFixture({ now }));
  const [starts_at = ""] = fixtureSlots(now, 1);
  const body = { starts_at, time_zone: "UTC", reminder_channel: "email" as const, reminder_offer: null };

  expect((await open.book(body)).booking?.starts_at).toBe(starts_at);
  await expect(open.book(body)).rejects.toHaveProperty("type", "urn:talvoro:problem:link-already-booked");
});
