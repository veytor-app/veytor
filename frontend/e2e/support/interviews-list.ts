import type { PageMonitor } from "./audits";
import { requestsOfOwnUnits } from "./unit-reads";

/** `GET /v1/business-units/{id}/scorecard-requests?status=…&limit=100`, as /interviews lists the user's own scorecards. */
const SCORECARD_REQUESTS =
  /^scorecard-requests\?(?:status=(?:requested|submitted)&limit=100|limit=100&status=(?:requested|submitted))$/;

/**
 * The scorecard list requests the page has sent so far (pipeline spec §9 S5): `/interviews` asks
 * for the requested and the submitted scorecards of the active business unit.
 */
export function interviewsListRequests(monitor: PageMonitor): string[] {
  return requestsOfOwnUnits(monitor, [SCORECARD_REQUESTS]);
}
