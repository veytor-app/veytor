import { queryOptions } from "@tanstack/react-query";

import { apiClient, isApiError, isWriteOutcomeUnknown } from "./api-client";
import type { components } from "./api-types.gen";

type Schema = components["schemas"];
export type CareerDocument = Schema["CareerSiteDocument"];
export type CareerBlock = Schema["CareerSiteBlock"];
export type CareerRevision = Schema["CareerSiteRevision"];
export type CareerSettings = Schema["CareerSiteSettings"];
export type CareerTheme = Schema["PublicCareerSiteTheme"];
export type CareerLanguage = Schema["JobLanguageName"];
export type CareerHistoryItem = Schema["CareerSiteRevisionListItem"];
export type CareerVertical = Schema["IndustryVertical"];
export type CareerInspiration = Schema["CareerSiteInspirationItem"];

export const careerInspirations = (vertical: CareerVertical, language: CareerLanguage) =>
  queryOptions({
    queryKey: ["career-inspirations", vertical, language],
    queryFn: ({ signal }) =>
      apiClient.GET("/v1/career-site/inspirations", { params: { query: { vertical, language } }, signal }),
  });

const path = "/v1/business-units/{business_unit_id}/career-site";
const params = (unit: string) => ({ path: { business_unit_id: unit } });
export const careerKey = (unit: string) => ["career-site", unit] as const;

export const careerSettings = (unit: string) =>
  queryOptions({
    queryKey: [...careerKey(unit), "settings"],
    queryFn: ({ signal }) => apiClient.GET(path, { params: params(unit), signal }),
  });

export const careerRevision = (unit: string, id: string) =>
  queryOptions({
    queryKey: [...careerKey(unit), "revision", id],
    queryFn: ({ signal }) =>
      apiClient.GET(`${path}/revisions/{revision_id}`, {
        params: { path: { business_unit_id: unit, revision_id: id } },
        signal,
      }),
  });

export const careerHistory = (unit: string) =>
  queryOptions({
    queryKey: [...careerKey(unit), "history"],
    queryFn: async ({ signal }) => {
      const items: CareerHistoryItem[] = [];
      let cursor: string | undefined;
      do {
        const page = await apiClient.GET(`${path}/revisions`, {
          params: { ...params(unit), query: { cursor } },
          signal,
        });
        items.push(...page.items);
        cursor = page.next_cursor ?? undefined;
      } while (cursor);
      return items;
    },
  });

export const generateCareer = (unit: string, body: Schema["GenerateCareerSiteRevision"]) =>
  apiClient.POST(`${path}/revisions/generate`, { params: params(unit), body });
export const saveCareer = (unit: string, body: Schema["SaveCareerSiteRevision"]) =>
  apiClient.POST(`${path}/revisions`, { params: params(unit), body });
export const saveCareerSlug = (unit: string, career_site_slug: string) =>
  apiClient.PATCH(path, { params: params(unit), body: { career_site_slug } });
export const publishCareer = (unit: string, revision: string, expected_published_revision_id: string | null) =>
  apiClient.POST(`${path}/revisions/{revision_id}/publish`, {
    params: { path: { business_unit_id: unit, revision_id: revision } },
    body: { expected_published_revision_id },
  });

/** A failed AI provider stored nothing, although its `502` alone would not say so. */
export const isCareerWriteOutcomeUnknown = (error: unknown) =>
  isWriteOutcomeUnknown(error) && !(isApiError(error) && error.type.endsWith(":upstream-failed"));
