/**
 * The candidate screening page's API call (screening spec §7.13). The link token is kept in
 * memory only and travels only in a request header.
 */
import { type ApiClient, ApiError, createApiClient } from "./api-client";
import type { components } from "./api-types.gen";
import { isRefusedLink } from "./offer-page";

export type CurrentScreening = components["schemas"]["CurrentScreening"];

export type ScreeningPageView = { kind: "screening"; screening: CurrentScreening } | { kind: "invalid" };

export async function loadScreeningPage(
  token: string | null,
  signal?: AbortSignal,
  client: ApiClient = createApiClient({ baseUrl: import.meta.env.VITE_API_BASE_URL }),
): Promise<ScreeningPageView> {
  if (!token) return { kind: "invalid" };
  try {
    const screening = await client.GET("/v1/screening/current", {
      params: { header: { Authorization: `Screening ${token}` } },
      signal,
    });
    if (!screening) throw new ApiError({ type: "about:blank", title: "Empty response", status: 502 });
    return { kind: "screening", screening };
  } catch (error) {
    if (!isRefusedLink(error)) throw error;
    return { kind: "invalid" };
  }
}
