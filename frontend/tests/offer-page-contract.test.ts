import createClient from "openapi-fetch";
import { expect, test } from "vitest";

import { offerPageFixture, offerPageTokens, offerStateFixture } from "../e2e/support/offer-page";
import { createApiClient } from "../src/lib/api-client";
import type { paths } from "../src/lib/api-types.gen";
import { offerPageApi } from "../src/lib/offer-page";

const client = () => createClient<paths>({ baseUrl: "https://example.test", fetch: offerPageFixture() });

const as = (token: string) => ({ header: { Authorization: `Offer ${token}` } });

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

test("a refused link reads as invalid after one request", async () => {
  const requests: string[] = [];
  const fixture = offerPageFixture();
  const api = offerPageApi(
    offerPageTokens.invalid,
    createApiClient({
      baseUrl: "https://example.test",
      fetch: (request) => {
        requests.push(new URL(request.url).pathname);
        return fixture(request);
      },
    }),
  );

  expect(await api.load()).toEqual({ kind: "invalid" });
  expect(requests).toEqual(["/v1/offers/current"]);
});

test("an identical accept retry answers again, another answer is refused, and an expired offer takes none", async () => {
  const api = client();
  const body = {
    signature_name: "Alex Example",
    letter_sha256: offerStateFixture.letter.sha256,
    disclosure_version: offerStateFixture.disclosure.version,
    disclosure_sha256: offerStateFixture.disclosure.sha256,
    agree_to_electronic_signature: true,
  };
  const accept = (token: string) => api.POST("/v1/offers/current/accept", { params: as(token), body });

  const first = await accept(offerPageTokens.open);
  expect(first.data?.status).toBe("accepted");
  const retry = await accept(offerPageTokens.open);
  expect(retry.response.status).toBe(200);
  expect(retry.data).toEqual(first.data);

  const other = await api.POST("/v1/offers/current/accept", {
    params: as(offerPageTokens.open),
    body: { ...body, signature_name: "Another Name" },
  });
  expect(other.error?.type).toBe("urn:talvoro:problem:offer-state-conflict");
  const decline = await api.POST("/v1/offers/current/decline", {
    params: as(offerPageTokens.open),
    body: { reason: "personal" },
  });
  expect(decline.error?.type).toBe("urn:talvoro:problem:offer-state-conflict");
  expect((await accept(offerPageTokens.expired)).error?.type).toBe("urn:talvoro:problem:offer-expired");
});
