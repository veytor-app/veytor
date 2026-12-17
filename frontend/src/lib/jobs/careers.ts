import { queryOptions } from "@tanstack/react-query";

import { createApiClient } from "../api-client";
import type { components } from "../api-types.gen";
import { countriesQueryOptions } from "../business-units";

export type PublicJobSummary = components["schemas"]["PublicJobSummaryBody"];
export type PublicJob = components["schemas"]["PublicJobBody"];

export const CAREERS_QUERY_KEY = ["careers"] as const;

const publicClient = createApiClient({
  baseUrl: import.meta.env.VITE_API_BASE_URL,
  fetch: (request) => fetch(request, { credentials: "omit", cache: "no-store" }),
});

export const careersCountriesQueryOptions = () => countriesQueryOptions(publicClient);

const JOBS_PATH = "/v1/public/organizations/{organization_slug}/jobs";
const publicCache = { gcTime: 0, staleTime: 0 } as const;

export function careersQueryOptions(organizationSlug: string) {
  return queryOptions({
    ...publicCache,
    queryKey: [...CAREERS_QUERY_KEY, organizationSlug, "list"],
    queryFn: async ({ signal }) => {
      const items: PublicJobSummary[] = [];
      const path = { organization_slug: organizationSlug };
      const first = await publicClient.GET(JOBS_PATH, { params: { path }, signal });
      items.push(...first.items);
      let cursor = first.next_cursor;
      while (cursor) {
        const page = await publicClient.GET(JOBS_PATH, { params: { path, query: { cursor } }, signal });
        items.push(...page.items);
        cursor = page.next_cursor;
      }
      return { organization: first.organization, items };
    },
  });
}

export function publicJobQueryOptions(organizationSlug: string, jobId: string) {
  return queryOptions({
    ...publicCache,
    queryKey: [...CAREERS_QUERY_KEY, organizationSlug, "job", jobId],
    queryFn: ({ signal }) =>
      publicClient.GET(`${JOBS_PATH}/{job_id}`, {
        params: { path: { organization_slug: organizationSlug, job_id: jobId } },
        signal,
      }),
  });
}
