/**
 * The candidate booking page's API calls and times (interview scheduling spec §7.5). The link
 * token stays in this tab's `sessionStorage` and travels only in a request header.
 */
import { type ApiClient, ApiError, buildUrl, createApiClient, isApiError } from "./api-client";
import type { components } from "./api-types.gen";

type Schema = components["schemas"];
export type SchedulingState = Schema["SchedulingState"];
export type SchedulingBooking = Schema["SchedulingBooking"];
export type SchedulingSlots = Schema["SchedulingSlots"];
export type ReminderOption = Schema["SchedulingReminderOption"];
export type BookSlot = Schema["BookSchedulingSlot"];

export type BookingPageView =
  | { kind: "state"; state: SchedulingState }
  /** `cancelSent`: the page's own cancel was refused, so the interview may well be cancelled. */
  | { kind: "invalid"; cancelSent?: boolean };

/** The longest window of one slot read: 336 elapsed hours, whatever the clocks do in it. */
const SLOT_WINDOW_MS = 336 * 60 * 60 * 1000;

const TOKEN_KEY = "veytor.scheduling.token";

// Holds the token for this page when the browser refuses storage.
let memory: string | null = null;

function keptToken(): string | null {
  try {
    return window.sessionStorage.getItem(TOKEN_KEY) ?? memory;
  } catch {
    return memory;
  }
}

/**
 * The tab's link token: the one of the link just opened, or the kept one. An empty string is a
 * broken link: it replaces the kept token, like every other link.
 */
export function schedulingToken(fromLink: string | null): string | null {
  if (typeof window === "undefined") return null;
  if (fromLink === null) return keptToken();
  memory = fromLink;
  try {
    window.sessionStorage.setItem(TOKEN_KEY, fromLink);
  } catch {
    // The token then lasts until the page is closed or reloaded.
  }
  return fromLink;
}

/** Every refused link answers `401`, whatever the reason. */
export function isRefusedLink(error: unknown): boolean {
  return isApiError(error) && error.status === 401;
}

/** The request may or may not have been recorded: only reading the state tells. */
export function isLostAnswer(error: unknown): boolean {
  return isApiError(error) && (error.status === 0 || error.status === 408 || error.status >= 500);
}

export function isProblem(error: unknown, slug: string): boolean {
  return isApiError(error) && error.type === `urn:talvoro:problem:${slug}`;
}

/** The end of the window that starts at `from`, inside the horizon. */
export function windowEnd(from: string, horizonEnd: string): string {
  return new Date(Math.min(Date.parse(from) + SLOT_WINDOW_MS, Date.parse(horizonEnd))).toISOString();
}

export function browserTimeZone(): string {
  return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
}

export function timeZones(current: string): string[] {
  return [...new Set([...Intl.supportedValuesOf("timeZone"), "UTC", current])].sort();
}

/** The calendar day of an instant in a zone, as `YYYY-MM-DD`. */
export function localDay(instant: string, timeZone: string): string {
  const parts = new Intl.DateTimeFormat("en-US", {
    timeZone,
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
  }).formatToParts(new Date(instant));
  const part = (type: Intl.DateTimeFormatPartTypes) => parts.find((entry) => entry.type === type)?.value ?? "";
  return `${part("year")}-${part("month")}-${part("day")}`;
}

/** The slots' instants once each, in order, grouped by their day in the chosen zone. */
export function slotsByDay(starts: string[], timeZone: string): [day: string, starts: string[]][] {
  const days = new Map<string, string[]>();
  for (const start of [...new Set(starts)].sort((a, b) => Date.parse(a) - Date.parse(b))) {
    const day = localDay(start, timeZone);
    const list = days.get(day);
    if (list) list.push(start);
    else days.set(day, [start]);
  }
  return [...days];
}

export function bookingPageApi(
  token: string,
  client: ApiClient = createApiClient({ baseUrl: import.meta.env.VITE_API_BASE_URL }),
) {
  const params = () => ({ header: { Authorization: `Scheduling ${token}` } });
  const required = <T>(value: T | undefined): T => {
    if (!value) throw new ApiError({ type: "about:blank", title: "Empty response", status: 502 });
    return value;
  };

  return {
    async load(signal?: AbortSignal): Promise<BookingPageView> {
      try {
        const state = required(await client.GET("/v1/scheduling/current", { params: params(), signal }));
        return { kind: "state", state };
      } catch (error) {
        if (!isRefusedLink(error)) throw error;
        return { kind: "invalid" };
      }
    },
    slots: async (from: string, to: string, signal?: AbortSignal): Promise<SchedulingSlots> =>
      required(
        await client.GET("/v1/scheduling/current/slots", {
          params: { ...params(), query: { from, to } },
          signal,
        }),
      ),
    book: async (body: BookSlot) =>
      required(await client.POST("/v1/scheduling/current/book", { params: params(), body })),
    reschedule: async (bookingId: string) =>
      required(
        await client.POST("/v1/scheduling/current/reschedule", {
          params: params(),
          body: { booking_id: bookingId },
        }),
      ),
    cancel: async (bookingId: string) =>
      required(
        await client.POST("/v1/scheduling/current/cancel", { params: params(), body: { booking_id: bookingId } }),
      ),
    /** The calendar file is not JSON, so it is read here and never through a URL with the token. */
    async calendarFile(): Promise<Blob> {
      const url = buildUrl(
        import.meta.env.VITE_API_BASE_URL,
        "/v1/scheduling/current/calendar.ics",
        window.location.origin,
      );
      const response = await fetch(url, { headers: params().header, cache: "no-store" }).catch(() => null);
      if (!response?.ok) {
        const status = response?.status ?? 0;
        throw new ApiError({ type: "about:blank", title: "Calendar file unavailable", status });
      }
      return response.blob();
    },
  };
}

export type BookingPageApi = ReturnType<typeof bookingPageApi>;
