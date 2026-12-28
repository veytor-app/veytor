import { describe, expect, it } from "vitest";

import { ApiError } from "@/lib/api-client";

import { copyToWeekdays, draftOf, preferencesErrors, requestOf, type SchedulingPreferences } from "./preferences";

const UNSET: SchedulingPreferences = {
  time_zone: null,
  weekly_hours: null,
  buffer_minutes: 15,
  daily_cap: 3,
  updated_at: null,
};

describe("the working hours draft", () => {
  it("takes the browser's zone and the server's defaults when nothing is stored", () => {
    const draft = draftOf(UNSET, "America/Sao_Paulo");
    expect(draft).toMatchObject({ timeZone: "America/Sao_Paulo", buffer: "15", dailyCap: "3" });
    expect(Object.values(draft.hours).flat()).toEqual([]);
  });

  it("keeps a stored zone", () => {
    expect(draftOf({ ...UNSET, time_zone: "Europe/Berlin" }, "UTC").timeZone).toBe("Europe/Berlin");
  });

  it("copies one day to the other weekdays and leaves the weekend alone", () => {
    const stored = { ...UNSET, weekly_hours: { tue: [{ start: "10:00", end: "12:00" }], sat: [] } };
    const copied = copyToWeekdays(draftOf(stored, "UTC"), "tue");
    for (const day of ["mon", "tue", "wed", "thu", "fri"] as const) {
      expect(copied.hours[day]).toMatchObject([{ start: "10:00", end: "12:00" }]);
    }
    expect(copied.hours.sat).toEqual([]);
    expect(
      new Set(
        Object.values(copied.hours)
          .flat()
          .map((row) => row.key),
      ).size,
    ).toBe(5);
  });

  it("becomes the request without the row keys", () => {
    const stored = { ...UNSET, weekly_hours: { mon: [{ start: "09:00", end: "24:00" }] } };
    expect(requestOf(draftOf(stored, "UTC"))).toMatchObject({
      body: {
        time_zone: "UTC",
        buffer_minutes: 15,
        daily_cap: 3,
        weekly_hours: { mon: [{ start: "09:00", end: "24:00" }], sun: [] },
      },
    });
  });

  it("refuses an empty number before anything is sent", () => {
    expect(requestOf({ ...draftOf(UNSET, "UTC"), buffer: "", dailyCap: "1.5" })).toEqual({
      errors: { buffer_minutes: "scheduling.buffer_invalid", daily_cap: "scheduling.daily_cap_invalid" },
    });
  });

  it("puts each server refusal on its field or weekday", () => {
    const error = new ApiError({
      type: "urn:talvoro:problem:validation-failed",
      title: "Validation Failed",
      status: 422,
      detail: "",
      errors: [
        { pointer: "/time_zone", code: "scheduling.time_zone_unknown", message: "" },
        { pointer: "/weekly_hours/wed", code: "scheduling.hours_invalid", message: "" },
        { pointer: "/daily_cap", code: "scheduling.daily_cap_invalid", message: "" },
      ],
    });
    expect(preferencesErrors(error)).toEqual({
      time_zone: "scheduling.time_zone_unknown",
      wed: "scheduling.hours_invalid",
      daily_cap: "scheduling.daily_cap_invalid",
    });
  });
});
