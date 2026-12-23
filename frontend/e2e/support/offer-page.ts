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
  /** The entry credential of a phone-bound offer, which reads nothing without a proof grant. */
  phone: "phone-offer",
  invalid: "unknown-offer",
} as const;

export const offerPageProof = { code: "123456", grant: "synthetic-proof-grant" } as const;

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

export function offerPageFixture() {
  const states = new Map<string, Schema["CurrentOffer"]>([
    [offerPageTokens.open, offerStateFixture],
    [offerPageTokens.expired, expiredOfferStateFixture],
    [offerPageTokens.accepted, accepted],
    [offerPageTokens.declined, declined],
    [offerPageTokens.shared, { ...offerStateFixture, notified_by_email: false }],
    [offerPageTokens.phone, { ...offerStateFixture, notified_by_email: false }],
  ]);

  return async (request: Request): Promise<Response> => {
    const route = `${request.method} ${new URL(request.url).pathname}`;
    const token = request.headers.get("Authorization")?.replace(/^Offer /, "") ?? "";
    if (route === "GET /v1/offers/current/proof") {
      if (token !== offerPageTokens.phone) return invalidToken();
      const { organization_name, language } = offerStateFixture;
      const prompt: Schema["OfferProofPrompt"] = { organization_name, language, notice };
      return Response.json(prompt, { headers: { "cache-control": "no-store" } });
    }
    if (route === "POST /v1/offers/current/proof/request") {
      if (token !== offerPageTokens.phone) return invalidToken();
      const handle: Schema["OfferProofRequested"] = { handle: "synthetic-handle" };
      return Response.json(handle, { status: 202 });
    }
    if (route === "POST /v1/offers/current/proof/verify") {
      const { code }: Schema["VerifyOfferProof"] = await request.json();
      if (token !== offerPageTokens.phone || code !== offerPageProof.code) return invalidToken();
      const grant: Schema["OfferProofGrant"] = { proof_grant: offerPageProof.grant };
      return Response.json(grant);
    }

    const state = states.get(token);
    const unproven = token === offerPageTokens.phone && request.headers.get("Offer-Proof") !== offerPageProof.grant;
    if (!state || unproven) return invalidToken();
    if (route === "GET /v1/offers/current") return Response.json(state);

    const answer =
      route === "POST /v1/offers/current/accept"
        ? "accepted"
        : route === "POST /v1/offers/current/decline"
          ? "declined"
          : null;
    if (!answer) return problem(404, "not-found", "Not Found");
    if (!("letter" in state)) return problem(409, "offer-expired", "Offer Expired");
    if (state.answer) return problem(409, "offer-state-conflict", "Offer State Conflict");
    const body: Partial<Schema["AcceptOfferRequest"]> = await request.json();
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
    return Response.json(next);
  };
}

export async function useOfferPageFixture(page: Page): Promise<void> {
  const fetchFixture = offerPageFixture();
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
      await route.fulfill({
        status: response.status,
        headers: Object.fromEntries(response.headers),
        body: await response.text(),
      });
    },
  );
}
