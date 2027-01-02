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
  return isApiError(error) ? error : undefined;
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
    const error = await refusal({ type: "urn:talvoro:problem:stage-conflict", items: many });
    expect(error?.refusedApplications).toHaveLength(140);
    expect(error?.refusalReasons).toEqual({ stale: many.map((item) => item.application_id), offers: [] });
  });

  it("reads every application a live offer holds", async () => {
    const error = await refusal({
      type: "urn:talvoro:problem:offer-live",
      offers: [{ application_id: id(1) }, { other: true }],
    });
    expect(error?.refusedApplications).toEqual([id(1)]);
    expect(error?.refusalReasons).toEqual({ stale: [], offers: [id(1)] });
  });

  it("keeps both reasons for a member while preserving the primary list", async () => {
    const error = await refusal({
      type: "urn:talvoro:problem:stage-conflict",
      items: [many[0], many[1], { application_id: "invalid" }],
      offers: [many[1], many[2], null],
    });
    expect(error?.refusedApplications).toEqual([id(0), id(1)]);
    expect(error?.refusalReasons).toEqual({ stale: [id(0), id(1)], offers: [id(1), id(2)] });
  });

  it("reads none from another refusal", async () => {
    const error = await refusal({ type: "urn:talvoro:problem:spam-cluster-changed", items: many, offers: many });
    expect(error?.refusedApplications).toBeUndefined();
    expect(error?.refusalReasons).toBeUndefined();
  });
});
