// Synthetic calendar and scheduling HTTP responses for the self-scheduling pages (spec §9 S5).

import type { Page } from "@playwright/test";

import type { components } from "../../src/lib/api-types.gen";

type Schema = components["schemas"];

function id(number: number): string {
  return `50000000-0000-4000-8000-${String(number).padStart(12, "0")}`;
}

export const schedulingFixtureIds = { interviewer: id(1), link: id(2), event: id(3), connection: id(4), pool: id(7) };

const ids = schedulingFixtureIds;
const at = "2026-03-02T15:00:00Z";

export const sharedBookingUrl = "https://example.test/schedule#t=FixtureBookingCredential0001";
export const authorizationUrl = "https://calendar.example.test/authorize?state=fixture";

export const brokenConnection: Schema["CalendarConnection"] = {
  id: ids.connection,
  provider: "google",
  account_email: "interviewer@example.test",
  status: "needs_reconnect",
  status_reason: "token_revoked",
  created_at: at,
};

export function interview(application: string, job: string): Schema["ScheduledInterview"] {
  return {
    id: ids.event,
    link_id: ids.link,
    application_id: application,
    status: "confirmed",
    title: "Technical interview",
    starts_at: at,
    ends_at: "2026-03-02T16:00:00Z",
    booked_at: at,
    cancelled_at: null,
    cancel_reason: null,
    candidate: { id: id(5), full_name: "Jordan Example" },
    candidate_notified: true,
    candidate_time_zone: "America/Sao_Paulo",
    interviewer: { id: ids.interviewer, display_name: "Sam Interviewer" },
    job: { id: job, title: "Product Designer" },
    pool: null,
    video_url: "https://meet.example.test/room",
    calendar_sync: "synced",
    calendar_sync_reason: null,
    confirmation_channel: "email",
    confirmation_delivery: "sent",
    reminder_channel: "email",
    reminders: [
      { recipient: "candidate", offset_kind: "24h", channel: "email", status: "pending", outcome_code: null },
    ],
  };
}

export type SchedulingFixture = {
  /** The bodies of the writes, by the last path segment. */
  writes: { path: string; body: unknown }[];
  /** Problem bodies that answer the next creates, in order, instead of a new link. */
  refusals: { status: number; type: string; [member: string]: unknown }[];
};

/** Serves the links of one application, and the writes on them. */
export async function installSchedulingFixture(
  page: Page,
  { unit, application, job }: { unit: string; application: string; job: string },
): Promise<SchedulingFixture> {
  const fixture: SchedulingFixture = { writes: [], refusals: [] };
  const unitPath = `/v1/business-units/${unit}`;
  let event = interview(application, job);
  let link: Schema["SchedulingLink"] = {
    id: ids.link,
    application_id: application,
    stage_id: id(6),
    pool: null,
    interviewer: event.interviewer,
    title: "Technical interview",
    title_findings: [],
    duration_minutes: 60,
    min_notice_minutes: 720,
    horizon_days: 14,
    status: "booked",
    expires_at: "2026-03-09T15:00:00Z",
    link_version: 1,
    reschedule_count: 0,
    invitation_channel: "none",
    invitation_delivery: "no_channel",
    shared_at: null,
    created_by: { id: ids.interviewer, kind: "user" },
    created_at: at,
    events: [],
  };
  await page.route(`**${unitPath}/members`, (route) =>
    route.fulfill({
      json: {
        members: [
          {
            user_id: ids.interviewer,
            access: "interviewer",
            display_name: "Sam Interviewer",
            email: "sam@example.test",
            masked_fields: [],
          },
        ],
      } satisfies Schema["MemberList"],
    }),
  );
  await page.route(`**${unitPath}/interviewer-pools?*`, (route) =>
    route.fulfill({
      json: {
        items: [
          {
            id: ids.pool,
            name: "Design panel",
            allocation: "round_robin",
            members: [
              { user: event.interviewer, position: 0, eligibility: "eligible" },
              { user: { id: id(8), display_name: "Alex Panelist" }, position: 1, eligibility: "not_connected" },
            ],
            archived_at: null,
            created_by: { id: ids.interviewer, kind: "user" },
            created_at: at,
            updated_at: at,
          },
        ],
      } satisfies Schema["InterviewerPoolList"],
    }),
  );
  await page.route(`**${unitPath}/interviewer-pools/${ids.pool}/availability?*`, (route) => {
    const from = new URL(route.request().url()).searchParams.get("from") ?? "";
    // Two slots on the second day of the week that was asked for; the colleague is free in the later one.
    const colleague = { id: id(9), display_name: "Maria Aparecida dos Santos Albuquerque" };
    const slot = (hour: number) => new Date(Date.parse(from) + (24 + hour) * 3_600_000).toISOString();
    return route.fulfill({
      json: {
        members: [
          { user: event.interviewer, eligibility: "eligible", slot_count: 2 },
          {
            user: { id: id(8), display_name: "Alex Panelist" },
            eligibility: "provider_unavailable",
            slot_count: 0,
          },
          { user: colleague, eligibility: "eligible", slot_count: 1 },
        ],
        slots: [
          { starts_at: slot(10), user_ids: [ids.interviewer] },
          { starts_at: slot(11), user_ids: [ids.interviewer, colleague.id] },
        ],
      },
    });
  });
  await page.route(`**${unitPath}/applications/${application}/scheduling-links`, (route) => {
    if (route.request().method() === "POST") {
      fixture.writes.push({ path: "create", body: route.request().postDataJSON() });
      const refusal = fixture.refusals.shift();
      if (refusal) {
        return route.fulfill({
          status: refusal.status,
          contentType: "application/problem+json",
          body: JSON.stringify({ title: "Refused", ...refusal }),
        });
      }
      return route.fulfill({ status: 201, json: { ...link, events: [event] } });
    }
    return route.fulfill({ json: { items: [{ ...link, events: [event] }] } satisfies Schema["SchedulingLinkList"] });
  });
  await page.route(`**${unitPath}/scheduling-links/${ids.link}/share`, (route) => {
    fixture.writes.push({ path: "share", body: null });
    link = { ...link, invitation_channel: "shared", invitation_delivery: "shared" };
    return route.fulfill({
      json: { link: { ...link, events: [event] }, url: sharedBookingUrl } satisfies Schema["SharedSchedulingLink"],
      headers: { "cache-control": "no-store" },
    });
  });
  await page.route(`**${unitPath}/scheduling-links/${ids.link}/resend`, (route) => {
    fixture.writes.push({ path: "resend", body: route.request().postDataJSON() });
    return route.fulfill({ json: { ...link, events: [event] } });
  });
  await page.route(`**${unitPath}/scheduling-links/${ids.link}/cancel`, (route) => {
    fixture.writes.push({ path: "cancel-link", body: null });
    link = { ...link, status: "cancelled" };
    event = { ...event, status: "cancelled", cancel_reason: "staff" };
    return route.fulfill({ json: { ...link, events: [event] } });
  });
  await page.route(`**${unitPath}/interviews/${ids.event}/cancel`, (route) => {
    fixture.writes.push({ path: "cancel-interview", body: route.request().postDataJSON() });
    event = { ...event, status: "cancelled", cancel_reason: "staff", candidate_notified: false };
    return route.fulfill({ json: event });
  });
  return fixture;
}
