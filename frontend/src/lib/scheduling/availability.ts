/** The availability preview of an interviewer pool (interview scheduling spec §7.3). */
import { queryOptions } from "@tanstack/react-query";

import { apiClient } from "@/lib/api-client";

import { type PoolMember, poolsKey } from "./pools";

// TODO: take these from `api-types.gen.ts` once the operation is in `openapi.json`.
export type PreviewEligibility = PoolMember["eligibility"] | "provider_unavailable";
export type AvailabilityMember = { user: PoolMember["user"]; eligibility: PreviewEligibility; slot_count: number };
export type AvailabilitySlot = { starts_at: string; user_ids: string[] };
export type PoolAvailability = { members: AvailabilityMember[]; slots: AvailabilitySlot[] };

type Get = (
  path: "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}/availability",
  init: {
    params: {
      path: { business_unit_id: string; pool_id: string };
      query: { from: string; to: string; duration_minutes: number };
    };
    signal: AbortSignal;
  },
) => Promise<PoolAvailability>;

export const PREVIEW_DAYS = 7;

/** The seven local days of the week `week` weeks after today's, from the first midnight to the last. */
export function previewWindow(today: Date, week: number) {
  const day = (offset: number) =>
    new Date(today.getFullYear(), today.getMonth(), today.getDate() + week * PREVIEW_DAYS + offset);
  return { from: day(0), to: day(PREVIEW_DAYS), lastDay: day(PREVIEW_DAYS - 1) };
}

/** The slots by local day, in the order they start. */
export function slotsByDay(slots: readonly AvailabilitySlot[]): { day: Date; slots: AvailabilitySlot[] }[] {
  const days: { day: Date; slots: AvailabilitySlot[] }[] = [];
  for (const slot of slots) {
    const start = new Date(slot.starts_at);
    const day = new Date(start.getFullYear(), start.getMonth(), start.getDate());
    const last = days.at(-1);
    if (last && last.day.getTime() === day.getTime()) last.slots.push(slot);
    else days.push({ day, slots: [slot] });
  }
  return days;
}

export function poolAvailabilityQuery(unit: string, pool: string, from: Date, to: Date, duration: number) {
  const query = { from: from.toISOString(), to: to.toISOString(), duration_minutes: duration };
  return queryOptions({
    queryKey: [...poolsKey(unit), pool, "availability", query],
    // Each read asks the members' calendar providers: only the user asks again.
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    queryFn: ({ signal }) =>
      (apiClient.GET as unknown as Get)(
        "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}/availability",
        { params: { path: { business_unit_id: unit, pool_id: pool }, query }, signal },
      ),
  });
}
