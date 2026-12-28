import type { PageMonitor } from "./audits";
import { requestsOfOwnUnits } from "./unit-reads";

/** `GET /v1/business-units/{id}/jobs?limit=100`, each page of it, as the Jobs page lists the active unit's jobs. */
const JOBS_LIST = /^jobs\?(?:status=[a-z_]+&)?limit=100(?:&cursor=[^&]+)?$/;

/**
 * The jobs list requests the page has sent so far (job requisitions spec §9 S5): `/jobs` lists the
 * active business unit's jobs, so a scenario that opens it declares these calls to the API request
 * audit (AC-G6), whichever of the user's units is active.
 */
export function jobsListRequests(monitor: PageMonitor): string[] {
  return requestsOfOwnUnits(monitor, [JOBS_LIST]);
}
