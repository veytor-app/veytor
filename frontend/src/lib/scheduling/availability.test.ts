import { describe, expect, it } from "vitest";

import { previewWindow, slotsByDay } from "./availability";

describe("the preview window", () => {
  it("is seven local days, and the next week starts where this one ends", () => {
    const today = new Date(2026, 11, 28, 15, 30);
    const first = previewWindow(today, 0);
    expect(first.from).toEqual(new Date(2026, 11, 28));
    expect(first.lastDay).toEqual(new Date(2027, 0, 3));
    expect(previewWindow(today, 1).from).toEqual(first.to);
  });

  it("groups the slots by local day", () => {
    const slot = (day: number, hour: number) => ({
      starts_at: new Date(2026, 11, day, hour).toISOString(),
      user_ids: [],
    });
    const days = slotsByDay([slot(28, 9), slot(28, 23), slot(29, 0)]);
    expect(days.map(({ day, slots }) => [day.getDate(), slots.length])).toEqual([
      [28, 2],
      [29, 1],
    ]);
  });
});
