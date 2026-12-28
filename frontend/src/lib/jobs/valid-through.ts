/**
 * `valid_through` as the editors show it: a day. A posting stays valid to the end of that day in UTC.
 */
export const validThroughDay = (value: string | null): string => value?.slice(0, 10) ?? "";

export const validThroughOf = (day: string): string | null => (day === "" ? null : `${day}T23:59:59Z`);
