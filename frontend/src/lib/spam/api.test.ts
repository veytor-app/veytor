import { describe, expect, it } from "vitest";

import { createApiClient, isApiError } from "@/lib/api-client";

import { similarityShare } from "./api";

async function refusal(body: unknown) {
  const client = createApiClient({
    origin: "https://app.example.test",
    fetch: () =>
      Promise.resolve(
        new Response(JSON.stringify(body), { status: 409, headers: { "content-type": "application/problem+json" } }),
      ),
  });
  const error = await client.GET("/v1/me").catch((caught: unknown) => caught);
  return isApiError(error) ? error.refusedApplications : undefined;
}

const id = (number: number) => `30000000-0000-4000-8000-${String(number).padStart(12, "0")}`;
const many = Array.from({ length: 140 }, (_, index) => ({ application_id: id(index) }));

describe("similarityShare", () => {
  it("is the share of equal fingerprint bits, never rounded up", () => {
    expect(similarityShare(64)).toBe(1);
    expect(similarityShare(61)).toBe(0.95);
    expect(similarityShare(63)).toBe(0.98);
  });
});

describe("the applications a refused review names", () => {
  it("reads every stale member, past the public bulk move's 100", async () => {
    await expect(refusal({ type: "urn:talvoro:problem:stage-conflict", items: many })).resolves.toHaveLength(140);
  });

  it("reads every application a live offer holds", async () => {
    await expect(
      refusal({ type: "urn:talvoro:problem:offer-live", offers: [{ application_id: id(1) }, { other: true }] }),
    ).resolves.toEqual([id(1)]);
  });

  it("reads none from another refusal", async () => {
    await expect(refusal({ type: "urn:talvoro:problem:spam-cluster-changed", items: many })).resolves.toBeUndefined();
  });
});
