import type { PageMonitor } from "./audits";
import { requestsOfOwnUnits } from "./unit-reads";

/** The Overview's reads of a unit: the open jobs with their boards' counts, and what waits for the user. */
const UNIT_READS = [
  /^jobs\?status=(?:open|pending_approval)&limit=100$/,
  /^jobs\/[0-9a-f-]{36}\/pipeline\?limit_per_stage=1$/,
  /^scorecard-requests\?status=requested&limit=100$/,
];

/** What waits for the user that belongs to no unit. */
const OTHER_READS = [/^v1\/me\/offer-approvals$/, /^v1\/privacy-requests$/];

/**
 * The requests the Overview has sent so far, whichever of the user's units is active: a scenario that opens `/`
 * declares them to the API request audit (AC-G6).
 */
export function overviewRequests(monitor: PageMonitor): string[] {
  return requestsOfOwnUnits(monitor, UNIT_READS, OTHER_READS);
}
