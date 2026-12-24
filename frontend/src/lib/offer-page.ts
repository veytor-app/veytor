/**
 * The candidate offer page's API calls (offers spec §7.6). The link token stays in this tab's
 * `sessionStorage` and travels only in a request header.
 */
import { type ApiClient, ApiError, createApiClient, isApiError } from "./api-client";
import type { components } from "./api-types.gen";

type Schema = components["schemas"];
export type OfferState = Schema["OfferState"];
export type ExpiredOfferState = Schema["ExpiredOfferState"];
export type AcceptOffer = Schema["AcceptOfferRequest"];
export type DeclineOffer = Schema["DeclineOfferRequest"];
export type DeclineReason = Schema["OfferDeclineReason"];

export const DECLINE_REASONS: readonly DeclineReason[] = [
  "compensation",
  "accepted_other_offer",
  "role_or_scope",
  "location_or_remote",
  "start_date",
  "personal",
  "other",
];

export type OfferPageView =
  | { kind: "offer"; offer: OfferState }
  | { kind: "expired"; offer: ExpiredOfferState }
  | { kind: "invalid" };

const TOKEN_KEY = "veytor.offer.token";

// Holds the token for this page when the browser refuses storage.
let memory: string | null = null;

function keptToken(): string | null {
  try {
    return window.sessionStorage.getItem(TOKEN_KEY) ?? memory;
  } catch {
    return memory;
  }
}

/**
 * The tab's link token: the one of the link just opened, or the kept one. An empty string is a
 * broken link: it replaces the kept token, like every other link.
 */
export function offerToken(fromLink: string | null): string | null {
  if (typeof window === "undefined") return null;
  if (fromLink === null) return keptToken();
  memory = fromLink;
  try {
    window.sessionStorage.setItem(TOKEN_KEY, fromLink);
  } catch {
    // The token then lasts until the page is closed or reloaded.
  }
  return fromLink;
}

export function isRefusedLink(error: unknown): boolean {
  return isApiError(error) && error.type === "urn:talvoro:problem:invalid-token";
}

/** The answer may or may not have been recorded, so the same request is safe to send again. */
export function isLostAnswer(error: unknown): boolean {
  return isApiError(error) && (error.status === 0 || error.status >= 500);
}

export function offerPageApi(
  token: string,
  client: ApiClient = createApiClient({ baseUrl: import.meta.env.VITE_API_BASE_URL }),
) {
  const params = () => ({ header: { Authorization: `Offer ${token}` } });

  return {
    async load(signal?: AbortSignal): Promise<OfferPageView> {
      try {
        const offer = await client.GET("/v1/offers/current", { params: params(), signal });
        if (!offer) throw new ApiError({ type: "about:blank", title: "Empty response", status: 502 });
        return "letter" in offer ? { kind: "offer", offer } : { kind: "expired", offer };
      } catch (error) {
        if (!isRefusedLink(error)) throw error;
        return { kind: "invalid" };
      }
    },
    accept: (body: AcceptOffer) => client.POST("/v1/offers/current/accept", { params: params(), body }),
    decline: (body: DeclineOffer) => client.POST("/v1/offers/current/decline", { params: params(), body }),
  };
}

export type OfferPageApi = ReturnType<typeof offerPageApi>;
