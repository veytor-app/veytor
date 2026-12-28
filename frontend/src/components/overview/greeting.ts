export type DayPart = "morning" | "afternoon" | "evening";

/** The part of the day at a local hour, for the greeting. The night still says "Good evening". */
export function dayPart(hour: number): DayPart {
  if (hour >= 5 && hour < 12) return "morning";
  return hour >= 12 && hour < 18 ? "afternoon" : "evening";
}
