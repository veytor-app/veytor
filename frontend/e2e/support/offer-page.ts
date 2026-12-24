// Synthetic candidate offer page responses for pages built before the handlers ship. Each state
// of the page has a link token of its own.

import type { Page } from "@playwright/test";

import type { components } from "../../src/lib/api-types.gen";

type Schema = components["schemas"];

export const offerPageTokens = {
  open: "open-offer",
  expired: "expired-offer",
  accepted: "accepted-offer",
  declined: "declined-offer",
  /** No receipt will be emailed: the link was shared by a staff user. */
  shared: "shared-offer",
  invalid: "unknown-offer",
} as const;

const answeredAt = "2026-01-02T10:00:00Z";
const notice = { privacy_portal_url: "https://example.test/portal/example-co" };

export const offerStateFixture: Schema["OfferState"] = {
  organization_name: "Example Co",
  business_unit_name: "Example Unit",
  job_title: "Platform Engineer",
  language: "en-US",
  status: "sent_to_candidate",
  letter: {
    text: "Hello, Alex Example.\n\nWe are pleased to offer you the position of Platform Engineer.",
    sha256: "1".repeat(64),
  },
  terms: {
    contract_type_label: "Full-time",
    start_date: "2026-02-02",
    currency: "USD",
    base_salary_cents: 12_000_000,
    salary_period: "year",
    sign_on_bonus_cents: 500_000,
    variable_pay_target_cents: null,
    additional_terms: "",
  },
  expires_at: "2026-01-08T09:00:00Z",
  expired: false,
  disclosure: {
    text: "By typing your name you sign this offer electronically.",
    version: 1,
    locale: "en-US",
    sha256: "2".repeat(64),
  },
  answer: null,
  notice,
  notified_by_email: true,
};

export const expiredOfferStateFixture: Schema["ExpiredOfferState"] = {
  organization_name: "Example Co",
  language: "en-US",
  expired: true,
  expires_at: "2026-01-08T09:00:00Z",
  notice,
};

const accepted: Schema["OfferState"] = {
  ...offerStateFixture,
  status: "accepted",
  answer: { status: "accepted", answered_at: answeredAt, signature_name: "Alex Example" },
};

const declined: Schema["OfferState"] = {
  ...offerStateFixture,
  status: "declined",
  answer: { status: "declined", answered_at: answeredAt, signature_name: null },
};

function problem(status: number, slug: string, title: string): Response {
  const body: Schema["ProblemDetails"] = { type: `urn:talvoro:problem:${slug}`, title, status, detail: title };
  return Response.json(body, { status, headers: { "content-type": "application/problem+json" } });
}

/** One body for every refused link. */
const invalidToken = () => problem(400, "invalid-token", "Invalid Token");

export function offerPageFixture(language: string = offerStateFixture.language) {
  const states = new Map<string, Schema["CurrentOffer"]>([
    [offerPageTokens.open, offerStateFixture],
    [offerPageTokens.expired, expiredOfferStateFixture],
    [offerPageTokens.accepted, accepted],
    [offerPageTokens.declined, declined],
    [offerPageTokens.shared, { ...offerStateFixture, notified_by_email: false }],
  ]);
  for (const [token, state] of states) states.set(token, { ...state, language });

  /** The accept request that was recorded, so that an identical retry is answered again. */
  const acceptedRequests = new Map<string, string>();

  return async (request: Request): Promise<Response> => {
    const route = `${request.method} ${new URL(request.url).pathname}`;
    const token = request.headers.get("Authorization")?.replace(/^Offer /, "") ?? "";
    const state = states.get(token);
    if (!state) return invalidToken();
    if (route === "GET /v1/offers/current") return Response.json(state);

    const answer =
      route === "POST /v1/offers/current/accept"
        ? "accepted"
        : route === "POST /v1/offers/current/decline"
          ? "declined"
          : null;
    if (!answer) return problem(404, "not-found", "Not Found");
    if (!("letter" in state)) return problem(409, "offer-expired", "Offer Expired");
    const sent = await request.text();
    if (state.answer) {
      if (answer === "accepted" && acceptedRequests.get(token) === sent) return Response.json(state);
      return problem(409, "offer-state-conflict", "Offer State Conflict");
    }
    const body: Partial<Schema["AcceptOfferRequest"]> = JSON.parse(sent);
    const next: Schema["OfferState"] = {
      ...state,
      status: answer,
      answer: {
        status: answer,
        answered_at: answeredAt,
        signature_name: body.signature_name ?? null,
      },
    };
    states.set(token, next);
    if (answer === "accepted") acceptedRequests.set(token, sent);
    return Response.json(next);
  };
}

export type OfferPageFixtureOptions = {
  /** The offers' language. */
  language?: string;
  /** How many answers are recorded while their response never arrives. */
  lostAnswers?: number;
};

export async function useOfferPageFixture(page: Page, options: OfferPageFixtureOptions = {}): Promise<void> {
  const fetchFixture = offerPageFixture(options.language);
  let lost = options.lostAnswers ?? 0;
  await page.route(
    ({ pathname }) => pathname.startsWith("/v1/offers/current"),
    async (route) => {
      const request = route.request();
      const response = await fetchFixture(
        new Request(request.url(), {
          method: request.method(),
          headers: await request.allHeaders(),
          body: request.method() === "GET" ? undefined : request.postData(),
        }),
      );
      if (lost > 0 && /\/(accept|decline)$/.test(request.url())) {
        lost -= 1;
        await route.abort("connectionreset");
        return;
      }
      await route.fulfill({
        status: response.status,
        headers: Object.fromEntries(response.headers),
        body: await response.text(),
      });
    },
  );
}
