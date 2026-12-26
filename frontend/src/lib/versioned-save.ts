/**
 * The settings saves that replace a whole configuration and carry the version the edit started from
 * (multi-tenant workspaces spec §7.9, ADR 0022 §2 to §4).
 */
import { isApiError } from "./api-client";
import { isCandidateWriteOutcomeUnknown } from "./candidates";
import { ENCRYPTION_NOT_CONFIGURED_TYPE } from "./llm-credentials";

export const LLM_CREDENTIALS_CHANGED_TYPE = "urn:talvoro:problem:llm-credentials-changed";
export const SSO_CONFIGURATION_CHANGED_TYPE = "urn:talvoro:problem:sso-configuration-changed";

/** The configuration is not the one the save was made from. Nothing was stored by this save. */
export function isOutdatedSave(error: unknown): boolean {
  return (
    isApiError(error) && (error.type === LLM_CREDENTIALS_CHANGED_TYPE || error.type === SSO_CONFIGURATION_CHANGED_TYPE)
  );
}

/** Nobody knows whether the server stored the save. A server that cannot store secrets stored none. */
export function isSaveOutcomeUnknown(error: unknown): boolean {
  return isCandidateWriteOutcomeUnknown(error) && !(isApiError(error) && error.type === ENCRYPTION_NOT_CONFIGURED_TYPE);
}

/**
 * The form after an out-of-date save: what the person changed since `before`, and what is `stored`
 * now in every other member. All three are form values built by the same function.
 */
export function rebase<Values extends object>(before: Values, mine: Values, stored: Values): Values {
  return Object.fromEntries(
    (Object.keys(stored) as (keyof Values)[]).map((name) => [
      name,
      JSON.stringify(mine[name]) === JSON.stringify(before[name]) ? stored[name] : mine[name],
    ]),
  ) as Values;
}
