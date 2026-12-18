/**
 * What the staff Overview shows, derived only from answers the API already gives the page:
 * the signed-in user and their units (`Me`), the active unit's jobs and candidates, and the
 * unit's privacy requests. Every count here is a filter over those lists, so the page never
 * invents a number and never needs a new endpoint.
 */
import type { Candidate, PrivacyRequest } from "./candidates";
import type { Job } from "./jobs/api";
import { CONSENT_PURPOSES } from "./portal";
import { readPreference, STORAGE_KEYS, writePreference } from "./preferences";
import type { Me } from "./session";

export type BusinessUnitSummary = Pick<Me["business_units"][number], "country_code" | "archived">;

/** The given name: the first word of the display name, or "" when there is none. */
export function firstName(displayName: string | undefined): string {
  return displayName?.trim().split(/\s+/)[0] ?? "";
}

/** Whether any consent purpose is not actively granted. Anonymized candidates never count. */
export function hasIncompleteConsent(candidate: Pick<Candidate, "consents" | "anonymized_at">): boolean {
  if (candidate.anonymized_at != null) {
    return false;
  }
  return CONSENT_PURPOSES.some((purpose) => candidate.consents[purpose].status !== "active");
}

const DAY_MS = 86_400_000;

/** Whether a retention date falls in the next `days` days from `now` (inclusive). */
export function isRetentionDueSoon(
  candidate: Pick<Candidate, "retention_until" | "anonymized_at">,
  now: Date,
  days = 30,
): boolean {
  if (candidate.anonymized_at != null) {
    return false;
  }
  const due = new Date(candidate.retention_until).getTime();
  return due >= now.getTime() && due <= now.getTime() + days * DAY_MS;
}

/** Jobs still in draft, the count the Overview names. */
export function draftJobs<T extends Pick<Job, "status">>(jobs: readonly T[]): T[] {
  return jobs.filter((job) => job.status === "draft");
}

export type AttentionKind = "draftJobs" | "incompleteConsent" | "overduePrivacy" | "retentionDueSoon";

export type AttentionItem = { kind: AttentionKind; count: number };

export type AttentionSources = {
  /** `undefined` when the caller cannot read jobs in the active unit. */
  jobs: readonly Pick<Job, "status">[] | undefined;
  /** `undefined` when the caller cannot read candidates in the active unit. */
  candidates: readonly Pick<Candidate, "consents" | "anonymized_at" | "retention_until">[] | undefined;
  /** `undefined` when the caller cannot read the unit's privacy requests. */
  privacyRequests: readonly Pick<PrivacyRequest, "overdue">[] | undefined;
  now: Date;
};

/** The "Needs attention" rows, in display order, each present only with a positive count. */
export function needsAttention(sources: AttentionSources): AttentionItem[] {
  const items: AttentionItem[] = [];
  if (sources.jobs) {
    const count = sources.jobs.filter((job) => job.status === "draft").length;
    if (count > 0) {
      items.push({ kind: "draftJobs", count });
    }
  }
  if (sources.candidates) {
    const consentCount = sources.candidates.filter(hasIncompleteConsent).length;
    if (consentCount > 0) {
      items.push({ kind: "incompleteConsent", count: consentCount });
    }
  }
  if (sources.privacyRequests) {
    const count = sources.privacyRequests.filter((request) => request.overdue).length;
    if (count > 0) {
      items.push({ kind: "overduePrivacy", count });
    }
  }
  if (sources.candidates) {
    const count = sources.candidates.filter((candidate) => isRetentionDueSoon(candidate, sources.now)).length;
    if (count > 0) {
      items.push({ kind: "retentionDueSoon", count });
    }
  }
  return items;
}

/** Units per country code, highest count first, then by country code. */
export function unitsByCountry(units: readonly BusinessUnitSummary[]): { countryCode: string; count: number }[] {
  const counts = new Map<string, number>();
  for (const unit of units) {
    if (unit.archived) {
      continue;
    }
    counts.set(unit.country_code, (counts.get(unit.country_code) ?? 0) + 1);
  }
  return [...counts.entries()]
    .map(([countryCode, count]) => ({ countryCode, count }))
    .sort((a, b) => b.count - a.count || a.countryCode.localeCompare(b.countryCode));
}

export type UpcomingKind = "retention" | "consentExpiry" | "privacyDue";

export type UpcomingDate = {
  kind: UpcomingKind;
  /** ISO date-time the event falls on. */
  at: string;
  candidateId?: string;
  /** The candidate's name as the API sends it (shortened when masked), when known. */
  candidateName?: string;
  requestId?: string;
};

/**
 * The next retention, consent-expiry, and privacy-deadline dates from `now`, soonest first,
 * at most `limit`. Past dates and anonymized candidates are not upcoming.
 */
export function upcomingDates(sources: {
  candidates: readonly Pick<Candidate, "id" | "full_name" | "retention_until" | "anonymized_at" | "consents">[];
  privacyRequests: readonly Pick<PrivacyRequest, "id" | "candidate_id" | "due_at" | "status" | "overdue">[];
  now: Date;
  limit?: number;
}): UpcomingDate[] {
  const now = sources.now.getTime();
  const upcoming: UpcomingDate[] = [];
  const nameOf = (candidate: Pick<Candidate, "full_name">): string | undefined => candidate.full_name ?? undefined;
  const namesById = new Map(sources.candidates.map((candidate) => [candidate.id, nameOf(candidate)]));
  for (const candidate of sources.candidates) {
    if (candidate.anonymized_at != null) {
      continue;
    }
    const candidateName = nameOf(candidate);
    if (new Date(candidate.retention_until).getTime() >= now) {
      upcoming.push({
        kind: "retention",
        at: candidate.retention_until,
        candidateId: candidate.id,
        ...(candidateName ? { candidateName } : {}),
      });
    }
    for (const purpose of CONSENT_PURPOSES) {
      const state = candidate.consents[purpose];
      if (state.status === "active" && state.expires_at && new Date(state.expires_at).getTime() >= now) {
        upcoming.push({
          kind: "consentExpiry",
          at: state.expires_at,
          candidateId: candidate.id,
          ...(candidateName ? { candidateName } : {}),
        });
      }
    }
  }
  for (const request of sources.privacyRequests) {
    const open = request.status === "open" || request.status === "scheduled";
    if (open && !request.overdue && new Date(request.due_at).getTime() >= now) {
      const candidateName = namesById.get(request.candidate_id);
      upcoming.push({
        kind: "privacyDue",
        at: request.due_at,
        candidateId: request.candidate_id,
        ...(candidateName ? { candidateName } : {}),
        requestId: request.id,
      });
    }
  }
  upcoming.sort((a, b) => new Date(a.at).getTime() - new Date(b.at).getTime());
  return upcoming.slice(0, sources.limit ?? 5);
}

export type SetupStepId = "firstJob" | "firstCandidate" | "inviteTeammate";

export type SetupStep = { id: SetupStepId; done: boolean };

/**
 * The first-run checklist, each step from real state only. A step whose source the caller
 * cannot read is `undefined` and the page omits it rather than guessing.
 */
export function setupSteps(sources: {
  jobs: readonly unknown[] | undefined;
  candidates: readonly unknown[] | undefined;
  teammateInvited: boolean | undefined;
}): SetupStep[] {
  const steps: SetupStep[] = [];
  if (sources.jobs) {
    steps.push({ id: "firstJob", done: sources.jobs.length > 0 });
  }
  if (sources.candidates) {
    steps.push({ id: "firstCandidate", done: sources.candidates.length > 0 });
  }
  if (sources.teammateInvited !== undefined) {
    steps.push({ id: "inviteTeammate", done: sources.teammateInvited });
  }
  return steps;
}

/** Whether a teammate has been invited or has joined: another active user, or a pending invite. */
export function teammateInvited(
  activeUserCount: number | undefined,
  pendingInvitations: number | undefined,
): boolean | undefined {
  if (activeUserCount === undefined && pendingInvitations === undefined) {
    return undefined;
  }
  return (activeUserCount ?? 0) > 1 || (pendingInvitations ?? 0) > 0;
}

/** The localStorage key of the setup checklist dismissal, per organization and business unit. */
export function overviewSetupKey(organizationSlug: string, businessUnitId: string | null): string {
  return `${STORAGE_KEYS.overviewSetup}.${organizationSlug}.${businessUnitId ?? "no-unit"}`;
}

export function isSetupDismissed(organizationSlug: string, businessUnitId: string | null): boolean {
  return readPreference(overviewSetupKey(organizationSlug, businessUnitId)) === "dismissed";
}

export function dismissSetup(organizationSlug: string, businessUnitId: string | null): void {
  writePreference(overviewSetupKey(organizationSlug, businessUnitId), "dismissed");
}
