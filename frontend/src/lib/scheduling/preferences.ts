/**
 * The signed-in user's working hours, buffer, and daily cap (interview scheduling spec §7.3): the
 * editor's draft, the request it becomes, and where each server refusal belongs.
 */
import { onlineManager, queryOptions } from "@tanstack/react-query";

import { apiClient, isApiError } from "@/lib/api-client";
import type { components } from "@/lib/api-types.gen";

type Schema = components["schemas"];
export type SchedulingPreferences = Schema["SchedulingPreferences"];
export type PutSchedulingPreferences = Schema["PutSchedulingPreferences"];
export type WorkingInterval = Schema["WorkingInterval"];

export const DAYS = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"] as const;
export type Day = (typeof DAYS)[number];
export const WEEKDAYS: readonly Day[] = ["mon", "tue", "wed", "thu", "fri"];
export const MAX_INTERVALS = 3;
export const NEW_INTERVAL: WorkingInterval = { start: "09:00", end: "17:00" };

/** A row keeps its own key, so removing one does not move another's input state. */
export type DraftInterval = WorkingInterval & { key: number };

export type PreferencesDraft = {
  timeZone: string;
  hours: Record<Day, DraftInterval[]>;
  buffer: string;
  dailyCap: string;
};

let nextKey = 0;
export function draftInterval({ start, end }: WorkingInterval): DraftInterval {
  nextKey += 1;
  return { key: nextKey, start, end };
}

export function browserTimeZone(): string {
  return Intl.DateTimeFormat().resolvedOptions().timeZone;
}

export function draftOf(stored: SchedulingPreferences, timeZone = browserTimeZone()): PreferencesDraft {
  const hours = Object.fromEntries(
    DAYS.map((day) => [day, (stored.weekly_hours?.[day] ?? []).map(draftInterval)]),
  ) as PreferencesDraft["hours"];
  return {
    timeZone: stored.time_zone ?? timeZone,
    hours,
    buffer: String(stored.buffer_minutes),
    dailyCap: String(stored.daily_cap),
  };
}

export function copyToWeekdays(draft: PreferencesDraft, from: Day): PreferencesDraft {
  const hours = { ...draft.hours };
  for (const day of WEEKDAYS) {
    if (day !== from) hours[day] = draft.hours[from].map(draftInterval);
  }
  return { ...draft, hours };
}

export type PreferencesField = "time_zone" | "weekly_hours" | "buffer_minutes" | "daily_cap" | Day;
export type PreferencesErrors = Partial<Record<PreferencesField, string>>;

/** A whole number, or `undefined`: a number field reads as empty when its text is not a number. */
function whole(value: string): number | undefined {
  return /^-?\d+$/.test(value.trim()) ? Number(value) : undefined;
}

/** The request, or the errors of the numbers that cannot be sent as numbers. */
export function requestOf(draft: PreferencesDraft): { body: PutSchedulingPreferences } | { errors: PreferencesErrors } {
  const buffer = whole(draft.buffer);
  const dailyCap = whole(draft.dailyCap);
  if (buffer === undefined || dailyCap === undefined) {
    return {
      errors: {
        ...(buffer === undefined ? { buffer_minutes: "scheduling.buffer_invalid" } : {}),
        ...(dailyCap === undefined ? { daily_cap: "scheduling.daily_cap_invalid" } : {}),
      },
    };
  }
  const weekly_hours = Object.fromEntries(
    DAYS.map((day) => [day, draft.hours[day].map(({ start, end }) => ({ start: start.trim(), end: end.trim() }))]),
  );
  return {
    body: { time_zone: draft.timeZone.trim(), weekly_hours, buffer_minutes: buffer, daily_cap: dailyCap },
  };
}

const POINTER = /^\/(time_zone|buffer_minutes|daily_cap|weekly_hours(?:\/(mon|tue|wed|thu|fri|sat|sun))?)(?:\/|$)/;

/** The server's refusals by the field or the weekday their pointer names. */
export function preferencesErrors(error: unknown): PreferencesErrors {
  const errors: PreferencesErrors = {};
  if (!isApiError(error)) return errors;
  for (const { pointer, code } of error.errors ?? []) {
    const match = POINTER.exec(pointer);
    if (match) errors[(match[2] ?? match[1]) as PreferencesField] = code ?? "";
  }
  return errors;
}

export const SCHEDULING_QUERY_KEY = ["scheduling"] as const;

export function preferencesQuery(user: string) {
  return queryOptions({
    queryKey: [...SCHEDULING_QUERY_KEY, "preferences", user],
    queryFn: ({ signal }) => apiClient.GET("/v1/me/scheduling-preferences", { signal }),
    // The form starts from what is stored now, never from an earlier visit.
    refetchOnMount: "always",
  });
}

/** Offline, a write sends nothing: a request without a response reads as an unknown outcome. */
export function offline() {
  return onlineManager.isOnline() ? undefined : Promise.reject(new Error("Offline: nothing was sent"));
}

export function savePreferences(body: PutSchedulingPreferences) {
  return offline() ?? apiClient.PUT("/v1/me/scheduling-preferences", { body });
}
