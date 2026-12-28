/**
 * Business units, countries, and roles through the generated client (multi-tenant workspaces spec
 * §7.6, §7.8, §11 S5). React Query keeps the answers; every write refreshes the unit list and the
 * session, because `Me` lists the units the switcher offers.
 */
import { type QueryClient, queryOptions } from "@tanstack/react-query";

import { type ApiClient, type ApiError, apiClient } from "./api-client";
import type { components } from "./api-types.gen";
import { backgroundHeaders, liveReads } from "./background-reads";
import { SESSION_QUERY_KEY } from "./session";

export type BusinessUnit = components["schemas"]["BusinessUnitBody"];
export type Country = components["schemas"]["Country"];
export type CreateBusinessUnit = components["schemas"]["CreateBusinessUnit"];
export type UpdateBusinessUnit = components["schemas"]["UpdateBusinessUnit"];
export type DistanceUnit = components["schemas"]["DistanceUnitName"];
export type RoleMatrix = components["schemas"]["RoleMatrix"];
export type UnitMember = components["schemas"]["MemberBody"];

export type IndustryVertical = components["schemas"]["IndustryVertical"];

export const DISTANCE_UNITS: readonly DistanceUnit[] = ["km", "mi"];

export const INDUSTRY_VERTICALS = [
  "tech_startup",
  "logistics_supply_chain",
  "healthcare",
  "retail_supermarkets",
  "banking_fintech",
  "hr_consulting",
  "energy_utilities",
  "education",
  "manufacturing_industry",
  "real_estate_construction",
  "hospitality_travel",
  "corporate_services",
  "other",
] as const satisfies readonly IndustryVertical[];

/** The API's limits of a unit's public profile (career builder spec §5.1). */
export const MAX_COMPANY_SUMMARY_CHARS = 1000;
export const MAX_WEBSITE_URL_CHARS = 512;

/** A request a signed-in user may not make: their role does not grant the permission (spec §4). */
export const FORBIDDEN_TYPE = "urn:talvoro:problem:forbidden";
/** The request breaks an invariant, such as a unit name already in use (spec §4). */
export const CONFLICT_TYPE = "urn:talvoro:problem:conflict";
/** One or more fields are invalid; each item of `errors` has a pointer and, usually, a code. */
export const VALIDATION_FAILED_TYPE = "urn:talvoro:problem:validation-failed";

export const BUSINESS_UNITS_QUERY_KEY = ["business-units"] as const;
export const COUNTRIES_QUERY_KEY = ["countries"] as const;
export const ROLES_QUERY_KEY = ["roles"] as const;

/** `GET /v1/business-units?include_archived=true`: every unit, for `business_units.manage`. */
export function businessUnitsQueryOptions(client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: BUSINESS_UNITS_QUERY_KEY,
    queryFn: async ({ signal }) =>
      (await client.GET("/v1/business-units", { params: { query: { include_archived: true } }, signal }))
        .business_units,
  });
}

/**
 * `GET /v1/business-units/{id}`: one unit, through the API's business unit scope (spec §7.2). A
 * unit of another organization is `404`, the same as one that does not exist; a unit of the
 * caller's organization they may not read is `403` (spec §4 "Existence is private").
 */
export function businessUnitQueryOptions(businessUnitId: string, client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: [...BUSINESS_UNITS_QUERY_KEY, businessUnitId],
    queryFn: ({ signal }) =>
      client.GET("/v1/business-units/{business_unit_id}", {
        params: { path: { business_unit_id: businessUnitId } },
        signal,
      }),
  });
}

/** `GET /v1/business-units/{id}/members`: the people who can act in the unit (spec §7.6). */
export function businessUnitMembersQueryOptions(businessUnitId: string, client: ApiClient = apiClient) {
  return queryOptions({
    ...liveReads,
    queryKey: [...BUSINESS_UNITS_QUERY_KEY, businessUnitId, "members"],
    queryFn: async (context) =>
      (
        await client.GET("/v1/business-units/{business_unit_id}/members", {
          params: { path: { business_unit_id: businessUnitId } },
          signal: context.signal,
          ...backgroundHeaders(context),
        })
      ).members,
  });
}

/** `GET /v1/countries`: public reference data that only changes with a new API release. */
export function countriesQueryOptions(client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: COUNTRIES_QUERY_KEY,
    queryFn: async ({ signal }) => (await client.GET("/v1/countries", { signal })).countries,
    staleTime: Number.POSITIVE_INFINITY,
  });
}

/** `GET /v1/roles`: the fixed role matrix (spec §6). */
export function rolesQueryOptions(client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: ROLES_QUERY_KEY,
    queryFn: ({ signal }) => client.GET("/v1/roles", { signal }),
    staleTime: Number.POSITIVE_INFINITY,
  });
}

/** After a write: the settings list and the session's units (the switcher and the Overview). */
async function refreshUnits(queryClient: QueryClient): Promise<void> {
  await Promise.all([
    queryClient.invalidateQueries({ queryKey: BUSINESS_UNITS_QUERY_KEY }),
    queryClient.invalidateQueries({ queryKey: SESSION_QUERY_KEY }),
  ]);
}

export async function createBusinessUnit(
  queryClient: QueryClient,
  body: CreateBusinessUnit,
  client: ApiClient = apiClient,
): Promise<BusinessUnit> {
  const unit = await client.POST("/v1/business-units", { body });
  await refreshUnits(queryClient);
  return unit;
}

export async function updateBusinessUnit(
  queryClient: QueryClient,
  businessUnitId: string,
  body: UpdateBusinessUnit,
  client: ApiClient = apiClient,
): Promise<BusinessUnit> {
  const unit = await client.PATCH("/v1/business-units/{business_unit_id}", {
    params: { path: { business_unit_id: businessUnitId } },
    body,
  });
  await refreshUnits(queryClient);
  return unit;
}

export async function setBusinessUnitArchived(
  queryClient: QueryClient,
  businessUnitId: string,
  archived: boolean,
  client: ApiClient = apiClient,
): Promise<BusinessUnit> {
  const init = { params: { path: { business_unit_id: businessUnitId } } };
  const unit = archived
    ? await client.POST("/v1/business-units/{business_unit_id}/archive", init)
    : await client.POST("/v1/business-units/{business_unit_id}/unarchive", init);
  await refreshUnits(queryClient);
  return unit;
}

/** The form fields a server validation error can point at. */
export const BUSINESS_UNIT_FIELDS = [
  "name",
  "country_code",
  "tax_id",
  "currency_code",
  "distance_unit",
  "is_external_client",
  "industry_vertical",
  "company_summary",
  "website_url",
] as const;
export type BusinessUnitField = (typeof BUSINESS_UNIT_FIELDS)[number];

/** One server validation error on a form field, with its stable code (`tax_id.invalid_checksum`). */
export type ServerFieldError = { field: BusinessUnitField; code: string | undefined };

/**
 * The field errors of a `422 validation-failed` answer that belong to a form field (pointer
 * `/tax_id` is the `tax_id` field). Errors on other members, or on the whole body, are left out:
 * the form shows a general message for them.
 */
export function serverFieldErrors(error: ApiError): ServerFieldError[] {
  if (error.type !== VALIDATION_FAILED_TYPE) {
    return [];
  }
  return (error.errors ?? []).flatMap(({ pointer, code }) => {
    const field = BUSINESS_UNIT_FIELDS.find((name) => pointer === `/${name}`);
    return field ? [{ field, code }] : [];
  });
}
