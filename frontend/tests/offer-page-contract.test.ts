import createClient from "openapi-fetch";
import { expect, test } from "vitest";

import { offerPageFixture, offerPageProof, offerPageTokens, offerStateFixture } from "../e2e/support/offer-page";
import type { paths } from "../src/lib/api-types.gen";

const client = () => createClient<paths>({ baseUrl: "https://example.test", fetch: offerPageFixture() });

const as = (token: string, grant?: string) => ({
  header: { Authorization: `Offer ${token}`, "Offer-Proof": grant },
});

test("each link state reads as the page shows it", async () => {
  const api = client();
  const read = (token: string) => api.GET("/v1/offers/current", { params: as(token) });

  for (const [token, status] of [
    [offerPageTokens.open, "sent_to_candidate"],
    [offerPageTokens.accepted, "accepted"],
    [offerPageTokens.declined, "declined"],
  ] as const) {
    const { data } = await read(token);
    expect(data && "status" in data && data.status).toBe(status);
  }

  const expired = await read(offerPageTokens.expired);
  expect(expired.data?.expired).toBe(true);
  expect(expired.data).not.toHaveProperty("letter");

  const shared = await read(offerPageTokens.shared);
  expect(shared.data).toHaveProperty("notified_by_email", false);

  const invalid = await read(offerPageTokens.invalid);
  expect(invalid.response.status).toBe(400);
  expect(invalid.error?.type).toBe("urn:talvoro:problem:invalid-token");
});

test("a phone-bound offer opens only after a code", async () => {
  const api = client();
  const params = as(offerPageTokens.phone);
  const before = await api.GET("/v1/offers/current", { params });
  expect(before.response.status).toBe(400);

  const requested = await api.POST("/v1/offers/current/proof/request", { params });
  expect(requested.response.status).toBe(202);
  const wrong = await api.POST("/v1/offers/current/proof/verify", { params, body: { code: "000000" } });
  expect(wrong.error?.type).toBe("urn:talvoro:problem:invalid-token");
  const proven = await api.POST("/v1/offers/current/proof/verify", { params, body: { code: offerPageProof.code } });

  const after = await api.GET("/v1/offers/current", {
    params: as(offerPageTokens.phone, proven.data?.proof_grant),
  });
  expect(after.data).toHaveProperty("job_title", offerStateFixture.job_title);
});

test("only the entry credential of a phone-bound offer gets the code prompt", async () => {
  const api = client();
  const prompt = (token: string) => api.GET("/v1/offers/current/proof", { params: as(token) });

  const phone = await prompt(offerPageTokens.phone);
  expect(phone.data).toEqual({
    organization_name: offerStateFixture.organization_name,
    language: offerStateFixture.language,
    notice: offerStateFixture.notice,
  });
  expect(phone.response.headers.get("Cache-Control")).toBe("no-store");

  for (const token of Object.values(offerPageTokens).filter((value) => value !== offerPageTokens.phone)) {
    const refused = await prompt(token);
    expect(refused.error?.type, token).toBe("urn:talvoro:problem:invalid-token");
  }
});

test("an answer is recorded once and an expired offer takes none", async () => {
  const api = client();
  const body = {
    signature_name: "Alex Example",
    letter_sha256: offerStateFixture.letter.sha256,
    disclosure_version: offerStateFixture.disclosure.version,
    disclosure_sha256: offerStateFixture.disclosure.sha256,
    agree_to_electronic_signature: true,
  };
  const accept = (token: string) => api.POST("/v1/offers/current/accept", { params: as(token), body });

  expect((await accept(offerPageTokens.open)).data?.status).toBe("accepted");
  expect((await accept(offerPageTokens.open)).response.status).toBe(409);
  expect((await accept(offerPageTokens.expired)).error?.type).toBe("urn:talvoro:problem:offer-expired");
});
