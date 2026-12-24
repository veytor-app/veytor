import { useState } from "react";

import { queryOptions, type UseQueryResult } from "@tanstack/react-query";

import { createApiClient, isApiError } from "../api-client";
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

export function careersQueryOptions(organizationSlug: string, site?: string, country?: string, department?: string) {
  const filters = { career_site: site, country_code: country, department };

  return queryOptions({
    ...publicCache,
    queryKey: [...CAREERS_QUERY_KEY, organizationSlug, "list", site, country, department],
    queryFn: async ({ signal }) => {
      const items: PublicJobSummary[] = [];
      const path = { organization_slug: organizationSlug };
      const first = await publicClient.GET(JOBS_PATH, { params: { path, query: filters }, signal });
      items.push(...first.items);
      let cursor = first.next_cursor;
      while (cursor) {
        const page = await publicClient.GET(JOBS_PATH, { params: { path, query: { ...filters, cursor } }, signal });
        items.push(...page.items);
        cursor = page.next_cursor;
      }
      return { organization: first.organization, items, facets: first.facets };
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

export function publicCareerSites(organizationSlug: string) {
  return queryOptions({
    ...publicCache,
    queryKey: [...CAREERS_QUERY_KEY, organizationSlug, "sites"],
    queryFn: ({ signal }) =>
      publicClient.GET("/v1/public/organizations/{organization_slug}/career-sites", {
        params: { path: { organization_slug: organizationSlug } },
        signal,
      }),
  });
}

export function publicCareerSite(organizationSlug: string, site: string) {
  return queryOptions({
    ...publicCache,
    queryKey: [...CAREERS_QUERY_KEY, organizationSlug, "site", site],
    queryFn: ({ signal }) =>
      publicClient.GET("/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}", {
        params: { path: { organization_slug: organizationSlug, career_site_slug: site } },
        signal,
      }),
  });
}

/**
 * The data a public page may show. What it has read stays through a refetch that fails for a
 * transient reason, so the visitor keeps their place; a `404` withdraws it until a later read
 * succeeds, also when another failure follows the `404`.
 */
export function usePublishedData<T>({
  data,
  error,
  dataUpdatedAt,
}: Pick<UseQueryResult<T>, "data" | "error" | "dataUpdatedAt">): T | undefined {
  const notFound = isApiError(error) && error.status === 404;
  const [withdrawnAt, setWithdrawnAt] = useState<number>();
  if (notFound && data !== undefined && withdrawnAt !== dataUpdatedAt) setWithdrawnAt(dataUpdatedAt);
  return notFound || withdrawnAt === dataUpdatedAt ? undefined : data;
}
