import { QueryClient } from "@tanstack/react-query";

import { isApiError } from "./api-client";

/** Data counts as fresh for 30 seconds, so moving between pages does not refetch it at once. */
export const QUERY_STALE_TIME_MS = 30_000;
/** A failed query is retried at most twice. */
export const QUERY_MAX_RETRIES = 2;

/**
 * Retries failures that may pass on a second try (network errors, 408, 429, and 5xx) and never
 * retries other client errors: a 401, 403, 404, or 422 stays the same however often it is sent.
 */
export function shouldRetryQuery(failureCount: number, error: unknown): boolean {
  if (failureCount >= QUERY_MAX_RETRIES) {
    return false;
  }
  if (!isApiError(error)) {
    return true;
  }
  const { status } = error;
  return status === 0 || status === 408 || status === 429 || status >= 500;
}

/**
 * The app's React Query client (spec section 8 rule 5). React Query is the only server-state
 * store. Mutations are never retried: repeating a write is not always safe.
 *
 * Mutations also run while the browser is offline, so an action fails at once with its normal
 * error. React Query's default would pause it and send it on reconnect, perhaps after the person
 * has left the page. Queries keep the default.
 */
export function createQueryClient(): QueryClient {
  return new QueryClient({
    defaultOptions: {
      queries: { staleTime: QUERY_STALE_TIME_MS, retry: shouldRetryQuery },
      mutations: { retry: false, networkMode: "always" },
    },
  });
}
