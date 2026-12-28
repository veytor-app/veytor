// What a recruiter and an interviewer do before a candidate can book, through the real API, and
// what the calendar stand-in holds afterwards.

import { type APIRequestContext, request } from "@playwright/test";

import { type AppDriver, expect } from "./app-test";
import { createOpenJob } from "./career-journey";
import { calendarMockOrigin } from "./editions";
import { type CreatedUser, OwnerApi, uniqueEmail } from "./team-api";
import { randomUUID } from "node:crypto";
import { mkdirSync, rmdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

export const INTERVIEWER_ZONE = "Europe/Berlin";
export const INTERVIEWER_HOURS = { start: "09:00", end: "12:00" };

export type MockEvent = {
  account: string;
  id: string;
  body: { attendees?: { email?: string }[]; start: { dateTime: string } };
  cancelled: boolean;
};

/** The events the stand-in holds for one candidate: every run and project shares the stand-in. */
export async function eventsOf(email: string): Promise<MockEvent[]> {
  const context = await request.newContext();
  try {
    const response = await context.get(`${calendarMockOrigin()}/inspector/events`);
    expect(response.status(), "read the calendar stand-in").toBe(200);
    const events = (await response.json()) as MockEvent[];
    return events.filter((event) => event.body.attendees?.some((attendee) => attendee.email === email));
  } finally {
    await context.dispose();
  }
}

/**
 * The stand-in signs every authorization in as the account named last, so naming it and granting
 * access is one step that parallel workers take in turn.
 */
async function withMockAccount(email: string, connect: (context: APIRequestContext) => Promise<void>) {
  const lock = join(tmpdir(), `veytor-e2e-calendar-account-${process.env.VEYTOR_E2E_RUN_ID}`);
  await expect(() => mkdirSync(lock), "the calendar stand-in's account is free").toPass({ timeout: 60_000 });
  const context = await request.newContext();
  try {
    const named = await context.post(`${calendarMockOrigin()}/inspector/next-account`, {
      data: { email, sub: `sub-${email}`, oid: `oid-${email}` },
    });
    expect(named.ok(), "name the calendar account").toBe(true);
    await connect(context);
  } finally {
    await context.dispose();
    rmdirSync(lock);
  }
}

/** An interviewer of the unit with a connected calendar and Berlin working hours, every day. */
async function addInterviewer(app: AppDriver, owner: OwnerApi, unit: string): Promise<CreatedUser> {
  const user = await owner.createUser("interviewer", "member", [{ business_unit_id: unit, role: "interviewer" }]);
  const origin = app.monitor.appOrigin;
  await withMockAccount(user.email, async () => {
    const context = await request.newContext({ baseURL: origin, extraHTTPHeaders: { Origin: origin } });
    try {
      const session = await context.post("/v1/auth/sessions", {
        data: { organization_slug: user.organizationSlug, email: user.email, password: user.password },
      });
      expect(session.status(), "interviewer sign-in").toBe(200);
      const authorize = await context.post("/v1/me/calendar-connection/authorize", { data: { provider: "google" } });
      expect(authorize.status(), "start the calendar connection").toBe(200);
      const { authorization_url } = (await authorize.json()) as { authorization_url: string };
      // Follows the provider's redirect back to the callback, with the state cookie.
      expect((await context.get(authorization_url)).ok(), "grant calendar access").toBe(true);
      const connection = await context.get("/v1/me/calendar-connection");
      expect(await connection.text(), "the calendar is connected").toContain(user.email);
      const day = [INTERVIEWER_HOURS];
      const saved = await context.put("/v1/me/scheduling-preferences", {
        data: {
          time_zone: INTERVIEWER_ZONE,
          weekly_hours: { mon: day, tue: day, wed: day, thu: day, fri: day, sat: day, sun: day },
        },
      });
      expect(saved.status(), "save the working hours").toBe(200);
    } finally {
      await context.dispose();
    }
  });
  return user;
}

export type Interviewing = {
  owner: OwnerApi;
  interviewer: CreatedUser;
  /** A candidate of the job with a scheduling link to the one interviewer. */
  invite(
    contact: { email: string } | { phone: string },
  ): Promise<{ linkId: string; share(): Promise<URL>; resend(): Promise<void> }>;
  email(local: string): string;
};

/** A unit of its own, an open job, and one connected interviewer. */
export async function prepareInterviewing(app: AppDriver): Promise<Interviewing> {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, app.account);
  const unit = await owner.createUnit(`Scheduling ${randomUUID().slice(0, 8)}`, { countryCode: "US" });
  await app.open("/jobs");
  const job = await createOpenJob(app, unit, "Platform engineer");
  const interviewer = await addInterviewer(app, owner, unit);
  const base = `/v1/business-units/${unit}`;
  return {
    owner,
    interviewer,
    email: (local) => uniqueEmail(app.account, local),
    async invite(contact) {
      const candidate = await owner.createCandidate(unit, { fullName: "Rafa Souza", locale: app.locale, ...contact });
      const application = await owner.write<{ id: string }>("post", `${base}/jobs/${job.id}/applications`, {
        candidate_id: candidate,
      });
      const link = await owner.write<{ id: string }>(
        "post",
        `${base}/applications/${application.id}/scheduling-links`,
        {
          interviewer_user_id: interviewer.id,
          title: "Technical interview",
          duration_minutes: 60,
        },
      );
      const path = `${base}/scheduling-links/${link.id}`;
      return {
        linkId: link.id,
        share: async () => new URL((await owner.write<{ url: string }>("post", `${path}/share`)).url),
        resend: async () => {
          await owner.write("post", `${path}/resend`, {});
        },
      };
    },
  };
}
