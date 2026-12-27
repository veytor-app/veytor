import { onlineManager, type QueryClient, queryOptions } from "@tanstack/react-query";

import type { ParseKeys } from "i18next";

import { apiClient, isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import type { components } from "@/lib/api-types.gen";
import { backgroundHeaders, liveReads } from "@/lib/background-reads";

type Schema = components["schemas"];
export type CalendarConnection = Schema["CalendarConnection"];
export type CalendarProvider = Schema["CalendarProviderName"];
export type SchedulingLink = Schema["SchedulingLink"];
export type ScheduledInterview = Schema["ScheduledInterview"];
export type CreateSchedulingLink = Schema["CreateSchedulingLink"];

export const SCHEDULING_QUERY_KEY = ["scheduling"] as const;

export function refreshScheduling(client: QueryClient) {
  return client.invalidateQueries({ queryKey: SCHEDULING_QUERY_KEY });
}

export function calendarConnectionQuery(user: string) {
  return queryOptions({
    ...liveReads,
    queryKey: [...SCHEDULING_QUERY_KEY, "connection", user],
    queryFn: (context) =>
      apiClient.GET("/v1/me/calendar-connection", { signal: context.signal, ...backgroundHeaders(context) }),
  });
}

export function myInterviewsQuery(user: string) {
  return queryOptions({
    ...liveReads,
    queryKey: [...SCHEDULING_QUERY_KEY, "mine", user],
    queryFn: (context) => apiClient.GET("/v1/me/interviews", { signal: context.signal, ...backgroundHeaders(context) }),
  });
}

export function schedulingLinksQuery(unit: string, application: string) {
  return queryOptions({
    ...liveReads,
    queryKey: [...SCHEDULING_QUERY_KEY, unit, "links", application],
    queryFn: async (context) => {
      const { signal, client, queryKey } = context;
      try {
        return await apiClient.GET(
          "/v1/business-units/{business_unit_id}/applications/{application_id}/scheduling-links",
          {
            params: { path: { business_unit_id: unit, application_id: application } },
            signal,
            ...backgroundHeaders(context),
          },
        );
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

export function interviewersQuery(unit: string) {
  return queryOptions({
    ...liveReads,
    queryKey: [...SCHEDULING_QUERY_KEY, unit, "members"],
    queryFn: async (context) => {
      const { members } = await apiClient.GET("/v1/business-units/{business_unit_id}/members", {
        params: { path: { business_unit_id: unit } },
        signal: context.signal,
        ...backgroundHeaders(context),
      });
      // Every access but `client_reviewer` holds `interviews.feedback.write` (multi-tenant spec §6.2).
      return members.filter((member) => member.access !== "client_reviewer");
    },
  });
}

/** Offline, a write sends nothing: a request without a response reads as an unknown outcome. */
function offline() {
  return onlineManager.isOnline() ? undefined : Promise.reject(new Error("Offline: nothing was sent"));
}

export function authorizeCalendar(provider: CalendarProvider) {
  return offline() ?? apiClient.POST("/v1/me/calendar-connection/authorize", { body: { provider } });
}

export function disconnectCalendar() {
  return offline() ?? apiClient.DELETE("/v1/me/calendar-connection");
}

export function createSchedulingLink(unit: string, application: string, body: CreateSchedulingLink) {
  return (
    offline() ??
    apiClient.POST("/v1/business-units/{business_unit_id}/applications/{application_id}/scheduling-links", {
      params: { path: { business_unit_id: unit, application_id: application } },
      body,
    })
  );
}

function linkParams(unit: string, link: string) {
  return { path: { business_unit_id: unit, link_id: link } };
}

export function resendSchedulingLink(unit: string, link: string) {
  return (
    offline() ??
    apiClient.POST("/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/resend", {
      params: linkParams(unit, link),
      body: {},
    })
  );
}

export function cancelSchedulingLink(unit: string, link: string) {
  return (
    offline() ??
    apiClient.POST("/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/cancel", {
      params: linkParams(unit, link),
    })
  );
}

/**
 * The answer holds a booking credential. The caller keeps it in component state only: it must not
 * pass through a query or a mutation, whose caches would keep it (spec §7.4).
 */
export function shareSchedulingLink(unit: string, link: string) {
  return (
    offline() ??
    apiClient.POST("/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/share", {
      params: linkParams(unit, link),
    })
  );
}

export function cancelInterview(unit: string, event: string, reopenLink: boolean) {
  return (
    offline() ??
    apiClient.POST("/v1/business-units/{business_unit_id}/interviews/{event_id}/cancel", {
      params: { path: { business_unit_id: unit, event_id: event } },
      body: { reopen_link: reopenLink },
    })
  );
}

/** Only an `http(s)` address from the API is ever opened or linked. */
export function webUrl(value: string | null | undefined): string | undefined {
  return value && /^https?:\/\//i.test(value) ? value : undefined;
}

export const CALENDAR_RESULTS = [
  "connected",
  "denied",
  "expired",
  "invalid_state",
  "scope_missing",
  "exchange_failed",
  "already_connected",
] as const;
export type CalendarResult = (typeof CALENDAR_RESULTS)[number];

export function calendarResult(value: unknown): CalendarResult | undefined {
  return CALENDAR_RESULTS.find((result) => result === value);
}

export type InvitationState = "pending" | "email" | "whatsapp" | "sms" | "shared" | "notSent";

export function invitationState(link: Pick<SchedulingLink, "invitation_channel" | "invitation_delivery">) {
  const { invitation_channel: channel, invitation_delivery: delivery } = link;
  if (delivery === "Shared") return "shared" satisfies InvitationState;
  if (delivery === "Pending" || delivery === "Sending") return "pending" satisfies InvitationState;
  if (delivery === "Sent") {
    if (channel === "Email") return "email" satisfies InvitationState;
    if (channel === "Whatsapp") return "whatsapp" satisfies InvitationState;
    if (channel === "Sms") return "sms" satisfies InvitationState;
  }
  return "notSent" satisfies InvitationState;
}

const PREFIX = "urn:talvoro:problem:";

const PROBLEMS: Readonly<Record<string, ParseKeys>> = {
  "calendar-already-connected": "interviews.scheduling.errors.alreadyConnected",
  "encryption-not-configured": "interviews.scheduling.errors.notConfigured",
  "calendar-not-connected": "interviews.scheduling.errors.notConnected",
  "application-held": "interviews.scheduling.errors.held",
  "candidate-anonymized": "interviews.scheduling.errors.anonymized",
  "validation-failed": "interviews.scheduling.errors.validation",
  conflict: "interviews.scheduling.errors.stateConflict",
};

export function schedulingErrorKey(error: unknown): ParseKeys {
  const name = isApiError(error) && error.type.startsWith(PREFIX) ? error.type.slice(PREFIX.length) : "";
  if (isApiError(error) && error.errors?.some(({ code }) => code === "scheduling.link_exists")) {
    return "interviews.scheduling.errors.linkExists";
  }
  if (PROBLEMS[name]) return PROBLEMS[name];
  // The change may be saved, so it must not read as safe to repeat.
  if (isWriteOutcomeUnknown(error)) return "interviews.scheduling.errors.outcomeUnknown";
  if (isApiError(error) && error.status === 409) return "interviews.scheduling.errors.stateConflict";
  return "interviews.scheduling.errors.generic";
}
