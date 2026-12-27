import type { PageMonitor } from "./audits";

const UNIT = "v1/business-units/[0-9a-f-]{36}";

/** The Overview's reads: the open jobs with their boards' counts, and what waits for the user. */
const OVERVIEW_READS = [
  new RegExp(`^${UNIT}/jobs\\?status=(?:open|pending_approval)&limit=100$`),
  new RegExp(`^${UNIT}/jobs/[0-9a-f-]{36}/pipeline\\?limit_per_stage=1$`),
  new RegExp(`^${UNIT}/scorecard-requests\\?status=requested&limit=100$`),
  /^v1\/me\/offer-approvals$/,
  /^v1\/privacy-requests(?:\?.*)?$/,
];

/**
 * The requests the Overview has sent so far, whichever unit is active: a scenario that opens `/`
 * declares them to the API request audit (AC-G6).
 */
export function overviewRequests(monitor: PageMonitor): string[] {
  return monitor
    .apiRequests()
    .filter((url) => OVERVIEW_READS.some((read) => read.test(url.slice(monitor.apiBase.length))));
}
