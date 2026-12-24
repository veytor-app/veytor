/**
 * The signed-in candidate's applications (resume parsing and matching spec §7.10). The API alone
 * decides what a session may see: a phone session never gets an evaluation.
 */
import { queryOptions } from "@tanstack/react-query";

import type { components } from "./api-types.gen";
import { isSignedOutOfPortal, PORTAL_ME_QUERY_KEY, portalClient } from "./portal";

export type PortalApplication = components["schemas"]["PortalApplication"];
export type PortalEvaluation = components["schemas"]["PortalEvaluation"];

/**
 * Under the overview's key, so invalidating or resetting the overview reaches these, and leaving
 * the portal drops them. Writing the overview's data does not: whoever does that after a change
 * that can withdraw an evaluation resets this prefix.
 */
export const PORTAL_APPLICATIONS_QUERY_KEY = [...PORTAL_ME_QUERY_KEY, "applications"] as const;

/** An evaluation can be withdrawn at any time, so a read is never fresh. */
export function portalApplicationsQueryOptions(sessionReference: string) {
  return queryOptions({
    queryKey: [...PORTAL_APPLICATIONS_QUERY_KEY, sessionReference] as const,
    staleTime: 0,
    gcTime: 0,
    retry: (count, error) => !isSignedOutOfPortal(error) && count < 2,
    queryFn: ({ signal }) => portalClient.GET("/v1/portal/applications", { signal }),
  });
}
