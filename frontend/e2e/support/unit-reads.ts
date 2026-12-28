import type { PageMonitor } from "./audits";

const UNIT_PATH = /^v1\/business-units\/([0-9a-f-]{36})\/(.*)$/;

/**
 * The page's requests so far that are one of `unitReads` (matched against what follows
 * `v1/business-units/{id}/`) in a unit of the signed-in user, or one of `otherReads` (matched
 * against the whole path below the API base). A read of any other unit is left out, so the API
 * request audit fails on it (AC-G6).
 */
export function requestsOfOwnUnits(monitor: PageMonitor, unitReads: RegExp[], otherReads: RegExp[] = []): string[] {
  return monitor
    .apiRequestsWithUnits()
    .filter(({ path, units }) => {
      const [, unit, read] = UNIT_PATH.exec(path) ?? [];
      return unit !== undefined && read !== undefined
        ? units.has(unit) && unitReads.some((pattern) => pattern.test(read))
        : otherReads.some((pattern) => pattern.test(path));
    })
    .map(({ url }) => url);
}
