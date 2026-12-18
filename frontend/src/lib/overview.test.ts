/**
 * The Overview derivations: counts and dates come only from lists the page already loads, and
 * the setup checklist never guesses a step it cannot read.
 */
import { afterEach, describe, expect, it, vi } from "vitest";

import type { Candidate } from "./candidates";
import {
  dismissSetup,
  firstName,
  hasIncompleteConsent,
  isRetentionDueSoon,
  isSetupDismissed,
  needsAttention,
  overviewSetupKey,
  setupSteps,
  teammateInvited,
  unitsByCountry,
  upcomingDates,
} from "./overview";

const NOW = new Date("2026-12-09T00:00:00Z");

function candidate(overrides: Partial<Candidate> = {}): Candidate {
  return {
    id: "cand-1",
    business_unit_id: "unit-1",
    locale: "en-US",
    created_at: "2026-01-01T00:00:00Z",
    last_activity_at: "2026-01-01T00:00:00Z",
    retention_until: "2027-06-01T00:00:00Z",
    masked_fields: [],
    consents: {
      ai_scoring: { status: "active" },
      interview_recording: { status: "active" },
      talent_pool: { status: "active" },
    },
    ...overrides,
  } as Candidate;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("firstName", () => {
  it("takes the first word and tolerates a missing name", () => {
    expect(firstName("Joana Silva")).toBe("Joana");
    expect(firstName("  Joana  Silva ")).toBe("Joana");
    expect(firstName("")).toBe("");
    expect(firstName(undefined)).toBe("");
  });
});

describe("hasIncompleteConsent", () => {
  it("is true when any purpose is not active, false when all are, and ignores anonymized", () => {
    expect(hasIncompleteConsent(candidate())).toBe(false);
    expect(
      hasIncompleteConsent(
        candidate({
          consents: {
            ai_scoring: { status: "none" },
            interview_recording: { status: "active" },
            talent_pool: { status: "active" },
          },
        }),
      ),
    ).toBe(true);
    expect(
      hasIncompleteConsent(
        candidate({
          anonymized_at: "2026-02-01T00:00:00Z",
          consents: {
            ai_scoring: { status: "none" },
            interview_recording: { status: "none" },
            talent_pool: { status: "none" },
          },
        }),
      ),
    ).toBe(false);
  });
});

describe("isRetentionDueSoon", () => {
  it("bounds the window at 30 days and ignores anonymized and past dates", () => {
    expect(isRetentionDueSoon(candidate({ retention_until: "2026-12-20T00:00:00Z" }), NOW)).toBe(true);
    expect(isRetentionDueSoon(candidate({ retention_until: "2027-02-01T00:00:00Z" }), NOW)).toBe(false);
    expect(isRetentionDueSoon(candidate({ retention_until: "2026-12-01T00:00:00Z" }), NOW)).toBe(false);
    expect(
      isRetentionDueSoon(
        candidate({ retention_until: "2026-12-20T00:00:00Z", anonymized_at: "2026-12-01T00:00:00Z" }),
        NOW,
      ),
    ).toBe(false);
  });
});

describe("needsAttention", () => {
  it("omits zero counts and unreadable sources", () => {
    expect(
      needsAttention({
        jobs: [{ status: "open" }],
        candidates: [candidate()],
        privacyRequests: [{ overdue: false }],
        now: NOW,
      }),
    ).toEqual([]);
    expect(needsAttention({ jobs: undefined, candidates: undefined, privacyRequests: undefined, now: NOW })).toEqual(
      [],
    );
  });

  it("counts drafts, incomplete consents, overdue requests, and due-soon retention", () => {
    const incomplete = candidate({
      id: "cand-2",
      retention_until: "2026-12-20T00:00:00Z",
      consents: {
        ai_scoring: { status: "withdrawn" },
        interview_recording: { status: "active" },
        talent_pool: { status: "active" },
      },
    });
    expect(
      needsAttention({
        jobs: [{ status: "draft" }, { status: "draft" }, { status: "open" }],
        candidates: [candidate(), incomplete],
        privacyRequests: [{ overdue: true }, { overdue: false }],
        now: NOW,
      }),
    ).toEqual([
      { kind: "draftJobs", count: 2 },
      { kind: "incompleteConsent", count: 1 },
      { kind: "overduePrivacy", count: 1 },
      { kind: "retentionDueSoon", count: 1 },
    ]);
  });
});

describe("unitsByCountry", () => {
  it("groups non-archived units by country, most first", () => {
    expect(
      unitsByCountry([
        { country_code: "BR", archived: false },
        { country_code: "BR", archived: false },
        { country_code: "US", archived: false },
        { country_code: "US", archived: true },
      ]),
    ).toEqual([
      { countryCode: "BR", count: 2 },
      { countryCode: "US", count: 1 },
    ]);
  });
});

describe("upcomingDates", () => {
  it("orders retention, consent expiry, and privacy deadlines, capped at five by default", () => {
    const expiring = candidate({
      id: "cand-9",
      retention_until: "2027-01-15T00:00:00Z",
      consents: {
        ai_scoring: { status: "active" },
        interview_recording: { status: "active" },
        talent_pool: { status: "active", expires_at: "2026-12-25T00:00:00Z" },
      },
    });
    const dates = upcomingDates({
      candidates: [candidate({ retention_until: "2026-12-20T00:00:00Z" }), expiring],
      privacyRequests: [
        {
          id: "req-1",
          candidate_id: "cand-1",
          due_at: "2026-12-18T00:00:00Z",
          status: "open",
          overdue: false,
        } as never,
      ],
      now: NOW,
    });
    expect(dates.map((d) => d.kind)).toEqual(["privacyDue", "retention", "consentExpiry", "retention"]);
    expect(dates[0]?.requestId).toBe("req-1");
  });

  it("carries the candidate name so identical dates stay distinguishable", () => {
    const dates = upcomingDates({
      candidates: [
        candidate({ id: "cand-a", full_name: "Ana Souza", retention_until: "2027-06-07T00:00:00Z" }),
        candidate({ id: "cand-b", full_name: "Bruno Lima", retention_until: "2027-06-07T00:00:00Z" }),
      ],
      privacyRequests: [
        {
          id: "req-2",
          candidate_id: "cand-b",
          due_at: "2026-12-20T00:00:00Z",
          status: "open",
          overdue: false,
        } as never,
      ],
      now: NOW,
    });
    expect(dates.map((d) => [d.kind, d.candidateName])).toEqual([
      ["privacyDue", "Bruno Lima"],
      ["retention", "Ana Souza"],
      ["retention", "Bruno Lima"],
    ]);
  });

  it("skips past, overdue, and anonymized entries", () => {
    expect(
      upcomingDates({
        candidates: [candidate({ retention_until: "2026-12-01T00:00:00Z" })],
        privacyRequests: [
          { id: "r", candidate_id: "c", due_at: "2026-12-20T00:00:00Z", status: "open", overdue: true } as never,
        ],
        now: NOW,
      }),
    ).toEqual([]);
  });
});

describe("setupSteps and teammateInvited", () => {
  it("omits steps it cannot read and derives the invite step from users and invitations", () => {
    expect(setupSteps({ jobs: undefined, candidates: [], teammateInvited: undefined })).toEqual([
      { id: "firstCandidate", done: false },
    ]);
    expect(setupSteps({ jobs: [{}], candidates: [{}], teammateInvited: true })).toEqual([
      { id: "firstJob", done: true },
      { id: "firstCandidate", done: true },
      { id: "inviteTeammate", done: true },
    ]);
    expect(teammateInvited(1, 0)).toBe(false);
    expect(teammateInvited(2, undefined)).toBe(true);
    expect(teammateInvited(undefined, 1)).toBe(true);
    expect(teammateInvited(undefined, undefined)).toBe(undefined);
  });
});

describe("setup dismissal", () => {
  it("keys dismissal by organization slug and business unit", () => {
    const stored = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => stored.get(key) ?? null,
      setItem: (key: string, value: string) => stored.set(key, value),
    });
    expect(overviewSetupKey("acme", "unit-1")).toBe("talvoro.overviewSetup.acme.unit-1");
    expect(overviewSetupKey("acme", null)).toBe("talvoro.overviewSetup.acme.no-unit");
    expect(isSetupDismissed("acme", "unit-1")).toBe(false);
    dismissSetup("acme", "unit-1");
    expect(isSetupDismissed("acme", "unit-1")).toBe(true);
    expect(isSetupDismissed("acme", "unit-2")).toBe(false);
    expect(isSetupDismissed("other", "unit-1")).toBe(false);
  });
});
