// Synthetic booking page responses for the page built before the handlers ship. Each state of the
// page has a link token of its own.

import type { Page } from "@playwright/test";

import type { components } from "../../src/lib/api-types.gen";

type Schema = components["schemas"];

export const bookingPageTokens = {
  open: "open-link",
  /** A candidate without an email: only `none` is offered. */
  noEmail: "no-email-link",
  /** `email` and a stubbed `whatsapp` entry. */
  whatsapp: "whatsapp-link",
  booked: "booked-link",
  invalid: "unknown-link",
} as const;

export const maskedNumber = "•• •• 42";
export const whatsappConsent = `Send a WhatsApp reminder to ${maskedNumber}. You can reply STOP at any time.`;

export const newMaskedNumber = "•• •• 77";
export const newConsent = `Send a WhatsApp reminder to ${newMaskedNumber}. You can reply STOP at any time.`;

type FixtureRoute = "slots" | "book" | "reschedule" | "cancel";

const HOUR = 60 * 60 * 1000;
const DAY = 24 * HOUR;

/**
 * The instants of one day of the fixture, `days` after `now`: 12:00, 13:00 and 14:00 UTC, which
 * stay on one calendar day from UTC-12 to UTC+9.
 */
export function fixtureSlots(now: number, days: number): string[] {
  const midnight = Math.floor(now / DAY) * DAY;
  return [12, 13, 14].map((hour) => new Date(midnight + days * DAY + hour * HOUR).toISOString());
}

const emailOption: Schema["SchedulingReminderOption"] = {
  channel: "email",
  destination_hint: null,
  reminder_offer: null,
  consent_text: null,
};

function problem(status: number, slug: string, extra: object = {}): Response {
  return Response.json(
    { type: `urn:talvoro:problem:${slug}`, title: slug, status, ...extra },
    { status, headers: { "content-type": "application/problem+json" } },
  );
}

export function bookingPageFixture({ locale = "en-US", now = Date.now() } = {}) {
  const horizonEnd = new Date(now + 30 * DAY).toISOString();
  const open: Schema["SchedulingState"] = {
    organization_name: "Example Co",
    job_title: "Platform Engineer",
    locale,
    status: "open",
    interview: { title: "Technical interview", duration_minutes: 60 },
    horizon_end: horizonEnd,
    reminder_channels: [emailOption],
    booking: null,
    reschedules_left: 3,
    notice: { privacy_portal_url: "https://example.test/portal/example-co" },
  };
  const booking = (startsAt: string, timeZone: string, channel: Schema["SchedulingReminderChannel"]) => ({
    id: crypto.randomUUID(),
    starts_at: startsAt,
    ends_at: new Date(Date.parse(startsAt) + HOUR).toISOString(),
    interviewer_display_name: "Robin Example",
    time_zone: timeZone,
    video_url: null,
    reminder_channel: channel,
  });
  const states = new Map<string, Schema["SchedulingState"]>([
    [bookingPageTokens.open, open],
    [bookingPageTokens.noEmail, { ...open, reminder_channels: [{ ...emailOption, channel: "none" as const }] }],
    [
      bookingPageTokens.whatsapp,
      {
        ...open,
        reminder_channels: [
          emailOption,
          {
            channel: "whatsapp" as const,
            destination_hint: maskedNumber,
            reminder_offer: "offer-1",
            consent_text: whatsappConsent,
          },
        ],
      },
    ],
    [
      bookingPageTokens.booked,
      {
        ...open,
        status: "booked",
        booking: {
          ...booking(fixtureSlots(now, 2)[0] ?? "", "America/Sao_Paulo", "email"),
          video_url: "https://meet.example.test/abc",
        },
      },
    ],
  ]);
  /** Slots that another candidate took. */
  const taken = new Set<string>();
  const cancelled = new Set<string>();

  /** The answers the next requests of a route get instead of the fixture's own. */
  const failures = new Map<FixtureRoute, Response[]>();
  const failNext = (route: FixtureRoute, status: number, slug: string) =>
    failures.set(route, [...(failures.get(route) ?? []), problem(status, slug)]);

  /** The candidate's number is corrected: the offer the page holds no longer matches. */
  const changeNumber = (token: string) => {
    const state = states.get(token);
    if (!state) return;
    states.set(token, {
      ...state,
      reminder_channels: state.reminder_channels.map((option) =>
        option.channel === "whatsapp"
          ? { ...option, destination_hint: newMaskedNumber, reminder_offer: "offer-2", consent_text: newConsent }
          : option,
      ),
    });
  };

  /** Another tab books on the same link. */
  const bookElsewhere = (token: string, startsAt: string) => {
    const state = states.get(token);
    if (state) states.set(token, { ...state, status: "booked", booking: booking(startsAt, "UTC", "email") });
  };

  /** Another candidate books this instant. */
  const take = (startsAt: string) => taken.add(startsAt);

  async function handle(request: Request): Promise<Response> {
    const url = new URL(request.url);
    const route = `${request.method} ${url.pathname}`;
    const token = request.headers.get("Authorization")?.replace(/^Scheduling /, "") ?? "";
    const state = states.get(token);
    if (!state || cancelled.has(token)) return problem(401, "invalid-token");
    const failure = failures.get(url.pathname.split("/").pop() as FixtureRoute)?.shift();
    if (failure) return failure;
    if (route === "GET /v1/scheduling/current") return Response.json(state);

    if (route === "GET /v1/scheduling/current/slots") {
      if (state.status === "booked") return problem(409, "link-already-booked");
      const from = Date.parse(url.searchParams.get("from") ?? "");
      const to = Date.parse(url.searchParams.get("to") ?? "");
      if (!(to > from) || to - from > 336 * HOUR) return problem(422, "validation-failed");
      const starts = [1, 2, 20]
        .flatMap((days) => fixtureSlots(now, days))
        .filter((start) => !taken.has(start) && Date.parse(start) >= from && Date.parse(start) < to);
      return Response.json({
        duration_minutes: 60,
        slots: starts.map((starts_at) => ({ starts_at })),
        server_now: new Date(now).toISOString(),
      });
    }

    if (route === "GET /v1/scheduling/current/calendar.ics") {
      if (!state.booking) return problem(404, "not-found");
      const stamp = state.booking.starts_at.replace(/[-:]|\.\d{3}/g, "");
      return new Response(`BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nDTSTART:${stamp}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n`, {
        headers: { "content-type": "text/calendar", "content-disposition": "attachment" },
      });
    }

    if (route === "POST /v1/scheduling/current/book") {
      const body = (await request.json()) as Schema["BookSchedulingSlot"];
      if (state.booking) return problem(409, "link-already-booked");
      if (taken.has(body.starts_at)) return problem(409, "slot-unavailable");
      const offered = state.reminder_channels.find((option) => option.channel === body.reminder_channel);
      if (offered?.reminder_offer && offered.reminder_offer !== body.reminder_offer) {
        return problem(409, "reminder-destination-changed", { scheduling: state });
      }
      const next: Schema["SchedulingState"] = {
        ...state,
        status: "booked",
        booking: booking(body.starts_at, body.time_zone, body.reminder_channel),
      };
      states.set(token, next);
      return Response.json(next);
    }

    const change = /^POST \/v1\/scheduling\/current\/(reschedule|cancel)$/.exec(route)?.[1];
    if (!change) return problem(404, "not-found");
    const { booking_id } = (await request.json()) as Schema["ChangeSchedulingBooking"];
    if (state.booking?.id !== booking_id) return problem(409, "booking-changed", { scheduling: state });
    if (change === "cancel") {
      cancelled.add(token);
      return Response.json({ ...state, status: "cancelled", booking: null });
    }
    const next: Schema["SchedulingState"] = {
      ...state,
      status: "open",
      booking: null,
      reschedules_left: state.reschedules_left - 1,
    };
    states.set(token, next);
    return Response.json(next);
  }

  /** A change made elsewhere: the booking the page shows is no longer the link's current one. */
  const replaceBooking = (token: string) => {
    const state = states.get(token);
    if (state?.booking) states.set(token, { ...state, booking: { ...state.booking, id: crypto.randomUUID() } });
  };

  return { handle, take, replaceBooking, failNext, changeNumber, bookElsewhere };
}

export type BookingPageFixture = ReturnType<typeof bookingPageFixture>;

export type BookingPageFixtureOptions = {
  locale?: string;
  now?: number;
  /** How many cancels are recorded while their response never arrives. */
  lostCancels?: number;
};

export async function useBookingPageFixture(
  page: Page,
  options: BookingPageFixtureOptions = {},
): Promise<BookingPageFixture> {
  const fixture = bookingPageFixture(options);
  let lost = options.lostCancels ?? 0;
  await page.route(
    ({ pathname }) => pathname.startsWith("/v1/scheduling/current"),
    async (route) => {
      const request = route.request();
      const response = await fixture.handle(
        new Request(request.url(), {
          method: request.method(),
          headers: await request.allHeaders(),
          body: request.method() === "GET" ? undefined : request.postData(),
        }),
      );
      if (lost > 0 && request.url().endsWith("/cancel")) {
        lost -= 1;
        await route.abort("connectionreset");
        return;
      }
      await route.fulfill({
        status: response.status,
        headers: Object.fromEntries(response.headers),
        body: await response.text(),
      });
    },
  );
  return fixture;
}
