import { isApiError } from "@/lib/api-client";

/** The translated message a failed sign-in shows, as a key and its values (spec §11 S2, AC 3). */
export type SignInError =
  | { key: "auth.signIn.errors.invalidCredentials" }
  | { key: "auth.signIn.errors.rateLimited"; count: number }
  | { key: "auth.signIn.errors.rateLimitedLater" }
  | { key: "auth.signIn.errors.unavailable" };

/**
 * - `401` (and `422`, a value the API cannot read): one message for every wrong field, so the
 *   page never tells which of organization, email, or password was wrong.
 * - `429`: try again later, in whole minutes from `Retry-After` when the API sends it.
 * - Anything else (network failure, `403`, `5xx`): sign-in is not available right now.
 */
export function signInError(error: unknown): SignInError {
  if (isApiError(error)) {
    if (error.status === 401 || error.status === 422) {
      return { key: "auth.signIn.errors.invalidCredentials" };
    }
    if (error.status === 429) {
      const seconds = error.retryAfterSeconds;
      return seconds
        ? { key: "auth.signIn.errors.rateLimited", count: Math.ceil(seconds / 60) }
        : { key: "auth.signIn.errors.rateLimitedLater" };
    }
  }
  return { key: "auth.signIn.errors.unavailable" };
}

/** The translated message a failed SSO start shows (spec §9.2.3). */
export type SsoStartError =
  | { key: "auth.signIn.sso.errors.notAvailable" }
  | { key: "auth.signIn.sso.errors.providerUnavailable" }
  | { key: "auth.signIn.errors.rateLimited"; count: number }
  | { key: "auth.signIn.errors.rateLimitedLater" }
  | { key: "auth.signIn.errors.unavailable" };

/**
 * - `400 sso-not-available`: SSO is not set up for this organization and email; one answer for
 *   every cause, so it never says which. Password sign-in still works.
 * - `502`: the identity provider could not be reached.
 * - `429`: try again later, as for a password sign-in.
 * - Anything else: sign-in is not available right now.
 */
export function ssoStartError(error: unknown): SsoStartError {
  if (isApiError(error)) {
    if (error.status === 400) {
      return { key: "auth.signIn.sso.errors.notAvailable" };
    }
    if (error.status === 502) {
      return { key: "auth.signIn.sso.errors.providerUnavailable" };
    }
    if (error.status === 429) {
      const seconds = error.retryAfterSeconds;
      return seconds
        ? { key: "auth.signIn.errors.rateLimited", count: Math.ceil(seconds / 60) }
        : { key: "auth.signIn.errors.rateLimitedLater" };
    }
  }
  return { key: "auth.signIn.errors.unavailable" };
}
