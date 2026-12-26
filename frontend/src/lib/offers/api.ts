import { infiniteQueryOptions, onlineManager, type QueryClient, queryOptions } from "@tanstack/react-query";

import { apiClient, isApiError } from "@/lib/api-client";
import type { components } from "@/lib/api-types.gen";
import { backgroundHeaders, liveReads } from "@/lib/background-reads";

type Schema = components["schemas"];
export type Offer = Schema["Offer"];
export type OfferStatus = Schema["OfferStatus"];
export type OfferFields = Schema["OfferFields"];

export const OFFER_STATUSES = [
  "draft",
  "pending_approver",
  "approved",
  "sent_to_candidate",
  "accepted",
  "declined",
  "withdrawn",
] as const satisfies readonly OfferStatus[];

/** An offer that still holds its opening; an application has at most one. */
export function isLive(status: OfferStatus): boolean {
  return status !== "declined" && status !== "withdrawn";
}

/** The offers page spans units: My approvals is open to an approver whatever the active unit. */
export const OFFERS_PAGE_ACCESS = { unit: "offers.read", orAnyUnit: "offers.approve" } as const;

export const OFFERS_QUERY_KEY = ["offers"] as const;

export function applicationOffersQuery(unit: string, application: string) {
  return queryOptions({
    ...liveReads,
    queryKey: [...OFFERS_QUERY_KEY, unit, "application", application],
    queryFn: async (context) => {
      const { signal, client, queryKey } = context;
      try {
        return await apiClient.GET("/v1/business-units/{business_unit_id}/applications/{application_id}/offers", {
          params: { path: { business_unit_id: unit, application_id: application } },
          signal,
          ...backgroundHeaders(context),
        });
      } catch (error) {
        // A refusal drops what was read before, so that a later failure cannot put it back on screen.
        if (isApiError(error) && [401, 403, 404].includes(error.status)) {
          client.getQueryCache().find({ queryKey, exact: true })?.setState({ data: undefined });
        }
        throw error;
      }
    },
  });
}

export function unitOffersQuery(unit: string, status: OfferStatus | undefined) {
  return infiniteQueryOptions({
    ...liveReads,
    queryKey: [...OFFERS_QUERY_KEY, unit, "list", status ?? "all"],
    initialPageParam: null as string | null,
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/offers", {
        params: {
          path: { business_unit_id: unit },
          query: { ...(status ? { status } : {}), ...(context.pageParam ? { cursor: context.pageParam } : {}) },
        },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
    getNextPageParam: (page) => page.next_cursor ?? undefined,
  });
}

/** Offers of every unit that wait for the signed-in user's decision. */
export function myApprovalsQuery(user: string) {
  return infiniteQueryOptions({
    ...liveReads,
    queryKey: [...OFFERS_QUERY_KEY, "mine", user],
    initialPageParam: null as string | null,
    queryFn: (context) =>
      apiClient.GET("/v1/me/offer-approvals", {
        params: { query: context.pageParam ? { cursor: context.pageParam } : {} },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
    getNextPageParam: (page) => page.next_cursor ?? undefined,
  });
}

export function membersQuery(unit: string) {
  return queryOptions({
    ...liveReads,
    queryKey: [...OFFERS_QUERY_KEY, unit, "members"],
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/members", {
        params: { path: { business_unit_id: unit } },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

/** Organization roles with every unit, and hiring managers, hold `offers.approve` (spec §7.1). */
export function mayApproveOffers(member: Pick<Schema["MemberBody"], "access">): boolean {
  return member.access === "organization" || member.access === "hiring_manager";
}

/** Offline, a write sends nothing: a request without a response reads as an unknown outcome. */
function offline() {
  return onlineManager.isOnline() ? undefined : Promise.reject(new Error("Offline: nothing was sent"));
}

export function createOffer(unit: string, application: string, opening: string) {
  return (
    offline() ??
    apiClient.POST("/v1/business-units/{business_unit_id}/applications/{application_id}/offers", {
      params: { path: { business_unit_id: unit, application_id: application } },
      body: { job_opening_id: opening },
    })
  );
}

export function updateOffer(unit: string, offer: string, body: OfferFields) {
  return (
    offline() ??
    apiClient.PATCH("/v1/business-units/{business_unit_id}/offers/{offer_id}", {
      params: { path: { business_unit_id: unit, offer_id: offer } },
      body,
    })
  );
}

export type OfferAction =
  | { action: "submit" | "recall" | "reopen" | "withdraw" | "send" | "resend" | "share" }
  | { action: "approve"; recipientTag: string }
  | { action: "reject"; comment: string };

export function runOfferAction(
  unit: string,
  offer: Pick<Offer, "id" | "revision">,
  request: OfferAction,
): Promise<Offer | Schema["SharedOffer"]> {
  const refused = offline();
  if (refused) return refused;
  const params = { path: { business_unit_id: unit, offer_id: offer.id } };
  switch (request.action) {
    case "approve":
      return apiClient.POST("/v1/business-units/{business_unit_id}/offers/{offer_id}/approve", {
        params,
        body: { revision: offer.revision, recipient_tag: request.recipientTag },
      });
    case "reject":
      return apiClient.POST("/v1/business-units/{business_unit_id}/offers/{offer_id}/reject", {
        params,
        body: { revision: offer.revision, comment: request.comment },
      });
    case "send":
    case "resend":
      return apiClient.POST(`/v1/business-units/{business_unit_id}/offers/{offer_id}/${request.action}`, {
        params,
        body: {},
      });
    case "share":
      // The plain share only: it never names a `contact` (spec §7.6, no phone-bound dispatch in v1).
      return apiClient.POST("/v1/business-units/{business_unit_id}/offers/{offer_id}/share", { params, body: {} });
    default:
      return apiClient.POST(`/v1/business-units/{business_unit_id}/offers/{offer_id}/${request.action}`, { params });
  }
}

export function refreshOffers(client: QueryClient) {
  return client.invalidateQueries({ queryKey: OFFERS_QUERY_KEY });
}
