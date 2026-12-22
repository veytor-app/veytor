/**
 * The organization's Enterprise license (enterprise license spec §7.2, §9 S3). Every Enterprise
 * affordance is decided by `Me.enterprise_modules` through `hasEnterpriseModule`; the status of
 * `GET /v1/license` is only for the License page.
 */
import { queryOptions } from "@tanstack/react-query";

import { type ApiClient, apiClient } from "./api-client";
import type { components } from "./api-types.gen";

export type EnterpriseModule = components["schemas"]["EnterpriseModule"];
export type LicenseStatus = components["schemas"]["LicenseStatus"];
export type License = components["schemas"]["License"];

/** The modules in the order of spec §6.5. */
export const ENTERPRISE_MODULES: readonly EnterpriseModule[] = [
  "sso_saml",
  "white_label_rpo",
  "outcome_ledger",
  "enterprise_country_packs",
  "advanced_compliance_exports",
];

/** Whether the license of the signed-in user's organization allows `module` now. */
export function hasEnterpriseModule(
  me: { enterprise_modules: readonly EnterpriseModule[] } | undefined,
  module: EnterpriseModule,
): boolean {
  return me?.enterprise_modules.includes(module) ?? false;
}

export const LICENSE_QUERY_KEY = ["license"] as const;

/** `GET /v1/license`. Needs `license.read`. */
export function licenseQueryOptions(client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: LICENSE_QUERY_KEY,
    queryFn: async ({ signal }) => client.GET("/v1/license", { signal }),
  });
}
