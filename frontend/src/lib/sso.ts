/**
 * Single sign-on with OpenID Connect (multi-tenant workspaces spec §9.2, §11 S11b), through the
 * generated client. The edition and the sign-in start are public routes; the configuration is the
 * owner's (`sso.manage`, Enterprise build only). The API never returns the client secret, only
 * whether one is stored, and the app never keeps one: the secret the owner types goes into one
 * `PUT` body and nowhere else (no cache, no storage, no log).
 */
import { type QueryClient, queryOptions } from "@tanstack/react-query";

import { type ApiClient, apiClient, isApiError } from "./api-client";
import type { components } from "./api-types.gen";
import { bindToIdentity } from "./session";

export type SsoConfiguration = components["schemas"]["SsoConfiguration"];
export type PutSsoConfiguration = components["schemas"]["PutSsoConfiguration"];
export type EditionName = components["schemas"]["EditionName"];

export const EDITION_QUERY_KEY = ["edition"] as const;
export const SSO_CONFIGURATION_QUERY_KEY = ["sso-configuration"] as const;

/** `400`: SSO cannot start for this organization and email. One body for every cause (spec §9.2.3). */
export const SSO_NOT_AVAILABLE_TYPE = "urn:talvoro:problem:sso-not-available";
/** `503`: the server has no `SECRETS_ENCRYPTION_KEYS`, so it cannot store a secret (spec §4). */
export const ENCRYPTION_NOT_CONFIGURED_TYPE = "urn:talvoro:problem:encryption-not-configured";

/** The results the callback puts in `/auth/sign-in?sso_error=` (spec §9.2.4). */
export const SSO_ERRORS = ["cancelled", "expired", "no_account", "failed"] as const;
export type SsoErrorResult = (typeof SSO_ERRORS)[number];

export function parseSsoError(value: unknown): SsoErrorResult | undefined {
  return SSO_ERRORS.find((result) => result === value);
}

/** The longest values the API accepts (spec §9.2.2). */
export const MAX_ISSUER_CHARS = 2048;
export const MAX_CLIENT_ID_CHARS = 255;
export const MAX_CLIENT_SECRET_CHARS = 1024;
export const MAX_ALLOWED_DOMAINS = 20;

/** The form fields a server validation error can point at. */
export const SSO_FIELDS = ["issuer", "client_id", "client_secret", "allowed_email_domains"] as const;
export type SsoField = (typeof SSO_FIELDS)[number];

/** `GET /v1/edition`: public, so the sign-in page knows whether to offer SSO. */
export function editionQueryOptions(client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: EDITION_QUERY_KEY,
    queryFn: async ({ signal }): Promise<EditionName> => (await client.GET("/v1/edition", { signal })).edition,
    staleTime: 5 * 60_000,
  });
}

/** `GET /v1/sso/oidc`: the configuration without the secret, or `null` when there is none (`404`). */
export function ssoConfigurationQueryOptions(client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: SSO_CONFIGURATION_QUERY_KEY,
    queryFn: async ({ signal }): Promise<SsoConfiguration | null> => {
      try {
        return await client.GET("/v1/sso/oidc", { signal });
      } catch (error) {
        if (isApiError(error) && error.status === 404) {
          return null;
        }
        throw error;
      }
    },
  });
}

/** `PUT /v1/sso/oidc`: replaces the configuration; the answer becomes the cached one. */
export async function saveSsoConfiguration(
  queryClient: QueryClient,
  body: PutSsoConfiguration,
  client: ApiClient = apiClient,
): Promise<SsoConfiguration> {
  const sameIdentity = bindToIdentity();
  const saved = await client.PUT("/v1/sso/oidc", { body });
  sameIdentity(() => queryClient.setQueryData(SSO_CONFIGURATION_QUERY_KEY, saved));
  return saved;
}

/** `DELETE /v1/sso/oidc`: the organization has no configuration any more. */
export async function removeSsoConfiguration(queryClient: QueryClient, client: ApiClient = apiClient): Promise<void> {
  const sameIdentity = bindToIdentity();
  await client.DELETE("/v1/sso/oidc");
  sameIdentity(() => queryClient.setQueryData(SSO_CONFIGURATION_QUERY_KEY, null));
}

/** `POST /v1/auth/sso/start`: the URL of the identity provider's sign-in page. */
export async function startSso(
  body: components["schemas"]["StartSso"],
  client: ApiClient = apiClient,
): Promise<string> {
  return (await client.POST("/v1/auth/sso/start", { body })).authorization_url;
}

/** An email domain as the API stores it: trimmed, lowercase, without one trailing dot. */
export function normalizeDomain(value: string): string {
  return value.trim().toLowerCase().replace(/\.$/, "");
}

/** A DNS name with at least two labels and no wildcard, ASCII only (spec §9.2.2 rule 4). */
const DOMAIN_PATTERN = /^(?=.{1,253}$)(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;

export function isValidDomain(domain: string): boolean {
  return DOMAIN_PATTERN.test(domain);
}

/** What the secret field means for the form's current values, by the API's rule (spec §9.2.2, P12). */
export type SecretRule = { kind: "required"; identityChanged: boolean } | { kind: "optional" };

/** The identity of a provider client: its issuer and client ID, as the API compares them. */
export type ProviderClient = { issuer: string; client_id: string };

export function secretRule(stored: SsoConfiguration | null, next: ProviderClient): SecretRule {
  if (stored === null) {
    return { kind: "required", identityChanged: false };
  }
  const changed = stored.issuer !== next.issuer.trim() || stored.client_id !== next.client_id;
  if (changed || !stored.client_secret_set) {
    return { kind: "required", identityChanged: changed };
  }
  return { kind: "optional" };
}

/** The form's values, as typed. */
export type SsoFormValues = {
  issuer: string;
  client_id: string;
  client_secret: string;
  allowed_email_domains: string[];
  enabled: boolean;
};

/** The `PUT` body for the form's values: an empty secret is left out, so the API keeps the stored one. */
export function putBody(values: SsoFormValues): PutSsoConfiguration {
  const secret = values.client_secret;
  return {
    issuer: values.issuer.trim(),
    client_id: values.client_id,
    allowed_email_domains: values.allowed_email_domains,
    enabled: values.enabled,
    ...(secret === "" ? {} : { client_secret: secret }),
  };
}

/** The form's starting values: the stored configuration, never a secret, or an empty form. */
export function formValuesOf(stored: SsoConfiguration | null): SsoFormValues {
  return {
    issuer: stored?.issuer ?? "",
    client_id: stored?.client_id ?? "",
    client_secret: "",
    allowed_email_domains: stored?.allowed_email_domains ?? [],
    enabled: stored?.enabled ?? true,
  };
}
